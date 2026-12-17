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
        self.prepared.clear();
        self.binds.begin();
        self.blur_binds.begin();
        let vw = frame.viewport[0] as f32;
        let vh = frame.viewport[1] as f32;
        self.viewport = frame.viewport;
        self.blur_weights.clear();
        self.blur_cleared = 0;
        let wants_blur = |l: &FxLayer| {
            !l.silent()
                && match l.fx {
                    Fx::Distort(DistortParams::Lens(p)) => p.frost_blur_pt() > 0.0,
                    Fx::Fill(FillParams { style: FillStyle::FlutedGlass(p), .. }) => p.frost.is_finite() && p.frost > 0.0,
                    _ => false,
                }
        };
        if frame.viewport[0] > 0 && frame.viewport[1] > 0 && frame.layers.iter().any(wants_blur) {
            self.blur_passes.get();
            if self.blur.as_ref().is_none_or(|b| b.size != frame.viewport) {
                let blur_uniforms = self.blur_uniforms.ensure_static(device);
                self.blur = Some(BlurPyramid::new(device, frame.viewport, &self.blur_bgl, &self.dummy, &self.sampler, blur_uniforms));
            }
        } else {
            // Freed with the last frosted layer: two half-resolution Rgba16Float mip chains.
            self.blur = None;
        }
        if let Some(sims) = self.sims.as_mut() {
            sims.begin_frame();
        }
        let mut blue_noise = None;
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
            layer.fill(&mut inst, &mut self.scratch_xf, &mut blue_noise);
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
            // Layers that bind the same resources share one group, kept across frames.
            let reads_bd = needs_bd && frame.backdrop.is_some();
            let bd = if reads_bd { frame.backdrop.unwrap() } else { &self.dummy };
            let src = match (grid, self.sims.as_ref()) {
                (Some(g), Some(sims)) => sims.final_view(g),
                _ => layer.source.and_then(|s| frame.sources.get(s.slot as usize).copied()).unwrap_or(&self.dummy),
            };
            let blurred = if blur_px > 0.0 && frame.backdrop.is_some() { self.blur.as_ref().map_or(&self.dummy, |b| &b.result) } else { &self.dummy };
            let enc = (usize::from(reads_bd) << 1) | usize::from(slot.backdrop_srgb.unwrap_or(false));
            let bind = fx1(&mut self.binds, device, &self.bgl1, &self.sampler, &self.backdrop_encoding, [bd, src, blurred], enc);
            stats.drawn += 1;
            stats.pixels += ((x1 - x0) * (y1 - y0)) as u64;
            self.prepared.push(Some(Prepared { kind, instance: self.scratch.len() as u32, bind, bounds: [x0, y0, x1, y1], blur_px, needs_backdrop: needs_bd,
                backdrop_srgb: slot.backdrop_srgb.unwrap_or(frame.backdrop.is_none() && self.srgb.unwrap_or(false)), blend: slot.blend }));
            self.scratch.push(inst.to_words());
        }
        let mut regrow = self.bg0.is_none();
        regrow |= self.insts.ensure(device, self.scratch.len());
        regrow |= self.xforms.ensure(device, self.scratch_xf.len());
        if regrow {
            self.bg0 = Some(device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("fx0"),
                layout: &self.bgl0,
                entries: &[
                    rune_gpu::BindGroupEntry { binding: 0, resource: self.globals.as_entire_binding() },
                    rune_gpu::BindGroupEntry { binding: 1, resource: self.insts.as_entire_binding() },
                    rune_gpu::BindGroupEntry { binding: 2, resource: self.xforms.as_entire_binding() },
                ],
            }));
        }
        let staging = self.staging(device, queue);
        staging.write_buffer(self.insts.buffer(), 0, bytemuck::cast_slice(&self.scratch));
        staging.write_buffer(self.xforms.buffer(), 0, bytemuck::cast_slice(&self.scratch_xf));
        let g = Globals {
            viewport: [vw, vh],
            dither: if self.opts.dither { 1.0 } else { 0.0 },
            srgb: if self.srgb.unwrap_or(false) { 1.0 } else { 0.0 },
        };
        let written = &mut self.staging.as_mut().unwrap().1;
        if *written != g {
            *written = g;
            staging.write_buffer(&self.globals, 0, bytemuck::bytes_of(&g.to_floats()));
        }
        if self.uploaded_fade_stops != self.fade_stops {
            let stops = self.fade_stops;
            for (buf, (encoded, present)) in self.backdrop_encoding.iter().zip([(0.0f32, 0.0f32), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]) {
                staging.write_buffer(buf, 0, bytemuck::cast_slice(&[encoded, present, stops[0], stops[1]]));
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
