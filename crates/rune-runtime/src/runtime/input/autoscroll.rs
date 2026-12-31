//! Middle-click autoscroll, as Chromium has it on Windows and Linux (Blink's
//! `AutoscrollController`). A middle press that no element takes (`El::on_middle_press`, a
//! link's `on_link`, `El::pointer_buttons`), over a viewport that can scroll, scrolls toward the
//! pointer: on each axis, the innermost viewport under the press that scrolls on it, at a speed
//! that grows with the pointer's distance from where the press landed: none within [`RADIUS`],
//! then `RATE · d^EXPONENT` points a second (measured on Desktop at a 1x raster: 29 at 20 px, 616
//! at 80, 4,632 at 200, 11,290 at 300). Released after the pointer has left the radius, it stops;
//! released before, it keeps scrolling until the next press of any button or any key, which it
//! takes (only passive `El::on_any_press` observers still hear a press that starts a new gesture).
//! Wheel scrolls go on as usual meanwhile, and a pointer that leaves
//! the window keeps the speed its last position gave, as Chromium's does. The pointer shows
//! Chromium's pan cursors. A step asks for the next frame only while it moves something, so a
//! pointer resting inside the radius, or a viewport at its end, wakes nothing until the pointer
//! moves or a layout or scroll gives the viewport room to scroll that way again.
use crate::machine::{Attempt, Effects, Seq};
use crate::PointerButton;

use super::*;
use crate::runtime::scroll::snap as scroll_snap;

/// Default compile-time autoscroll enablement: Chromium on Windows and Linux autoscrolls on a
/// middle click, while macOS, iOS, and Android do not. Web (`wasm32`) builds start disabled at
/// compile time and enable this at runtime from the host browser's OS via
/// [`RuntimeCore::set_autoscroll_enabled`].
#[doc(hidden)] pub const ENABLED: bool = cfg!(any(target_os = "windows", target_os = "linux"));
/// Points from where the press landed, per axis, that don't scroll (Blink's
/// `kNoMiddleClickAutoscrollRadius`).
const RADIUS: f32 = 15.0;
/// Speed is `RATE · d^EXPONENT` points a second for a pointer `d` points away on an axis.
const RATE: f32 = 0.04;
const EXPONENT: f32 = 2.2;
/// Upper bound on autoscroll speed (points a second) so extreme distances stay finite.
#[doc(hidden)] pub const MAX_SPEED: f32 = 100_000.0;
/// The longest a step covers, so a late frame doesn't jump.
const MAX_STEP: f64 = 0.05;

#[derive(Debug)]
#[doc(hidden)] pub struct Autoscroll {
    enabled: bool,
    #[doc(hidden)] pub seq: Seq,
    #[doc(hidden)] pub state: State,
}

impl Default for Autoscroll {
    fn default() -> Self {
        Self { enabled: ENABLED, seq: Seq::default(), state: State::Idle }
    }
}

/// The viewports it scrolls: the innermost under the press on each axis (horizontal, vertical).
type Viewports = (Option<NodeId>, Option<NodeId>);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum State {
    #[default]
    Idle,
    /// Scrolling `views` toward the pointer, last seen `at`, from `origin` (window points).
    /// `held`: the middle button that started it is still down. `away`: the pointer has left the
    /// radius since, so that button's release stops it. `last`: when it last stepped.
    /// `attempt`: the step asked for, while one is.
    Active { views: Viewports, origin: (f32, f32), at: (f32, f32), held: bool, away: bool, last: f64, attempt: Option<Attempt> },
    /// A press of this button ended it: its release goes nowhere either.
    Swallowing(PointerButton),
}

#[doc(hidden)] pub enum Event {
    Down { views: Viewports, origin: (f32, f32), now: f64 },
    Moved { at: (f32, f32), now: f64 },
    /// A frame for the step asked for as `attempt`.
    Due { attempt: Attempt, now: f64 },
    /// The step scrolled nothing: the viewports are at their ends that way.
    Stuck,
    /// A layout or scroll gave a stuck viewport room to scroll toward the pointer again.
    Room { now: f64 },
    Press(PointerButton),
    Release(PointerButton),
    Key,
    Cancel,
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    Scroll { views: Viewports, by: (f64, f64) },
    WakeAt(f64),
}

/// Points a second on one axis for a pointer `d` points from the origin.
#[doc(hidden)] pub fn speed(d: f32) -> f32 {
    if !d.is_finite() || d.abs() <= RADIUS { return 0.0; }
    (RATE * d.abs().powf(EXPONENT)).min(MAX_SPEED) * d.signum()
}

fn velocity(views: Viewports, origin: (f32, f32), at: (f32, f32)) -> (f32, f32) {
    let v = |on: Option<NodeId>, d: f32| if on.is_some() { speed(d) } else { 0.0 };
    (v(views.0, at.0 - origin.0), v(views.1, at.1 - origin.1))
}

/// Steps it; true when it took the input.
#[doc(hidden)] pub fn step(seq: &mut Seq, state: &mut State, event: Event) -> (bool, Effects<Effect>) {
    match (event, *state) {
        (Event::Down { views, origin, now }, State::Idle) => {
            *state = State::Active { views, origin, at: origin, held: true, away: false, last: now, attempt: None };
            (true, Effects::none())
        }
        (Event::Moved { at, now }, State::Active { views, origin, held, away, last, attempt, .. }) => {
            let moving = velocity(views, origin, at) != (0.0, 0.0);
            // A pointer back inside the radius stops asking for frames; one that leaves it asks again.
            let (attempt, last, effects) = match (moving, attempt) {
                (false, _) => (None, last, Effects::none()),
                (true, Some(a)) => (Some(a), last, Effects::none()),
                (true, None) => (Some(seq.next()), now, Effects::one(Effect::WakeAt(now))),
            };
            *state = State::Active { views, origin, at, held, away: away || moving, last, attempt };
            (false, effects)
        }
        (Event::Due { attempt, now }, State::Active { views, origin, at, held, away, last, attempt: Some(armed) }) if armed == attempt => {
            let (vx, vy) = velocity(views, origin, at);
            let raw_dt = now - last;
            let dt = if raw_dt.is_finite() { raw_dt.clamp(0.0, MAX_STEP) } else { 0.0 };
            *state = State::Active { views, origin, at, held, away, last: now, attempt: Some(seq.next()) };
            let mut effects = Effects::one(Effect::Scroll { views, by: (f64::from(vx) * dt, f64::from(vy) * dt) });
            effects.push(Effect::WakeAt(now));
            (false, effects)
        }
        (Event::Stuck, State::Active { views, origin, at, held, away, last, .. }) => {
            *state = State::Active { views, origin, at, held, away, last, attempt: None };
            (false, Effects::none())
        }
        (Event::Room { now }, State::Active { views, origin, at, held, away, attempt: None, .. })
            if velocity(views, origin, at) != (0.0, 0.0) =>
        {
            *state = State::Active { views, origin, at, held, away, last: now, attempt: Some(seq.next()) };
            (false, Effects::one(Effect::WakeAt(now)))
        }
        (Event::Release(PointerButton::Middle), State::Active { views, origin, at, held: true, away, last, attempt }) => {
            *state = if away { State::Idle } else { State::Active { views, origin, at, held: false, away, last, attempt } };
            (true, Effects::none())
        }
        (Event::Press(button), State::Active { .. }) => {
            *state = State::Swallowing(button);
            (true, Effects::none())
        }
        (Event::Release(button), State::Swallowing(held)) if button == held => {
            *state = State::Idle;
            (true, Effects::none())
        }
        (Event::Key, State::Active { .. }) => {
            *state = State::Idle;
            (true, Effects::none())
        }
        (Event::Cancel, _) => {
            *state = State::Idle;
            (false, Effects::none())
        }
        _ => (false, Effects::none()),
    }
}

impl capture::PointerState {
    fn autoscroll_step(&mut self, event: Event) -> (bool, Effects<Effect>) {
        let a = &mut self.autoscroll;
        step(&mut a.seq, &mut a.state, event)
    }

    /// Starts autoscrolling `views` from `origin`.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_start(&mut self, views: Viewports, origin: (f32, f32), now: f64) -> bool {
        self.autoscroll_step(Event::Down { views, origin, now }).0
    }

    /// A press of `button` while it runs: it ends, and the press goes nowhere. True when it took
    /// the press.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_press(&mut self, button: PointerButton) -> bool {
        self.autoscroll_step(Event::Press(button)).0
    }

    /// A release of `button`: the middle button that started it (which stops it once the pointer
    /// has left the radius), or the press that ended it. True when it took the release.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_release(&mut self, button: PointerButton) -> bool {
        self.autoscroll_step(Event::Release(button)).0
    }

    /// A key went down while it runs: it ends, and the key goes nowhere. True when it took it.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_key(&mut self) -> bool {
        self.autoscroll_step(Event::Key).0
    }

    /// Updates pointer position while autoscrolling; returns a wake deadline when armed.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_moved(&mut self, at: (f32, f32), now: f64) -> Option<f64> {
        if !matches!(self.autoscroll.state, State::Active { .. }) { return None; }
        let (_, effects) = self.autoscroll_step(Event::Moved { at, now });
        effects.into_iter().find_map(|e| match e {
            Effect::WakeAt(due) => Some(due),
            Effect::Scroll { .. } => None,
        })
    }

    /// The window lost its focus or the pointer's capture.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_cancel(&mut self) {
        let _ = self.autoscroll_step(Event::Cancel);
    }

    /// Whether middle-click autoscroll is currently active (held or latched).
    #[inline]
    #[doc(hidden)] pub fn autoscroll_active(&self) -> bool {
        matches!(self.autoscroll.state, State::Active { .. })
    }

    /// Whether middle-click autoscroll is still being initiated by a held middle button.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn autoscroll_held(&self) -> bool {
        matches!(self.autoscroll.state, State::Active { held: true, .. })
    }

    /// Whether an active autoscroll has an armed step waiting for the next frame.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_armed(&self) -> bool {
        matches!(self.autoscroll.state, State::Active { attempt: Some(_), .. })
    }

    /// Whether an active autoscroll currently owns viewport `id` on axis `h` (`true` = X).
    #[inline]
    #[doc(hidden)] pub fn autoscroll_holds(&self, id: NodeId, h: bool) -> bool {
        match self.autoscroll.state {
            State::Active { views, .. } => (if h { views.0 } else { views.1 }) == Some(id),
            State::Idle | State::Swallowing(_) => false,
        }
    }

    /// The pan cursor while it runs: which way it scrolls, or the axes it can.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_cursor(&self) -> Option<crate::el::Cursor> {
        let State::Active { views, origin, at, .. } = self.autoscroll.state else { return None };
        let v = velocity(views, origin, self.pos.unwrap_or(at));
        Some(crate::el::Cursor::Image(crate::cursor::pan((views.0.is_some(), views.1.is_some()), v)))
    }

    fn autoscroll_due(&mut self, has_viewport: bool, now: f64) -> Effects<Effect> {
        let State::Active { attempt: Some(attempt), .. } = self.autoscroll.state else { return Effects::none() };
        // The viewports went: nothing to scroll.
        if !has_viewport {
            self.autoscroll_cancel();
            return Effects::none();
        }
        self.autoscroll_step(Event::Due { attempt, now }).1
    }

    fn autoscroll_stuck(&mut self) {
        let _ = self.autoscroll_step(Event::Stuck);
    }

    /// Re-arms a stuck autoscroll once a viewport has room to scroll toward the pointer again.
    #[inline]
    fn autoscroll_room(&mut self, now: f64) -> Option<f64> {
        if !matches!(self.autoscroll.state, State::Active { attempt: None, .. }) { return None; }
        let (_, effects) = self.autoscroll_step(Event::Room { now });
        effects.into_iter().find_map(|e| match e {
            Effect::WakeAt(due) => Some(due),
            Effect::Scroll { .. } => None,
        })
    }
}

impl RuntimeCore {
    /// Overrides whether middle-click autoscroll may start on this runtime (used on web to gate
    /// autoscroll on the host browser's OS). Disabling cancels any in-flight autoscroll.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_autoscroll_enabled(&mut self, enabled: bool) {
        self.pointer.autoscroll.enabled = enabled;
        if !enabled {
            self.pointer.autoscroll_cancel();
        }
    }

    /// Whether middle-click autoscroll is currently enabled for this runtime.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn autoscroll_enabled(&self) -> bool {
        self.pointer.autoscroll.enabled
    }

    /// Whether middle-click autoscroll is currently active (held or latched).
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn autoscroll_active(&self) -> bool {
        self.pointer.autoscroll_active()
    }

    /// Whether middle-click autoscroll is still held by the originating middle button.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn autoscroll_held(&self) -> bool {
        self.pointer.autoscroll_held()
    }

    /// Ends an active middle-click autoscroll on a press of `button` at `(x, y)` while still
    /// notifying passive `El::on_any_press` observers when the press starts a new gesture.
    /// Returns `true` when autoscroll consumed the press.
    #[inline]
    pub(crate) fn finish_autoscroll_press(
        &mut self,
        button: PointerButton,
        x: f32,
        y: f32,
        touch: bool,
        starts_gesture: bool,
    ) -> bool {
        if !self.pointer.autoscroll_press(button) {
            return false;
        }
        self.finish_autoscroll_press_cold(button, x, y, touch, starts_gesture);
        true
    }

    #[cold]
    #[inline(never)]
    fn finish_autoscroll_press_cold(
        &mut self,
        button: PointerButton,
        x: f32,
        y: f32,
        touch: bool,
        starts_gesture: bool,
    ) {
        let _ = self.disarm_space_for_pointer(None);
        if button == PointerButton::Primary && !touch {
            self.queue_press_finish_ime();
        }
        self.pointer.clear_press_clicks();
        self.pointer.pos = Some((x, y));
        if starts_gesture {
            let activation = (!touch).then(|| self.classify_mouse_press());
            self.queue_any_press(button, x, y, touch, activation);
        }
    }

    /// A middle press at (x, y) that no element took: autoscroll the viewports there, if one can
    /// scroll. True when it started.
    #[doc(hidden)] pub fn autoscroll_down(&mut self, x: f32, y: f32) -> bool {
        if !self.pointer.autoscroll.enabled || !x.is_finite() || !y.is_finite() { return false; }
        let start = crate::runtime::gesture_dispatch::WheelStart::At(self.raw_chain_start(x, y));
        let views = (self.scroll_at_axis_from(x, y, true, start), self.scroll_at_axis_from(x, y, false, start));
        if views == (None, None) { return false; }
        let now = self.now_clock();
        self.pointer.autoscroll_start(views, (x, y), now)
    }

    #[doc(hidden)] pub fn autoscroll_moved(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() || !matches!(self.pointer.autoscroll.state, State::Active { .. }) { return; }
        let now = self.now_clock();
        if let Some(due) = self.pointer.autoscroll_moved((x, y), now) {
            self.wake_at(due);
        }
    }

    fn autoscroll_has_viewport(&self, id: NodeId) -> bool {
        self.scroll.scrolls.contains_key(&id)
            && self.tree.slot_of_id(id).is_some_and(|i| self.tree.node(i).scroll.is_some() && !self.subtree_exiting(i))
    }

    /// Takes the step due by this frame.
    #[doc(hidden)] pub fn fire_autoscroll(&mut self) {
        let State::Active { views, attempt: Some(_), .. } = self.pointer.autoscroll.state else { return };
        let has_viewport = [views.0, views.1].into_iter().flatten().any(|id| self.autoscroll_has_viewport(id));
        let effects = self.pointer.autoscroll_due(has_viewport, self.clock);
        for effect in effects {
            match effect {
                // A step of no length (the first, in the frame of the move that armed it) moves
                // nothing and says nothing about the ends.
                Effect::Scroll { views, by } => {
                    if by != (0.0, 0.0) && !self.autoscroll_by(views, by) {
                        self.pointer.autoscroll_stuck();
                        return;
                    }
                }
                Effect::WakeAt(due) => self.wake_at(due),
            }
        }
    }

    /// After a frame's scroll and layout settle: an active autoscroll that stopped at a
    /// viewport's end resumes once content or scroll gives it room to scroll toward the pointer
    /// again (for instance, infinite scroll prepending older rows while waiting at the top).
    #[inline]
    #[doc(hidden)] pub fn laid_autoscroll(&mut self) {
        if !matches!(self.pointer.autoscroll.state, State::Active { attempt: None, .. }) {
            return;
        }
        self.laid_autoscroll_cold();
    }

    #[cold]
    #[inline(never)]
    fn laid_autoscroll_cold(&mut self) {
        let State::Active { views, origin, at, attempt: None, .. } = self.pointer.autoscroll.state else { return };
        if [views.0, views.1].into_iter().flatten().all(|id| !self.autoscroll_has_viewport(id)) {
            self.pointer.autoscroll_cancel();
            return;
        }
        let v = velocity(views, origin, at);
        if v == (0.0, 0.0) || !self.autoscroll_has_room(views, v) { return; }
        if let Some(due) = self.pointer.autoscroll_room(self.clock) {
            self.wake_at(due);
        }
    }

    /// Whether either autoscroll viewport has room to move in the direction of velocity `v`.
    #[doc(hidden)] pub fn autoscroll_has_room(&self, views: Viewports, v: (f32, f32)) -> bool {
        let x_room = views.0.is_some_and(|id| {
            v.0 != 0.0
                && self.scroll.scrolls.get(&id).is_some_and(|st| {
                    // Positive `v.0` points right: viewport moves right (content moves left).
                    let max = scroll_snap::clamp_max(st.x.max);
                    let offset = if st.x.offset.is_finite() { st.x.offset } else { 0.0 };
                    let dx = st.x.toward(-f64::from(v.0));
                    max > 0.0 && ((dx < 0.0 && offset > 0.0) || (dx > 0.0 && offset < max))
                })
        });
        let y_room = views.1.is_some_and(|id| {
            v.1 != 0.0
                && self.scroll.scrolls.get(&id).is_some_and(|st| {
                    let max = scroll_snap::clamp_max(st.max);
                    let offset = if st.offset.is_finite() { st.offset } else { 0.0 };
                    max > 0.0 && ((v.1 < 0.0 && offset > 0.0) || (v.1 > 0.0 && offset < max))
                })
        });
        x_room || y_room
    }

    /// The pan cursor while it runs: which way it scrolls, or the axes it can.
    #[inline]
    #[doc(hidden)] pub fn autoscroll_cursor(&self) -> Option<crate::el::Cursor> {
        self.pointer.autoscroll_cursor()
    }

    /// Scrolls `views` by `by` (horizontal, vertical) points toward the pointer (positive moves the
    /// viewport right and down, shifting content left and up). True when one moved.
    #[doc(hidden)] pub fn autoscroll_by(&mut self, views: Viewports, by: (f64, f64)) -> bool {
        let mut moved_x = false;
        if let Some(id) = views.0 {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                if !by.0.is_finite() {
                    if !st.x.offset.is_finite() { st.x.offset = 0.0; }
                } else {
                    let max = scroll_snap::clamp_max(st.x.max);
                    let before_raw = st.x.offset;
                    let before = scroll_snap::clean_intended(before_raw, max);
                    let next = before + st.x.toward(-by.0);
                    st.x.offset = if next.is_finite() { next.clamp(0.0, max) } else { before };
                    st.x.motion = XMotion::Rest;
                    st.moved();
                    if st.x.offset != before_raw {
                        st.note_source(crate::ScrollSource::Direct);
                        moved_x = true;
                    }
                }
            }
            if moved_x {
                self.scroll_cancels_press(id);
                self.note_continuous_scroll_snap(id, true);
            }
        }
        let mut moved_y = false;
        if let Some(id) = views.1 {
            let stick = self.tree.slot_of_id(id).and_then(|i| self.tree.node(i).scroll).is_some_and(|s| s.stick_bottom);
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                if !by.1.is_finite() {
                    if !st.offset.is_finite() { st.offset = 0.0; }
                } else {
                    let max = scroll_snap::clamp_max(st.max);
                    let before_raw = st.offset;
                    let before = scroll_snap::clean_intended(before_raw, max);
                    let next = before + by.1;
                    st.offset = if next.is_finite() { next.clamp(0.0, max) } else { before };
                    st.moved();
                    st.land(stick && by.1 >= 0.0);
                    if st.offset != before_raw {
                        st.note_source(crate::ScrollSource::Direct);
                        moved_y = true;
                    }
                }
            }
            if moved_y {
                self.scroll_cancels_press(id);
                self.cancel_glide_reveal_for(id);
                self.note_continuous_scroll_snap(id, false);
            }
        }
        moved_x || moved_y
    }
}
