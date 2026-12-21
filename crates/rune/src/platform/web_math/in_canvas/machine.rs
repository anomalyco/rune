//! Explicit state machine for interactive in-canvas window chrome: close-button press tracking,
//! title-bar dragging, and edge/corner resizing.

use crate::el::Cursor;
use crate::machine::Effects;
use crate::time::Instant;
use crate::window::{RestEffect, RestEvent};
use crate::ResizeEdge;

use super::host::InCanvasManager;
use super::slot::Slot;
use super::{HitRegion, apply_resize_edge, clamp_origin, point_in_rect};

/// Active chrome pointer interaction on an in-canvas window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum InteractionState {
    #[default]
    Idle,
    /// Primary pointer pressed on the close button; closes only if released inside it.
    PressingClose { slot: usize, inside: bool },
    /// Dragging a window by its title bar (or a `.window_drag()` region).
    Dragging { slot: usize, pointer_start: (f32, f32), frame_start: [f32; 4] },
    /// Resizing a window from one of its outer edges or corners.
    Resizing { slot: usize, edge: ResizeEdge, pointer_start: (f32, f32), frame_start: [f32; 4] },
}

impl InteractionState {
    #[inline]
    pub(crate) const fn is_active(self) -> bool {
        !matches!(self, Self::Idle)
    }

    #[inline]
    pub(crate) const fn slot(self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::PressingClose { slot, .. }
            | Self::Dragging { slot, .. }
            | Self::Resizing { slot, .. } => Some(slot),
        }
    }

    #[inline]
    pub(crate) const fn close_pressed_slot(self) -> Option<usize> {
        match self {
            Self::PressingClose { slot, inside: true } => Some(slot),
            _ => None,
        }
    }
}

/// Geometry constraints supplied when advancing an active drag, resize, or close press.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MoveConstraints {
    pub(crate) canvas: (f32, f32),
    pub(crate) min_content: (f32, f32),
    pub(crate) max_content: Option<(f32, f32)>,
    pub(crate) aspect: Option<(f32, f32)>,
    pub(crate) titled: bool,
    pub(crate) close_rect: Option<[f32; 4]>,
}

/// Events fed into [`step`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum InteractionEvent {
    PointerDown {
        slot: usize,
        hit: HitRegion,
        pos: (f32, f32),
        frame: [f32; 4],
    },
    PointerMove {
        pos: (f32, f32),
        constraints: MoveConstraints,
    },
    PointerUp {
        pos: (f32, f32),
        close_rect: Option<[f32; 4]>,
    },
    Cancel,
    WindowRemoved {
        slot: usize,
    },
}

/// Effects returned by [`step`] for [`super::host::InCanvasManager`] to execute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum InteractionEffect {
    Focus(usize),
    SetFrame { slot: usize, frame: [f32; 4] },
    RequestClose(usize),
    SetCursor(Cursor),
    Repaint,
}

/// Advances `state` for `event` without performing side effects directly.
pub(crate) fn step(
    state: &mut InteractionState,
    event: InteractionEvent,
) -> Effects<InteractionEffect> {
    let mut out = Effects::none();
    match (*state, event) {
        (InteractionState::Idle, InteractionEvent::PointerDown { slot, hit, pos, frame }) => {
            match hit {
                HitRegion::CloseButton => {
                    *state = InteractionState::PressingClose { slot, inside: true };
                    out.push(InteractionEffect::Focus(slot));
                    out.push(InteractionEffect::SetCursor(Cursor::Pointer));
                    out.push(InteractionEffect::Repaint);
                }
                HitRegion::TitleBar => {
                    *state = InteractionState::Dragging {
                        slot,
                        pointer_start: pos,
                        frame_start: frame,
                    };
                    out.push(InteractionEffect::Focus(slot));
                    out.push(InteractionEffect::SetCursor(Cursor::Grabbing));
                }
                HitRegion::Resize(edge) => {
                    *state = InteractionState::Resizing {
                        slot,
                        edge,
                        pointer_start: pos,
                        frame_start: frame,
                    };
                    out.push(InteractionEffect::Focus(slot));
                    out.push(InteractionEffect::SetCursor(edge.cursor()));
                }
                HitRegion::Content => {}
            }
        }
        (
            InteractionState::PressingClose { slot, inside },
            InteractionEvent::PointerMove { pos, constraints },
        ) => {
            let now_inside = constraints.close_rect.is_some_and(|r| point_in_rect(r, pos));
            if now_inside != inside {
                *state = InteractionState::PressingClose { slot, inside: now_inside };
                out.push(InteractionEffect::Repaint);
            }
            out.push(InteractionEffect::SetCursor(if now_inside {
                Cursor::Pointer
            } else {
                Cursor::Default
            }));
        }
        (
            InteractionState::Dragging { slot, pointer_start, frame_start },
            InteractionEvent::PointerMove { pos, constraints },
        ) => {
            let dx = if pos.0.is_finite() { pos.0 - pointer_start.0 } else { 0.0 };
            let dy = if pos.1.is_finite() { pos.1 - pointer_start.1 } else { 0.0 };
            let (nx, ny) = clamp_origin(
                (frame_start[0] + dx, frame_start[1] + dy),
                (frame_start[2], frame_start[3]),
                constraints.canvas,
                constraints.titled,
            );
            out.push(InteractionEffect::SetFrame {
                slot,
                frame: [nx, ny, frame_start[2], frame_start[3]],
            });
            out.push(InteractionEffect::SetCursor(Cursor::Grabbing));
        }
        (
            InteractionState::Resizing { slot, edge, pointer_start, frame_start },
            InteractionEvent::PointerMove { pos, constraints },
        ) => {
            let dx = if pos.0.is_finite() { pos.0 - pointer_start.0 } else { 0.0 };
            let dy = if pos.1.is_finite() { pos.1 - pointer_start.1 } else { 0.0 };
            let next = apply_resize_edge(
                frame_start,
                edge,
                (dx, dy),
                constraints.canvas,
                constraints.min_content,
                constraints.max_content,
                constraints.aspect,
                constraints.titled,
            );
            out.push(InteractionEffect::SetFrame { slot, frame: next });
            out.push(InteractionEffect::SetCursor(edge.cursor()));
        }
        (InteractionState::PressingClose { slot, .. }, InteractionEvent::PointerUp { pos, close_rect }) => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
            out.push(InteractionEffect::Repaint);
            if close_rect.is_some_and(|r| point_in_rect(r, pos)) {
                out.push(InteractionEffect::RequestClose(slot));
            }
        }
        (InteractionState::Dragging { .. } | InteractionState::Resizing { .. }, InteractionEvent::PointerUp { .. }) => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
        }
        (active, InteractionEvent::Cancel) if active.is_active() => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
            if matches!(active, InteractionState::PressingClose { .. }) {
                out.push(InteractionEffect::Repaint);
            }
        }
        (active, InteractionEvent::WindowRemoved { slot }) if active.slot() == Some(slot) => {
            *state = InteractionState::Idle;
            out.push(InteractionEffect::SetCursor(Cursor::Default));
            out.push(InteractionEffect::Repaint);
        }
        _ => {}
    }
    out
}

/// Default hover cursor for a chrome region when no drag/resize is active.
#[inline]
pub(crate) const fn hover_cursor(hit: HitRegion) -> Option<Cursor> {
    match hit {
        HitRegion::CloseButton => Some(Cursor::Pointer),
        HitRegion::TitleBar => Some(Cursor::Grab),
        HitRegion::Resize(edge) => Some(edge.cursor()),
        HitRegion::Content => None,
    }
}

/// Clears render-side motion/loop wakes and deactivates caret blinking without changing
/// `live_visible()` (which `platform_events::apply_visibility` uses as the per-canvas document
/// visibility latch, and which hidden `in_canvas` children have no tab-show restore hook for).
/// Returns `true` when a motion/caret wake, active loop, or animation was present.
pub(crate) fn pause_motion_wake(rt: &mut crate::runtime::RuntimeCore) -> bool {
    let active = rt.motion.loop_wake().is_some()
        || rt.motion.loops_active()
        || rt.animating
        || rt.edit.caret_blink.due().is_some()
        || rt.edit.caret_blink.is_pulsing();
    rt.motion.clear_loop_wake();
    rt.edit.caret_blink.deactivate();
    active
}

/// Whether `rt` still holds active visual loops, animation, or an eligible focused caret whose
/// render-side wake was cleared while covered and therefore needs one catch-up redraw on reveal.
pub(crate) fn needs_motion_reveal_redraw(rt: &crate::runtime::RuntimeCore) -> bool {
    rt.motion.loops_active()
        || rt.motion.loop_wake().is_some()
        || rt.animating
        || (rt.caret_blink_eligible()
            && rt.host.system_caret_blink.is_some()
            && (rt.focused_input().is_some() || rt.caret_browsing_focused_host().is_some()))
}

/// Per-slot renderer action emitted when stepping an in-canvas window's [`crate::window::Rest`]
/// state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotRestAction {
    pub(crate) slot: usize,
    pub(crate) effect: RestEffect,
}

/// Aggregated result of stepping in-canvas window [`crate::window::Rest`] machines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InCanvasRestOutcome {
    /// Slots whose CPU/GPU renderer caches must run `trim_unused` or `give_back`.
    pub(crate) actions: Vec<SlotRestAction>,
    /// True when a visible `on_rest` or `on_active_trim` callback mutated view state.
    pub(crate) needs_redraw: bool,
    /// True when an unseen `on_rest` or image drop invalidated a window for reveal.
    pub(crate) dirty_unseen: bool,
}

impl InCanvasManager {
    /// Returns a mutable reference to slot `idx`'s live [`crate::runtime::RuntimeCore`], if started.
    pub(crate) fn slot_rt_mut(&mut self, idx: usize) -> Option<&mut crate::runtime::RuntimeCore> {
        self.slots.get_mut(idx)?.as_mut()?.rt_mut()
    }

    /// Earliest raw runtime wake deadline across all started in-canvas slots (windows and overlays).
    pub(crate) fn earliest_wake_deadline(&self) -> Option<f64> {
        let mut earliest: Option<f64> = None;
        for slot in self.slots.iter().flatten() {
            if let Some(d) = slot.rt().and_then(crate::runtime::RuntimeCore::wake_deadline) {
                earliest = Some(match earliest {
                    Some(best) => best.min(d),
                    None => d,
                });
            }
        }
        earliest
    }

    /// Earliest covered poll timer deadline across all started in-canvas slots projected onto
    /// `primary_wall_start` (flooring overdue child timers by each slot's `polled_at + TIMER_FRAME`,
    /// excluding render-side motion/loop wakes that do not advance without drawing).
    pub(crate) fn earliest_covered_deadline_s(&self, primary_wall_start: Instant) -> Option<f64> {
        let mut earliest: Option<f64> = None;
        for slot in self.slots.iter().flatten() {
            let Some(rt) = slot.rt() else { continue };
            let Some(child_start) = rt.wall_start else { continue };
            let Some(deadline) = rt.poll_wake_deadline() else { continue };
            let target = super::super::web_hidden_timer_target(deadline, rt.polled_at());
            let at = child_start + std::time::Duration::from_secs_f64(target.max(0.0));
            let s = at.saturating_duration_since(primary_wall_start).as_secs_f64();
            earliest = Some(match earliest {
                Some(best) => best.min(s),
                None => s,
            });
        }
        earliest
    }

    /// True when any started in-canvas slot has a covered runtime poll timer due at `now`.
    pub(crate) fn any_covered_timer_due(&self, now: Instant) -> bool {
        self.slots.iter().flatten().any(|slot| {
            let Some(rt) = slot.rt() else { return false };
            let Some(start) = rt.wall_start else { return false };
            let Some(deadline) = rt.poll_wake_deadline() else { return false };
            let elapsed = now.saturating_duration_since(start).as_secs_f64();
            super::super::web_hidden_timer_target(deadline, rt.polled_at()) <= elapsed + 1e-4
        })
    }

    /// Advances every started in-canvas slot whose covered poll timer is due at `now` via
    /// `RuntimeCore::covered_wake` without drawing, returning `(dirty, next_earliest_deadline)`.
    pub(crate) fn covered_wake_due(&mut self, now: Instant) -> (bool, Option<f64>) {
        let mut dirty = false;
        let len = self.slots.len();
        for idx in 0..len {
            let due = self.slots.get(idx).and_then(Option::as_ref).is_some_and(|slot| {
                let Some(rt) = slot.rt() else { return false };
                let Some(start) = rt.wall_start else { return false };
                let Some(deadline) = rt.poll_wake_deadline() else { return false };
                let elapsed = now.saturating_duration_since(start).as_secs_f64();
                super::super::web_hidden_timer_target(deadline, rt.polled_at()) <= elapsed + 1e-4
            });
            if !due {
                continue;
            }
            if let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                slot.with_driver(&mut |rt, app| {
                    if rt.covered_wake(app) || rt.needs_commit() || rt.live_pending() {
                        dirty = true;
                    }
                });
            }
        }
        if dirty {
            self.dirty_composite = true;
        }
        (dirty, self.earliest_wake_deadline())
    }

    /// True when any visible started in-canvas window or overlay needs a catch-up redraw on host
    /// reveal to resume active visual loops or an eligible focused caret paused while covered.
    pub(crate) fn any_needs_motion_reveal(&self) -> bool {
        self.z_order.iter().any(|&idx| {
            self.slots
                .get(idx)
                .and_then(Option::as_ref)
                .filter(|slot| slot.visible())
                .and_then(Slot::rt)
                .is_some_and(needs_motion_reveal_redraw)
        })
    }

    /// Earliest visible `Rest` idle-trim deadline across all live in-canvas secondary windows.
    pub(crate) fn rest_wake_deadline(&self, paced: bool, idle: bool, now: Instant) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        for slot in self.slots.iter().flatten() {
            let Slot::Window(win) = slot else { continue };
            if !win.visible() {
                continue;
            }
            if let Some(due) = win.rest().wake_deadline(paced, idle, now) {
                earliest = Some(match earliest {
                    Some(best) => best.min(due),
                    None => due,
                });
            }
        }
        earliest
    }

    /// Steps one in-canvas secondary window slot's `Rest` machine (overlays do not invoke
    /// `on_rest` / `on_active_trim`).
    pub(crate) fn step_rest_slot(&mut self, idx: usize, event: RestEvent) -> InCanvasRestOutcome {
        let mut out = InCanvasRestOutcome::default();
        let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
            return out;
        };
        if !win.is_started() {
            return out;
        }
        if matches!(event, RestEvent::Unseen) {
            let visible = win.visible();
            if win.rt_mut().is_some_and(pause_motion_wake) && visible {
                out.dirty_unseen = true;
            }
        }
        let rest_after = win.rest_after();
        for effect in crate::window::rest::step_with_delay(win.rest_mut(), event, rest_after) {
            match effect {
                RestEffect::TrimUnused => {
                    if let Some(rt) = win.rt_mut() {
                        rt.trim_unused();
                    }
                    let stale = win.run_on_active_trim();
                    if let Some(rt) = win.rt_mut() {
                        rt.schedule_pending_wakes();
                    }
                    if stale {
                        out.needs_redraw = true;
                    }
                    out.actions.push(SlotRestAction { slot: idx, effect });
                }
                RestEffect::GiveBackUnused => {
                    if let Some(rt) = win.rt_mut() {
                        rt.rest();
                    }
                    let stale = win.run_on_rest();
                    if let Some(rt) = win.rt_mut() {
                        rt.schedule_pending_wakes();
                    }
                    if stale {
                        out.needs_redraw = true;
                    }
                    out.actions.push(SlotRestAction { slot: idx, effect });
                }
                RestEffect::GiveBackAll => {
                    let mut invalidated = false;
                    if let Some(rt) = win.rt_mut() {
                        let had_images = !rt.images.pages.is_empty();
                        rt.drop_images();
                        if had_images {
                            rt.invalidate();
                            invalidated = true;
                        }
                        rt.rest();
                    }
                    let stale = win.run_on_rest();
                    if let Some(rt) = win.rt_mut() {
                        rt.schedule_pending_wakes();
                    }
                    if stale || invalidated {
                        out.dirty_unseen = true;
                    }
                    out.actions.push(SlotRestAction { slot: idx, effect });
                }
            }
        }
        if out.needs_redraw || out.dirty_unseen {
            self.dirty_composite = true;
        }
        out
    }

    /// Steps `Rest` across all eligible in-canvas secondary windows: every started window for
    /// `RestEvent::Unseen`, or every visible window for `RestEvent::Drew` / `RestEvent::Woke` /
    /// `RestEvent::CheckSustainedTrim`.
    pub(crate) fn step_rest_windows(&mut self, event: RestEvent) -> InCanvasRestOutcome {
        let mut merged = InCanvasRestOutcome::default();
        let include_hidden = matches!(event, RestEvent::Unseen);
        let len = self.slots.len();
        for idx in 0..len {
            if include_hidden
                && let Some(Slot::Overlay(ov)) = self.slots.get_mut(idx).and_then(Option::as_mut)
            {
                let visible = ov.visible();
                if pause_motion_wake(ov.rt_mut()) && visible {
                    merged.dirty_unseen = true;
                    self.dirty_composite = true;
                }
                continue;
            }
            let eligible = matches!(
                self.slots.get(idx).and_then(Option::as_ref),
                Some(Slot::Window(win)) if win.is_started() && (include_hidden || win.visible())
            );
            if !eligible {
                continue;
            }
            let one = self.step_rest_slot(idx, event);
            merged.needs_redraw |= one.needs_redraw;
            merged.dirty_unseen |= one.dirty_unseen;
            merged.actions.extend(one.actions);
        }
        merged
    }

    /// Sweeps runtime caches and invokes `on_active_trim` across all started in-canvas secondary
    /// windows during a covered 30 s background-tab trim without touching GPU renderers or rAF.
    pub(crate) fn trim_unused_covered(&mut self) -> bool {
        let mut dirty = false;
        for slot in self.slots.iter_mut().flatten() {
            let Slot::Window(win) = slot else { continue };
            if !win.is_started() {
                continue;
            }
            if let Some(rt) = win.rt_mut() {
                rt.trim_unused();
            }
            let stale = win.run_on_active_trim();
            if let Some(rt) = win.rt_mut() {
                rt.schedule_pending_wakes();
            }
            if stale {
                dirty = true;
            }
        }
        if dirty {
            self.dirty_composite = true;
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::overlay::OverlaySpec;
    use crate::window::RestEvent;
    use crate::{App, AppSpec, Color, WindowSpec, el};

    use super::InCanvasManager;
    use super::super::{PendingWebOverlay, WebOverlayDefaults};

    #[test]
    fn covered_deadlines_ignore_motion_loop_wake_and_keep_poll_timers() {
        let mut main_app = App::new(AppSpec::new("Main", (800.0, 600.0), || (), |_, _| el()));
        let child_spec = WindowSpec::new(
            "child",
            AppSpec::new("Child", (300.0, 200.0), || (), |_, _| el().w_full().h_full().fill(Color::WHITE)),
        );
        let child_handles = main_app.window(child_spec);
        let raw = std::mem::take(&mut main_app.windows);

        let mut mgr = InCanvasManager::default();
        let win_slot = mgr.open_spec(raw.into_iter().next().expect("child spec")).expect("opened");
        assert!(!mgr.drain_all(None).should_quit);
        assert!(!mgr.step_all(0.0).animating);

        let ov_spec = OverlaySpec::new("hud", (100.0, 40.0), |_: &(), _| el().size(100.0, 40.0));
        let (ov_pending, ov_handle) = PendingWebOverlay::new(ov_spec, (), &WebOverlayDefaults::default());
        let ov_slot = mgr.add_overlay(ov_pending);
        ov_handle.show();
        assert!(!mgr.drain_all(None).should_quit);
        assert!(!mgr.step_all(0.0).animating);

        let t0 = crate::time::now();
        let later = t0 + Duration::from_secs(1);
        mgr.set_wall_start(t0);

        let win_rt = mgr.slot_rt_mut(win_slot).expect("started window");
        win_rt.motion.set_raw_loop_wake(Some((0.0, 0.0)));
        win_rt.motion.arm_image_wake(0.01, 0.0);
        win_rt.motion.set_scroll_hold_wake(Some((0.02, 0.0)));
        assert_eq!(win_rt.wake_deadline(), Some(0.0));
        assert_eq!(win_rt.poll_wake_deadline(), None);
        mgr.slot_rt_mut(ov_slot).expect("started overlay").motion.set_raw_loop_wake(Some((0.0, 0.0)));

        // Overdue motion wakes must never schedule or trigger covered wakes.
        assert_eq!(mgr.earliest_covered_deadline_s(t0), None);
        assert!(!mgr.any_covered_timer_due(later));
        assert!(!mgr.covered_wake_due(later).0);
        assert!(mgr.any_needs_motion_reveal());

        // Stepping Unseen clears child window and overlay motion wakes and marks reveal dirty.
        assert!(mgr.step_rest_windows(RestEvent::Unseen).dirty_unseen);
        assert_eq!(mgr.slot_rt_mut(win_slot).expect("window").motion.loop_wake(), None);
        assert_eq!(mgr.slot_rt_mut(ov_slot).expect("overlay").motion.loop_wake(), None);
        assert_eq!(mgr.earliest_wake_deadline(), None);
        assert!(!mgr.any_needs_motion_reveal());

        // Genuine poll timers stay scheduled even alongside an earlier overdue loop_wake.
        let win_rt = mgr.slot_rt_mut(win_slot).expect("window");
        win_rt.motion.set_raw_loop_wake(Some((0.0, 0.0)));
        win_rt.motion.mark_loops_active(true);
        win_rt.schedule_wakes_from(0.0, [Duration::from_secs(5)]);
        assert_eq!(win_rt.poll_wake_deadline(), Some(5.0));
        let due_s = mgr.earliest_covered_deadline_s(t0).expect("app timer deadline");
        assert!((due_s - 5.0).abs() < 1e-3, "expected ~5.0s, got {due_s}");
        assert!(!mgr.any_covered_timer_due(later));
        assert!(mgr.any_covered_timer_due(t0 + Duration::from_secs(6)));
        assert!(mgr.any_needs_motion_reveal());
        drop((child_handles, ov_handle));
    }
}
