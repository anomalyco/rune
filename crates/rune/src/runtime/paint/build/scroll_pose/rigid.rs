//! Rigid-translation glide stepping and whole-pixel scroll snapping for scroll viewports and
//! growth stacks.

use super::*;

/// Environment variable overriding whole-pixel scroll snapping (`"1"` / `"true"` / `"on"` / `"yes"`
/// forces whole-pixel snapping; `"0"` / `"false"` / `"off"` / `"no"` forces continuous sub-pixel
/// scroll glides for A/B testing).
pub(super) const SCROLL_PIXEL_SNAP_ENV: &str = "RUNE_SCROLL_PIXEL_SNAP";

/// Parses an explicit [`SCROLL_PIXEL_SNAP_ENV`] (`RUNE_SCROLL_PIXEL_SNAP`) override value.
pub(super) fn parse_scroll_pixel_snap_override(raw: Option<&str>) -> Option<bool> {
    let trimmed = raw?.trim();
    if trimmed.eq_ignore_ascii_case("1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
        || trimmed.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// Whether rigid scroll translations at display scale `s` should snap to whole physical pixels
/// (`round(raw)`) given `is_android`, adapter `outline_gliding`, and an optional
/// `RUNE_SCROLL_PIXEL_SNAP` override. Low-tier adapters (`outline_gliding == false`) snap scroll
/// to whole pixels so `PaintKeep` (`shift::plan`) and `TextQuads` keep hitting on every frame
/// without forcing full atlas-glyph repaints, while leaving non-scroll element glides untouched.
#[inline]
pub(super) fn scroll_pixel_snap_for(
    s: f32,
    is_android: bool,
    outline_gliding: bool,
    env_override: Option<bool>,
) -> bool {
    if let Some(explicit) = env_override {
        return explicit;
    }
    !outline_gliding || (is_android && s.is_finite() && s >= 2.0)
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_SCROLL_PIXEL_SNAP: std::cell::Cell<Option<Option<bool>>> = const { std::cell::Cell::new(None) };
}

fn scroll_pixel_snap_env() -> Option<bool> {
    #[cfg(test)]
    if let Some(override_val) = TEST_SCROLL_PIXEL_SNAP.with(std::cell::Cell::get) {
        return override_val;
    }
    static OVERRIDE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        parse_scroll_pixel_snap_override(rune_core::env::var(SCROLL_PIXEL_SNAP_ENV).as_deref())
    })
}

/// Physical device-pixel speed (px/s) at or above which a fallback (non-`PoseOnly`) `WheelEase`
/// snaps rigid scroll translations to whole physical pixels (`round(raw)`).
///
/// At `>= 240 px/s` (`>= 4.0 px/frame` at 60 Hz, `>= 2.0 px/frame` at 120 Hz, `>= 1.5 px/frame`
/// at 160 Hz, `>= 1.0 px/frame` at 240 Hz), whole-pixel stepping never produces a 0 px frozen
/// frame and motion blur masks sub-pixel glyph placement, while keeping `rigid_gliding == false`
/// and `rigid_corr == 0.0` restores `PaintKeep` shift-reuse (`Emit::Atlas`) instead of
/// re-emitting Windfoil outlines across the viewport every frame. Below this speed (slow settle
/// tails and fine wheel ticks), continuous sub-pixel `RigidGlide` and Windfoil outlines run as
/// usual.
pub(super) const FAST_WHEEL_SNAP_PX_PER_SEC: f64 = 240.0;

/// Whether an active fallback `WheelEase` axis moving at `velocity_pt_per_sec` (points/s) and
/// display scale `s` should snap to whole physical pixels on this frame.
///
/// Honors an explicit `RUNE_SCROLL_PIXEL_SNAP=0` (`Some(false)`) override so A/B testing can
/// force continuous sub-pixel wheel glides at any speed.
#[inline]
pub(super) fn should_snap_fast_wheel_axis(
    velocity_pt_per_sec: f64,
    s: f32,
    env_override: Option<bool>,
) -> bool {
    if env_override == Some(false) || !s.is_finite() || s <= 0.0 {
        return false;
    }
    let speed_px = velocity_pt_per_sec.abs() * f64::from(s);
    speed_px.is_finite() && speed_px >= FAST_WHEEL_SNAP_PX_PER_SEC
}

#[inline]
fn should_snap_scroll_to_pixels(s: f32, outline_gliding: bool) -> bool {
    scroll_pixel_snap_for(
        s,
        cfg!(target_os = "android"),
        outline_gliding,
        scroll_pixel_snap_env(),
    )
}

impl RuntimeCore {
    /// Whether growth stack `id` currently has active row growth, climbs, or slides.
    #[inline]
    pub(in crate::runtime::paint) fn growth_stack_moving(&self, id: rune_motion::NodeId) -> bool {
        self.motion.has_active_growth
            && self.motion.stacks.get(&id).is_some_and(|stack| {
                stack.moving || stack.growing || stack.slides.shifts().next().is_some()
            })
    }

    /// Whether growth stack `id` may step or mutate `RigidGlide` state this frame (moving growth
    /// or an active/settling/snapped `RigidTrack`).
    #[inline]
    pub(in crate::runtime::paint) fn growth_rigid_active(&self, id: rune_motion::NodeId) -> bool {
        self.paint.pixel_snap.has_active_or_snapped_rigid(id) || self.growth_stack_moving(id)
    }

    /// Computes vertical rigid-motion flags `(y_driven, reflow_only_y, hold_corr_y, target_y_end)`
    /// for scroll viewport `i`. `hold_corr_y` is true when scroll moves solely to track a
    /// growing/folding stack (pinned tail, `give_way` collapse, or `keep_on_screen` anchor, with
    /// no user scroll/glide/momentum/touch). When `target_y_end` is also true (unpinned active
    /// `give_way` converging to `st.laid()`, where `SnapPhase` holds constant), `RigidGlide`
    /// aligns `corr` to the resting target pixel grid during early motion; pinned viewports keep
    /// `from_corr` locked while `SnapPhase` absorbs the pinned reflow so `rc == from_corr` at rest.
    fn scroll_rigid_motion_y(&self, i: usize, st: &ScrollState) -> (bool, bool, bool, bool) {
        let n = &self.tree.nodes[i];
        let id = n.id;
        let stack_moving = self.viewport_growth_moving(i);
        let touch_y = self
            .pointer
            .touch_scroll()
            .is_some_and(|ts| ts.id() == id && !ts.horizontal());
        let scroll_driven = n.scroll.is_some()
            && (matches!(
                st.mode,
                scroll_mode::ScrollMode::Wheel { .. }
                    | scroll_mode::ScrollMode::Glide { .. }
                    | scroll_mode::ScrollMode::Momentum { .. }
            ) || st.slack.height() != 0.0
                || touch_y);
        let hand_y = st.mode.hand().scrolling || st.mode.hand().direct;
        let user_hand_y = st.user_hand_moving();
        let hold_target_y = n.scroll.is_some()
            && stack_moving
            && !user_hand_y
            && self.viewport_fold_hold_target_y(i, st).is_some();
        let holding_keep_y = n.scroll.is_some()
            && self.scroll.requests.has_keeps()
            && self
                .scroll
                .requests
                .keeps()
                .any(|k| k.viewport == n.path.as_str());
        let growth_tracks_scroll = st.pinned() || hold_target_y || holding_keep_y;
        let hold_corr_y = n.scroll.is_some()
            && !scroll_driven
            && !user_hand_y
            && stack_moving
            && growth_tracks_scroll;
        let y_driven = scroll_driven
            || (n.scroll.is_some() && (st.pinned() || hold_target_y) && stack_moving);
        let target_y_end = hold_corr_y && hold_target_y && !st.pinned();
        let reflow_only_y = !y_driven
            && !hand_y
            && !user_hand_y
            && !(stack_moving && growth_tracks_scroll)
            && self.scene.store().active_len() == 0;
        (y_driven, reflow_only_y, hold_corr_y, target_y_end)
    }

    #[cfg(test)]
    pub(in crate::runtime) fn debug_scroll_rigid_motion_y(
        &self,
        i: usize,
        st: &ScrollState,
    ) -> (bool, bool, bool, bool) {
        self.scroll_rigid_motion_y(i, st)
    }

    /// Whether any enclosing vertical scroll viewport above node `i` snapped Y to `Rest` on this
    /// paint frame (e.g. a `wheel_glide(false)` discrete notch or `scroll_to_instant` jump).
    #[inline]
    fn enclosing_scroll_snapped_y(&self, i: usize) -> bool {
        if !self.paint.pixel_snap.any_snapped_y_this_frame() {
            return false;
        }
        let mut cur = self.tree.nodes[i].parent();
        while let Some(p) = cur {
            let pn = &self.tree.nodes[p];
            if pn.scroll.is_some() && self.paint.pixel_snap.snapped_y_this_frame(pn.id) {
                return true;
            }
            cur = pn.parent();
        }
        false
    }

    /// Updates inherited continuous rigid-translation glide state (`next_cold.rigid_corr` /
    /// `next_cold.rigid_gliding`) for scroll viewports and growth stacks so all descendants
    /// share one uniform sub-pixel shift while moving and ease smoothly onto `round(rigid)` at rest.
    pub(in crate::runtime::paint::build) fn step_node_rigid_glide(
        &mut self,
        i: usize,
        pcold: &InhCold,
        next_cold: &mut InhCold,
        next_rigid: [f32; 2],
        scroll_drawn_y: Option<f64>,
        s: f32,
    ) {
        let n = &self.tree.nodes[i];
        let is_scroll = n.scroll.is_some() || n.scroll_axes.x();
        let is_growth = n.growth.is_some();
        if !is_scroll && !is_growth {
            return;
        }
        let id = n.id;
        let raw = [
            pixel_snap::quantize_px(next_rigid[0] * s),
            quantize_rigid_y(
                next_rigid[1],
                next_cold.scroll_rigid_err,
                next_cold.snap_phase,
                next_cold.snap_phase_err,
                s,
            ),
        ];
        if self.host.renderer_kind.is_cpu() {
            // CPU software rendering snaps rigid scroll and growth translations to whole physical
            // pixels (`round(raw)`) so `PaintKeep` and `CpuPainter`'s tile scroll blitter hit and
            // glyph `subpy` stays 0. Keep `rigid_tracks` synced at `Rest` so a later CPU->GPU
            // handover starts smoothly across half-pixel boundaries.
            self.paint.pixel_snap.rest_rigid(id, raw);
            next_cold.rigid_corr = [0.0; 2];
            next_cold.rigid_gliding = [false; 2];
            return;
        }
        let mut scroll_snapped_y = false;
        if is_scroll
            && let Some(st) = self.scroll.scrolls.get(&id)
        {
            if should_snap_scroll_to_pixels(s, self.text.outline_gliding()) {
                // High-DPI mobile scroll, low-fill-rate adapters (`outline_gliding == false`), or
                // explicit `RUNE_SCROLL_PIXEL_SNAP=1`: snap rigid scroll translations to whole
                // physical pixels (`round(raw)`) so every drag, wheel, and fling frame produces an
                // exact integer `(dx, dy)` for `ScrollBlit` and stable `inh_base` for `PaintKeep`.
                self.paint.pixel_snap.rest_rigid(id, raw);
                for a in 0..2 {
                    if !pcold.rigid_gliding[a] {
                        next_cold.rigid_corr[a] = 0.0;
                        next_cold.rigid_gliding[a] = false;
                    }
                }
            } else {
                let (y_driven, reflow_only_y, hold_corr_y, target_y_end) =
                    self.scroll_rigid_motion_y(i, st);
                let direct_y = n.scroll.is_some() && st.user_hand_moving();
                let target_raw_y = if target_y_end
                    && let Some(drawn_now) = scroll_drawn_y
                {
                    let target_offset = self
                        .viewport_fold_hold_target_y(i, st)
                        .unwrap_or_else(|| st.laid().unwrap_or(st.max));
                    let target_rigid_y64 = f64::from(next_rigid[1])
                        + next_cold.scroll_rigid_err
                        + (drawn_now - target_offset);
                    if target_offset.is_finite() && target_rigid_y64.is_finite() {
                        let y32 = target_rigid_y64 as f32;
                        Some(quantize_rigid_y(
                            y32,
                            target_rigid_y64 - f64::from(y32),
                            next_cold.snap_phase,
                            next_cold.snap_phase_err,
                            s,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let env_override = scroll_pixel_snap_env();
                let touch_y = self
                    .pointer
                    .touch_scroll()
                    .is_some_and(|ts| ts.id() == id && !ts.horizontal());
                let fast_wheel_y = n.scroll.is_some()
                    && !hold_corr_y
                    && !touch_y
                    && st.slack.height() == 0.0
                    && matches!(
                        st.mode,
                        scroll_mode::ScrollMode::Wheel { curve, .. }
                            if should_snap_fast_wheel_axis(curve.velocity(), s, env_override)
                    );
                let touch_x = self
                    .pointer
                    .touch_scroll()
                    .is_some_and(|ts| ts.id() == id && ts.horizontal());
                let x_driven =
                    n.scroll_axes.x() && (!matches!(st.x.motion, XMotion::Rest) || touch_x);
                let fast_wheel_x = n.scroll_axes.x()
                    && !touch_x
                    && matches!(
                        st.x.motion,
                        XMotion::Wheel(curve)
                            if should_snap_fast_wheel_axis(curve.velocity(), s, env_override)
                    );
                let fingers_held = self.scroll.wheel_active_phased(self.now_clock());
                if fast_wheel_x {
                    self.paint.pixel_snap.snap_rigid_x(id);
                }
                if fast_wheel_y {
                    self.paint.pixel_snap.snap_rigid_y(id);
                }
                let (corr, gliding) = self.paint.pixel_snap.rigid_glide_scroll(
                    id,
                    raw,
                    [x_driven && !fast_wheel_x, y_driven && !fast_wheel_y],
                    [false, direct_y && !fast_wheel_y],
                    [false, reflow_only_y],
                    [false, hold_corr_y],
                    [None, target_raw_y],
                    !fingers_held,
                );
                scroll_snapped_y = self.paint.pixel_snap.snapped_y_this_frame(id);
                for a in 0..2 {
                    if gliding[a] {
                        next_cold.rigid_corr[a] = corr[a];
                        next_cold.rigid_gliding[a] = true;
                    } else if !pcold.rigid_gliding[a] {
                        next_cold.rigid_corr[a] = 0.0;
                        next_cold.rigid_gliding[a] = false;
                    }
                }
            }
        }
        if is_growth {
            if next_cold.rigid_gliding[1] {
                // An enclosing scroll viewport or outer growth stack owns the active rigid glide.
                // Reset this stack's track to `Rest` at the current `raw` so when the outer glide
                // finishes settling, this stack rebases onto the new resting pixel phase instead
                // of resuming a stale pre-scroll `from_corr`.
                self.paint.pixel_snap.rest_rigid(id, raw);
            } else {
                let stack_moving = self.growth_stack_moving(id);
                if scroll_snapped_y || self.enclosing_scroll_snapped_y(i) {
                    // An enclosing scroll viewport snapped Y to `Rest` on this frame (e.g. a
                    // `wheel_glide(false)` discrete notch or `scroll_to_instant` jump): snap any
                    // stale track on this growth stack so idle stacks land cleanly and active
                    // stacks rebase onto the new resting pixel phase.
                    self.paint.pixel_snap.snap_rigid_y(id);
                }
                let (corr, gliding) = self.paint.pixel_snap.rigid_glide_with(
                    id,
                    raw,
                    [false, stack_moving],
                    [true, !stack_moving],
                    [false, stack_moving],
                    stack_moving,
                );
                if gliding[1] {
                    next_cold.rigid_corr[1] = corr[1];
                    next_cold.rigid_gliding[1] = true;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "rigid_tests.rs"]
mod tests;
