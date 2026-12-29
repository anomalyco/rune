//! Rigid-translation glide stepping and whole-pixel scroll snapping for scroll viewports and
//! growth stacks.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// Accumulates enclosing `SpatialNode` scroll offsets (logical pt), `snap_phase_px[1]` (device px),
/// and the nearest enclosing scroll scope's `(rigid_gliding, rigid_corr_px)` so a nested scrollport
/// steps its rigid-glide track on the combined window-space offset and observes parent glides even
/// though `try_open_scroll_spatial_scope` resets `InhCold` to content-local coordinates.
pub(in crate::runtime::paint::build) fn spatial_ancestor_scroll_rigid(
    entries: &[crate::runtime::paint::spatial::SpatialEntry],
    mut sid: u16,
) -> Option<([f64; 2], f64, [bool; 2], [f32; 2])> {
    let mut off_pt = [0.0f64; 2];
    let mut phase_y = 0.0f64;
    let mut nearest: Option<([bool; 2], [f32; 2])> = None;
    let mut saw_scroll = false;
    while sid != 0 {
        let e = entries.get(usize::from(sid))?;
        off_pt[0] += e.offset_pt[0];
        off_pt[1] += e.offset_pt[1];
        phase_y += e.snap_phase_px[1];
        if e.is_scroll() {
            saw_scroll = true;
            if nearest.is_none() {
                nearest = Some(([!e.snap_int[0], !e.snap_int[1]], e.rigid_corr_px));
            }
        }
        if e.parent >= sid {
            break;
        }
        sid = e.parent;
    }
    saw_scroll.then(|| {
        let (gliding, corr) = nearest.unwrap_or(([false; 2], [0.0; 2]));
        (off_pt, phase_y, gliding, corr)
    })
}

/// Folds an enclosing spatial scroll chain's `(off_pt, phase_y, gliding, corr)` into temporary
/// `step_node_rigid_glide` inputs without mutating the node's content-local `InhCold` offsets.
pub(in crate::runtime::paint::build) fn apply_spatial_ancestor_rigid(
    pcold: &mut InhCold,
    next_cold: &mut InhCold,
    next_rigid: &mut [f32; 2],
    (anc_off, anc_phase_y, anc_gliding, anc_corr): ([f64; 2], f64, [bool; 2], [f32; 2]),
) {
    let anc_sp = anc_phase_y as f32;
    pcold.in_scroll = true;
    pcold.snap_phase = anc_sp;
    pcold.snap_phase_err = anc_phase_y - f64::from(anc_sp);
    pcold.rigid_gliding = anc_gliding;
    pcold.rigid_corr = anc_corr;
    next_rigid[0] += anc_off[0] as f32;
    add_f64_err(&mut next_rigid[1], &mut next_cold.scroll_rigid_err, anc_off[1]);
    let total_phase = f64::from(next_cold.snap_phase) + next_cold.snap_phase_err + anc_phase_y;
    let tsp = total_phase as f32;
    next_cold.snap_phase = tsp;
    next_cold.snap_phase_err = total_phase - f64::from(tsp);
    next_cold.rigid_gliding = anc_gliding;
    next_cold.rigid_corr = anc_corr;
}

/// Environment variable overriding whole-pixel scroll snapping (`"1"` / `"true"` / `"on"` / `"yes"`
/// forces whole-pixel snapping; `"0"` / `"false"` / `"off"` / `"no"` forces continuous sub-pixel
/// scroll glides for A/B testing).
#[doc(hidden)] pub const SCROLL_PIXEL_SNAP_ENV: &str = "RUNE_SCROLL_PIXEL_SNAP";

/// Parses an explicit [`SCROLL_PIXEL_SNAP_ENV`] (`RUNE_SCROLL_PIXEL_SNAP`) override value.
#[doc(hidden)] pub fn parse_scroll_pixel_snap_override(raw: Option<&str>) -> Option<bool> {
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
/// (`round(raw)`) given `is_android`, effective `draws_outline_glides`, and an optional
/// `RUNE_SCROLL_PIXEL_SNAP` override. Low-tier adapters (`outline_gliding == false`) and
/// atlas-only smoothing modes (`FontSmoothing::On`, `Off`, `DirectWrite`, `ClearType`, or
/// `Support::MasksOnly`/`Unavailable`) snap scroll to whole pixels so `PaintKeep`
/// (`shift::plan`) and `TextQuads` keep hitting on every frame without forcing full atlas-glyph
/// repaints, while leaving non-scroll element glides untouched.
#[inline]
#[doc(hidden)] pub fn scroll_pixel_snap_for(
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

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    #[doc(hidden)] pub static TEST_SCROLL_PIXEL_SNAP: std::cell::Cell<Option<Option<bool>>> = const { std::cell::Cell::new(None) };
}

fn scroll_pixel_snap_env() -> Option<bool> {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(override_val) = TEST_SCROLL_PIXEL_SNAP.with(std::cell::Cell::get) {
        return override_val;
    }
    static OVERRIDE: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        parse_scroll_pixel_snap_override(rune_core::env::var(SCROLL_PIXEL_SNAP_ENV).as_deref())
    })
}

/// Physical device-pixel speed (px/s) at or above which a fallback (non-`PoseOnly`) `WheelEase`
/// enters whole-pixel rigid snapping (`round(raw)`) from smooth sub-pixel gliding.
#[doc(hidden)] pub const FAST_WHEEL_SNAP_ENTER_PX_PER_SEC: f64 = 320.0;

/// Physical device-pixel speed (px/s) below which an already fast-snapped fallback `WheelEase`
/// exits back to smooth sub-pixel `RigidGlide` and Windfoil outline gliding.
///
/// The `200..320 px/s` hysteresis band prevents chatter when consecutive notched-wheel retargets
/// briefly dip velocity across a single cutoff while keeping `rigid_gliding == false` and
/// `rigid_corr == 0.0` across fast cruise frames to restore `PaintKeep` shift-reuse
/// (`Emit::Atlas`), and still preserving smooth sub-pixel settle tails.
#[doc(hidden)] pub const FAST_WHEEL_SNAP_EXIT_PX_PER_SEC: f64 = 200.0;

/// Whether an active fallback `WheelEase` axis moving at `velocity_pt_per_sec` (points per
/// animation second), animation `time_scale`, and display scale `s` should snap to whole
/// physical pixels on this frame, using per-axis hysteresis keyed on whether this axis was already
/// fast-snapped on the previous frame (`was_snapped`).
///
/// Honors an explicit `RUNE_SCROLL_PIXEL_SNAP=0` (`Some(false)`) override so A/B testing can
/// force continuous sub-pixel wheel glides at any speed.
#[inline]
#[doc(hidden)] pub fn should_snap_fast_wheel_axis(
    velocity_pt_per_sec: f64,
    time_scale: f32,
    s: f32,
    env_override: Option<bool>,
    was_snapped: bool,
) -> bool {
    if env_override == Some(false)
        || !s.is_finite()
        || s <= 0.0
        || !time_scale.is_finite()
        || time_scale <= 0.0
    {
        return false;
    }
    let speed_px = velocity_pt_per_sec.abs() * f64::from(time_scale) * f64::from(s);
    let threshold = if was_snapped {
        FAST_WHEEL_SNAP_EXIT_PX_PER_SEC
    } else {
        FAST_WHEEL_SNAP_ENTER_PX_PER_SEC
    };
    speed_px.is_finite() && speed_px >= threshold
}

#[inline]
#[doc(hidden)] pub fn should_snap_scroll_to_pixels(s: f32, outline_gliding: bool) -> bool {
    scroll_pixel_snap_for(
        s,
        cfg!(target_os = "android"),
        outline_gliding,
        scroll_pixel_snap_env(),
    )
}

/// Instantaneous velocity `(vel_pt_per_sec, is_momentum)` for active vertical scroll drivers.
#[inline]
fn scroll_driver_velocity_y(mode: scroll_mode::ScrollMode) -> Option<(f64, bool)> {
    match mode {
        scroll_mode::ScrollMode::Wheel { curve, .. } => Some((curve.velocity(), false)),
        scroll_mode::ScrollMode::Glide { v, .. } => Some((f64::from(v), false)),
        scroll_mode::ScrollMode::Momentum { v, .. } => Some((f64::from(v), true)),
        scroll_mode::ScrollMode::Rest(_) | scroll_mode::ScrollMode::Pinned(_) => None,
    }
}

/// Instantaneous velocity `(vel_pt_per_sec, is_momentum)` for active horizontal scroll drivers.
#[inline]
fn scroll_driver_velocity_x(motion: XMotion) -> Option<(f64, bool)> {
    match motion {
        XMotion::Wheel(curve) => Some((curve.velocity(), false)),
        XMotion::Glide { v, .. } => Some((f64::from(v), false)),
        XMotion::Momentum(v) => Some((f64::from(v), true)),
        XMotion::Rest => None,
    }
}

impl PaintBuildScrollPoseRigidCoreExt for RuntimeCore {
    /// Whether growth stack `id` currently has active row growth, climbs, or slides.
    #[inline]
    fn growth_stack_moving(&self, id: rune_motion::NodeId) -> bool {
        self.motion.has_active_growth
            && self.motion.stacks.get(&id).is_some_and(|stack| {
                stack.moving || stack.growing || stack.slides.shifts().next().is_some()
            })
    }

    /// Whether growth stack `id` may step or mutate `RigidGlide` state this frame (moving growth
    /// or an active/settling/snapped `RigidTrack`).
    #[inline]
    fn growth_rigid_active(&self, id: rune_motion::NodeId) -> bool {
        self.paint.pixel_snap.or_init().has_active_or_snapped_rigid(id) || self.growth_stack_moving(id)
    }

    /// Computes vertical rigid-motion flags `(y_driven, reflow_only_y, hold_corr_y, target_y_end)`
    /// for scroll viewport `i`. `hold_corr_y` is true when scroll moves solely to track a
    /// growing/folding stack (pinned tail, `give_way` collapse, or `keep_on_screen` anchor, with
    /// no user scroll/glide/momentum/touch). When `target_y_end` is also true (unpinned active
    /// `give_way` converging to `st.laid()`, where `SnapPhase` holds constant), `RigidGlide`
    /// aligns `corr` to the resting target pixel grid during early motion; pinned viewports keep
    /// `from_corr` locked while `SnapPhase` absorbs the pinned reflow so `rc == from_corr` at rest.
    fn scroll_rigid_motion_y(&self, i: usize, st: &ScrollState, stuck_y: bool) -> (bool, bool, bool, bool) {
        let n = self.tree.node(i);
        let id = n.id;
        let hold_spine_moving = n.scroll.is_some()
            && self.scroll.requests.has_keeps()
            && self.scroll.requests.keeps().any(|k| {
                k.viewport == n.path.as_str()
                    && k.hold
                        .as_ref()
                        .is_some_and(|h| self.fold_hold_spine_moving(&h.path, n.path.as_str()))
            });
        let stack_moving = self.viewport_growth_moving(i) || hold_spine_moving;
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
        // A shrinking stack can catch the reader after a wheel gesture
        // drops the header hold. Once clamped, the collapsing edge sets
        // the pace. Counting that travel as wheel speed snaps the glyphs
        // on every tick, even below a row that cancels the whole scroll.
        let clamped = !scroll_driven && st.shrink_cut() && st.offset == st.max
            && st.laid().is_some_and(|end| end <= st.max);
        let follows_end = st.pinned() || hold_target_y || clamped;
        let growth_tracks_scroll = follows_end || holding_keep_y;
        let hold_corr_y = n.scroll.is_some()
            && !scroll_driven
            && (!user_hand_y || clamped)
            && stack_moving
            && growth_tracks_scroll;
        let y_driven = scroll_driven || stuck_y
            || (n.scroll.is_some() && follows_end && stack_moving);
        let target_y_end = hold_corr_y && follows_end;
        let reflow_only_y = !y_driven
            && !hand_y
            && !user_hand_y
            && !(stack_moving && growth_tracks_scroll);
        (y_driven, reflow_only_y, hold_corr_y, target_y_end)
    }

    /// Resting vertical scroll offset (points) a pinned `stick_bottom` viewport `i` settles to
    /// once all enclosing growth stacks finish animating.
    #[inline]
    fn viewport_pinned_aim_y(
        &self,
        i: usize,
        st: &ScrollState,
    ) -> Option<f64> {
        if !st.pinned() || !self.tree.node(i).scroll.is_some_and(|sp| sp.stick_bottom) {
            return None;
        }
        let raw_overflow = st
            .prev_layout_overflow
            .unwrap_or_else(|| self.scroll_layout_overflow(i));
        let rest_rect = |id| self.scene_rest(id).or_else(|| self.scene_presented(id).map(|p| p.rect));
        let rest_lag = self
            .scroll_content(i)
            .and_then(|c| {
                let c_top = rest_rect(self.tree.node(c).id)?.edges()[1];
                let vp_bot = rest_rect(self.tree.node(i).id)?.edges()[3];
                Some(f64::from(
                    (c_top - self.node_target(c)[1]) - (vp_bot - self.node_target(i)[3]),
                ))
            })
            .filter(|l| l.is_finite())
            .unwrap_or(0.0);
        let aim = (raw_overflow + rest_lag).max(0.0);
        aim.is_finite().then_some(aim)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn debug_scroll_rigid_motion_y(
        &self,
        i: usize,
        st: &ScrollState,
    ) -> (bool, bool, bool, bool) {
        self.scroll_rigid_motion_y(i, st, false)
    }

    /// Whether any enclosing vertical scroll viewport above node `i` snapped Y to `Rest` on this
    /// paint frame (e.g. a `wheel_glide(false)` discrete notch or `scroll_to_instant` jump).
    #[inline]
    fn enclosing_scroll_snapped_y(&self, i: usize) -> bool {
        if !self.paint.pixel_snap.or_init().any_snapped_y_this_frame() {
            return false;
        }
        let mut cur = self.tree.node(i).parent();
        while let Some(p) = cur {
            let pn = self.tree.node(p);
            if pn.scroll.is_some() && self.paint.pixel_snap.or_init().snapped_y_this_frame(pn.id) {
                return true;
            }
            cur = pn.parent();
        }
        false
    }

    /// Updates inherited continuous rigid-translation glide state (`next_cold.rigid_corr` /
    /// `next_cold.rigid_gliding`) for scroll viewports and growth stacks so all descendants
    /// share one uniform sub-pixel shift while moving and ease smoothly onto `round(rigid)` at rest.
    fn step_node_rigid_glide(
        &mut self,
        i: usize,
        pcold: &InhCold,
        next_cold: &mut InhCold,
        next_rigid: [f32; 2],
        (drawn_y, stuck_y): (Option<f64>, bool),
        s: f32,
    ) {
        let n = self.tree.node(i);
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
            self.paint.pixel_snap.or_insert().rest_rigid(id, raw);
            next_cold.rigid_corr = [0.0; 2];
            next_cold.rigid_gliding = [false; 2];
            return;
        }
        let mut scroll_snapped_y = false;
        if is_scroll
            && let Some(st) = self.scroll.scrolls.get(&id)
        {
            if should_snap_scroll_to_pixels(s, self.text.draws_outline_glides()) {
                // High-DPI mobile scroll, low-fill-rate adapters (`outline_gliding == false`),
                // atlas-only smoothing modes (`draws_outlines() == false`, e.g. macOS default
                // `FontSmoothing::On`), or explicit `RUNE_SCROLL_PIXEL_SNAP=1`: snap rigid
                // scroll translations to whole physical pixels (`round(raw)`) so every drag,
                // wheel, and fling frame produces an exact integer `(dx, dy)` for `ScrollBlit`
                // and stable `inh_base` for `PaintKeep`.
                self.paint.pixel_snap.or_insert().rest_rigid(id, raw);
                scroll_snapped_y = self.paint.pixel_snap.or_init().snapped_y_this_frame(id);
                for a in 0..2 {
                    if !pcold.rigid_gliding[a] {
                        next_cold.rigid_corr[a] = 0.0;
                        next_cold.rigid_gliding[a] = false;
                    }
                }
            } else {
                let (mut y_driven, mut reflow_only_y, mut hold_corr_y, target_y_end) =
                    self.scroll_rigid_motion_y(i, st, stuck_y);
                let mut nested_target = None;
                let mut independent = false;
                if reflow_only_y && pcold.rigid_gliding[1] {
                    // Accumulate only the row movement below the track we borrow.
                    // A growth stack can own that track without an outer scroll.
                    let mut dy = 0.0;
                    let mut child = i;
                    let owners = std::iter::from_fn(|| {
                        let node = self.tree.node(child);
                        if node.above.is_some() { return None; }
                        let parent = node.parent()?;
                        dy += if self.paint.row_dy_exact.is_empty() {
                            f64::from(self.paint.row_dy_at(child))
                        } else { self.paint.row_dy_exact_at(child) };
                        child = parent;
                        Some(self.tree.node(parent).id)
                    });
                    let local_phase = drawn_y.is_some_and(|d| (d * f64::from(s)).fract() != 0.0)
                        || next_cold.snap_phase != pcold.snap_phase;
                    if let Some((moving, held, remaining)) = self.paint.pixel_snap.or_init().nested_motion_y(id, owners, raw[1], local_phase) {
                        // The child may still need to settle when the owner lands exactly,
                        // or already be at rest while the owner is settling.
                        y_driven = moving;
                        hold_corr_y = held;
                        // The owner's remaining travel is in device pixels. Remove
                        // transient row offsets before rounding the child's rest.
                        if held {
                            let travel = f64::from(remaining.unwrap_or(0.0)) / f64::from(s);
                            nested_target = Some(quantize_rigid_y(
                                next_rigid[1], next_cold.scroll_rigid_err + travel - dy,
                                next_cold.snap_phase, next_cold.snap_phase_err, s,
                            ));
                        }
                        independent = true;
                        reflow_only_y = !moving;
                        next_cold.rigid_gliding[1] = false;
                        next_cold.rigid_corr[1] = 0.0;
                    } else {
                        self.paint.pixel_snap.or_insert().inherit_rigid_y(id);
                    }
                } else if reflow_only_y && self.enclosing_scroll_snapped_y(i) {
                    self.paint.pixel_snap.or_insert().snap_rigid_y(id);
                }
                let direct_y = n.scroll.is_some() && st.user_hand_moving();
                let rest_held_target_y = !y_driven
                    && !direct_y
                    && !hold_corr_y
                    && self.paint.pixel_snap.or_init().has_held_target_rigid_y(id);
                let target_raw_y = if target_y_end
                    && let Some(drawn_now) = drawn_y
                {
                    let target_offset = self
                        .viewport_fold_hold_target_y(i, st)
                        .or_else(|| self.viewport_pinned_aim_y(i, st))
                        .unwrap_or_else(|| st.laid().unwrap_or(st.max));
                    let target_drawn = crate::runtime::scroll::drawn::grid_f64(target_offset, s);
                    let target_rigid_y64 = f64::from(next_rigid[1])
                        + next_cold.scroll_rigid_err
                        + (drawn_now - target_drawn);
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
                    nested_target
                };
                if rest_held_target_y {
                    self.paint.pixel_snap.or_insert().rest_rigid_y(id, raw);
                }
                let env_override = scroll_pixel_snap_env();
                let fast_axis_query = |vel_mode: Option<(f64, bool)>| -> Option<(bool, bool, bool)> {
                    let (vel, is_momentum) = vel_mode?;
                    Some((
                        should_snap_fast_wheel_axis(vel, self.time_scale, s, env_override, false),
                        should_snap_fast_wheel_axis(vel, self.time_scale, s, env_override, true),
                        is_momentum,
                    ))
                };
                let direct_thresholds = (env_override != Some(false) && s.is_finite() && s > 0.0)
                    .then_some((
                        FAST_WHEEL_SNAP_ENTER_PX_PER_SEC,
                        FAST_WHEEL_SNAP_EXIT_PX_PER_SEC,
                        self.time_scale,
                    ));
                let touch_scroll = self.pointer.touch_scroll();
                let touch_x = touch_scroll.is_some_and(|ts| ts.id() == id && ts.horizontal());
                let touch_blocks_x = touch_scroll.is_some_and(|ts| {
                    ts.id() == id
                        && ts.horizontal()
                        && !matches!(
                            ts,
                            crate::runtime::scroll::touch::TouchScroll::Coasting { touch_origin: false, .. }
                                if (0.0..=st.x.max).contains(&st.x.offset)
                        )
                });
                let touch_blocks_y = touch_scroll.is_some_and(|ts| {
                    ts.id() == id
                        && !ts.horizontal()
                        && !matches!(
                            ts,
                            crate::runtime::scroll::touch::TouchScroll::Coasting { touch_origin: false, .. }
                                if (0.0..=st.max).contains(&st.offset)
                        )
                });
                let x_driven =
                    n.scroll_axes.x() && (!matches!(st.x.motion, XMotion::Rest) || touch_x);
                let x_can_fast = n.scroll_axes.x() && !touch_blocks_x && !pcold.rigid_gliding[0];
                let y_can_fast = n.scroll.is_some()
                    && !hold_corr_y
                    && !touch_blocks_y
                    && st.slack.height() == 0.0
                    && !pcold.rigid_gliding[1];
                let fast_x_driver = x_can_fast
                    .then(|| fast_axis_query(scroll_driver_velocity_x(st.x.motion)))
                    .flatten();
                let fast_y_driver = y_can_fast
                    .then(|| fast_axis_query(scroll_driver_velocity_y(st.mode)))
                    .flatten();
                let fast_x_direct = (x_can_fast
                    && matches!(st.x.motion, XMotion::Rest)
                    && fast_x_driver.is_none())
                    .then_some(direct_thresholds.map(|(e, x, ts)| (e, x, ts, true)))
                    .flatten();
                let fast_y_direct = (y_can_fast
                    && matches!(st.mode, scroll_mode::ScrollMode::Rest(_))
                    && fast_y_driver.is_none())
                    .then_some(direct_thresholds.map(|(e, x, ts)| (e, x, ts, !reflow_only_y)))
                    .flatten();
                let fingers_held = self.scroll.wheel_active_phased(self.now_clock());
                let [fast_scroll_x, fast_scroll_y] = self.paint.pixel_snap.or_insert().prepare_rigid_fast_snap(
                    id,
                    raw,
                    [fast_x_driver, fast_y_driver],
                    [fast_x_direct, fast_y_direct],
                );
                let (corr, gliding) = self.paint.pixel_snap.or_insert().rigid_glide_scroll(
                    id,
                    raw,
                    [x_driven && !fast_scroll_x, y_driven && !fast_scroll_y && !rest_held_target_y],
                    [false, direct_y && !fast_scroll_y && !rest_held_target_y],
                    [false, reflow_only_y || rest_held_target_y],
                    [false, hold_corr_y && !rest_held_target_y],
                    [None, target_raw_y],
                    !fingers_held,
                );
                self.paint.pixel_snap.or_insert().set_independent_y(id, independent);
                scroll_snapped_y = self.paint.pixel_snap.or_init().snapped_y_this_frame(id);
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
                self.paint.pixel_snap.or_insert().rest_rigid(id, raw);
            } else if should_snap_scroll_to_pixels(s, self.text.draws_outline_glides()) {
                // Match `is_scroll`: atlas-only smoothing modes (e.g. macOS default
                // `FontSmoothing::On`) snap rigid growth translations to whole physical pixels so
                // streaming growth keeps `PaintKeep` and glyph `subpy` stable without per-frame
                // subpixel glyph allocations.
                self.paint.pixel_snap.or_insert().rest_rigid(id, raw);
                if !pcold.rigid_gliding[1] {
                    next_cold.rigid_corr[1] = 0.0;
                    next_cold.rigid_gliding[1] = false;
                }
            } else {
                let stack_moving = self.growth_stack_moving(id);
                if scroll_snapped_y || self.enclosing_scroll_snapped_y(i) {
                    // An enclosing scroll viewport snapped Y to `Rest` on this frame (e.g. a
                    // `wheel_glide(false)` discrete notch or `scroll_to_instant` jump): snap any
                    // stale track on this growth stack so idle stacks land cleanly and active
                    // stacks rebase onto the new resting pixel phase.
                    self.paint.pixel_snap.or_insert().snap_rigid_y(id);
                }
                let (corr, gliding) = self.paint.pixel_snap.or_insert().rigid_glide_with(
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

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildScrollPoseRigidCoreExt {
    fn growth_stack_moving(&self, id: rune_motion::NodeId) -> bool;
    fn growth_rigid_active(&self, id: rune_motion::NodeId) -> bool;
    fn scroll_rigid_motion_y(&self, i: usize, st: &ScrollState, stuck_y: bool) -> (bool, bool, bool, bool);
    fn viewport_pinned_aim_y(&self, i: usize, st: &ScrollState) -> Option<f64>;
    #[cfg(any(test, feature = "test-helpers"))]
    fn debug_scroll_rigid_motion_y(&self, i: usize, st: &ScrollState) -> (bool, bool, bool, bool);
    fn enclosing_scroll_snapped_y(&self, i: usize) -> bool;
    fn step_node_rigid_glide(&mut self, i: usize, pcold: &InhCold, next_cold: &mut InhCold, next_rigid: [f32; 2], arg0: (Option<f64>, bool), s: f32);
}

impl PaintBuildScrollPoseRigid2CoreExt for RuntimeCore {
    /// Whether the active rigid-scroll snap policy for a cached `ScrollSlot` (`cycle/scroll.rs`)
    /// would change `rigid_gliding` on either axis for the stepped `(next_x_motion, next_mode)`
    /// compared to the slot's recorded `slot_gliding`.
    ///
    /// Keeps `loop_step` bit-for-bit aligned with `build()` across both `slow -> fast` (entering
    /// whole-pixel snap) and `fast -> slow` (exiting back to sub-pixel glide) `WheelEase`
    /// transitions, as well as runtime changes to `outline_gliding`, `reduced_motion`, `settled`,
    /// `renderer_kind`, or `time_scale`.
    #[inline]
    fn scroll_slot_snap_mode_changed(
        &self,
        node_id: rune_motion::NodeId,
        (axes_x, axes_y): (bool, bool),
        next_x_motion: XMotion,
        next_mode: scroll_mode::ScrollMode,
        slot_gliding: [bool; 2],
        s: f32,
    ) -> bool {
        let always_snap = self.host.renderer_kind.is_cpu()
            || self.reduced_motion
            || self.settled
            || should_snap_scroll_to_pixels(s, self.text.draws_outline_glides());
        if always_snap {
            return slot_gliding != [false; 2];
        }
        let env_override = scroll_pixel_snap_env();
        if axes_x && let Some((vel, is_momentum)) = scroll_driver_velocity_x(next_x_motion) {
            let enter = should_snap_fast_wheel_axis(vel, self.time_scale, s, env_override, false);
            let stay = should_snap_fast_wheel_axis(vel, self.time_scale, s, env_override, true);
            let (fast_x, changed) =
                self.paint.pixel_snap.or_init().eval_rigid_fast_snap(node_id, 0, enter, stay, is_momentum);
            if fast_x == slot_gliding[0] || changed {
                return true;
            }
        }
        if axes_y && let Some((vel, is_momentum)) = scroll_driver_velocity_y(next_mode) {
            let enter = should_snap_fast_wheel_axis(vel, self.time_scale, s, env_override, false);
            let stay = should_snap_fast_wheel_axis(vel, self.time_scale, s, env_override, true);
            let (fast_y, changed) =
                self.paint.pixel_snap.or_init().eval_rigid_fast_snap(node_id, 1, enter, stay, is_momentum);
            if fast_y == slot_gliding[1] || changed {
                return true;
            }
        }
        false
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildScrollPoseRigid2CoreExt {
    fn scroll_slot_snap_mode_changed(&self, node_id: rune_motion::NodeId, arg0: (bool, bool), next_x_motion: XMotion, next_mode: scroll_mode::ScrollMode, slot_gliding: [bool; 2], s: f32) -> bool;
}
