//! The titlebar press state machine: deferred drag threshold, double-click pairing, secondary
//! press ownership and the zoom-toggle watermark, stepped by [`step`].

use crate::machine::Effects;

use super::*;

/// Pointer travel (points, per axis) from a deferred bare `.window_drag()` mouse press before
/// the native move starts, matching GTK's `gtk-dnd-drag-threshold` (8) and Chromium's
/// `LinuxUi::kDefaultWindowDragThreshold` (8).
#[doc(hidden)] pub const DRAG_THRESHOLD: f32 = 8.0;

/// Whether mouse presses on bare `.window_drag()` regions wait for pointer motion past
/// [`DRAG_THRESHOLD`] before requesting [`TitlebarAction::Drag`]: true on Linux/desktop Unix
/// (where `xdg_toplevel.move` / `_NET_WM_MOVERESIZE` grabs the pointer at once and would swallow
/// the second press of a double-click), false on macOS (AppKit's `performWindowDragWithEvent:`
/// runs inside mouse-down and handles click vs drag itself) and Windows (bare regions use native
/// `WM_NCHITTEST` `HTCAPTION`, and `rune-window` gates the client-area `HTCAPTION` handoff behind
/// `SM_CXDRAG` / `SM_CYDRAG` in physical pixels).
#[doc(hidden)] pub const DEFER_MOUSE_DRAG: bool =
    cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")));

/// Whether `point` has reached or crossed [`DRAG_THRESHOLD`] on either axis from `origin`,
/// matching Chromium's `WindowEventFilterLinux` and GTK's `gtk-dnd-drag-threshold`.
fn past_drag_threshold(origin: (f32, f32), point: (f32, f32)) -> bool {
    (point.0 - origin.0).abs() >= DRAG_THRESHOLD || (point.1 - origin.1).abs() >= DRAG_THRESHOLD
}

/// A press that may pair with the next one: when, where and with which pointer modality.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Pair {
    /// Clock seconds it went down at.
    #[doc(hidden)] pub at: f64,
    /// Window points it went down at.
    #[doc(hidden)] pub point: (f32, f32),
    /// Whether the press came from a touchscreen contact.
    #[doc(hidden)] pub touch: bool,
}

impl Pair {
    /// Whether a press at `point` at `now` is this press's second: same modality, within the
    /// double-click interval and that modality's multi-tap slop.
    fn second(self, now: f64, point: (f32, f32), interval: f64, touch: bool) -> bool {
        self.touch == touch && press_run::follows(self.at, self.point, now, point, interval, touch)
    }
}

/// The titlebar's press: whether a deferred drag press is held waiting for motion past
/// [`DRAG_THRESHOLD`], what a released press can pair with, and whether a secondary press on a
/// bare `.window_drag()` region still owes its release.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum TitlebarPress {
    /// No press is in flight.
    #[default]
    Rest,
    /// A primary mouse press went down on a bare `.window_drag()` region in deferred-drag mode
    /// and is still held within [`DRAG_THRESHOLD`]: moving past the threshold starts the drag,
    /// and releasing within it arms `Pair` for a double-click.
    Holding(Pair),
    /// A primary mouse press went down on a bare `.window_drag_only()` region in deferred-drag
    /// mode and is still held within [`DRAG_THRESHOLD`]: moving past the threshold starts the
    /// drag, and releasing within it returns to [`TitlebarPress::Rest`] without arming `Pair`.
    HoldingDragOnly((f32, f32)),
    /// A press went down where a second one means something.
    Armed(Pair),
    /// A secondary press began on a bare drag region: its release there opens the window menu.
    /// `Some` is the primary run it didn't end.
    SecondaryOnRegion(Option<Pair>),
    /// A synchronous titlebar double-click toggle (macOS `NSWindow::zoom:`) is in flight;
    /// titlebar presses arriving before `ToggleEnd` are dropped.
    Toggling,
    /// The last titlebar double-click toggle ended at runtime clock time `until`. Any press whose
    /// native event timestamp is strictly earlier than `until` was queued while the toggle blocked
    /// the main thread and is dropped; presses at or after `until` resume normal pairing.
    Settled { until: f64 },
}

impl TitlebarPress {
    /// Whether a secondary press `SecondaryDown` began on a bare region owes its release.
    #[doc(hidden)] pub fn secondary_armed(self) -> bool { matches!(self, TitlebarPress::SecondaryOnRegion(_)) }
}

/// What the titlebar's press sees.
#[doc(hidden)] pub enum Event {
    /// A primary press on a bare `.window_drag()` or `.window_drag_only()` region. `defer`
    /// holds `TitlebarAction::Drag` until pointer motion crosses [`DRAG_THRESHOLD`];
    /// `double_click` allows pairing with or arming a double-click zoom/minimise action.
    Region { now: f64, point: (f32, f32), interval: f64, defer: bool, touch: bool, double_click: bool },
    /// The pointer moved to `point` while a deferred press may be held.
    Move { point: (f32, f32) },
    /// The primary pointer button was released.
    Release,
    /// The pointer left the window.
    Leave,
    /// A primary press on a bare `.window_resize(edge)` region.
    Resize { edge: crate::ResizeEdge },
    /// A primary press that hit nothing; `band` when it is in the native titlebar band, where
    /// the system drags the window itself and only the double click is Rune's.
    Empty { now: f64, point: (f32, f32), interval: f64, band: bool, touch: bool },
    /// A primary press on an interactive or non-drag element.
    OtherPress,
    /// A secondary press: `None` outside a bare drag region (or when the window has no menu),
    /// `OnPress` to open immediately (Wayland), or `OnRelease` to arm until release (Windows, X11).
    SecondaryDown { trigger: WindowMenuTrigger },
    /// A secondary release; `region` when it is over a bare drag region now.
    SecondaryUp { region: bool },
    /// Pointer cancellation or stage replacement ends both halves of any pending press.
    Clear,
    /// The host is starting a synchronous titlebar double-click toggle.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ToggleStart,
    /// The host's titlebar double-click toggle finished at runtime clock time `until`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    ToggleEnd { until: f64 },
}

/// What a press or deferred drag motion asks the window for: the shell starts a native drag
/// inside that press or motion event, and the window menu opens where the pointer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Request {
    /// Move the window, or the titlebar's double-click action.
    Action(TitlebarAction),
    /// Resize the window from this edge or corner.
    Resize(crate::ResizeEdge),
    /// Open the window menu at the pointer.
    Menu,
}

/// The run a `Region` or `Empty` press carries on with or starts, and whether it was a double.
fn pair_of(last: Option<Pair>, now: f64, point: (f32, f32), interval: f64, touch: bool) -> (Option<Pair>, bool) {
    match last {
        Some(last) if last.second(now, point, interval, touch) => (None, true),
        _ => (Some(Pair { at: now, point, touch }), false),
    }
}

/// The press run `state` holds, whatever it is doing with a secondary press.
fn pair(state: &TitlebarPress) -> Option<Pair> {
    match *state {
        TitlebarPress::Rest
        | TitlebarPress::HoldingDragOnly(_)
        | TitlebarPress::Toggling
        | TitlebarPress::Settled { .. } => None,
        TitlebarPress::Holding(pair) | TitlebarPress::Armed(pair) => Some(pair),
        TitlebarPress::SecondaryOnRegion(pair) => pair,
    }
}

fn armed(pair: Option<Pair>) -> TitlebarPress {
    pair.map_or(TitlebarPress::Rest, TitlebarPress::Armed)
}

/// The state with its press run replaced, keeping a secondary press that still owes its release.
fn keep_secondary(state: &TitlebarPress, pair: Option<Pair>) -> TitlebarPress {
    if state.secondary_armed() { TitlebarPress::SecondaryOnRegion(pair) } else { armed(pair) }
}

#[doc(hidden)] pub fn step(state: &mut TitlebarPress, event: Event) -> Effects<Request> {
    match event {
        // A press on a drag region moves the window at once when `!defer`, or waits in
        // `Holding` / `HoldingDragOnly` until motion crosses `DRAG_THRESHOLD` when `defer`;
        // when `double_click` is true, a second press within the double-click interval and slop
        // triggers the double-click action. When `!double_click` (`El::window_drag_only`), never
        // pair with a prior `Pair` and never arm one for a future press.
        Event::Region { now, point, interval, defer, touch, double_click } => {
            match *state {
                TitlebarPress::Toggling => return Effects::none(),
                TitlebarPress::Settled { until } if now < until => return Effects::none(),
                _ => {}
            }
            if !double_click {
                if defer {
                    *state = TitlebarPress::HoldingDragOnly(point);
                    return Effects::none();
                }
                *state = keep_secondary(state, None);
                return Effects::one(Request::Action(TitlebarAction::Drag));
            }
            let (next, double) = pair_of(pair(state), now, point, interval, touch);
            if double {
                *state = keep_secondary(state, None);
                Effects::one(Request::Action(TitlebarAction::DoubleClick))
            } else if defer {
                *state = next.map_or(TitlebarPress::Rest, TitlebarPress::Holding);
                Effects::none()
            } else {
                *state = keep_secondary(state, next);
                Effects::one(Request::Action(TitlebarAction::Drag))
            }
        }
        Event::Move { point } => match *state {
            TitlebarPress::Holding(held) if past_drag_threshold(held.point, point) => {
                // Keep `held` armed, as Chromium's `WindowEventFilterLinux` and immediate-drag
                // platforms do: a caption double-click is judged by the time and distance between the
                // two presses, even if a slight drag started on the first press.
                *state = TitlebarPress::Armed(held);
                Effects::one(Request::Action(TitlebarAction::Drag))
            }
            TitlebarPress::HoldingDragOnly(origin) if past_drag_threshold(origin, point) => {
                *state = TitlebarPress::Rest;
                Effects::one(Request::Action(TitlebarAction::Drag))
            }
            _ => Effects::none(),
        },
        // Release or pointer leave ends the held drag wait without losing the armed pair: after a
        // compositor grab the client may receive leave and enter with no release before the second
        // press arrives.
        Event::Release | Event::Leave => {
            match *state {
                TitlebarPress::Holding(held) => *state = TitlebarPress::Armed(held),
                TitlebarPress::HoldingDragOnly(_) => *state = TitlebarPress::Rest,
                _ => {}
            }
            Effects::none()
        }
        Event::OtherPress => {
            if matches!(*state, TitlebarPress::Holding(_) | TitlebarPress::HoldingDragOnly(_)) {
                *state = TitlebarPress::Rest;
            }
            Effects::none()
        }
        Event::Resize { edge } => {
            if matches!(*state, TitlebarPress::Toggling) { return Effects::none(); }
            *state = keep_secondary(state, None);
            Effects::one(Request::Resize(edge))
        }
        // AppKit drags the band itself and never sees the double click over the content.
        Event::Empty { now, point, interval, band, touch } => {
            match *state {
                TitlebarPress::Toggling => return Effects::none(),
                TitlebarPress::Settled { until } if !band || now < until => return Effects::none(),
                _ => {}
            }
            if !band {
                if matches!(*state, TitlebarPress::Holding(_) | TitlebarPress::HoldingDragOnly(_)) {
                    *state = TitlebarPress::Rest;
                }
                return Effects::none();
            }
            let (next, double) = pair_of(pair(state), now, point, interval, touch);
            *state = keep_secondary(state, next);
            if double { Effects::one(Request::Action(TitlebarAction::DoubleClick)) } else { Effects::none() }
        }
        Event::SecondaryDown { trigger } => {
            if matches!(*state, TitlebarPress::Toggling) { return Effects::none(); }
            let kept = match *state {
                TitlebarPress::Holding(_) | TitlebarPress::HoldingDragOnly(_) => None,
                _ => pair(state),
            };
            match trigger {
                WindowMenuTrigger::None => {
                    *state = armed(kept);
                    Effects::none()
                }
                WindowMenuTrigger::OnPress => {
                    *state = armed(kept);
                    Effects::one(Request::Menu)
                }
                WindowMenuTrigger::OnRelease => {
                    *state = TitlebarPress::SecondaryOnRegion(kept);
                    Effects::none()
                }
            }
        }
        Event::SecondaryUp { region } => {
            let TitlebarPress::SecondaryOnRegion(pair) = *state else { return Effects::none() };
            *state = armed(pair);
            if region { Effects::one(Request::Menu) } else { Effects::none() }
        }
        Event::Clear => {
            // Preserve an active or settled zoom toggle watermark across focus/modal cancellation
            // so stale presses queued during the zoom are still dropped.
            if !matches!(*state, TitlebarPress::Toggling | TitlebarPress::Settled { .. }) {
                *state = TitlebarPress::Rest;
            }
            Effects::none()
        }
        Event::ToggleStart => {
            *state = TitlebarPress::Toggling;
            Effects::none()
        }
        Event::ToggleEnd { until } => {
            let until = match *state {
                TitlebarPress::Settled { until: prev } => until.max(prev),
                _ => until,
            };
            *state = TitlebarPress::Settled { until };
            Effects::none()
        }
    }
}
