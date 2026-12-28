//! `LightRenderer::render`: upload a scene and record its lighting passes.

#![forbid(unsafe_code)]

use super::*;

impl LightRenderer {
    /// Light `base` (the UI without text, linear, filterable; premultiplied when using
    /// [`OutputAlpha::Premultiplied`]) and composite `text` (premultiplied linear) over it into `target`, applying
    /// [`LightRenderer::effective_output_resolve`] (default: opaque, SDR-referred `0.8 -> 1.0` soft shoulder even on
    /// floating-point targets). Returns `false` and records nothing when there's nothing to light.
    #[allow(clippy::too_many_arguments)] // A pass's inputs, spelled out: base, text, and where they land.
    pub fn render(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        scene: &Scene<'_>,
        base: &rune_gpu::TextureView,
        text: &rune_gpu::TextureView,
        target: &rune_gpu::TextureView,
    ) -> bool {
        static EMPTY_POLYGONS: PolygonBuffer = PolygonBuffer::new();
        self.render_with_polygons(device, queue, encoder, scene, &EMPTY_POLYGONS, base, text, target)
    }

    /// Like [`LightRenderer::render`], also supplying the [`PolygonBuffer`] referenced by any
    /// [`FLAG_POLYGON`] primitives in `scene.prims`.
    ///
    /// Polygon edge storage on the GPU is allocated lazily on the first non-empty `polygons` frame
    /// and released when an idle frame returns `false`. Any [`FLAG_POLYGON`] primitive whose edge
    /// range falls outside `polygons` is safely ignored by the shaders.
    #[allow(clippy::too_many_arguments)] // Mirrors `render` with the optional polygon edge buffer.
    pub fn render_with_polygons(
        &mut self,
        device: &rune_gpu::Device,
        _queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        scene: &Scene<'_>,
        polygons: &PolygonBuffer,
        base: &rune_gpu::TextureView,
        text: &rune_gpu::TextureView,
        target: &rune_gpu::TextureView,
    ) -> bool {
        let any_emit = scene.prims.iter().any(|p| p.flags() & FLAG_EMISSIVE != 0) || scene.emission.is_some();
        if scene.lights.is_empty() && !(any_emit && scene.settings.gi.is_some()) {
            self.release_gi_targets();
            let prims_shrunk = self.prims.shrink_if_oversized(device, 0, PRIM_MIN_BYTES);
            let poly_dropped = self.poly_edges.take().is_some();
            if prims_shrunk || poly_dropped {
                self.rebind_prims(device);
                self.scene_bg.clear();
                if prims_shrunk {
                    self.comp_bg.clear();
                    self.t.uploads.a = None;
                }
                if poly_dropped {
                    self.t.uploads.c = None;
                }
            }
            return false;
        }
        let s = &scene.settings;
        let used_bytes = (scene.prims.len() as u64).saturating_mul(std::mem::size_of::<Prim>() as u64);
        let mut prims_replaced = self.prims.shrink_if_oversized(device, used_bytes, PRIM_MIN_BYTES);
        prims_replaced |= self.prims.ensure(device, scene.prims.len());
        let raw_edges = polygons.edges();
        let edges = &raw_edges[..raw_edges.len().min(MAX_POLYGON_EDGES)];
        let poly_replaced = if edges.is_empty() {
            self.poly_edges
                .as_mut()
                .is_some_and(|buf| buf.shrink_if_oversized(device, 0, POLY_MIN_BYTES))
        } else if let Some(buf) = self.poly_edges.as_mut() {
            let poly_bytes = (edges.len() as u64).saturating_mul(std::mem::size_of::<[f32; 4]>() as u64);
            let mut replaced = buf.shrink_if_oversized(device, poly_bytes, POLY_MIN_BYTES);
            replaced |= buf.ensure(device, edges.len());
            replaced
        } else {
            let mut buf = rune_staging::GrowBuffer::new(
                device,
                "light poly edges",
                rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST,
                std::mem::size_of::<[f32; 4]>(),
                INITIAL_POLY_EDGES.max(edges.len()),
                0,
            );
            self.poly_edges = Some(buf);
            true
        };
        if prims_replaced || poly_replaced {
            self.rebind_prims(device);
            self.scene_bg.clear();
            if prims_replaced {
                self.comp_bg.clear();
                self.t.uploads.a = None;
            }
            if poly_replaced {
                self.t.uploads.c = None;
            }
        }
        self.t.uploads.sync_lost(self.staging.lost());
        targets::upload_slice_if_changed(
            &self.staging,
            self.prims.buffer(),
            bytemuck::cast_slice(scene.prims),
            &mut self.t.uploads.a,
        );
        if let Some(buf) = self.poly_edges.as_ref() {
            targets::upload_slice_if_changed(
                &self.staging,
                buf.buffer(),
                bytemuck::cast_slice(edges),
                &mut self.t.uploads.c,
            );
        }
        let nl = scene.lights.len().min(MAX_LIGHTS);
        targets::upload_slice_if_changed(
            &self.staging,
            &self.lights,
            bytemuck::cast_slice(&scene.lights[..nl]),
            &mut self.t.uploads.b,
        );
        let zmax = scene.prims.iter().filter(|p| p.flags() & FLAG_OCCLUDER != 0).fold(0.0f32, |m, p| m.max(p.z[1]));
        let shafts = scene.lights.iter().any(|l| l.extra[0] > 0.0);
        let gi = s.gi.filter(|g| any_emit || (g.bounce > 0.0 && nl > 0));
        let packed = resolve::pack_frame_resolve(self.output_format, self.output_resolve);
        let extra = gi.is_some() && scene.emission.is_some();
        let flags = gi.is_some() as u32
            | (shafts as u32) << 1
            | packed.flags
            | ((s.contact_ao > 0.0) as u32) << 3
            | (extra as u32) << 4;
        if gi.is_some() {
            self.gi_targets(device);
            if self.inspect {
                self.own_targets(device);
            } else {
                self.release_own_targets();
            }
        } else {
            self.release_gi_targets();
        }
        self.timed = self.timing() && self.timestamps;
        if self.timed && self.query.is_none() {
            self.query = Some(Self::queries(device));
        }
        self.timed_gi = gi.is_some();
        let g = gi.unwrap_or_default();
        let fu = FrameU {
            sf: [self.width as f32, self.height as f32, self.field_size.0 as f32, self.field_size.1 as f32],
            gs: [self.gi_size.0 as f32, self.gi_size.1 as f32, 0.5, GI_SCALE],
            ambient: [s.ambient[0], s.ambient[1], s.ambient[2], s.exposure],
            counts: [scene.prims.len() as u32, nl as u32, CASCADES, flags],
            misc: [zmax, s.time, s.seed, s.shafts_over],
            text: [s.text.floor, s.text.ceiling, s.text.lit, s.text.specular],
            gi: [g.strength, g.air, g.bounce, g.absorption],
            bg: [s.background_gloss, s.background_roughness, s.contact_ao, s.rim],
            ext: [s.albedo_floor, g.emission, packed.headroom, edges.len() as f32],
        };
        let words = fu.to_words();
        self.t.uploads.write_uniform(&self.staging, &self.uniforms, bytemuck::bytes_of(&words));
        self.staging.flush(encoder);

        let query = self.query.as_ref().filter(|_| self.timed);
        let ts = |i: u32| {
            query.map(|(qs, _, _)| rune_gpu::ComputePassTimestampWrites {
                query_set: qs,
                beginning_of_pass_write_index: Some(i),
                end_of_pass_write_index: Some(i + 1),
            })
        };
        // Render-pass timestamps are unreliable on tile GPUs, so the two render passes are timed between the end of
        // an empty marker pass before them and the start of the compute pass (or marker) after them.
        let marker = |encoder: &mut rune_gpu::CommandEncoder, passes: &mut u32, begin: Option<u32>, end: Option<u32>| {
            if let Some((qs, _, _)) = query {
                *passes += 1;
                let mut pass = encoder.begin_compute_pass(&rune_gpu::ComputePassDescriptor {
                    label: Some("light ts marker"),
                    timestamp_writes: Some(rune_gpu::ComputePassTimestampWrites {
                        query_set: qs,
                        beginning_of_pass_write_index: begin,
                        end_of_pass_write_index: end,
                    }),
                });
                pass.set_pipeline(&self.noop_pipe);
                pass.dispatch_workgroups(1, 1, 1);
            }
        };
        let mut passes = 0;
        marker(encoder, &mut passes, None, Some(0));

        {
            fn clear(v: &rune_gpu::TextureView, c: rune_gpu::Color) -> rune_gpu::RenderPassColorAttachment<'_> {
                rune_gpu::RenderPassColorAttachment {
                    view: v,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(c), store: rune_gpu::StoreOp::Store },
                }
            }
            let gb0 = clear(&self.t.gb0, rune_gpu::Color { r: 1e4, g: 0.0, b: 0.0, a: 0.0 });
            let gb1 = clear(&self.t.gb1, rune_gpu::Color::TRANSPARENT);
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("light surface"),
                color_attachments: &[Some(gb0), Some(gb1)],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !scene.prims.is_empty() {
                pass.set_pipeline(&self.gbuf_pipe);
                pass.set_bind_group(0, &self.gbuf_bg, &[]);
                pass.draw(0..4, 0..scene.prims.len() as u32);
            }
        }
        let wg = |w: u32, h: u32| (w.div_ceil(8), h.div_ceil(8));
        passes += 2;
        {
            let mut pass = encoder.begin_compute_pass(&rune_gpu::ComputePassDescriptor { label: Some("light field"), timestamp_writes: ts(1) });
            pass.set_pipeline(&self.field_pipe);
            pass.set_bind_group(0, &self.t.field_bg, &[]);
            let (x, y) = (self.field_size.0.div_ceil(16), self.field_size.1.div_ceil(16));
            pass.dispatch_workgroups(x, y, 1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&rune_gpu::ComputePassDescriptor { label: Some("light shadows"), timestamp_writes: ts(3) });
            pass.set_pipeline(&self.shadow_pipe);
            pass.set_bind_group(0, &self.t.shadow_bg, &[]);
            let (x, y) = wg(self.field_size.0, self.field_size.1);
            pass.dispatch_workgroups(x, y, 1);
        }
        // GI: media, then each cascade top down, then fluence, each in its own timed pass.
        let smp = rune_gpu::BindingResource::Sampler(&self.sampler);
        if let (Some(_), Some(gt)) = (gi, self.t.gi.as_ref()) {
            let gi_pass = |encoder: &mut rune_gpu::CommandEncoder, label: &str, q: u32, f: &dyn Fn(&mut rune_gpu::ComputePass<'_>)| {
                let mut pass = encoder.begin_compute_pass(&rune_gpu::ComputePassDescriptor { label: Some(label), timestamp_writes: ts(q) });
                pass.set_bind_group(0, &self.gi_bg0, &[]);
                f(&mut pass);
            };
            let poly_buf = self.poly_edges.as_ref().map_or(&self.lights, rune_staging::GrowBuffer::buffer);
            let scene_bg = self.scene_bg.get((self.prims.buffer().clone(), poly_buf.clone(), scene.emission.cloned()), || {
                bind(
                    device,
                    &self.scene_bgl,
                    [
                        self.prims.as_entire_binding(),
                        self.lights.as_entire_binding(),
                        tv(&self.t.vis),
                        tv(scene.emission.unwrap_or(&self.black)),
                        smp.clone(),
                        tv(&gt.scene_emit),
                        tv(&gt.scene_occ),
                        poly_buf.as_entire_binding(),
                    ],
                )
            });
            gi_pass(encoder, "gi scene", 5, &|pass| {
                pass.set_pipeline(&self.scene_pipe);
                pass.set_bind_group(1, scene_bg, &[]);
                let (x, y) = wg(self.gi_size.0, self.gi_size.1);
                pass.dispatch_workgroups(x, y, 1);
            });
            for (k, bg) in gt.cascade_bgs.iter().enumerate() {
                let n = CASCADES - 1 - k as u32;
                gi_pass(encoder, "gi cascade", 7 + 2 * n, &|pass| {
                    pass.set_pipeline(&self.cascade_pipe);
                    pass.set_bind_group(1, bg, &[]);
                    let (x, y) = wg(self.gi_size.0 * 2, self.gi_size.1 * 2);
                    pass.dispatch_workgroups(x, y, 1);
                });
            }
            let fq = 7 + 2 * CASCADES;
            gi_pass(encoder, "gi fluence", fq, &|pass| {
                pass.set_pipeline(&self.fluence_pipe);
                pass.set_bind_group(1, &gt.fluence_bg, &[]);
                let (x, y) = wg(self.gi_size.0, self.gi_size.1);
                pass.dispatch_workgroups(x, y, 1);
            });
            passes += 2 + CASCADES;
            if self.inspect && !gt.own_bgs.is_empty() {
                let mut pass = encoder.begin_compute_pass(&rune_gpu::ComputePassDescriptor { label: Some("gi inspect"), timestamp_writes: None });
                pass.set_bind_group(0, &self.gi_bg0, &[]);
                pass.set_pipeline(&self.cascade_pipe);
                for bg in &gt.own_bgs {
                    pass.set_bind_group(1, bg, &[]);
                    let (x, y) = wg(self.gi_size.0 * 2, self.gi_size.1 * 2);
                    pass.dispatch_workgroups(x, y, 1);
                }
                passes += 1;
            }
        }
        let fluence = match (gi, self.t.gi.as_ref()) {
            (Some(_), Some(gt)) => &gt.fluence,
            _ => &self.black,
        };
        let comp_bg = self.comp_bg.get((self.prims.buffer().clone(), [base.clone(), text.clone(), fluence.clone()]), || {
            bind(
                device,
                &self.comp_bgl,
                [
                    frame_binding(&self.uniforms),
                    self.prims.as_entire_binding(),
                    self.lights.as_entire_binding(),
                    tv(base),
                    tv(text),
                    tv(&self.t.gb0),
                    tv(&self.t.gb1),
                    tv(&self.t.vis),
                    tv(&self.t.air),
                    tv(fluence),
                    tv(&self.t.field),
                    smp,
                ],
            )
        });
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("light composite"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.comp_pipe);
            pass.set_bind_group(0, comp_bg, &[]);
            pass.draw(0..3, 0..1);
        }
        let last = self.last_query();
        marker(encoder, &mut passes, Some(last), None);
        if let Some((qs, resolve, read)) = query {
            encoder.resolve_query_set(qs, 0..last + 1, resolve, 0);
            encoder.copy_buffer_to_buffer(resolve, 0, read, 0, (last as u64 + 1) * 8);
        }
        self.compute_passes = passes;
        true
    }

    /// Compute passes the last `render` recorded, timestamp markers included. For tests.
    #[doc(hidden)]
    pub fn compute_passes(&self) -> u32 {
        self.compute_passes
    }
}
