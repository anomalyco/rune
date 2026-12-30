//! App-owned scroll offset, gesture, momentum spring, and typeahead state for
//! [`WheelPicker`](super::WheelPicker).

use rune::{GesturePhase, Haptic, Tx, WheelEvent};

use super::WheelOption;
use super::math::{
    apply_bounds, circular_delta, project_landing_offset, snap_nearest_index_inner,
    step_enabled_index, wrap_offset,
};

/// Target wake interval during momentum/spring settling (~60 Hz).
const FRAME_DT: f64 = 1.0 / 60.0;
/// Maximum integration step to keep spring math stable across long stalls.
const MAX_STEP_DT: f64 = 0.1;
/// Critically-damped snap spring duration in seconds.
const SNAP_SPRING_DURATION: f64 = 0.28;
/// Position settle epsilon in row units.
const SETTLE_POS_EPS: f64 = 0.002;
/// Velocity settle epsilon in rows/s.
const SETTLE_VEL_EPS: f64 = 0.02;
/// Seconds before typed prefix characters reset into a fresh typeahead query.
const TYPEAHEAD_TIMEOUT_SECS: f64 = 0.75;

/// Lifecycle phase of a [`WheelPickerState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WheelPhase {
    /// Resting at a fixed offset (or an explicit headless snapshot offset).
    #[default]
    Idle,
    /// Actively tracking a vertical pointer or touch drag.
    Dragging,
    /// Easing toward a snapped target row via [`WheelPickerState::poll`].
    Settling,
}

/// Outcome returned by [`WheelPickerState::apply_wheel`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WheelStepOutcome {
    /// Whether this wheel event was consumed (vertical axis or gesture completion).
    pub consumed: bool,
    /// New committed selection when changed immediately (notch step, or trackpad end in
    /// zero-`poll` mode).
    pub committed: Option<usize>,
    /// Live centered enabled index during precise trackpad scrolling.
    pub live: Option<usize>,
    /// Whether a row boundary was crossed (should trigger `Haptic::Selection` if enabled).
    pub haptic: bool,
    /// Whether `poll` needs a scheduled wake (`Tx::wake_at`).
    pub needs_wake: bool,
}

struct WheelStepCtx {
    item_height: f32,
    len: usize,
    looping: bool,
    animate_poll: bool,
    now: f64,
    current_selected: Option<usize>,
}

/// App-owned scroll offset, gesture, momentum spring, and typeahead state for a
/// [`WheelPicker`](super::WheelPicker).
#[derive(Clone, Debug, PartialEq)]
pub struct WheelPickerState {
    offset: f64,
    velocity: f64,
    target_offset: f64,
    selected: Option<usize>,
    phase: WheelPhase,
    len: usize,
    looping: bool,
    haptics: bool,
    last_tick_index: Option<usize>,
    drag_start_offset: f64,
    drag_start_selected: Option<usize>,
    drag_was_settling: bool,
    wheel_active: bool,
    wheel_start_selected: Option<usize>,
    typeahead: String,
    typeahead_at: f64,
    last_poll_at: Option<f64>,
    pending_settle: Option<usize>,
    initialized: bool,
}

impl Default for WheelPickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl WheelPickerState {
    /// Creates a new idle wheel state positioned at row `0`.
    pub fn new() -> Self {
        Self {
            offset: 0.0,
            velocity: 0.0,
            target_offset: 0.0,
            selected: None,
            phase: WheelPhase::Idle,
            len: 0,
            looping: false,
            haptics: true,
            last_tick_index: None,
            drag_start_offset: 0.0,
            drag_start_selected: None,
            drag_was_settling: false,
            wheel_active: false,
            wheel_start_selected: None,
            typeahead: String::new(),
            typeahead_at: f64::NEG_INFINITY,
            last_poll_at: None,
            pending_settle: None,
            initialized: false,
        }
    }

    /// Creates an idle wheel state pre-positioned on `index`.
    pub fn at(index: usize) -> Self {
        let mut s = Self::new();
        s.offset = index as f64;
        s.target_offset = index as f64;
        s.selected = Some(index);
        s.last_tick_index = Some(index);
        s.initialized = true;
        s
    }

    /// Current visual scroll offset in row units (`0.0` centers row `0`).
    pub fn offset(&self) -> f64 {
        self.offset
    }

    /// Current visual scroll offset in logical points for `item_height`.
    pub fn offset_px(&self, item_height: f32) -> f32 {
        (self.offset * f64::from(item_height)) as f32
    }

    /// Sets an exact scroll offset in row units (for headless mid-scroll snapshots or manual
    /// scrubbing). Stops any active drag or momentum spring.
    pub fn set_offset(&mut self, offset: f64) {
        let safe = if offset.is_finite() { offset } else { 0.0 };
        self.offset = safe;
        self.target_offset = safe;
        self.velocity = 0.0;
        self.phase = WheelPhase::Idle;
        self.pending_settle = None;
        self.last_poll_at = None;
        self.initialized = true;
    }

    /// Sets an exact scroll offset in logical points for `item_height`.
    pub fn set_offset_px(&mut self, offset_px: f32, item_height: f32) {
        if item_height.is_finite() && item_height > 0.0 && offset_px.is_finite() {
            self.set_offset(f64::from(offset_px) / f64::from(item_height));
        }
    }

    /// Currently active/selected row index known to this state.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    /// Pending destination index while [`WheelPhase::Settling`], or [`Self::selected_index`] when
    /// idle.
    pub fn target_index(&self) -> Option<usize> {
        self.pending_settle.or(self.selected)
    }

    /// Current gesture/animation lifecycle phase.
    pub fn phase(&self) -> WheelPhase {
        self.phase
    }

    /// Whether a drag gesture is currently active on this wheel.
    pub fn is_dragging(&self) -> bool {
        self.phase == WheelPhase::Dragging
    }

    /// Whether a momentum/snap spring glide is waiting on [`Self::poll`].
    pub fn is_settling(&self) -> bool {
        self.phase == WheelPhase::Settling
    }

    /// Current vertical velocity in rows per second.
    pub fn velocity(&self) -> f64 {
        self.velocity
    }

    /// Whether the state has been explicitly positioned (`at`, `set_offset`, `scroll_to_*`, or
    /// user interaction).
    pub(crate) fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub(crate) fn drag_start_selected(&self) -> Option<usize> {
        self.drag_start_selected
    }

    /// Updates cached list geometry and haptic preference used by [`Self::poll`].
    pub(crate) fn sync_context(&mut self, len: usize, looping: bool, haptics: bool) {
        self.len = len;
        self.looping = looping;
        self.haptics = haptics;
    }

    /// Immediately jumps to `index` with no animation.
    pub fn snap_to_index(&mut self, index: usize) {
        let pos = index as f64;
        self.offset = pos;
        self.target_offset = pos;
        self.velocity = 0.0;
        self.selected = Some(index);
        self.last_tick_index = Some(index);
        self.phase = WheelPhase::Idle;
        self.pending_settle = None;
        self.last_poll_at = None;
        self.initialized = true;
    }

    /// Scrolls programmatically to `index` (e.g. for "Today" or "Reset" actions).
    ///
    /// When `animated` is `false`, lands on `index` immediately. When `animated` is `true`, enters
    /// [`WheelPhase::Settling`] along the shortest arc (respecting `looping`) so [`Self::poll`]
    /// eases it smoothly into place.
    pub fn scroll_to_index(&mut self, index: usize, len: usize, looping: bool, animated: bool) {
        if len == 0 {
            return;
        }
        let target = if looping { index % len } else { index.min(len - 1) };
        self.len = len;
        self.looping = looping;
        self.initialized = true;
        if !animated {
            self.snap_to_index(target);
            return;
        }
        let delta = if looping {
            circular_delta(self.offset, target as f64, len)
        } else {
            target as f64 - self.offset
        };
        if delta.abs() < SETTLE_POS_EPS && self.velocity.abs() < SETTLE_VEL_EPS {
            self.snap_to_index(target);
            return;
        }
        self.target_offset = self.offset + delta;
        self.selected = Some(target);
        self.pending_settle = Some(target);
        self.phase = WheelPhase::Settling;
        self.last_poll_at = None;
    }

    /// Finds the first enabled option matching `value` and scrolls to it, returning its index.
    pub fn scroll_to_value<T: PartialEq>(
        &mut self,
        items: &[WheelOption<T>],
        value: &T,
        looping: bool,
        animated: bool,
    ) -> Option<usize> {
        let idx = items.iter().position(|opt| !opt.disabled && opt.value == *value)?;
        self.scroll_to_index(idx, items.len(), looping, animated);
        Some(idx)
    }

    /// Begins a vertical drag gesture anchored at `current_offset` and `current_selected`.
    pub fn begin_drag(&mut self, current_offset: f64, current_selected: Option<usize>) {
        let safe = if current_offset.is_finite() { current_offset } else { 0.0 };
        self.offset = safe;
        self.target_offset = safe;
        self.velocity = 0.0;
        self.drag_start_offset = safe;
        self.drag_start_selected = current_selected;
        self.drag_was_settling = self.phase == WheelPhase::Settling;
        self.last_tick_index = current_selected;
        self.pending_settle = None;
        self.last_poll_at = None;
        self.phase = WheelPhase::Dragging;
        self.initialized = true;
    }

    /// Updates the drag offset from cumulative vertical pointer travel `dy_px` (`+y` down pulls
    /// earlier rows downward into the center band).
    ///
    /// Returns `(nearest_enabled_index, crossed_row_boundary)`.
    #[inline]
    pub fn update_drag(
        &mut self,
        dy_px: f32,
        item_height: f32,
        len: usize,
        looping: bool,
        is_disabled: impl Fn(usize) -> bool,
    ) -> (Option<usize>, bool) {
        self.update_drag_inner(dy_px, item_height, len, looping, &is_disabled)
    }

    #[inline(never)]
    fn update_drag_inner(
        &mut self,
        dy_px: f32,
        item_height: f32,
        len: usize,
        looping: bool,
        is_disabled: &dyn Fn(usize) -> bool,
    ) -> (Option<usize>, bool) {
        self.len = len;
        self.looping = looping;
        if len == 0 || !item_height.is_finite() || item_height <= 0.0 {
            return (None, false);
        }
        let dy_rows = if dy_px.is_finite() { f64::from(dy_px) / f64::from(item_height) } else { 0.0 };
        let raw = self.drag_start_offset - dy_rows;
        self.offset = apply_bounds(raw, len, looping, true);
        self.target_offset = self.offset;
        self.phase = WheelPhase::Dragging;
        let nearest = snap_nearest_index_inner(self.offset, len, looping, is_disabled);
        let crossed = nearest.is_some() && nearest != self.last_tick_index;
        if let Some(idx) = nearest {
            self.last_tick_index = Some(idx);
            self.selected = Some(idx);
        }
        (nearest, crossed)
    }

    /// Cancels an active drag gesture, restoring the selection captured at press time and
    /// centering on a row (settling when the drag caught a glide, otherwise snapping).
    pub fn cancel_drag(&mut self) {
        self.cancel_drag_inner(self.drag_was_settling, f64::NAN, &|_| false);
    }

    pub(crate) fn cancel_drag_inner(&mut self, animate_poll: bool, now: f64, is_disabled: &dyn Fn(usize) -> bool) {
        self.offset = self.drag_start_offset;
        self.target_offset = self.drag_start_offset;
        self.selected = self.drag_start_selected;
        self.last_tick_index = self.drag_start_selected;
        self.velocity = 0.0;
        self.pending_settle = None;
        self.last_poll_at = None;
        self.phase = WheelPhase::Idle;
        self.drag_was_settling = false;
        let target = if self.len == 0 {
            self.drag_start_selected
        } else {
            self.drag_start_selected
                .filter(|&i| i < self.len && !is_disabled(i))
                .or_else(|| snap_nearest_index_inner(self.drag_start_offset, self.len, self.looping, is_disabled))
        };
        if let Some(idx) = target {
            if animate_poll && self.len > 0 {
                self.start_glide(idx, self.len, self.looping, now);
            } else {
                self.snap_to_index(idx);
            }
        }
    }

    /// Ends an active drag with pointer velocity `velocity_y_px` (points/s, `+y` down).
    ///
    /// When `animate_poll` is `true`, enters [`WheelPhase::Settling`] toward the projected landing
    /// row (leaving `offset` mid-scroll for [`Self::poll`] to integrate). When `animate_poll` is
    /// `false`, snaps `offset` straight to the projected landing row.
    ///
    /// Returns `(landing_index, crossed_row_for_haptic)`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn finish_drag(
        &mut self,
        velocity_y_px: f32,
        item_height: f32,
        len: usize,
        looping: bool,
        animate_poll: bool,
        now: f64,
        is_disabled: impl Fn(usize) -> bool,
    ) -> (Option<usize>, bool) {
        self.finish_drag_inner(
            velocity_y_px,
            item_height,
            len,
            looping,
            animate_poll,
            now,
            &is_disabled,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_drag_inner(
        &mut self,
        velocity_y_px: f32,
        item_height: f32,
        len: usize,
        looping: bool,
        animate_poll: bool,
        now: f64,
        is_disabled: &dyn Fn(usize) -> bool,
    ) -> (Option<usize>, bool) {
        self.len = len;
        self.looping = looping;
        if len == 0 || !item_height.is_finite() || item_height <= 0.0 {
            self.phase = WheelPhase::Idle;
            self.velocity = 0.0;
            return (None, false);
        }
        let vel_rows = if velocity_y_px.is_finite() {
            -f64::from(velocity_y_px) / f64::from(item_height)
        } else {
            0.0
        };
        let projected = project_landing_offset(self.offset, vel_rows);
        let landing = super::math::snap_nearest_index_inner(projected, len, looping, is_disabled);
        let Some(target) = landing else {
            self.cancel_drag_inner(animate_poll, now, is_disabled);
            return (None, false);
        };

        if animate_poll {
            let continuous_target = if looping {
                let d_proj = projected - self.offset;
                let base_wrap = wrap_offset(projected, len);
                let snap_err = circular_delta(base_wrap, target as f64, len);
                self.offset + d_proj + snap_err
            } else {
                target as f64
            };
            self.velocity = vel_rows;
            self.target_offset = continuous_target;
            self.pending_settle = Some(target);
            self.phase = WheelPhase::Settling;
            self.last_poll_at = now.is_finite().then_some(now);
            return (Some(target), false);
        }

        let crossed = self.last_tick_index != Some(target);
        self.snap_to_index(target);
        (Some(target), crossed)
    }

    /// Starts a critically-damped glide from the current offset to `target_index`, stamping `now`
    /// as the initial poll clock.
    pub fn start_glide(&mut self, target_index: usize, len: usize, looping: bool, now: f64) {
        self.scroll_to_index(target_index, len, looping, true);
        if self.phase == WheelPhase::Settling && now.is_finite() {
            self.last_poll_at = Some(now);
        }
    }

    /// Processes a mouse wheel or trackpad [`WheelEvent`].
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn apply_wheel(
        &mut self,
        ev: WheelEvent,
        item_height: f32,
        len: usize,
        looping: bool,
        animate_poll: bool,
        now: f64,
        current_selected: Option<usize>,
        is_disabled: impl Fn(usize) -> bool,
    ) -> WheelStepOutcome {
        let ctx = WheelStepCtx { item_height, len, looping, animate_poll, now, current_selected };
        self.apply_wheel_inner(ev, ctx, &is_disabled)
    }

    #[inline(never)]
    fn apply_wheel_inner(
        &mut self,
        ev: WheelEvent,
        ctx: WheelStepCtx,
        is_disabled: &dyn Fn(usize) -> bool,
    ) -> WheelStepOutcome {
        let WheelStepCtx { item_height, len, looping, animate_poll, now, current_selected } = ctx;
        self.len = len;
        self.looping = looping;
        if len == 0 || !item_height.is_finite() || item_height <= 0.0 {
            return WheelStepOutcome::default();
        }
        let is_end = ev.phase == GesturePhase::Ended;
        let vertical = ev.ticks.is_some()
            || ev.dy.abs() >= ev.dx.abs() && ev.dy.abs() > f32::EPSILON
            || (is_end && self.wheel_active);
        if !vertical {
            return WheelStepOutcome::default();
        }

        self.initialized = true;
        // Discrete notched mouse wheel (one row per notch).
        if !ev.precise || ev.notch || ev.ticks.is_some() {
            let raw_ticks = ev.ticks.unwrap_or_else(|| if ev.dy > 0.0 { 1.0 } else { -1.0 });
            if !raw_ticks.is_finite() || raw_ticks.abs() < f32::EPSILON {
                return WheelStepOutcome { consumed: true, ..WheelStepOutcome::default() };
            }
            let steps = raw_ticks.round() as i32;
            let steps = if steps == 0 {
                if raw_ticks > 0.0 { 1 } else { -1 }
            } else {
                steps
            };
            // Positive dy / ticks moves content down -> brings earlier row (lower index) into band.
            let next = step_enabled_index(current_selected, -steps, len, looping, is_disabled);
            self.wheel_active = false;
            if let Some(idx) = next {
                let changed = Some(idx) != current_selected;
                if animate_poll && changed {
                    self.start_glide(idx, len, looping, now);
                    return WheelStepOutcome {
                        consumed: true,
                        committed: Some(idx),
                        live: Some(idx),
                        haptic: true,
                        needs_wake: self.phase == WheelPhase::Settling,
                    };
                }
                self.snap_to_index(idx);
                return WheelStepOutcome {
                    consumed: true,
                    committed: changed.then_some(idx),
                    live: Some(idx),
                    haptic: changed,
                    needs_wake: false,
                };
            }
            return WheelStepOutcome { consumed: true, ..WheelStepOutcome::default() };
        }

        // Point-precise trackpad delta (including platform momentum events).
        if !self.wheel_active && (ev.phase == GesturePhase::Began || ev.dy.abs() > f32::EPSILON) {
            if let Some(sel) = current_selected
                && self.phase == WheelPhase::Idle
            {
                self.offset = sel as f64;
            }
            self.wheel_active = true;
            self.wheel_start_selected = current_selected;
            self.last_tick_index = current_selected;
        }
        if ev.dy.is_finite() && ev.dy.abs() > f32::EPSILON {
            let delta_rows = -f64::from(ev.dy) / f64::from(item_height);
            self.offset = apply_bounds(self.offset + delta_rows, len, looping, false);
            self.target_offset = self.offset;
        }
        let nearest = snap_nearest_index_inner(self.offset, len, looping, is_disabled);
        let crossed = nearest.is_some() && nearest != self.last_tick_index;
        if let Some(idx) = nearest {
            self.last_tick_index = Some(idx);
            self.selected = Some(idx);
        }

        if is_end {
            let start_sel = self.wheel_start_selected.take();
            self.wheel_active = false;
            if let Some(idx) = nearest {
                if animate_poll {
                    self.start_glide(idx, len, looping, now);
                    return WheelStepOutcome {
                        consumed: true,
                        committed: None,
                        live: Some(idx),
                        haptic: crossed,
                        needs_wake: self.phase == WheelPhase::Settling,
                    };
                }
                self.snap_to_index(idx);
                return WheelStepOutcome {
                    consumed: true,
                    committed: (Some(idx) != start_sel).then_some(idx),
                    live: Some(idx),
                    haptic: crossed,
                    needs_wake: false,
                };
            }
        }

        WheelStepOutcome {
            consumed: true,
            committed: None,
            live: nearest,
            haptic: crossed,
            needs_wake: false,
        }
    }

    /// Appends `fragment` to the typeahead buffer (resetting after 0.75 s) and returns the first
    /// enabled option whose label starts with the accumulated prefix (case-insensitive).
    pub fn apply_typeahead(
        &mut self,
        fragment: &str,
        now: f64,
        labels: &[String],
        disabled: &[bool],
    ) -> Option<usize> {
        self.apply_typeahead_with(
            fragment,
            now,
            labels.len(),
            &|idx| labels[idx].as_str(),
            &|idx| disabled.get(idx).copied().unwrap_or(false),
        )
    }

    pub(crate) fn apply_typeahead_options(
        &mut self,
        fragment: &str,
        now: f64,
        options: &dyn super::handlers::OptionSlice,
    ) -> Option<usize> {
        self.apply_typeahead_with(
            fragment,
            now,
            options.len(),
            &|idx| options.label(idx),
            &|idx| options.disabled(idx),
        )
    }

    #[inline(never)]
    fn apply_typeahead_with<'a>(
        &mut self,
        fragment: &str,
        now: f64,
        len: usize,
        label_at: &dyn Fn(usize) -> &'a str,
        disabled_at: &dyn Fn(usize) -> bool,
    ) -> Option<usize> {
        if len == 0 || !fragment.chars().any(|c| !c.is_control() && !c.is_whitespace()) {
            return None;
        }
        let clock = if now.is_finite() { now } else { 0.0 };
        if clock - self.typeahead_at > TYPEAHEAD_TIMEOUT_SECS {
            self.typeahead.clear();
        }
        let prev_len = self.typeahead.len();
        if fragment.is_ascii() {
            self.typeahead.reserve(fragment.len());
            for b in fragment.bytes() {
                if !b.is_ascii_control() && b != b' ' {
                    self.typeahead.push(b.to_ascii_lowercase() as char);
                }
            }
        } else if !fragment.contains('Σ') {
            self.typeahead.reserve(fragment.len());
            for c in fragment.chars() {
                if !c.is_control() && !c.is_whitespace() {
                    for lo in c.to_lowercase() {
                        self.typeahead.push(lo);
                    }
                }
            }
        } else {
            let trimmed: String = fragment.chars().filter(|c| !c.is_control() && !c.is_whitespace()).collect();
            self.typeahead.push_str(&trimmed.to_lowercase());
        }
        self.typeahead_at = clock;

        let start = self.selected.map_or(0, |s| if self.typeahead.len() == 1 { (s + 1) % len } else { s % len });
        let find_prefix = |needle: &str| -> Option<usize> {
            for step in 0..len {
                let idx = (start + step) % len;
                if disabled_at(idx) {
                    continue;
                }
                if starts_with_lowercase(label_at(idx), needle) {
                    return Some(idx);
                }
            }
            None
        };

        if let Some(found) = find_prefix(&self.typeahead) {
            return Some(found);
        }
        // If extending the buffer matched nothing, retry with just the newest fragment.
        if prev_len > 0 {
            self.typeahead.drain(..prev_len);
            return find_prefix(&self.typeahead);
        }
        None
    }

    /// Advances the settling spring to timestamp `now` (seconds) without requiring a [`Tx`].
    ///
    /// Returns `(still_moving, crossed_row_boundary, settled_index)`.
    pub fn step_motion(&mut self, now: f64) -> (bool, bool, Option<usize>) {
        if self.phase != WheelPhase::Settling {
            return (false, false, None);
        }
        let clock = if now.is_finite() { now } else { 0.0 };
        let dt = match self.last_poll_at {
            Some(prev) => (clock - prev).clamp(0.0, MAX_STEP_DT),
            None => FRAME_DT,
        };
        self.last_poll_at = Some(clock);

        let x0 = self.offset - self.target_offset;
        let v0 = self.velocity;
        let w = std::f64::consts::TAU / SNAP_SPRING_DURATION;
        let e = (-w * dt).exp();
        let d = e * (1.0 + w * dt) * x0 + e * dt * v0;
        let vel = -e * w * w * dt * x0 + e * (1.0 - w * dt) * v0;
        let next_offset = self.target_offset + d;

        let non_finite = !self.offset.is_finite()
            || !self.target_offset.is_finite()
            || !v0.is_finite()
            || !dt.is_finite()
            || !d.is_finite()
            || !vel.is_finite()
            || !next_offset.is_finite();
        if non_finite || (d.abs() < SETTLE_POS_EPS && vel.abs() < SETTLE_VEL_EPS) {
            let target = self.pending_settle.take().filter(|&i| i < self.len).or_else(|| {
                if self.len == 0 || !self.target_offset.is_finite() {
                    None
                } else if self.looping {
                    Some(wrap_offset(self.target_offset.round(), self.len) as usize % self.len)
                } else {
                    Some(self.target_offset.round().clamp(0.0, (self.len - 1) as f64) as usize)
                }
            });
            let crossed = target.is_some() && target != self.last_tick_index;
            if let Some(idx) = target {
                self.offset = idx as f64;
                self.target_offset = idx as f64;
                self.selected = Some(idx);
                self.last_tick_index = Some(idx);
            } else {
                let fallback = if !non_finite && self.target_offset.is_finite() { self.target_offset } else { 0.0 };
                self.offset = fallback;
                self.target_offset = fallback;
            }
            self.velocity = 0.0;
            self.phase = WheelPhase::Idle;
            self.last_poll_at = None;
            return (false, crossed, target);
        }

        self.offset = next_offset;
        self.velocity = vel;
        let live_row = if self.len == 0 {
            None
        } else if self.looping {
            Some((wrap_offset(self.offset.round(), self.len) as usize) % self.len)
        } else {
            Some(self.offset.round().clamp(0.0, (self.len - 1) as f64) as usize)
        };
        let crossed = live_row.is_some() && live_row != self.last_tick_index;
        if let Some(idx) = live_row {
            self.last_tick_index = Some(idx);
            self.selected = Some(idx);
        }
        (true, crossed, None)
    }

    /// Advances active momentum/snap settling on frame timestamp `now` (from `cx.time()` or
    /// `tx.clock()`), emitting [`Haptic::Selection`] on row crossings when enabled and scheduling
    /// [`Tx::wake_at`] until rest.
    ///
    /// Returns `Some(settled_index)` on the frame the wheel comes to rest.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> Option<usize> {
        let (moving, crossed, settled) = self.step_motion(now);
        if crossed && self.haptics {
            tx.haptic(Haptic::Selection);
        }
        if moving && now.is_finite() {
            tx.wake_at(now + FRAME_DT);
        }
        settled
    }

    /// Computes the next scheduled wake timestamp for a newly entered [`WheelPhase::Settling`].
    pub(crate) fn schedule_wake(now: f64, tx: &mut Tx) {
        if now.is_finite() {
            tx.wake_at(now + FRAME_DT);
        }
    }
}

#[inline]
fn starts_with_lowercase(label: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii()
        && let Some(prefix) = label.as_bytes().get(..needle.len())
        && prefix.is_ascii()
    {
        return prefix.eq_ignore_ascii_case(needle.as_bytes());
    }
    // Fold char by char instead of lowering a copy of every label; only `Σ` lowers by context
    // (a final `ς`), so a label holding it keeps the allocating `str::to_lowercase`.
    if label.contains('Σ') {
        return label.to_lowercase().starts_with(needle);
    }
    let mut folded = label.chars().flat_map(char::to_lowercase);
    needle.chars().all(|n| folded.next() == Some(n))
}
