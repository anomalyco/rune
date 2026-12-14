//! Paint keep: copying a subtree from the last paint, as it was or shifted, the records
//! the next paint copies it from, and gated zero-overhead miss-reason telemetry.
use super::*;
use crate::frame::stage::PaintKeepMissReason;

#[cfg(debug_assertions)]
pub(super) fn should_panic_on_mismatch(strict_check: bool, is_test: bool, env: Option<&str>) -> bool {
    strict_check || env == Some("1") || (is_test && env != Some("0"))
}

impl PaintKeep {
    /// Debug builds: records a self-check mismatch, writes the diagnostic to stderr, and panics
    /// when strict mode is active. Cold path: healthy debug frames never call this, and release
    /// builds compile it out.
    #[cfg(debug_assertions)]
    #[cold]
    #[inline(never)]
    pub(super) fn record_mismatch(&mut self, shifted: bool, path: &str, differ: &[&str]) {
        if shifted {
            self.verify_mismatches += 1;
        } else {
            self.check_mismatches += 1;
        }
        let kind = if shifted { " (scroll)" } else { "" };
        let joined = differ.join(", ");
        eprintln!(
            "rune: paint keep{kind}: {path} would have copied what differs: {joined} (set RUNE_PAINT_KEEP_STRICT=1 to panic)"
        );
        #[cfg(test)]
        let allowed = self.allow_check_mismatch;
        #[cfg(not(test))]
        let allowed = false;
        if !allowed {
            static STRICT_ENV: std::sync::OnceLock<Option<Box<str>>> = std::sync::OnceLock::new();
            let env = STRICT_ENV
                .get_or_init(|| rune_core::env::var("RUNE_PAINT_KEEP_STRICT").map(String::into_boxed_str))
                .as_deref();
            if should_panic_on_mismatch(self.strict_check, cfg!(test), env) {
                panic!("rune: paint keep{kind}: {path} would have copied what differs: {joined} (set RUNE_PAINT_KEEP_STRICT=1 to panic)");
            }
        }
    }

    /// Resets per-frame paint-keep telemetry state and latches whether `FrameObservation` is active.
    #[inline]
    pub(in crate::runtime) fn begin_frame_telemetry(&mut self, track_reasons: bool) {
        self.track_reasons = track_reasons;
        self.frame_paint_passes = 0;
        self.frame_unshifted_hits = 0;
        self.frame_exec_path = crate::frame::stage::FrameExecPath::Unknown;
        self.reset_pass_telemetry();
    }

    /// Resets per-pass telemetry scratch before a paint pass or retry so abandoned Pass 1 retries
    /// never double-count into cumulative totals.
    #[inline]
    pub(super) fn reset_pass_telemetry(&mut self) {
        self.pass_unshifted_hits = 0;
        self.pass_miss_reasons = [0; PaintKeepMissReason::COUNT];
        self.global_miss_reason = None;
    }

    /// Commits a completed paint pass's per-pass counters into the frame and cumulative snapshot
    /// (called strictly from `keep_end`, never for abandoned retry passes).
    #[inline]
    pub(super) fn commit_pass_telemetry(&mut self) {
        self.frame_unshifted_hits = self
            .frame_unshifted_hits
            .saturating_add(self.pass_unshifted_hits);
        self.pass_unshifted_hits = 0;
        if self.track_reasons {
            for (dst, src) in self
                .stats
                .miss_reasons
                .iter_mut()
                .zip(self.pass_miss_reasons.iter_mut())
            {
                *dst = dst.saturating_add(*src);
                *src = 0;
            }
        }
    }

    #[inline]
    pub(in crate::runtime) fn record_shape_splice(&mut self) {
        self.stats.shape_spliced_frames = self.stats.shape_spliced_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::ShapeSplice;
    }

    #[inline]
    pub(in crate::runtime) fn record_double_build_shape(&mut self) {
        self.stats.double_build_frames = self.stats.double_build_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::DoubleBuildShape;
    }

    #[inline]
    pub(in crate::runtime) fn record_retained_retry(&mut self) {
        self.stats.retained_retry_frames = self.stats.retained_retry_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::RetainedRetry;
    }

    #[inline]
    pub(in crate::runtime) fn record_idle_skip(&mut self) {
        self.stats.idle_skipped_frames = self.stats.idle_skipped_frames.saturating_add(1);
        self.frame_exec_path = crate::frame::stage::FrameExecPath::IdlePaintSkip;
    }

    #[cold]
    #[inline(never)]
    pub(super) fn record_begin_off(
        &mut self,
        n: usize,
        has_flights: bool,
        prev_key: Option<u64>,
        key: Option<u64>,
        retry_stamp_ok: bool,
        recording: bool,
    ) {
        let reason = if self.prev.is_empty() {
            PaintKeepMissReason::FirstPaint
        } else if has_flights {
            PaintKeepMissReason::MotionActive
        } else if !retry_stamp_ok {
            PaintKeepMissReason::CacheEvicted
        } else if prev_key.is_some() && key != prev_key {
            PaintKeepMissReason::StyleChanged
        } else {
            PaintKeepMissReason::Other
        };
        self.global_miss_reason = Some(reason);
        if !recording {
            self.bump_pass_miss_reason_n(reason, n);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn bump_pass_miss_reason(&mut self, reason: PaintKeepMissReason) {
        let idx = reason as usize;
        self.pass_miss_reasons[idx] = self.pass_miss_reasons[idx].saturating_add(1);
    }

    #[cold]
    #[inline(never)]
    fn bump_pass_miss_reason_n(&mut self, reason: PaintKeepMissReason, count: usize) {
        let idx = reason as usize;
        self.pass_miss_reasons[idx] = self.pass_miss_reasons[idx].saturating_add(count as u64);
    }
}

#[cold]
#[inline(never)]
fn classify_unfit_node(n: &Node) -> PaintKeepMissReason {
    if n.vis.has_surface()
        || n.vis.pixels.is_some()
        || n.vis.cold.get().is_some_and(|vc| vc.web_image.is_some())
    {
        return PaintKeepMissReason::ImageOrMedia;
    }
    if n.vis_flags.cache()
        || n.vis_flags.raise()
        || n.scroll_edges.fade_style.has_blur()
        || n.vis.cold.get().is_some_and(|vc| {
            vc.backdrop_blur > 0.0
                || vc.effect.is_some()
                || vc.shader.is_some()
                || vc.mask.is_some()
                || vc.motion_blur.is_some()
                || vc.alpha_cast != 0
        })
        || n.cold.get().is_some_and(|c| {
            c.material.is_some() || c.native_view.is_some() || c.retained_layer.is_some()
        })
    {
        return PaintKeepMissReason::EffectOrLayer;
    }
    if n.vis.cold.get().is_some_and(|vc| vc.clip_in_scroll || vc.clip_fade_while_moving) {
        return PaintKeepMissReason::ClipChanged;
    }
    if n.static_scale != 1.0 || n.scale_track() {
        return PaintKeepMissReason::OpacityOrTransform;
    }
    if n.input.is_some() || n.ime_cursor() || n.text().is_some() {
        return PaintKeepMissReason::TextOrSelection;
    }
    if n.growth.is_some()
        || n.cold.get().is_some_and(|c| c.looping.is_some() || c.matched.is_some())
    {
        return PaintKeepMissReason::MotionActive;
    }
    if n.cold.get().is_some_and(|c| c.scroll.is_some() || c.scroll_axes.x() || c.sticky.is_some()) {
        return PaintKeepMissReason::ScrollShiftBlocked;
    }
    PaintKeepMissReason::Other
}

impl RuntimeCore {
    /// Zero-allocation O(1) cold-path classifier for a node whose `SCAN_CLEAN` bit is clear.
    #[cold]
    #[inline(never)]
    fn classify_unclean_node(&self, i: usize) -> PaintKeepMissReason {
        let k = &self.paint.keep;
        let flags = k.scan_flags.get(i).copied().unwrap_or(0);
        let node = &self.tree.nodes[i];
        let o = if k.last_same_topo {
            i as u32
        } else {
            k.old.get(i).copied().unwrap_or(NONE)
        };
        if o == NONE {
            return PaintKeepMissReason::FirstPaint;
        }
        if (flags & SCAN_MOVED) != 0 {
            return PaintKeepMissReason::MotionActive;
        }
        if (flags & SCAN_LIFTED_EXCL) != 0 {
            return PaintKeepMissReason::EffectOrLayer;
        }
        if (flags & SCAN_RANGED) != 0 {
            return PaintKeepMissReason::TextOrSelection;
        }
        if (flags & SCAN_KEEP) == 0 {
            return classify_unfit_node(node);
        }
        let Some(r) = k.prev.get(o as usize) else {
            return PaintKeepMissReason::FirstPaint;
        };
        let parent = node.parent();
        let up = parent.map_or(0, |p| (i - p) as u32);
        let end_i = k.end.get(i).copied().unwrap_or(i as u32);
        let topo_ok = if k.last_same_topo {
            r.up == up && r.end - o == end_i - i as u32
        } else {
            r.end - o == end_i - i as u32
                && parent.map_or(r.up == 0, |p| {
                    let po = k.old.get(p).copied().unwrap_or(NONE);
                    po != NONE && r.up > 0 && o >= r.up && o - r.up == po
                })
        };
        if !topo_ok || r.epoch != node.epoch {
            return PaintKeepMissReason::TreeChanged;
        }
        if pages::rec_touches_mask(
            r,
            &k.prev_rec_extras,
            &k.prev_pages,
            k.last_evicted_pages,
        ) {
            return PaintKeepMissReason::CacheEvicted;
        }
        if k.own_at.get(i).is_some_and(|&own| r.own != own) {
            let layout_moved = k
                .drawn
                .get(o as usize)
                .zip(self.scene.presented(node.id))
                .is_some_and(|(&prev_r, p)| {
                    (prev_r[2] - p.rect.w).abs() > 1e-3
                        || (prev_r[3] - p.rect.h).abs() > 1e-3
                        || (prev_r[0] - p.rect.x).abs() > 1e-3
                        || (prev_r[1] - p.rect.y).abs() > 1e-3
                });
            return if layout_moved {
                PaintKeepMissReason::LayoutChanged
            } else if node.text().is_some() || node.input.is_some() {
                PaintKeepMissReason::TextOrSelection
            } else if node.vis.pixels.is_some() || node.vis.has_surface() {
                PaintKeepMissReason::ImageOrMedia
            } else {
                PaintKeepMissReason::StyleChanged
            };
        }
        PaintKeepMissReason::ParentDirty
    }

    #[cold]
    #[inline(never)]
    fn classify_shift_plan_miss(
        &self,
        o: usize,
        pinh: &Inh,
        pinh_clips: ([f32; 4], [f32; 4]),
        inh_base: u64,
    ) -> PaintKeepMissReason {
        let k = &self.paint.keep;
        let prev_sr = &k.prev_shift[o];
        if prev_sr.inh_base != inh_base {
            return PaintKeepMissReason::OpacityOrTransform;
        }
        let prev_clips = k.prev_inh_clips_of(&k.inh[o]);
        if prev_clips != pinh_clips {
            return PaintKeepMissReason::ClipChanged;
        }
        let s = self.env.scale;
        let ddx_px = (pinh.dx - prev_sr.origin[0]) * s;
        let ddy_px = (pinh.dy - prev_sr.origin[1]) * s;
        if (ddx_px - ddx_px.round()).abs() > 1e-3 || (ddy_px - ddy_px.round()).abs() > 1e-3 {
            return PaintKeepMissReason::SubpixelShift;
        }
        PaintKeepMissReason::ScrollShiftBlocked
    }

    /// Node `i` inherits `pinh`: copies its subtree from the last paint when that's what it would
    /// paint, and returns how many nodes it holds.
    pub(in crate::runtime) fn keep_or_paint(&mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, glyph_count: &mut usize) -> Option<usize> {
        // Only a node that can be copied needs what it inherits.
        if !self.paint.keep.recording || self.paint.keep.in_lifted || !self.paint.keep.recs[i].keep {
            if self.paint.keep.track_reasons && self.paint.keep.recording {
                let reason = if self.paint.keep.in_lifted {
                    PaintKeepMissReason::EffectOrLayer
                } else {
                    classify_unfit_node(&self.tree.nodes[i])
                };
                self.paint.keep.bump_pass_miss_reason(reason);
            }
            return None;
        }
        let (inh, inh_base) = scan::cached_inh_keys(&mut self.paint.keep.base_cache, &self.paint.inh_cold, &self.paint.pixel_snap, &self.tree.nodes, self.tree.has_sticky, &self.scroll.sticky_frame, i, pinh, pinh_clips, pcold_buf);
        self.paint.keep.recs[i].inh = inh;
        let sr = &mut self.paint.keep.shift[i];
        sr.inh_base = inh_base;
        sr.origin = [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]];
        let atlas_stamp = self.keep_atlas_stamp();
        if self.paint.keep.on && self.paint.keep.atlas_stamp != atlas_stamp {
            self.paint.keep.on = false;
            if self.paint.keep.track_reasons {
                self.paint.keep.global_miss_reason = Some(PaintKeepMissReason::CacheEvicted);
            }
        }
        let k = &self.paint.keep;
        if !k.on || !k.scan_flag(i, SCAN_CLEAN) {
            if k.track_reasons {
                let reason = if !k.on {
                    k.global_miss_reason.unwrap_or(PaintKeepMissReason::Other)
                } else {
                    self.classify_unclean_node(i)
                };
                self.paint.keep.bump_pass_miss_reason(reason);
            }
            return None;
        }
        let o = k.old[i] as usize;
        let r = k.prev[o];
        let end = k.end[i] as usize;
        if !r.keep || r.end as usize - o != end - i || !self.retained_keep_slot_matches(r.capture_slot) {
            if self.paint.keep.track_reasons {
                let reason = if !self.retained_keep_slot_matches(r.capture_slot) {
                    PaintKeepMissReason::EffectOrLayer
                } else if r.end as usize - o != end - i {
                    PaintKeepMissReason::TreeChanged
                } else {
                    PaintKeepMissReason::Other
                };
                self.paint.keep.bump_pass_miss_reason(reason);
            }
            return None;
        }
        #[cfg(debug_assertions)]
        let force_copy = k.force_copy;
        // Inside a scaled layer: in-place copy requires a settled, steady, still layer; shifted
        // horizontal integer-pixel reuse is validated strictly inside `shift::plan`.
        let pcold = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
        let layer = pcold.snap_layer;
        let vp_changed = r.capture_slot == 0 && k.vp_changed();
        let plan = if r.inh == inh {
            if layer != 0
                && (pinh.scale_motion != ScaleMotion::Still
                    || !self.paint.pixel_snap.layer_steady(layer))
            {
                if self.paint.keep.track_reasons {
                    self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::MotionActive);
                }
                return None;
            }
            if (k.prev_shift[o].flags & shift::HAS_OUTLINE_GLYPH) != 0 {
                let s = self.env.scale;
                let subpx_x = pcold.rigid_gliding[0] && {
                    let rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
                    (rx - rx.round()).abs() >= 1.0 / 256.0
                };
                let subpx_y = pcold.rigid_gliding[1] && {
                    let ry = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
                    (ry - ry.round()).abs() >= 1.0 / 256.0
                };
                if !self.text.draws_outline_glides() || !(subpx_x || subpx_y) || pcold.rigid_corr != [0.0; 2] {
                    if self.paint.keep.track_reasons {
                        self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::SubpixelShift);
                    }
                    return None;
                }
            }
            if vp_changed && !shift::vp_change_unshifted_ok(self, i, o, pinh_clips, pcold) {
                if self.paint.keep.track_reasons {
                    self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::ClipChanged);
                }
                return None;
            }
            None
        } else {
            match shift::plan(self, i, o, pinh, pinh_clips, pcold, inh, inh_base) {
                Some(p) => Some(p),
                None => {
                    if self.paint.keep.track_reasons {
                        let reason = self.classify_shift_plan_miss(o, pinh, pinh_clips, inh_base);
                        self.paint.keep.bump_pass_miss_reason(reason);
                    }
                    return None;
                }
            }
        };
        if r.capture_slot != 0 {
            if self.paint.keep.vp_changed()
                && !self.paint.keep.prev_dot_cycles.is_empty()
                && self.paint.keep.prev_dot_cycles.iter().any(|kd| kd.node >= o && kd.node < o + (end - i))
            {
                if self.paint.keep.track_reasons {
                    self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::ClipChanged);
                }
                return None;
            }
            let sr = self.paint.keep.prev_shift[o];
            let shift_px = plan.map_or([0.0; 2], |p| [p.ddx_px, p.ddy_px]);
            if !self.retained_keep_can_copy(r, (i, o, end), ((sr.flags & shift::ANY_SEEN) != 0, sr.bounds, sr.cull, shift_px)) {
                if self.paint.keep.track_reasons {
                    self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::EffectOrLayer);
                }
                return None;
            }
        }
        let r_imgs = r.images(&self.paint.keep.prev_rec_extras);
        let needs_images = r_imgs[1] > r_imgs[0] && plan.is_none_or(|p| p.mode == shift::ShiftMode::Visible);
        let imgs = r_imgs[0] as usize..r_imgs[1] as usize;
        #[cfg(debug_assertions)]
        if !force_copy {
            if needs_images && !self.paint.keep.prev_images[imgs].iter().all(|h| self.images.can_hold(h)) {
                if self.paint.keep.track_reasons {
                    self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia);
                }
                return None;
            }
            // Checked as one: what it holds paints as it does, inside it.
            let (a, b) = self.paint.keep.verify_span;
            if !(a..b).contains(&i) {
                self.paint.keep.verify[i] = o as u32;
                self.paint.keep.verify_shift[i] = plan;
                self.paint.keep.verify_span = (i, end);
                self.paint.keep.kept += end - i;
                if plan.is_none() {
                    self.paint.keep.unshifted_kept += end - i;
                    self.paint.keep.pass_unshifted_hits =
                        self.paint.keep.pass_unshifted_hits.saturating_add((end - i) as u64);
                }
            }
            return None;
        }
        if needs_images && !self.images.hold_all(&self.paint.keep.prev_images[imgs]) {
            if self.paint.keep.track_reasons {
                self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia);
            }
            return None;
        }
        if (self.paint.keep.prev_shift[o].flags & shift::HAS_UNBOXED_SHAPE) != 0
            && self.paint.has_open_retained_capture()
        {
            self.paint.fast.retained_unshiftable_shape = true;
        }
        match plan {
            None => self.keep_copy(i, o, end, glyph_count),
            Some(plan) => shift::copy_shifted(self, i, o, end, plan, glyph_count),
        }
        self.paint.keep.hi = self.paint.keep.hi.max(end);
        Some(end - i)
    }

    pub(in crate::runtime::paint) fn begin_kept_copy(&mut self, o: usize) -> (PaintRec, KeepBases) {
        let k = &mut self.paint.keep;
        k.open.pop();
        k.open_starts.pop();
        (k.prev[o], [self.instances.len(), self.hit.hits.len(), self.hit.wheel_hits.len(), self.hit.overlay_hits.len(), self.hit.help_hits.len(), self.hit.drop_hits.len(), k.pages.len(), k.images.len()])
    }

    pub(in crate::runtime::paint) fn finish_kept_copy(&mut self, i: usize, o: usize, len: usize, r_inst0: u32, inst_at: usize, dot_shift: Option<[f32; 2]>) {
        // Copying popped `i` from `k.open` and skipped `keep_close`, so fold its shift
        // metadata (INNER_CLIP, bounds, cull, hits, visibility) into its freshly painted parent.
        let k = &mut self.paint.keep;
        if let Some(p) = self.tree.nodes[i].parent() {
            let closed = k.recs[i];
            k.recs[p].keep &= closed.keep;
            shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, i, p);
        }
        k.kept += len;
        if let Some(delta) = dot_shift { self.keep_copy_dot_cycles(i, o, len, r_inst0, inst_at, delta); }
    }

    fn keep_copy(&mut self, i: usize, o: usize, end: usize, glyph_count: &mut usize) {
        let len = end - i;
        let (r, bases) = self.begin_kept_copy(o);
        shift::copy_kept_visible(self, r, bases, glyph_count, None);
        if (self.paint.keep.prev_shift[o].flags & shift::HAS_OUTLINE_GLYPH) != 0 {
            for j in i..end {
                if self.tree.nodes[j].text().is_some() {
                    self.text.keep_outline_moving(self.tree.nodes[j].id.0);
                }
            }
            self.paint.keep.has_outlines = true;
        }
        let paint = &mut self.paint;
        paint.drawn[i..end].copy_from_slice(&paint.keep.drawn[o..o + len]);
        paint.copy_kept_drawn_scale(i, o, len);
        paint.copy_kept_seen(i, o, len);
        paint.inh_scratch[i..end].copy_from_slice(&paint.keep.inh[o..o + len]);
        let has_cold = !paint.keep.inh_cold.is_empty();
        let has_clips = !paint.keep.inh_clips.is_empty();
        if has_cold || has_clips {
            let mut last_cold = (0u32, 0u32);
            let mut last_clip = (0u16, 0u16);
            for d in 0..len {
                let idx = i + d;
                if has_cold {
                    let old = paint.inh_scratch[idx].cold;
                    if old != 0 {
                        let mapped = if old == last_cold.0 {
                            last_cold.1
                        } else if let Some(&cached) = paint.keep.cold_remap.get(old as usize - 1) && cached != 0 {
                            let m = cached - 1;
                            last_cold = (old, m);
                            m
                        } else {
                            let m = shift::remap_kept_inh_cold_one(&self.tree.nodes, &paint.inh_scratch, &mut paint.inh_cold, &paint.keep, (i, o, idx), old, &mut last_cold);
                            if let Some(enc) = m.checked_add(1)
                                && let Some(slot) = paint.keep.cold_remap.get_mut(old as usize - 1)
                            {
                                *slot = enc;
                            }
                            m
                        };
                        paint.inh_scratch[idx].cold = mapped;
                    }
                }
                if has_clips {
                    let old_cid = paint.inh_scratch[idx].clip_id;
                    if old_cid != inh::CLIP_DEFAULT && old_cid != inh::CLIP_OVERFLOW {
                        if old_cid == last_clip.0 {
                            paint.inh_scratch[idx].clip_id = last_clip.1;
                        } else if let Some(&cached) = paint.keep.clip_remap.get((old_cid - 1) as usize) && cached != 0 {
                            paint.inh_scratch[idx].clip_id = cached;
                            last_clip = (old_cid, cached);
                        } else {
                            let (c, pc) = paint.keep.inh_clips[(old_cid - 1) as usize];
                            let parent_cid = self.tree.nodes[idx].parent().map_or(inh::CLIP_DEFAULT, |pr| paint.inh_scratch[pr].clip_id);
                            if let Some(new_cid) = inh::store_inh_clips_inline(&mut paint.inh_clips, parent_cid, c, pc) {
                                paint.inh_scratch[idx].clip_id = new_cid;
                                if let Some(slot) = paint.keep.clip_remap.get_mut((old_cid - 1) as usize) {
                                    *slot = new_cid;
                                }
                                last_clip = (old_cid, new_cid);
                            } else {
                                let mut cur_cold = *paint.inh_cold_of(&paint.inh_scratch[idx]);
                                let new_cid = inh::store_inh_clips_into(&mut paint.inh_clips, parent_cid, c, pc, &mut cur_cold);
                                paint.inh_scratch[idx].clip_id = new_cid;
                                let cur_c = paint.inh_scratch[idx].cold;
                                let new_cold = paint.store_inh_cold(cur_c, cur_cold);
                                paint.inh_scratch[idx].cold = new_cold;
                            }
                        }
                    }
                }
            }
        }
        if self.tree.has_sticky {
            self.scroll.sticky_frame.copy_range_from_cached(i, o, len, &paint.keep.sticky_frame, &mut paint.keep.sticky_remap);
        }
        // Records for the next paint, as if it had painted them here.
        let k = &mut paint.keep;
        k.shift[i..end].copy_from_slice(&k.prev_shift[o..o + len]);
        let root_up = self.tree.nodes[i].parent().map_or(0, |pr| (i - pr) as u32);
        let root_starts = r.extra_starts(&k.prev_rec_extras);
        let deltas = reclip::RebaseDeltas::new(r.inst[0], root_starts, bases, o, i);
        let prev_recs = &k.prev[o..o + len];
        let dst_recs = &mut k.recs[i..end];
        let prev_extras = &k.prev_rec_extras;
        let cur_extras = &mut k.rec_extras;
        for (d, (dst, &p)) in dst_recs.iter_mut().zip(prev_recs).enumerate() {
            *dst = p.rebase_with_deltas(
                &deltas,
                prev_extras,
                cur_extras,
                if d == 0 { root_up } else { p.up },
                p.inh,
                true,
            );
        }
        k.unshifted_kept += len;
        k.pass_unshifted_hits = k.pass_unshifted_hits.saturating_add(len as u64);
        self.finish_kept_copy(i, o, len, r.inst[0], bases[0], Some([0.0, 0.0]));
    }

    /// Fast-skips a dirty `SCAN_KEEP` subtree `i..end` that is strictly outside `intersect(vis_clip, vp)`
    /// by `2.0 px`, batch-filling exact `drawn`, `seen = false`, `inh_scratch`, `PaintRec`, and
    /// `ShiftRec` without running `build()`'s full per-node body.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::paint) fn try_skip_offscreen_subtree(
        &mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>,
        parent_cold: u32, parent_clip_id: u16, vp: [f32; 4], s: f32, tree_order: bool,
    ) -> Option<usize> {
        let (k, n_nodes) = (&self.paint.keep, self.tree.nodes.len());
        if tree_order || !k.recording || !k.on || k.in_lifted || !k.recs[i].keep
            || self.paint.is_snapshot() || self.paint.is_capturing_retained()
            || self.tree.has_sticky || self.tree.has_dissolve || self.tree.has_cache
            || self.tree.has_versioned_shapes() || k.cycles.has_open_cycle()
            || !self.motion.loops_is_empty() || !self.paint.row_dy.is_empty()
            || !self.paint.row_h.is_empty() || !self.paint.row_mask.is_empty()
            || !self.commit.virtuals.is_empty() || !self.scene.exiting().is_empty()
            || self.host.system_invert_colors || !self.paint.self_origin_delta.is_empty()
            || !self.paint.offset_snap_now.is_empty() || pcold_buf.is_some()
            || parent_clip_id == inh::CLIP_OVERFLOW
        { return None; }
        #[cfg(debug_assertions)]
        if k.verify.get(i).is_some_and(|&o| o != NONE) || (k.verify_span.0..k.verify_span.1).contains(&i) {
            return None;
        }
        if pinh.flags != 0 || pinh.turn != 0 || pinh.mark != 0
            || pinh.scale != 1.0 || pinh.scale_motion != ScaleMotion::Still
            || pinh.opacity != 1.0 || pinh.paint_opacity != 1.0 || pinh.hit_opacity != 1.0
            || pinh.group != 0.0 || pinh.cold != parent_cold || pinh.clip_id != parent_clip_id
            || pinh_clips.0.map(f32::to_bits) != pinh_clips.1.map(f32::to_bits)
        { return None; }
        let pcold = self.paint.inh_cold_of(pinh);
        if pcold.first_fade != 1.0 || pcold.fade != [0.0; 4] || pcold.paint_fade != [0.0; 4]
            || pcold.rounded.is_some() || pcold.outer.is_some()
            || pcold.anchor != [0.0; 2] || pcold.anchor_to != [0.0; 2] || pcold.has_exact_anchor
            || pcold.blur != 0.0 || pcold.brightness != 1.0 || pcold.color_matrix.is_some()
            || pcold.smart_invert_exempt || pcold.cover != [0.0; 2]
            || pcold.pressed != 0.0 || pcold.press_to.is_some() || pcold.group_hidden
            || pcold.still != (1.0, [0.0; 2], [0.0; 2]) || pcold.held != (1.0, [0.0; 2], [0.0; 2])
            || pcold.scale_target != 1.0 || !pcold.scale_lands_at_one
            || pcold.press_off_by != [0.0; 2] || pcold.snap_offset != [0.0; 2]
            || pcold.snap_layer != 0 || pcold.growth_bottom.is_some()
            || pcold.snap_parent.is_some() || pcold.screen_units.any()
            || pcold.rigid_corr != [0.0; 2] || pcold.rigid_gliding != [false; 2]
            || pcold.snap_steady != [0.0; 2] || pcold.snap_contain != [0.0; 2]
            || pcold.clip_spill.is_some() || !pcold.scroll_dy_err.is_finite()
            || !pcold.scroll_rigid_err.is_finite() || !pcold.snap_phase_err.is_finite()
        { return None; }
        let end = k.end.get(i).copied().unwrap_or(0) as usize;
        if end <= i || end > n_nodes { return None; }
        let (in_scroll, vis_clip) = (pcold.in_scroll, pinh_clips.1);
        let eff_clip = [vis_clip[0].max(vp[0]), vis_clip[1].max(vp[1]), vis_clip[2].min(vp[2]), vis_clip[3].min(vp[3])];
        let store = self.scene.store();
        let has_active_tracks = store.active_len() > 0;
        let nodes = &self.tree.nodes;
        let scan_flags = &k.scan_flags;
        let len = end - i;
        let mut cached_rects = [[[0.0f32; 4]; 2]; 16];
        for d in 0..len {
            let j = i + d;
            if (scan_flags[j] & SCAN_KEEP) == 0 {
                return None;
            }
            let n = &nodes[j];
            if n.hidden() || n.collapsing() || n.elided.is_some() || n.growth.is_some()
                || n.virtual_list() || n.group_fade()
                || n.vis_flags.no_pixel_snap() || n.vis_flags.hover_group()
                || n.vis_flags.blend() != crate::render::Blend::SourceOver
                || !n.vis.cold.is_empty() || n.vis.tracks_hover_paint()
                || n.handlers.get().is_some_and(|h| h.press_scale.is_some() || h.press_offset.is_some())
                || n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.retired_size_frac != 0)
                || crate::runtime::commit::inline::is_elided_inline_child(nodes, j)
                || n.text_spec().is_some_and(|sp| sp.paint_bleed_pt() != 0.0 || !sp.cold.line_layouts.is_empty())
            {
                return None;
            }
            let p = self.scene.presented(n.id)?;
            if p.opacity != 1.0 || p.blur != 0.0 || !p.mask.is_none()
                || p.transform.rotate != 0.0 || p.transform.scale.x != 1.0
                || p.phase != rune_motion::Phase::Present
                || store.get(n.id, prop::OFFSET).is_some_and(|o| o.x != 0.0 || o.y != 0.0)
                || store.get(n.id, P_BRIGHTNESS).is_some_and(|b| (b - 1.0).abs() > 1e-6)
                || store.get(n.id, P_ROTATE_X).is_some_and(|v| v.is_finite() && v != 0.0)
                || store.get(n.id, P_ROTATE_Y).is_some_and(|v| v.is_finite() && v != 0.0)
                || (has_active_tracks
                    && (store.is_animating(n.id, prop::PRESENCE)
                        || store.is_animating(n.id, prop::SCALE)
                        || store.is_animating(n.id, prop::OFFSET)))
            {
                return None;
            }
            let (rect_pt, screen_r) = offscreen_node_rect_px(&p, n, pinh.dx, pinh.dy, s);
            if !screen_r[0].is_finite() || !screen_r[1].is_finite()
                || !screen_r[2].is_finite() || !screen_r[3].is_finite()
            {
                return None;
            }
            let strictly_off = screen_r[2] < eff_clip[0] - 2.0
                || screen_r[0] > eff_clip[2] + 2.0
                || screen_r[3] < eff_clip[1] - 2.0
                || screen_r[1] > eff_clip[3] + 2.0;
            if !strictly_off {
                return None;
            }
            if d < cached_rects.len() {
                cached_rects[d] = [rect_pt, screen_r];
            }
        }
        let inst_pos = self.instances.len() as u32;
        let inh_i = self.paint.keep.recs[i].inh;
        let inh_base_i = self.paint.keep.shift[i].inh_base;
        let origin = [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]];
        self.paint.keep.open.pop();
        self.paint.keep.open_starts.pop();
        for d in 0..len {
            let j = i + d;
            let n = &self.tree.nodes[j];
            let (rect_pt, screen_r) = if d < cached_rects.len() {
                (cached_rects[d][0], cached_rects[d][1])
            } else {
                let p = self.scene.presented(n.id).unwrap();
                offscreen_node_rect_px(&p, n, pinh.dx, pinh.dy, s)
            };
            self.paint.drawn[j] = [
                screen_r[0] / s,
                screen_r[1] / s,
                (screen_r[2] - screen_r[0]) / s,
                (screen_r[3] - screen_r[1]) / s,
            ];
            self.paint.set_drawn_scale(j, 1.0, n_nodes);
            self.paint.seen.set(j, false);
            self.paint.inh_scratch[j] = *pinh;
            let cull = [screen_r[0] - 2.0, screen_r[1] - 2.0, screen_r[2] + 2.0, screen_r[3] + 2.0];
            let mut bounds = shift::union_bounds(cull, rect_pt.map(|v| v * s));
            if in_scroll {
                bounds[1] -= 1.0;
                bounds[3] += 1.0;
            }
            let has_text_fade = n.text().is_some_and(|t| t.truncate_fade || t.cold.live.is_some());
            let inner_clip = has_text_fade || n.text().is_some_and(|t| t.truncate);
            let waiting = n.deferred_offscreen()
                || matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
            let mut flags = shift::SHIFT_OFF;
            if !waiting { flags |= shift::SHIFT_VIS; }
            if inner_clip { flags |= shift::INNER_CLIP; }
            if has_text_fade { flags |= shift::HAS_TEXT_FADE; }
            let k = &mut self.paint.keep;
            k.recs[j] = PaintRec {
                id: n.id, own: k.own_at[j], inh: inh_i, epoch: n.epoch,
                up: n.parent().map_or(0, |pr| (j - pr) as u32), end: k.end[j],
                inst: [inst_pos, inst_pos], glyphs: 0, extra_base: NONE, range_mask: 0,
                flags: REC_FLAG_FITS, keep: true, capture_slot: 0,
            };
            k.shift[j] = shift::ShiftRec { inh_base: inh_base_i, origin, bounds, cull, flags, contain: 0 };
        }
        let k = &mut self.paint.keep;
        for j in (i + 1..end).rev() {
            if let Some(p) = self.tree.nodes[j].parent() {
                let closed = k.recs[j];
                k.recs[p].keep &= closed.keep;
                shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, j, p);
            }
        }
        if let Some(p) = self.tree.nodes[i].parent() {
            let closed = k.recs[i];
            k.recs[p].keep &= closed.keep;
            shift::fold_into_parent(&self.tree.nodes, &mut k.shift, closed, i, p);
        }
        k.hi = k.hi.max(end);
        Some(len)
    }
}

#[inline(always)]
fn offscreen_node_rect_px(p: &rune_motion::Presented, n: &Node, dx: f32, dy: f32, s: f32) -> ([f32; 4], [f32; 4]) {
    let mut rect_pt = p.rect.edges();
    rect_pt[0] += dx;
    rect_pt[2] += dx;
    rect_pt[1] += dy;
    rect_pt[3] += dy;
    for (axis, target) in [n.local.w, n.local.h].into_iter().enumerate() {
        let target = grid(target, s);
        if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
            rect_pt[axis + 2] = rect_pt[axis] + target;
        }
    }
    let r_exact = rect_pt.map(|v| grid(v, s) * s);
    let screen_r = [r_exact[0], r_exact[1], r_exact[2].max(r_exact[0]), r_exact[3].max(r_exact[1])];
    (rect_pt, screen_r)
}
