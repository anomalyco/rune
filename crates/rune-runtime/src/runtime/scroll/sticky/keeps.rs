//! `Tx::keep_on_screen`, `El::scroll_anchor`, `Hold`, and `Reveal` tracking across commits and
//! active growth/layout motion.
use super::*;

/// One fallback anchor target for `El::scroll_anchor` when the primary anchor node is removed
/// or begins exiting during the commit.
#[derive(Clone)]
#[doc(hidden)] pub struct KeepCandidate {
    pub path: types::NodePath,
    pub was: f32,
    /// When the element lives inside a virtual row: `(virtual_list_path, row_key, y_in_row)`.
    pub virtual_row: Option<(types::NodePath, String, f32)>,
}

/// One `Tx::keep_on_screen` or `El::scroll_anchor` anchor captured before a commit.
#[derive(Clone)]
#[doc(hidden)] pub struct Keep {
    pub path: types::NodePath,
    pub viewport: types::NodePath,
    pub was: f32,
    /// When the element lives inside a virtual row: `(virtual_list_path, row_key, y_in_row)`.
    pub virtual_row: Option<(types::NodePath, String, f32)>,
    /// The element, or the header it's in, was stuck to the top: it stays there for the commit.
    pub hold: Option<Hold>,
    /// Ordered fallback candidates from `El::scroll_anchor` when `path` is removed by the commit.
    pub fallbacks: Vec<KeepCandidate>,
    /// An app's explicit `Tx::keep_on_screen`, rather than `El::scroll_anchor`'s automatic
    /// capture or a fold's own anchor (`Request::FoldAnchor`).
    pub explicit: bool,
    /// Viewport's window-space top when an explicit `Tx::keep_on_screen` was captured, or `None`
    /// for viewport-relative anchors (`El::scroll_anchor` and `Request::FoldAnchor`).
    pub viewport_was: Option<f32>,
}

impl Keep {
    /// Target top below the viewport's top (in unscaled viewport points). Explicit
    /// `Tx::keep_on_screen` anchors compensate for shifts in the viewport's own window-space top,
    /// clamping to the viewport's new top when a downward shift would cover the old position.
    #[inline]
    fn target_y(&self, viewport_y: f32, scale: f32) -> f32 {
        let Some(vp_was) = self.viewport_was else { return self.was };
        let shift = (viewport_y - vp_was) / scale.max(1e-4);
        if !shift.is_finite() || shift.abs() < 1e-4 {
            return self.was;
        }
        let want = self.was - shift;
        if shift > 0.0 && want < 0.0 { 0.0 } else { want }
    }

    fn promote_fallback(&mut self, pos: usize) {
        let fb = self.fallbacks.swap_remove(pos);
        self.path = fb.path;
        self.was = fb.was;
        self.virtual_row = fb.virtual_row;
        self.fallbacks.clear();
    }
}

/// A header stuck to the top when a `Tx::keep_on_screen` commit started. Until the motion
/// settles it sticks `inset` points below its viewport's top whether or not it's still sticky,
/// bounded by the bottom of the growth row it's drawn in rather than its parent's new layout, so
/// the rows under it fold up to it before the scroll moves, on the same frame.
#[derive(Clone)]
#[doc(hidden)] pub struct Hold {
    pub path: types::NodePath,
    pub inset: f32,
    /// Set for the single frame where a `give_way` fold finishes and clears `GrowTrack::give`
    /// right before `lower_hold` applies its final descent delta; cleared immediately after
    /// `follow_keeps` consumes that step so subsequent stationary compensations still record
    /// `SnapPhase::AnchorShift`.
    pub just_finished_give: bool,
    /// Countdown (2 -> 1 -> 0) set when a shutting fold lands (`GrowTrack::moving()` flips
    /// `true -> false`), covering the landing frame plus at most 1 post-landing frame for a
    /// `-1/64 pt` snapped residual before unconditionally dropping to `0`.
    pub just_finished_shut_frames: u8,
}

/// One `Tx::scroll_into_view` or `Tx::scroll_center` request that follows its target while the
/// viewport's subtree moves.
#[derive(Clone)]
#[doc(hidden)] pub struct Reveal {
    pub scope: Option<String>,
    pub key: String,
    /// Optional `TextHighlight` key inside `key`'s subtree.
    pub highlight: Option<String>,
    pub viewport: String,
    pub center: bool,
    /// Explicit alignment from `Tx::scroll_key_glide`, overriding `center` when set.
    pub align: Option<crate::ScrollAlign>,
    /// Keep a `stick_bottom` viewport detached even when landing clamps to its bottom.
    pub detach: bool,
    /// Whether this reveal lands at the bottom of a `stick_bottom` viewport.
    pub at_end: bool,
    /// Whether this reveal came from focus navigation (aligns oversized targets to nearest edge).
    pub focus: bool,
}

enum ResolvedKeep {
    Mounted,
    VirtualLaid(f64),
    Missing,
}

/// Keeps an active vertical touch pan's raw origin aligned with a `Keep` scroll shift by inverting
/// the active stretch curve across `[0.0, max]`, so the next pointer move stays at `after`.
#[inline]
fn sync_touch_keep_shift(
    touch: &mut Option<scroll_touch::TouchScroll>,
    id: NodeId,
    before: f64,
    after: f64,
    max: f64,
) {
    let scroll_touch::TouchHold::Active(curve) = scroll_touch::TouchScroll::hold_for(*touch, id, false) else {
        return;
    };
    if !before.is_finite() || !after.is_finite() || !max.is_finite() {
        return;
    }
    let max = max.max(0.0);
    let raw_delta = curve.inv_stretch(after, max) - curve.inv_stretch(before, max);
    if raw_delta != 0.0 && raw_delta.is_finite() {
        let _ = scroll_touch::step(touch, scroll_touch::TouchEvent::AnchorShift { id, horizontal: false, delta: raw_delta });
    }
}

/// Node `i`'s drawn top below viewport `s`'s top, in unscaled viewport points.
#[doc(hidden)] pub fn keep_y(drawn: &[[f32; 4]], drawn_scale: &[f32], i: usize, s: usize) -> f32 {
    let scale = drawn_scale.get(s).copied().unwrap_or(1.0).max(1e-4);
    (drawn[i][1] - drawn[s][1]) / scale
}

/// Spatial-aware counterpart to [`keep_y`] converting both `i` and `s` to window coordinates.
#[inline]
pub(crate) fn keep_y_at(paint: &crate::runtime::paint::state::PaintState, env_scale: f32, i: usize, s: usize) -> f32 {
    let scale = paint.drawn_scale.get(s).copied().unwrap_or(1.0).max(1e-4);
    let yi = crate::runtime::elements::spatial_offset_xywh_from(paint, env_scale, i, paint.drawn[i])[1];
    let ys = viewport_y_at(paint, env_scale, s);
    (yi - ys) / scale
}

/// Viewport `s`'s drawn top in window coordinates.
#[inline]
fn viewport_y_at(paint: &crate::runtime::paint::state::PaintState, env_scale: f32, s: usize) -> f32 {
    crate::runtime::elements::spatial_offset_xywh_from(paint, env_scale, s, paint.drawn[s])[1]
}

/// Minimum vertical keep displacement (in viewport points) treated as real motion.
///
/// `rune_motion::snap::grid` and `scroll::drawn::grid_f64` quantize drawn coordinates to
/// `1 / (64 * scale)` points (`1/64` device pixel). When `env_scale > 1.0`, scales the deadband
/// to `7/8` of one quantum (`0.875 / (64.0 * scale)`) so a genuine single-quantum step is never
/// dropped by an unscaled `1/64 pt` cutoff or by `f32` subtraction rounding in `keep_y - k.was`
/// at non-zero insets or viewport origins, while staying strictly above the `1/128 px`
/// half-quantum midpoint to suppress sub-quantum oscillation on continuous targets. Preserves the
/// exact `1/64 pt` deadband at `env_scale <= 1.0` and for non-finite scales.
#[inline]
#[doc(hidden)]
pub fn keep_deadband_pt(env_scale: f32) -> f32 {
    if !env_scale.is_finite() || env_scale <= 1.0 {
        return 1.0 / 64.0;
    }
    0.875 / (64.0 * env_scale.min(1e6))
}

impl RuntimeCore {
    #[doc(hidden)] pub fn keep_virtual_row(&self, i: usize, s: usize) -> Option<(types::NodePath, String, f32)> {
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .take_while(|&p| p != s)
            .find_map(|r| {
                let c = self.tree.node(r).parent()?;
                self.commit.virtuals.get(self.tree.node(c).path.as_str()).is_some_and(|v| !v.horizontal).then(|| (
                    self.tree.node(c).path.clone(),
                    self.tree.node(r).key.as_deref().unwrap_or_default().to_owned(),
                    self.node_target(i)[1] - self.node_target(r)[1],
                ))
            })
    }

    #[doc(hidden)] pub fn build_keep_candidate(&self, i: usize, s: usize) -> KeepCandidate {
        self.build_keep_candidate_shifted(i, s, s)
    }

    #[doc(hidden)] pub fn build_keep_candidate_shifted(&self, i: usize, s: usize, old_s: usize) -> KeepCandidate {
        let old_i = super::shifted_idx(old_s, s, i);
        KeepCandidate {
            path: self.tree.node(i).path.clone(),
            was: keep_y_at(&self.paint, self.env.scale, old_i, old_s),
            virtual_row: self.keep_virtual_row(i, s),
        }
    }

    #[doc(hidden)] pub fn build_keep(&self, i: usize, s: usize, fallbacks: Vec<KeepCandidate>) -> Keep {
        self.build_keep_shifted(i, s, s, fallbacks)
    }

    #[doc(hidden)] pub fn build_keep_shifted(&self, i: usize, s: usize, old_s: usize, fallbacks: Vec<KeepCandidate>) -> Keep {
        let old_i = super::shifted_idx(old_s, s, i);
        let hold = (self.tree.has_sticky && self.scroll.stuck.len() == self.paint.drawn.len())
            .then(|| self.scroll.stuck_header_shifted(&self.tree, i, s, old_s))
            .flatten()
            .map(|h| Hold {
                path: self.tree.node(h).path.clone(),
                inset: keep_y_at(&self.paint, self.env.scale, super::shifted_idx(old_s, s, h), old_s),
                just_finished_give: false,
                just_finished_shut_frames: 0,
            });
        Keep {
            path: self.tree.node(i).path.clone(),
            viewport: self.tree.node(s).path.clone(),
            was: keep_y_at(&self.paint, self.env.scale, old_i, old_s),
            virtual_row: self.keep_virtual_row(i, s),
            hold,
            fallbacks,
            explicit: false,
            viewport_was: None,
        }
    }

    /// Records where each `El::scroll_anchor` and `Tx::keep_on_screen` element showed on the
    /// last frame, before the commit moves it. Explicit `Tx::keep_on_screen` entries arrive
    /// after `El::scroll_anchor` captures and replace them on the same viewport.
    #[doc(hidden)] pub fn capture_keeps(&mut self, tx: &mut Tx) {
        self.capture_keeps_scoped(tx, false);
    }

    /// Like [`Self::capture_keeps`], optionally skipping exterior `El::scroll_anchor` viewports
    /// when the upcoming commit is an eligible `CommitKind::Retained` splice.
    #[doc(hidden)] pub fn capture_keeps_scoped(&mut self, tx: &mut Tx, scope_retained: bool) {
        // The last frame's rects describe these nodes only until a commit replaces them; when a
        // retained splice cleared `built`, restore deferred exterior anchor skips from `built_id_at`
        // instead of dropping them before the follow-up commit measures.
        if !self.tree.built || self.paint.drawn.len() != self.tree.slot_cap() {
            if !self.tree.built {
                self.restore_scoped_anchor_keeps();
                self.capture_explicit_keeps_from_built(tx);
            } else {
                self.scroll.clear_scoped_anchor_skips();
                if let Some(cold) = tx.cold.as_deref_mut() { cold.keep_on_screen.clear(); }
            }
            return;
        }
        self.capture_anchor_keeps_scoped(scope_retained);
        for key in tx.take_cold(|cold| &mut cold.keep_on_screen) {
            let Some(i) = self.live_named(None, &key) else { continue };
            let Some(s) = self.viewport_of(i) else { continue };
            let mut keep = self.build_keep(i, s, Vec::new());
            keep.explicit = true;
            keep.viewport_was = Some(viewport_y_at(&self.paint, self.env.scale, s));
            self.scroll.requests.step(requests::Event::Arrive(requests::Request::Capture(keep)));
        }
    }

    /// Captures explicit `Tx::keep_on_screen` targets after a retained splice cleared `tree.built`
    /// while `tree.built_id_at`, `paint.drawn`, and `scroll.stuck` still hold the pre-splice frame.
    #[cold]
    #[inline(never)]
    fn capture_explicit_keeps_from_built(&mut self, tx: &mut Tx) {
        let keys = tx.take_cold(|cold| &mut cold.keep_on_screen);
        let drawn_len = self.paint.drawn.len();
        if keys.is_empty()
            || drawn_len == 0
            || self.tree.built_compacted()
            || self.tree.built_slot_cap() != drawn_len
        {
            return;
        }
        for key in keys {
            let Some(i) = self.live_named(None, &key).filter(|&i| self.tree.is_present(i)) else { continue };
            let Some(s) = self.viewport_of(i).filter(|&s| self.tree.is_present(s)) else { continue };
            let vp_id = self.tree.node(s).id;
            let Some(old_s) = self.tree.built_slot_of_id(s, vp_id) else { continue };
            if i == s
                || !self.tree.contains_descendant(s, i)
                || !super::super::anchor::subtree_matches_built_ids(&self.tree, s, old_s)
            {
                continue;
            }
            let mut keep = self.build_keep_shifted(i, s, old_s, Vec::new());
            keep.explicit = true;
            keep.viewport_was = Some(viewport_y_at(&self.paint, self.env.scale, old_s));
            self.scroll.requests.step(requests::Event::Arrive(requests::Request::Capture(keep)));
        }
    }

    fn vertical_scroll_at(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |s| self.tree.node(s).scroll.is_some() && self.tree.node(s).scroll_axes.y())
    }

    fn live_in_viewport(&self, path: &str, s: usize) -> Option<usize> {
        self.live_index(path).filter(|&i| self.viewport_of(i) == Some(s))
    }

    fn virtual_row_laid(&self, vr: &Option<(types::NodePath, String, f32)>) -> Option<f64> {
        let (v_path, row_key, in_row) = vr.as_ref()?;
        let v = self.commit.virtuals.get(v_path.as_str())?;
        if v.horizontal { return None; }
        let idx = v.index_of(row_key)?;
        Some(v.top + f64::from(v.pad_top) + v.item_offset(idx) + f64::from(*in_row))
    }

    fn resolve_keep_target(&self, k: &mut Keep, s: usize) -> ResolvedKeep {
        if self.live_in_viewport(&k.path, s).is_some() {
            return ResolvedKeep::Mounted;
        }
        if let Some(pos) = k.fallbacks.iter().position(|fb| self.live_in_viewport(&fb.path, s).is_some()) {
            k.promote_fallback(pos);
            return ResolvedKeep::Mounted;
        }
        if let Some(laid) = self.virtual_row_laid(&k.virtual_row) {
            return ResolvedKeep::VirtualLaid(laid);
        }
        if let Some((pos, laid)) = k.fallbacks.iter().enumerate().find_map(|(i, fb)| Some((i, self.virtual_row_laid(&fb.virtual_row)?))) {
            k.promote_fallback(pos);
            return ResolvedKeep::VirtualLaid(laid);
        }
        ResolvedKeep::Missing
    }

    /// Scrolls each kept element's viewport so the element's top lands where it showed before
    /// the commit, clamped to the content, re-pinning a `stick_bottom` end, and remounting any
    /// virtual rows the jump brings into view.
    #[doc(hidden)] pub fn apply_keeps(&mut self, app: &mut dyn AppDriver) {
        if !self.scroll.requests.holds.is_empty() {
            self.apply_scroll_holds(app);
        }
        if !self.scroll.requests.has_keeps() { return; }
        let mut keeps = self.scroll.requests.take_keeps();
        for pass in 0..4 {
            // Unpin growing viewports owned by mounted keeps before `step_scroll(0.0)` so a
            // pinned `stick_bottom` viewport doesn't jump to the new end before unpinning.
            for k in &keeps {
                let Some(s) = self.vertical_scroll_at(&k.viewport) else { continue };
                if self.live_in_viewport(&k.path, s).is_none()
                    && !k.fallbacks.iter().any(|fb| self.live_in_viewport(&fb.path, s).is_some())
                {
                    continue;
                }
                let growing = self.viewport_growing(s);
                let grew = !growing && self.scroll.scrolls.get(&self.tree.node(s).id)
                    .is_some_and(|st| st.pinned() && self.scroll_overflow(s) > st.offset + 0.5);
                if (growing || grew) && let Some(st) = self.scroll.scrolls.get_mut(&self.tree.node(s).id) {
                    st.unpin();
                }
            }
            // Step with the keeps in place: they own their viewports (`ease_to_shrunk_end`).
            self.scroll.requests.restore_keeps(keeps);
            self.step_scroll(0.0);
            keeps = self.scroll.requests.take_keeps();
            let mut moved = false;
            for k in &mut keeps {
                let Some(s) = self.vertical_scroll_at(&k.viewport) else { continue };
                let growing = self.viewport_growing(s);
                let laid = match self.resolve_keep_target(k, s) {
                    ResolvedKeep::Mounted => {
                        if growing && let Some(st) = self.scroll.scrolls.get_mut(&self.tree.node(s).id) {
                            st.unpin();
                        }
                        // Mounted anchors follow drawn geometry after the motion step.
                        continue;
                    }
                    ResolvedKeep::VirtualLaid(laid) => laid,
                    ResolvedKeep::Missing => continue,
                };
                let id = self.tree.node(s).id;
                let stick = self.tree.node(s).scroll.is_some_and(|sc| sc.stick_bottom);
                let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
                st.keep_moved();
                let max = super::super::snap::clamp_max(st.max);
                let want = laid - f64::from(k.was);
                let end_clamped = stick && want > max + 0.5;
                let to = scroll_offset::clamp_axis_offset(want, max);
                if pass > 0 && (to - st.offset).abs() < 0.5 {
                    if end_clamped { st.keep_land(true); }
                    continue;
                }
                let before = st.offset;
                st.offset = to;
                let actual = st.offset - before;
                if actual.abs() > 1e-6 {
                    st.note_anchor_shift(actual);
                    st.note_source(crate::ScrollSource::Programmatic);
                    sync_touch_keep_shift(self.pointer.touch_scroll_mut(), id, before, to, max);
                }
                st.keep_land(stick && (!growing || end_clamped));
                moved = true;
            }
            if !moved || !self.virtual_window_changed() { break; }
            if self.scroll.scoped_anchors_skipped {
                self.scroll.requests.restore_keeps(keeps);
                self.restore_scoped_anchor_keeps();
                keeps = self.scroll.requests.take_keeps();
            }
            self.commit_virtual_scroll(app, &Tx::default());
        }
        self.scroll.requests.restore_keeps(keeps);
    }

    /// Compensate this frame's drawn displacement, in viewport coordinates. Sticky
    /// clamping may absorb part of a correction; the caller permits a bounded repaint.
    #[inline]
    #[doc(hidden)] pub fn follow_keeps(&mut self) -> bool {
        if self.scroll.requests.is_empty() { return false; }
        self.follow_keeps_cold()
    }

    #[cold]
    #[inline(never)]
    fn follow_keeps_cold(&mut self) -> bool {
        let mut moved = self.follow_scroll_holds();
        if !self.scroll.requests.has_keeps() && self.scroll.requests.reveals.is_empty() {
            return moved;
        }
        self.end_takes_over();
        let deadband = keep_deadband_pt(self.env.scale);
        for k in self.scroll.requests.keeps() {
            let Some(i) = self.live_index(&k.path) else { continue };
            let Some(s) = self.viewport_of(i).filter(|&s| self.tree.node(s).path == k.viewport) else { continue };
            let scale = self.paint.drawn_scale_at(s);
            if scale <= 1e-4 { continue; }
            let target = k.target_y(viewport_y_at(&self.paint, self.env.scale, s), scale);
            let delta = keep_y_at(&self.paint, self.env.scale, i, s) - target;
            let giving = k.hold.as_ref().is_some_and(|h| h.just_finished_give || self.fold_header_giving(&h.path));
            let hold_clamped = delta < 0.0
                && k.hold.as_ref().is_some_and(|h| {
                    if h.just_finished_shut_frames >= 2 {
                        delta.abs() <= 1.0 / 32.0
                            || self.live_index(&h.path).is_some_and(|hi| {
                                keep_y_at(&self.paint, self.env.scale, hi, s) <= h.inset - deadband
                            })
                    } else if h.just_finished_shut_frames == 1 {
                        delta.abs() <= 1.0 / 32.0
                    } else {
                        self.fold_header_shut(&h.path)
                            && self.live_index(&h.path).is_some_and(|hi| {
                                keep_y_at(&self.paint, self.env.scale, hi, s) <= h.inset - deadband
                            })
                    }
                });
            // Keep the device-pixel deadband only for active `giving` / `hold_clamped` keeps so
            // stationary anchors do not emit sub-`1/64 pt` `SnapPhase::AnchorShift` jumps.
            let cutoff = if giving || hold_clamped { deadband } else { 1.0 / 64.0 };
            if delta.abs() < cutoff {
                // An explicit `Tx::keep_on_screen` whose fold gave way has exhausted all slack
                // below the viewport; re-arm `stick_bottom` if `step_scroll` already clamped
                // `offset` onto `st.max` (setting `let_down`) right at `k.was`.
                if k.explicit
                    && giving
                    && self.tree.node(s).scroll.is_some_and(|sc| sc.stick_bottom)
                    && !self.viewport_growing(s)
                    && let Some(st) = self.scroll.scrolls.get_mut(&self.tree.node(s).id)
                    && st.offset >= st.max - 0.5
                {
                    st.keep_land(true);
                }
                continue;
            }
            let stick = self.tree.node(s).scroll.is_some_and(|sc| sc.stick_bottom);
            let growing = self.viewport_growing(s);
            let id = self.tree.node(s).id;
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
            let max = super::super::snap::clamp_max(st.max);
            let before = st.offset;
            let want = before + f64::from(delta);
            let to = scroll_offset::clamp_axis_offset(want, max);
            let end_clamped = stick && want > max + 0.5;
            // When `give_way` lowers `k.was` on a fold that exhausts all space below its kept
            // header (including `st.max == 0.0` when the closed document fits the viewport),
            // `delta` is negative and `step_scroll` may clamp `offset` into `let_down` early;
            // re-arm `stick_bottom` once the explicit keep lands at `st.max`.
            let give_end = stick && k.explicit && giving && !growing && to >= max - 0.5;
            let actual = to - before;
            if actual.abs() < 1e-5 {
                if end_clamped || give_end { st.keep_land(true); }
                continue;
            }
            st.offset = to;
            if !giving && !hold_clamped {
                st.note_anchor_shift(actual);
            } else {
                st.frame_keep_y += actual;
            }
            st.keep_land(stick && (!growing || end_clamped) && (delta >= 0.0 || (k.explicit && giving)));
            st.keep_moved();
            st.note_source(crate::ScrollSource::Programmatic);
            sync_touch_keep_shift(self.pointer.touch_scroll_mut(), id, before, to, max);
            moved = true;
        }
        // Clear one-shot final give_way marker once this pass has consumed it so subsequent
        // stationary anchor shifts while another animation holds the keep stay anchored.
        // `just_finished_shut_frames` stays unchanged across same-frame `follow_keeps` retries and
        // is decremented once per frame by `clear_finished_shut_holds()` once the loop exits.
        for k in self.scroll.requests.keeps_mut() {
            if let Some(h) = &mut k.hold {
                h.just_finished_give = false;
            }
        }
        for r in self.scroll.requests.reveals() {
            let Some((i, s, rect, is_whole_node)) = self.reveal_in_viewport(r) else { continue };
            let di = self.spatial_offset_xywh(i, self.paint.drawn[i]);
            let ds = self.spatial_offset_xywh(s, self.paint.drawn[s]);
            let (drawn_top, drawn_h) = if is_whole_node {
                (di[1], di[3])
            } else {
                let scale = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
                let dy = (rect[1] - self.node_target(i)[1]) * scale;
                (di[1] + dy, (rect[3] - rect[1]).max(0.0) * scale)
            };
            let scale = self.paint.drawn_scale_at(s);
            if scale <= 1e-4 { continue; }
            let cover = if matches!(r.align, Some(crate::ScrollAlign::Start(_) | crate::ScrollAlign::End(_))) { 0.0 } else { let Some(c) = self.stuck_cover_for(&r.viewport, r.scope.as_deref(), &r.key, r.highlight.as_deref()) else { continue }; c };
            let scale_f64 = f64::from(scale);
            let cover = cover / scale_f64;
            let (top_inset, vis_h) = self.visible_viewport_band(f64::from(ds[1]), f64::from(ds[3]));
            let top_inset = top_inset / scale_f64;
            let vis_cover = (cover - top_inset).max(0.0);
            let rel_top = f64::from((drawn_top - ds[1]) / scale) - (top_inset + vis_cover);
            let height = f64::from(drawn_h / scale) + vis_cover;
            let viewport = vis_h / scale_f64;
            let margin = self.apply_focus_ring_margin(
                super::super::edge::reveal_margins_y(self.tree.node(s)),
                Some(i),
                s,
                false,
                viewport - height,
                r.focus,
            );
            let stick = self.tree.node(s).scroll.is_some_and(|s| s.stick_bottom);
            let growing = self.viewport_growing(s);
            let snap_active = self.snap_axis_active(s, false);
            let sid = self.tree.node(s).id;
            let Some((cur, base, max)) = self.scroll.scrolls.get(&sid).map(|st| {
                let max = super::super::snap::clamp_max(st.max);
                let base = if r.focus { super::super::reveal::focus::glide_base_y(st, max) } else { st.offset };
                (st.offset, base, max)
            }) else { continue };
            let top = cur + rel_top;
            let raw_to = scroll_offset::clamp_axis_offset(scroll_offset::place_reveal(r.align, r.center, r.focus, base, top, height, viewport, margin), max);
            let (to, snap_hit) = if snap_active {
                let (ms, me) = super::super::edge::clamp_reveal_margins(margin, height, viewport);
                let vis_lo = top + height + me - viewport;
                let vis_hi = top - ms;
                self.resolve_snap_reveal_hit(s, false, raw_to, (vis_lo, vis_hi), max)
            } else {
                (raw_to, None)
            };
            let Some(st) = self.scroll.scrolls.get_mut(&sid) else { continue };
            if snap_active {
                st.snap.record_hit(false, snap_hit);
            }
            // A `Tx::scroll_center` glide follows its target once the target moves.
            if let ScrollMode::Glide { v, to: aim, direct, .. } = st.mode {
                if aim.offset().is_none_or(|g| (to - g).abs() >= 1.0 / 64.0) {
                    let aim = match aim {
                        GlideTo::ShrunkEnd(_) => GlideTo::ShrunkEnd(to),
                        GlideTo::OffsetDetached(_) => GlideTo::OffsetDetached(to),
                        GlideTo::Offset(_) | GlideTo::Snap(_) | GlideTo::Bottom => if r.detach { GlideTo::OffsetDetached(to) } else { GlideTo::Offset(to) },
                    };
                    scroll_offset::retarget_glide_y(st, aim, to, v, direct);
                }
                continue;
            }
            if (to - st.offset).abs() < 1.0 / 64.0 {
                if growing || r.detach {
                    st.unpin();
                    if r.detach && st.offset >= st.max - 0.5 { st.let_down = true; }
                }
                continue;
            }
            st.offset = to;
            st.keep_land(stick && !growing && !r.detach);
            if r.detach && st.offset >= st.max - 0.5 { st.let_down = true; }
            st.moved();
            st.note_source(crate::ScrollSource::Programmatic);
            moved = true;
        }
        // Once the content end prevents holding the anchor, let stick-bottom own the
        // viewport again, including growth committed while the collapse is still settling.
        self.scroll.requests.step(requests::EndClamps { shown: |k: &Keep| {
            let Some(i) = self.tree.find_path(&k.path, |_| true) else { return requests::Shown::Unmounted };
            let Some(s) = vertical_viewport_tree(&self.tree, i) else { return requests::Shown::Loose };
            if !self.scroll.scrolls.get(&self.tree.node(s).id).is_some_and(|st| st.pinned()) { return requests::Shown::Free; }
            let target = k.target_y(viewport_y_at(&self.paint, self.env.scale, s), self.paint.drawn_scale_at(s));
            requests::Shown::Pinned(keep_y_at(&self.paint, self.env.scale, i, s) + (k.was - target))
        } });
        moved
    }

    /// Decrements `Hold::just_finished_shut_frames` once per frame after the `follow_keeps`
    /// compensation loop finishes, bounding post-landing suppression to at most 1 frame.
    #[inline]
    #[doc(hidden)] pub fn clear_finished_shut_holds(&mut self) {
        if !self.scroll.requests.has_keeps() {
            return;
        }
        let mut requests = std::mem::take(&mut self.scroll.requests);
        for k in requests.keeps_mut() {
            if let Some(h) = &mut k.hold
                && h.just_finished_shut_frames > 0
                && !self.fold_hold_spine_moving(&h.path, &k.viewport)
            {
                h.just_finished_shut_frames = h.just_finished_shut_frames.saturating_sub(1);
            }
        }
        self.scroll.requests = requests;
    }

    /// A user or explicit scroll ends the holds and reveals that would pull the view back.
    #[inline]
    #[doc(hidden)] pub fn drop_scroll_holds(&mut self) {
        self.scroll.drop_holds();
    }

    /// Colour, hover or decorative motion must not extend the anchor's lifetime.
    #[inline]
    #[doc(hidden)] pub fn finish_keeps(&mut self) {
        if !self.scroll.requests.has_keeps() && self.scroll.requests.reveals.is_empty() {
            return;
        }
        self.finish_keeps_cold();
    }

    #[cold]
    #[inline(never)]
    fn finish_keeps_cold(&mut self) {
        let mut requests = std::mem::take(&mut self.scroll.requests);
        let store = self.scene.store();
        let tree = &self.tree;
        let index_valid = tree.node_index.len() == tree.live_len();
        let has_scene_active = store.active_len() > 0;
        let has_moving_grows = self.motion.grows.values().any(|g| g.moving());
        let has_slack_scrolls = self
            .scroll
            .scrolls
            .values()
            .any(|st| st.slack.height() != 0.0 || st.slack.moving());
        let path_within = |path: &str, viewport: &str| {
            path == viewport
                || (path.starts_with(viewport)
                    && path.as_bytes().get(viewport.len()) == Some(&b'/'))
        };
        let animating = |viewport: &str| {
            if !has_scene_active && !has_moving_grows && !has_slack_scrolls {
                return false;
            }
            if !index_valid {
                return tree.walk_nodes().any(|(_, n)| {
                    path_within(n.path.as_str(), viewport)
                        && (store.is_animating(n.id, prop::FRAME)
                            || store.is_animating(n.id, prop::TRAVEL)
                            || self.motion.grows.get(&n.id).is_some_and(|g| g.moving())
                            || self
                                .scroll
                                .scrolls
                                .get(&n.id)
                                .is_some_and(|st| st.slack.height() != 0.0 || st.slack.moving()))
                });
            }
            let vp_id = tree.path_ids.get(viewport).copied();
            let id_within = |id: NodeId| {
                if vp_id == Some(id) {
                    return tree
                        .slot_of_id(id)
                        .and_then(|idx| tree.get_node(idx))
                        .is_some_and(|n| n.path == viewport);
                }
                tree.slot_of_id(id)
                    .and_then(|idx| tree.get_node(idx))
                    .is_some_and(|n| path_within(n.path.as_str(), viewport))
            };
            (has_scene_active
                && store.active().any(|(id, prop_id)| {
                    (prop_id == prop::FRAME.id || prop_id == prop::TRAVEL.id) && id_within(id)
                }))
                || (has_moving_grows
                    && self
                        .motion
                        .grows
                        .iter()
                        .any(|(&id, g)| g.moving() && id_within(id)))
                || (has_slack_scrolls
                    && self.scroll.scrolls.iter().any(|(&id, st)| {
                        (st.slack.height() != 0.0 || st.slack.moving()) && id_within(id)
                    }))
        };
        let gliding = |viewport: &str| {
            self.tree
                .path_ids
                .get(viewport)
                .and_then(|id| self.scroll.scrolls.get(id))
                .is_some_and(|st| st.glide().is_some())
        };
        // A glide keeps its reveal until it lands; otherwise a reveal lasts while its viewport's
        // subtree moves with its target in it.
        requests.step(requests::Finish {
            animating,
            gliding,
            mounted: |r: &Reveal| self.reveal_mounted(r),
        });
        self.scroll.requests = requests;
    }

    fn reveal_in_viewport(&self, r: &Reveal) -> Option<(usize, usize, [f32; 4], bool)> {
        let (i, rect, is_whole) = self.resolve_reveal_target(r.scope.as_deref(), &r.key, r.highlight.as_deref())?;
        let s = self.viewport_of(i).filter(|&s| self.tree.node(s).path == r.viewport)?;
        Some((i, s, rect, is_whole))
    }

    /// Whether reveal `r`'s target element or highlight is mounted in its viewport.
    fn reveal_mounted(&self, r: &Reveal) -> bool {
        self.reveal_in_viewport(r).is_some()
    }
}
