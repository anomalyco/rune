//! Drawing the armed rectangles into the kept frame and copying or blitting it to the target.

use super::*;

enum ScrollExec {
    Copy {
        blit: ScrollBlit,
        back_texture: rune_gpu::Texture,
        back_view: rune_gpu::TextureView,
    },
    RenderPass {
        blit: ScrollBlit,
        shift_packed: u32,
        back_texture: rune_gpu::Texture,
        back_view: rune_gpu::TextureView,
        back_blit_bind: rune_gpu::BindGroup,
        kept_offset_blit_bind: rune_gpu::BindGroup,
        offset_blit_pipeline: rune_gpu::RenderPipeline,
    },
}

impl Renderer {
    /// `draw`'s part, when armed: redraws the armed rectangles into the kept frame (all of it
    /// when it's behind) and copies or blits it to `dst_view`. False when `draw` should draw whole.
    pub fn draw_armed(&self, encoder: &mut rune_gpu::CommandEncoder, dst_view: &rune_gpu::TextureView) -> bool {
        self.draw_armed_timed(encoder, dst_view, None)
    }

    /// `draw_armed` with optional render-pass GPU timestamp writes.
    pub fn draw_armed_timed(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        dst_view: &rune_gpu::TextureView,
        timestamps: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
    ) -> bool {
        self.draw_armed_with_timed(encoder, dst_view, None, timestamps, false)
    }

    /// `draw_armed` for `draw_with` (`hook`, cleared to `clear`): an opted-in compositor's
    /// effect slots that paint what they painted in the last frame are drawn by `hook` where they
    /// reach an armed rectangle, and left as kept elsewhere. The damage state isn't locked while
    /// anything is drawn: `hook` may use the renderer.
    pub fn draw_armed_with(&self, encoder: &mut rune_gpu::CommandEncoder, dst_view: &rune_gpu::TextureView, hook: Option<(&mut EffectBackdropHook<'_>, [f32; 4])>) -> bool {
        self.draw_armed_with_timed(encoder, dst_view, hook, None, false)
    }

    pub(crate) fn draw_armed_with_timed(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        dst_view: &rune_gpu::TextureView,
        hook: Option<(&mut EffectBackdropHook<'_>, [f32; 4])>,
        timestamps: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
        owns_ring: bool,
    ) -> bool {
        rune_staging::track_encoder(encoder);
        let (hook, asked) = match hook { Some((hook, clear)) => (Some(hook), Some(clear)), None => (None, None) };
        let mut none = |_: EffectPhase<'_, '_>, _: &EffectSite<'_>| {};
        let slots = hook.is_some();
        let hook: &mut EffectBackdropHook<'_> = match hook { Some(hook) => hook, None => &mut none };
        let dst = dst_view.texture();
        let mut guard = lock(&self.damage);
        let d = &mut *guard;
        #[cfg(not(target_arch = "wasm32"))]
        let looped = std::mem::take(&mut d.looped);
        if d.armed.is_empty() { return false; }
        if !supports_clear(d.clear) {
            d.armed.clear(); d.loop_armed = false;
            d.drawn = Some(Err("clear"));
            return false;
        }
        // A clear other than the armed one: the kept frame was drawn on another ground.
        if asked.is_some_and(|c| c != d.clear) {
            d.drawn = Some(Err("clear"));
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if slots && d.retained.target_size() == Some((dst.width(), dst.height())) {
            d.present_baseline.mark_hooked();
        }
        if let Err(why) = self.check_armed_in_place(d, slots && d.slots == Slots::Unchanged, dst) {
            d.drawn = Some(Err(why));
            return false;
        }
        let rect_count = d.armed.len().min(MAX_RECTS);
        let mut rects_buf = [[0u32; 4]; MAX_RECTS];
        rects_buf[..rect_count].copy_from_slice(&d.armed[..rect_count]);
        d.armed.clear(); d.loop_armed = false;
        let rects = &rects_buf[..rect_count];
        let scroll_blit = d.scroll_blit.take();
        let runs = d.runs.take();
        let layers_reached = d.layers_reached;
        let clear = d.clear;
        let copy_target = d.copy_ring_target;
        // First eligible partial-damage frame draws whole directly to `dst_view` without
        // allocating `"last frame"`, avoiding full-viewport VRAM on sparse boot/whole bursts.
        if let Some(spec) = d.retained.priming_spec() {
            if (dst.width(), dst.height()) != spec.size {
                d.scratch.stash_runs(runs);
                d.drawn = Some(Err("size"));
                return false;
            }
            drop(guard);
            if slots {
                let layers_wrote_begin = self.encode_layers_timed_inner(encoder, timestamps.as_ref(), hook);
                let pass_ts = timestamps.and_then(|mut t| {
                    if layers_wrote_begin { t.beginning_of_pass_write_index = None; }
                    (t.beginning_of_pass_write_index.is_some() || t.end_of_pass_write_index.is_some()).then_some(t)
                });
                let clear = rune_gpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
                let _ = self.draw_target_range_with_timed(encoder, dst_view, self.format, rune_gpu::LoadOp::Clear(clear), 0..self.count, hook, pass_ts, owns_ring, true);
            } else {
                let clear = rune_gpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
                let _ = self.draw_load_inner(encoder, dst_view, rune_gpu::LoadOp::Clear(clear), timestamps, owns_ring, true);
            }
            let mut d = lock(&self.damage);
            let policy = d.policy;
            d.retained.step_with_policy(RetainedEvent::FinishDraw { partial: false }, policy);
            d.copy_ring.note_whole(copy_target, (dst.width(), dst.height()));
            d.last_copy_plan.record(CopyPlan::Whole);
            d.scratch.stash_runs(runs);
            d.drawn = Some(Ok(KeptDraw::Whole));
            return true;
        }
        let partial = d.retained.is_current();
        let clear_transparent = clear == [0.0; 4];
        let clear_pipeline = if partial && clear_transparent {
            let Some(clear) = d.clear_transparent.as_ref().filter(|c| c.format == self.format) else {
                d.scratch.stash_runs(runs);
                d.drawn = Some(Err("clear"));
                return false;
            };
            Some(clear.pipeline.clone())
        } else {
            None
        };
        let can_copy = d.use_copy && dst.usage().contains(rune_gpu::TextureUsages::COPY_DST)
            && d.retained.as_allocated().is_some_and(|k| k.texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC));
        let can_blit = !can_copy
            && d.blit.as_ref().is_some_and(|b| b.format == self.format)
            && d.retained.as_allocated().is_some_and(|k| k.blit_bind.is_some());
        if !can_copy && !can_blit {
            d.scratch.stash_runs(runs);
            d.drawn = Some(Err("no copy or blit"));
            return false;
        }
        let blit_pipeline = can_blit.then(|| d.blit.as_ref().expect("checked").pipeline.clone());
        let quads = if !partial || clear_transparent {
            None
        } else {
            let Some(quads) = self.clear_quad.get() else { d.scratch.stash_runs(runs); return false };
            Some(quads)
        };
        if let Some(retired) = d.retained.promote_non_volatile_or_invalidate() {
            d.copy_ring.reset();
            d.scratch.stash_runs(runs);
            d.drawn = Some(Err("purged"));
            d.sync_gauge();
            drop(guard);
            drop(retired);
            return false;
        }
        let Some(kept) = d.retained.as_allocated() else { d.scratch.stash_runs(runs); return false };
        if (dst.width(), dst.height()) != (kept.texture.width(), kept.texture.height()) {
            d.scratch.stash_runs(runs);
            d.drawn = Some(Err("size"));
            return false;
        }
        let scroll_targets = if partial && let Some(blit) = scroll_blit {
            let target_size = (dst.width(), dst.height());
            let copy_both = rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::COPY_DST;
            let exec = if can_copy {
                kept.scroll_back
                    .as_ref()
                    .filter(|b| {
                        !slots
                            && blit.is_valid_for(target_size)
                            && kept.texture.usage().contains(copy_both)
                            && b.matches(target_size, kept.texture.format(), self.format, false)
                    })
                    .map(|back| ScrollExec::Copy {
                        blit,
                        back_texture: back.texture.clone_handle(),
                        back_view: back.view.clone(),
                    })
            } else if can_blit
                && !slots
                && self.supports_first_instance
                && crate::pass::blit::supports_render_pass_blit(self.format)
                && blit.is_valid_for(target_size)
                && kept.texture.usage().contains(rune_gpu::TextureUsages::TEXTURE_BINDING)
            {
                if let Some(shift_packed) = blit.pack_render_pass_offset()
                    && let Some(offset_blit) =
                        d.offset_blit.as_ref().filter(|b| b.format == self.format)
                    && let Some(back) = kept
                        .scroll_back
                        .as_ref()
                        .filter(|b| b.matches(target_size, kept.texture.format(), self.format, true))
                    && let Some(back_blit_bind) = back.blit_bind.as_ref()
                    && let Some(kept_offset_blit_bind) = back.kept_offset_blit_bind.as_ref()
                {
                    Some(ScrollExec::RenderPass {
                        blit,
                        shift_packed,
                        back_texture: back.texture.clone_handle(),
                        back_view: back.view.clone(),
                        back_blit_bind: back_blit_bind.clone(),
                        kept_offset_blit_bind: kept_offset_blit_bind.clone(),
                        offset_blit_pipeline: offset_blit.pipeline.clone(),
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let Some(exec) = exec else {
                d.scratch.stash_runs(runs);
                d.drawn = Some(Err("scroll blit"));
                return false;
            };
            Some(exec)
        } else {
            None
        };
        let (kept_texture, kept_view, blit_bind) = (kept.texture.clone_handle(), kept.view.clone(), kept.blit_bind.clone());
        let cached_blur_epoch = if partial { kept.hazards.pyramid_epoch } else { None };
        let blur_epoch_before = (!partial).then(|| self.backdrop_blur_pyramid_epoch());
        let copy_plan = if can_copy {
            if let Some(ScrollExec::Copy { blit, .. }) = &scroll_targets {
                let mut copy_rects = [[0u32; 4]; MAX_RECTS + 1];
                copy_rects[0] = blit.dst_xywh();
                copy_rects[1..1 + rect_count].copy_from_slice(rects);
                d.copy_ring.plan_copy(
                    copy_target,
                    (dst.width(), dst.height()),
                    true,
                    &copy_rects[..1 + rect_count],
                )
            } else {
                d.copy_ring
                    .plan_copy(copy_target, (dst.width(), dst.height()), partial, rects)
            }
        } else {
            d.copy_ring.reset();
            CopyPlan::Whole
        };
        // Behind until it's drawn: a frame that panics drawing leaves the next to draw whole.
        let policy = d.policy;
        d.retained.step_with_policy(RetainedEvent::BeginDraw, policy);
        #[cfg(not(target_arch = "wasm32"))]
        let mut pixel = if looped && partial { d.pixel.take() } else { None };
        drop(guard);
        let begin_only = timestamps.as_ref().and_then(|t| {
            t.beginning_of_pass_write_index
                .map(|b| rune_gpu::RenderPassTimestampWrites {
                    query_set: t.query_set,
                    beginning_of_pass_write_index: Some(b),
                    end_of_pass_write_index: None,
                })
        });
        let end_only = timestamps.as_ref().and_then(|t| {
            t.end_of_pass_write_index
                .map(|e| rune_gpu::RenderPassTimestampWrites {
                    query_set: t.query_set,
                    beginning_of_pass_write_index: None,
                    end_of_pass_write_index: Some(e),
                })
        });
        let mut reused_blur_epoch = None;
        if partial {
            let size = [dst.width(), dst.height()];
            let spatial_active = self.uploads.has_active_spatial_nodes();
            // Fail closed to unculled draws if the target viewport changed into a scaled or offset
            // projection while spatial nodes are active (matching `draw_chunks_inner`).
            let runs_active = runs.as_ref().filter(|_| {
                !(spatial_active && self.target_frame(None) != ([0.0, 0.0], size))
            });
            // No layer reaches the rectangles: their targets aren't drawn from, nor made again.
            // The uploads go into this encoder ahead of the pass either way (`encode_layers_timed`
            // flushes them too), not in a submission of their own: a submit costs the CPU about as
            // much as the rest of a loop-only frame.
            let layers_wrote_begin = if runs_active.is_none_or(|r| r.len() < rects.len())
                || layers_reached
                || self.layers.has_pending_cache_renders()
            {
                self.encode_layers_timed_for_rects(encoder, begin_only.as_ref(), hook, Some(rects))
            } else {
                self.flush_uploads(encoder);
                false
            };
            let pass_ts = timestamps.as_ref().and_then(|t| {
                let beginning_of_pass_write_index =
                    if layers_wrote_begin { None } else { t.beginning_of_pass_write_index };
                let end_of_pass_write_index = if can_copy { t.end_of_pass_write_index } else { None };
                (beginning_of_pass_write_index.is_some() || end_of_pass_write_index.is_some()).then_some(
                    rune_gpu::RenderPassTimestampWrites {
                        query_set: t.query_set,
                        beginning_of_pass_write_index,
                        end_of_pass_write_index,
                    },
                )
            });
            if let Some(ScrollExec::Copy { blit, back_texture, .. }) = &scroll_targets {
                scroll_blit::encode_scroll_blit_copy(
                    encoder,
                    &kept_texture,
                    back_texture,
                    *blit,
                    (dst.width(), dst.height()),
                    rects,
                );
            }
            let (render_view, load_op) = match &scroll_targets {
                Some(ScrollExec::Copy { back_view, .. }) => (back_view, rune_gpu::LoadOp::Load),
                Some(ScrollExec::RenderPass { back_view, .. }) => {
                    (back_view, rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT))
                }
                None => (&kept_view, rune_gpu::LoadOp::Load),
            };
            if owns_ring {
                self.frame_draw_counters.mark_timestamps_written();
            }
            self.frame_draw_counters.add_pass();
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("frame (damage)"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: render_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: load_op, store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: pass_ts,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(ScrollExec::RenderPass {
                blit,
                shift_packed,
                kept_offset_blit_bind,
                offset_blit_pipeline,
                ..
            }) = &scroll_targets
            {
                let draws = scroll_blit::encode_scroll_blit_pass(
                    &mut pass,
                    offset_blit_pipeline,
                    kept_offset_blit_bind,
                    *blit,
                    *shift_packed,
                    (dst.width(), dst.height()),
                    rects,
                );
                self.frame_draw_counters.add_draws(draws);
            }
            // frame-profile, `RUNE_LOOP_CHECK_SPOIL=1`: a loop-only frame skips its redraw, so the kept
            // picture goes stale and `RUNE_LOOP_CHECK=2` must find it (its failing row).
            #[cfg(all(not(target_arch = "wasm32"), feature = "frame-profile"))]
            let spoil = looped && crate::pixel_check::spoiled();
            #[cfg(not(all(not(target_arch = "wasm32"), feature = "frame-profile")))]
            let spoil = false;
            let opaque = clear[3] == 1.0 && !(slots && self.effects.iter().any(|(_, i)| i.kind() != Some(Kind::BackdropBlur)));
            let mut open_layers = Vec::new();
            let mut reused_blur = false;
            let mut read_tiled = false;
            for (n, &rect) in rects.iter().enumerate().filter(|_| !spoil) {
                let [x, y, w, h] = rect;
                pass.set_scissor_rect(x, y, w, h);
                self.frame_draw_counters.add_draws(1);
                if let Some(clear_pipeline) = &clear_pipeline {
                    pass.set_pipeline(clear_pipeline);
                    pass.draw(0..3, 0..1);
                } else {
                    pass.set_pipeline(self.draw_pipeline(self.format, None));
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_vertex_buffer(0, quads.expect("checked").slice(..));
                    pass.draw(0..crate::draw::frame_vertex_count(&self.uber), n as u32..n as u32 + 1);
                }
                let unscaled = size == self.target_frame(None).1 && size[0] > 0 && size[1] > 0;
                let mut active = ActivePass::borrowed_within(&mut pass, rect)
                    .with_opaque(opaque)
                    .with_unscaled_viewport(unscaled)
                    .with_cached_blur_epoch(cached_blur_epoch)
                    .with_tracked_encoder(true);
                active.set_scissor(None, size);
                match runs_active.and_then(|arc| arc.get(n).map(|r| (arc, r))) {
                    Some((_, rect_runs)) if rect_runs.is_empty() => {}
                    Some((_, rect_runs)) if spatial_active && self.layers.plan_is_empty() => {
                        self.draw_plain_culled(&mut active, self.format, 0..self.count, None, true, hook, rect_runs);
                    }
                    Some((runs_arc, rect_runs)) if spatial_active => {
                        self.draw_spatial_culled_layers(&mut active, self.format, runs_arc, n, rect_runs, hook);
                    }
                    // Only what reaches the rectangle (`arm_cycle`): none of the rest draws there.
                    Some((_, rect_runs)) => self.draw_culled_layer_runs(&mut active, self.format, rect_runs, hook, &mut open_layers),
                    None => self.draw_layer_range(&mut active, self.format, 0..self.count, None, hook),
                }
                reused_blur |= active.reused_blur();
                read_tiled |= active.read_tiled();
            }
            drop(pass);
            if reused_blur {
                self.record_backdrop_blur_read(encoder);
            }
            if read_tiled {
                self.record_tiled_layer_reads(encoder);
            }
        } else {
            // Behind: this frame draws whole, into the kept frame (a compositor's as its `draw_with` would).
            let draw_ts = if can_copy { timestamps.clone() } else { begin_only.clone() };
            let clear_color = rune_gpu::Color { r: clear[0] as f64, g: clear[1] as f64, b: clear[2] as f64, a: clear[3] as f64 };
            if slots {
                let layers_wrote_begin = self.encode_layers_timed_inner(encoder, draw_ts.as_ref(), hook);
                let pass_ts = draw_ts.and_then(|mut t| {
                    if layers_wrote_begin { t.beginning_of_pass_write_index = None; }
                    (t.beginning_of_pass_write_index.is_some() || t.end_of_pass_write_index.is_some()).then_some(t)
                });
                reused_blur_epoch = self.draw_target_range_with_timed(encoder, &kept_view, self.format, rune_gpu::LoadOp::Clear(clear_color), 0..self.count, hook, pass_ts, owns_ring, true);
            } else {
                reused_blur_epoch = self.draw_load_inner(encoder, &kept_view, rune_gpu::LoadOp::Clear(clear_color), draw_ts, owns_ring, true);
            }
        }
        let restore_texture = match &scroll_targets {
            Some(
                ScrollExec::Copy { back_texture, .. }
                | ScrollExec::RenderPass { back_texture, .. },
            ) => back_texture,
            None => &kept_texture,
        };
        // `RUNE_LOOP_CHECK=2`: this loop-only frame's picture, and the whole frame's beside it.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(c) = pixel.as_mut() { self.pixel_check_encode(encoder, c, restore_texture, clear, rects, slots.then_some(&mut *hook)); }
        if can_copy {
            match copy_plan {
                CopyPlan::Whole => {
                    let whole = rune_gpu::Extent3d {
                        width: dst.width(),
                        height: dst.height(),
                        depth_or_array_layers: 1,
                    };
                    encoder.copy_texture_to_texture(
                        restore_texture.as_image_copy(),
                        dst.as_image_copy(),
                        whole,
                    );
                }
                CopyPlan::SubRects(subrects) => {
                    encode_subrect_copy(encoder, restore_texture, dst, subrects.as_slice());
                }
            }
        } else {
            let pipeline = blit_pipeline.as_ref().expect("checked");
            let bind = match &scroll_targets {
                Some(ScrollExec::RenderPass { back_blit_bind, .. }) => back_blit_bind,
                _ => blit_bind.as_ref().expect("checked"),
            };
            self.frame_draw_counters.add_pass();
            self.frame_draw_counters.add_draws(1);
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("damage blit"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: dst_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: end_only,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        }
        let mut d = lock(&self.damage);
        let mut retired_scroll = None;
        if let Some(exec) = &scroll_targets {
            let (blit, is_render_pass) = match exec {
                ScrollExec::Copy { blit, .. } => (*blit, false),
                ScrollExec::RenderPass { blit, .. } => (*blit, true),
            };
            if let Some((k, _)) = d.retained.as_allocated_mut()
                && let Some(back) = k.scroll_back.as_mut()
            {
                std::mem::swap(&mut k.texture, &mut back.texture);
                std::mem::swap(&mut k.view, &mut back.view);
                if is_render_pass {
                    std::mem::swap(&mut k.blit_bind, &mut back.blit_bind);
                    std::mem::swap(&mut back.kept_offset_blit_bind, &mut back.offset_blit_bind);
                }
                back.idle_frames = 0;
            }
            d.last_scroll_blit.record(blit, is_render_pass);
        } else {
            // Keep `ScrollBack` across transient `!partial` catch-up whole draws while `Retained`
            // stays allocated at the matching `(size, format)` to avoid mid-scroll reallocation
            // stalls; lifecycle release/trim/resize/format change still drops it with `Retained`.
            retired_scroll = d.retained.tick_scroll_back_idle();
        }
        let policy = d.policy;
        d.retained.step_with_policy(RetainedEvent::FinishDraw { partial }, policy);
        if let Some(before) = blur_epoch_before
            && let Some((k, true)) = d.retained.as_allocated_mut()
        {
            let after = self.backdrop_blur_pyramid_epoch();
            k.hazards.pyramid_epoch = if after != before || (after.is_some() && after == reused_blur_epoch) {
                after
            } else {
                None
            };
            k.hazards.pyramid_dirty_from = usize::MAX;
        }
        d.scratch.stash_runs(runs);
        d.sync_gauge();
        #[cfg(not(target_arch = "wasm32"))]
        if pixel.is_some() { d.pixel = pixel; }
        d.last_restore.record(can_copy);
        if can_copy {
            d.last_copy_plan.record(copy_plan);
        }
        d.drawn = Some(Ok(copy_ring::kept_draw_for(partial, can_copy, copy_target, &copy_plan)));
        drop(d);
        drop(retired_scroll);
        true
    }

    fn draw_spatial_culled_layers(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        runs_arc: &std::sync::Arc<Runs>,
        rect_idx: usize,
        rect_runs: &[std::ops::Range<u32>],
        hook: &mut EffectBackdropHook<'_>,
    ) {
        let renderer_id = self.layers.descriptor_commit.renderer_id();
        let Some(top_scopes) = self.layers.top_scopes_for(self.count as usize) else {
            crate::draw::with_culled_runs(renderer_id, std::sync::Arc::clone(runs_arc), rect_idx, || {
                self.draw_layer_range(pass, format, 0..self.count, None, hook);
            });
            return;
        };
        let mut cursor = 0u32;
        let mut pending_scope: Option<std::ops::Range<u32>> = None;
        for &(begin, end) in top_scopes {
            if begin > cursor {
                self.flush_spatial_scope(&mut pending_scope, pass, format, renderer_id, runs_arc, rect_idx, hook);
                self.draw_plain_culled(pass, format, cursor..begin, None, true, hook, rect_runs);
            }
            let scope_end = end.saturating_add(1).min(self.count);
            if crate::draw::range_overlaps_runs(begin..scope_end, rect_runs) {
                if let Some(pending) = &mut pending_scope
                    && pending.end == begin
                {
                    pending.end = scope_end;
                } else {
                    self.flush_spatial_scope(&mut pending_scope, pass, format, renderer_id, runs_arc, rect_idx, hook);
                    pending_scope = Some(begin..scope_end);
                }
            } else {
                self.flush_spatial_scope(&mut pending_scope, pass, format, renderer_id, runs_arc, rect_idx, hook);
            }
            cursor = scope_end;
        }
        self.flush_spatial_scope(&mut pending_scope, pass, format, renderer_id, runs_arc, rect_idx, hook);
        if cursor < self.count {
            self.draw_plain_culled(pass, format, cursor..self.count, None, true, hook, rect_runs);
        }
    }

    fn flush_spatial_scope(
        &self,
        pending: &mut Option<std::ops::Range<u32>>,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        renderer_id: u64,
        runs_arc: &std::sync::Arc<Runs>,
        rect_idx: usize,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        if let Some(scope) = pending.take() {
            crate::draw::with_culled_runs(renderer_id, std::sync::Arc::clone(runs_arc), rect_idx, || {
                self.draw_layer_range(pass, format, scope, None, hook);
            });
        }
    }
}

/// Bridge into the vendored `wgpu-hal` DX12 one-shot sub-rect copy hook
/// (`wgpu_hal::dx12::Texture::set_next_copy_subrects`), using the `without_patch` trait fallback
/// so downstream workspaces without `[patch.crates-io]` still compile and fail closed to `Whole`.
#[cfg(target_os = "windows")]
mod dx12_subrect_copy {
    pub(super) enum Stage {
        /// Direct DX12 staged the sub-rectangles; issue a full-extent copy so the back buffer
        /// records dirty-rect copies cleanly without zero-clearing it.
        Staged,
        /// Texture is not backed by DX12 (e.g. headless noop); issue direct sub-rectangle copies.
        NotDx12,
    }

    pub(super) fn stage(dst: &rune_gpu::Texture, rects: &[[u32; 4]]) -> Stage {
        if dst.set_next_copy_subrects(rects) {
            Stage::Staged
        } else {
            Stage::NotDx12
        }
    }
}

fn encode_subrect_copy(
    encoder: &mut rune_gpu::CommandEncoder,
    kept_texture: &rune_gpu::Texture,
    dst: &rune_gpu::Texture,
    rects: &[[u32; 4]],
) {
    #[cfg(target_os = "windows")]
    match dx12_subrect_copy::stage(dst, rects) {
        dx12_subrect_copy::Stage::Staged => {
            let whole = rune_gpu::Extent3d {
                width: dst.width(),
                height: dst.height(),
                depth_or_array_layers: 1,
            };
            encoder.copy_texture_to_texture(
                kept_texture.as_image_copy(),
                dst.as_image_copy(),
                whole,
            );
            return;
        }
        dx12_subrect_copy::Stage::NotDx12 => {}
    }
    for &[x, y, w, h] in rects {
        let origin = rune_gpu::Origin3d { x, y, z: 0 };
        let mut src = kept_texture.as_image_copy();
        src.origin = origin;
        let mut dst_copy = dst.as_image_copy();
        dst_copy.origin = origin;
        encoder.copy_texture_to_texture(
            src,
            dst_copy,
            rune_gpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }
}
