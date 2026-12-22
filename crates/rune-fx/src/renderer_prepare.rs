//! `FxRenderer::prepare`: cull, pack and upload a frame's effects.

use super::*;

impl FxRenderer {
    /// Cull, pack and upload. Layer `i` of `frame.layers` can then be drawn with `draw_layer(pass, i)`.
    pub fn prepare(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, frame: &FxFrame) -> FxStats {
        self.prepare_with_slots(device, queue, frame, &[])
    }

    /// Like `prepare`, with device scale and clipping for each layer's effect slot.
    /// Entries correspond to `frame.layers`; missing entries use `FxSlot::default()`.
    pub fn prepare_with_slots(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, frame: &FxFrame, slots: &[FxSlot]) -> FxStats {
        self.prepare_frame(device, queue, None, frame, slots)
    }

    /// Like `prepare_with_slots`, recording the frame's uploads into `encoder` instead of
    /// submitting them on their own: one submission per frame instead of two. Draw the layers
    /// from passes recorded into `encoder` after this (or into an encoder submitted after it).
    pub fn prepare_with_encoder(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, encoder: &mut rune_gpu::CommandEncoder, frame: &FxFrame, slots: &[FxSlot]) -> FxStats {
        self.prepare_frame(device, queue, Some(encoder), frame, slots)
    }

    fn prepare_frame(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, encoder: Option<&mut rune_gpu::CommandEncoder>, frame: &FxFrame, slots: &[FxSlot]) -> FxStats {
        if let Some(srgb) = self.srgb {
            let target = if srgb { self.format.remove_srgb_suffix() } else { self.format.add_srgb_suffix() };
            self.set_format(target);
        }
        let mut stats = FxStats::default();
        self.scratch.clear();
        self.scratch_xf.clear();
        self.lightning.begin_frame();
        self.prepared.clear();
        self.binds.begin();
        self.blur_binds.begin();
        let vw = frame.viewport[0] as f32;
        let vh = frame.viewport[1] as f32;
        self.viewport = frame.viewport;
        self.blur_weights.clear();
        self.blur_cleared = 0;
        if let Some(sims) = self.sims.as_mut() {
            sims.begin_frame();
        }
        let mut blue_noise = None;
        let mut max_blur_px = 0.0f32;
        let mut deferred_binds = false;
        let mut had_electric = false;
        for (index, layer) in frame.layers.iter().enumerate() {
            let slot = slots.get(index).copied().unwrap_or_default();
            let Some((kind, mut inst, b)) = layer.pack() else {
                stats.culled_idle += 1;
                self.prepared.push(None);
                continue;
            };
            let s = if slot.scale.is_finite() && slot.scale > 0.0 { slot.scale } else { frame.scale };
            let c = slot.clip;
            let bounds_ok = b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite() && b.w >= 0.0 && b.h >= 0.0;
            let clip_ok = c.into_iter().all(f32::is_finite) && c[2] > c[0] && c[3] > c[1];
            if !s.is_finite() || s <= 0.0 || vw <= 0.0 || vh <= 0.0 || !bounds_ok || !clip_ok {
                stats.culled_offscreen += 1;
                self.prepared.push(None);
                continue;
            }
            let x0 = (b.x * s).floor().max(c[0].floor()).max(0.0);
            let y0 = (b.y * s).floor().max(c[1].floor()).max(0.0);
            let x1 = ((b.x + b.w) * s).ceil().min(c[2].ceil()).min(vw);
            let y1 = ((b.y + b.h) * s).ceil().min(c[3].ceil()).min(vh);
            if x0.is_nan() || y0.is_nan() || x1.is_nan() || y1.is_nan() || x1 <= x0 || y1 <= y0 {
                stats.culled_offscreen += 1;
                self.prepared.push(None);
                continue;
            }
            had_electric |= matches!(layer.fx, Fx::Electric(_));
            layer.fill_with_scratch(&mut inst, &mut self.scratch_xf, &mut blue_noise, &mut self.lightning);
            let grid = match (&layer.fx, self.sims.as_mut()) {
                (Fx::Fire(p), Some(sims)) if matches!(p.style, FireStyle::Top | FireStyle::Heat) => {
                    let pl = sims.plan(device, layer, p, b, layer.reduced_motion);
                    inst.t[2] = 4.0;
                    inst.aux = [pl.origin[0], pl.origin[1], pl.extent[0], pl.extent[1]];
                    inst.p3[1] = pl.fade_w;
                    inst.p3[2] = b.h;
                    Some(pl.index)
                }
                _ => None,
            };
            inst.bounds = [x0, y0, x1, y1];
            inst.clip = slot.clip;
            inst.fade = slot.fade;
            inst.shape[1] = s;
            inst.t[3] = ((inst.t[3] as u32) | (slot.blend.code() << 1)) as f32;
            let needs_bd = layer.fx.needs_backdrop() || slot.blend.needs_backdrop();
            stats.needs_backdrop |= needs_bd;
            let blur_px = match layer.fx {
                Fx::Distort(DistortParams::Lens(p)) => p.frost_blur_pt() * s,
                Fx::Fill(FillParams { style: FillStyle::FlutedGlass(p), .. }) if p.frost.is_finite() && p.frost > 0.0 => {
                    p.frost.min(1.0) * LENS_FROST_SIGMA * s
                }
                _ => 0.0,
            };
            let blur_px = if blur_px.is_finite() { blur_px.max(0.0) } else { 0.0 };
            if blur_px > 0.0 {
                max_blur_px = max_blur_px.max(blur_px);
            }
            // Layers that bind the same resources share one group, kept across frames.
            // Frosted layers with a frame backdrop wait until `self.blur` is sized after culling.
            let defer_bind = blur_px > 0.0 && frame.backdrop.is_some();
            deferred_binds |= defer_bind;
            let bind = if defer_bind {
                0
            } else {
                let reads_bd = needs_bd && frame.backdrop.is_some();
                let bd = if reads_bd { frame.backdrop.unwrap() } else { &self.dummy };
                let src = match (grid, self.sims.as_ref()) {
                    (Some(g), Some(sims)) => sims.final_view(g),
                    _ => layer.source.and_then(|s| frame.sources.get(s.slot as usize).copied()).unwrap_or(&self.dummy),
                };
                let enc = (usize::from(reads_bd) << 1) | usize::from(slot.backdrop_srgb.unwrap_or(false));
                fx1(&mut self.binds, device, &self.bgl1, &self.sampler, (&self.uniforms, self.u_stride), [bd, src, &self.dummy], enc)
            };
            stats.drawn += 1;
            stats.pixels += ((x1 - x0) * (y1 - y0)) as u64;
            self.prepared.push(Some(Prepared { kind, instance: self.scratch.len() as u32, bind, bounds: [x0, y0, x1, y1], blur_px, needs_backdrop: needs_bd,
                backdrop_srgb: slot.backdrop_srgb.unwrap_or(frame.backdrop.is_none() && self.srgb.unwrap_or(false)), blend: slot.blend }));
            self.scratch.push(inst.to_words());
        }
        if frame.viewport[0] > 0 && frame.viewport[1] > 0 && max_blur_px > 0.0 {
            self.blur_passes.get();
            let req_mips = required_blur_mips(frame.viewport, max_blur_px);
            if self.blur.as_ref().is_none_or(|b| b.size != frame.viewport || b.mips() < req_mips) {
                let blur_uniforms = self.blur_uniforms.ensure_static(&self.uniforms, self.u_stride);
                self.blur = Some(BlurPyramid::new(device, frame.viewport, req_mips, &self.blur_bgl, &self.dummy, &self.sampler, blur_uniforms));
            }
        } else {
            // Freed with the last surviving frosted layer: two half-resolution Rgba16Float mip chains.
            // Immediate release preserves `tests/integration/lifecycle.rs`.
            self.blur = None;
        }
        if deferred_binds && let Some(frame_bd) = frame.backdrop {
            let blurred = self.blur.as_ref().map_or(&self.dummy, |b| &b.result);
            for (index, slot_prepared) in self.prepared.iter_mut().enumerate() {
                let Some(p) = slot_prepared.as_mut() else { continue };
                if p.blur_px <= 0.0 {
                    continue;
                }
                let bd = if p.needs_backdrop { frame_bd } else { &self.dummy };
                let src = frame.layers[index].source.and_then(|s| frame.sources.get(s.slot as usize).copied()).unwrap_or(&self.dummy);
                let enc = (usize::from(p.needs_backdrop) << 1) | usize::from(p.backdrop_srgb);
                p.bind = fx1(&mut self.binds, device, &self.bgl1, &self.sampler, (&self.uniforms, self.u_stride), [bd, src, blurred], enc);
            }
        }
        let mut regrow = self.bg0.is_none();
        regrow |= self.insts.shrink_if_oversized(
            device,
            (self.scratch.len() as u64).saturating_mul(INST_SIZE as u64),
            (INITIAL_INSTS * INST_SIZE) as u64,
        );
        regrow |= self.xforms.shrink_if_oversized(
            device,
            (self.scratch_xf.len() as u64).saturating_mul(XFORM_SIZE as u64),
            (INITIAL_XFORMS * XFORM_SIZE) as u64,
        );
        regrow |= self.insts.ensure(device, self.scratch.len());
        regrow |= self.xforms.ensure(device, self.scratch_xf.len());
        if regrow {
            self.bg0 = Some(device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("fx0"),
                layout: &self.bgl0,
                entries: &[
                    rune_gpu::BindGroupEntry {
                        binding: 0,
                        resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                            buffer: &self.uniforms,
                            offset: 0,
                            size: rune_gpu::BufferSize::new(std::mem::size_of::<Globals>() as u64),
                        }),
                    },
                    rune_gpu::BindGroupEntry { binding: 1, resource: self.insts.as_entire_binding() },
                    rune_gpu::BindGroupEntry { binding: 2, resource: self.xforms.as_entire_binding() },
                ],
            }));
        }
        let staging = self.staging(device, queue);
        staging.write_buffer(self.insts.buffer(), 0, bytemuck::cast_slice(&self.scratch));
        staging.write_buffer(self.xforms.buffer(), 0, bytemuck::cast_slice(&self.scratch_xf));
        shrink_vec_4x(&mut self.scratch, INITIAL_INSTS);
        shrink_vec_4x(&mut self.scratch_xf, INITIAL_XFORMS);
        if had_electric {
            self.lightning.finish_frame();
        } else {
            self.lightning.clear();
        }
        let g = Globals {
            viewport: [vw, vh],
            dither: if self.opts.dither { 1.0 } else { 0.0 },
            srgb: if self.srgb.unwrap_or(false) { 1.0 } else { 0.0 },
        };
        let written = &mut self.staging.as_mut().unwrap().1;
        if *written != g {
            *written = g;
            staging.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&g.to_floats()));
        }
        if self.uploaded_fade_stops != self.fade_stops {
            let stops = self.fade_stops;
            for (idx, (encoded, present)) in BACKDROP_ENCODINGS.into_iter().enumerate() {
                let offset = (FX_BACKDROP_ENCODING_SLOT + idx as u64) * self.u_stride;
                staging.write_buffer(&self.uniforms, offset, bytemuck::cast_slice(&[encoded, present, stops[0], stops[1]]));
            }
            self.uploaded_fade_stops = stops;
        }
        // Recorded ahead of the draws, or submitted now, ahead of the frame that draws them, as
        // queue writes would be. Either does nothing when nothing was written.
        match encoder {
            Some(encoder) => staging.flush(encoder),
            None => staging.submit(),
        }
        self.pipes.warm(self.format, self.prepared.iter().flatten().map(|p| (p.kind, blend_index(p.blend))));
        stats
    }

    /// The upload staging; its globals start unknown (NaN), so the first `prepare` writes them.
    pub(super) fn staging(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> rune_staging::Staging {
        let nan = Globals { viewport: [f32::NAN; 2], dither: f32::NAN, srgb: f32::NAN };
        self.staging.get_or_insert_with(|| (rune_staging::Staging::new(device, queue), nan)).0.clone()
    }
}

#[inline]
fn shrink_vec_4x<T>(vec: &mut Vec<T>, min_cap: usize) {
    let target = vec.len().max(min_cap);
    if target.checked_mul(4).is_some_and(|t| vec.capacity() >= t) {
        vec.shrink_to(target);
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;

    #[test]
    fn prepare_defers_blur_pyramid_past_culling_and_sizes_mips_to_demand() {
        let Some(gpu) = rune::render::Gpu::test_headless() else { return };
        let fmt = rune_gpu::TextureFormat::Rgba8UnormSrgb;
        let mut fx = FxRenderer::new(&gpu.device, fmt, FxOptions::default());
        let bd = gpu
            .device
            .create_texture(&rune_gpu::TextureDescriptor {
                label: Some("fx-cull-blur-bd"),
                size: rune_gpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: fmt,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let onscreen = Shape::rounded(16.0, 16.0, 32.0, 32.0, 6.0);
        let offscreen = Shape::rounded(200.0, 200.0, 32.0, 32.0, 6.0);
        let lens = |sigma: f32, shape: Shape| Fx::lens(LensParams { frost: 1.0, frost_sigma: sigma, ..Default::default() }).on(shape);
        let glow = Fx::glow(GlowParams::default()).on(onscreen);

        // Offscreen frosted layers must not allocate the pyramid, its uniform buffer, or blur pipelines.
        let culled = [lens(64.0, offscreen), Fx::fill(FlutedGlassParams::frosted()).on(offscreen)];
        let stats = fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &culled, backdrop: Some(&bd), sources: &[] });
        assert_eq!((stats.drawn, stats.culled_offscreen), (0, 2));
        assert!(!fx.has_blur_pyramid());
        assert!(!fx.has_blur_uniform_buffer());
        assert_eq!(fx.compiled_pipeline_count(), 0);

        // Clipped frosted layer (lens bounds inflate by 28 pt; 48 - 28 = 20 > clip x1 = 4) is skipped.
        let clipped_shape = Shape::rounded(48.0, 48.0, 12.0, 12.0, 4.0);
        let slot = [FxSlot::default().clip([0.0, 0.0, 4.0, 4.0], [0; 4])];
        let stats = fx.prepare_with_slots(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &[lens(64.0, clipped_shape)], backdrop: None, sources: &[] }, &slot);
        assert_eq!((stats.drawn, stats.culled_offscreen), (0, 1));
        assert!(!fx.has_blur_pyramid());
        assert!(!fx.has_blur_uniform_buffer());

        // Onscreen 4 px blur with `backdrop: None` allocates 2 mips; an offscreen 64 px layer does not inflate it.
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &[lens(4.0, onscreen), lens(64.0, offscreen)], backdrop: None, sources: &[] });
        assert!(fx.has_blur_uniform_buffer());
        assert_eq!(fx.blur_pyramid_mips(), Some(2));

        // Larger blur grows on the same viewport; smaller blur reuses without shrinking.
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &[lens(18.0, onscreen)], backdrop: None, sources: &[] });
        assert_eq!(fx.blur_pyramid_mips(), Some(5));
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &[lens(4.0, onscreen)], backdrop: None, sources: &[] });
        assert_eq!(fx.blur_pyramid_mips(), Some(5));

        // Deferred group-1 binding with `backdrop: Some` updates on growth and reuses on the next steady frame.
        let mixed5 = [lens(18.0, onscreen), glow.clone()];
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &mixed5, backdrop: Some(&bd), sources: &[] });
        let bg5 = fx.layer_bind_group(0).cloned();
        let mixed6 = [lens(64.0, onscreen), glow];
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &mixed6, backdrop: Some(&bd), sources: &[] });
        assert_eq!(fx.blur_pyramid_mips(), Some(6));
        let bg6 = fx.layer_bind_group(0).cloned();
        let bg_glow = fx.layer_bind_group(1).cloned();
        assert!(bg5.is_some() && bg6.is_some() && bg_glow.is_some() && bg6 != bg5 && bg6 != bg_glow);
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [64, 64], scale: 1.0, layers: &mixed6, backdrop: Some(&bd), sources: &[] });
        assert_eq!(fx.layer_bind_group(0).cloned(), bg6);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(fx.blur_backdrop(&gpu.device, &gpu.queue, &mut enc, &bd, 0));
        gpu.queue.submit([enc.finish()]);

        // Resize reallocates to the new frame's demand rather than keeping the prior mip count.
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [128, 128], scale: 1.0, layers: &[lens(4.0, onscreen)], backdrop: None, sources: &[] });
        assert_eq!(fx.blur_pyramid_mips(), Some(2));

        // Moving the frosted layer offscreen releases the pyramid immediately (`lifecycle.rs` contract).
        fx.prepare(&gpu.device, &gpu.queue, &FxFrame { viewport: [128, 128], scale: 1.0, layers: &[lens(64.0, offscreen)], backdrop: None, sources: &[] });
        assert!(!fx.has_blur_pyramid());
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    }
}
