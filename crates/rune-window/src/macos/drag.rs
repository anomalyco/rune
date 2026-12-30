//! macOS client-initiated window dragging and fallback tracking when WindowServer declines
//! `-[NSWindow performWindowDragWithEvent:]`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ptr::{self, NonNull};
use std::time::Duration;

use rune_core::time::{self, Instant};
use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventMask, NSEventType, NSScreen, NSView, NSWindow,
    NSWindowStyleMask,
};
use rune_objc::cf::CFRunLoop;
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{
    AnyObject, BOOL, NSPoint, NSRect, NSString, RcBlock, Retained, autoreleasepool,
    from_objc_bool, msg_send,
};

use super::objc::retain_obj;
use super::view::RuneView;
use super::window_delegate::RuneWindowDelegate;
use crate::event_loop::ExternalError;

const FALLBACK_DRAG_SLOP_PT: f64 = 3.0;
const FALLBACK_DRAG_WAIT_EVENTS: u8 = 3;
const FALLBACK_NATIVE_MOVE_EPS_PT: f64 = 0.5;
const FALLBACK_NATIVE_TAKEOVER_PT: f64 = 2.0;
const ORIGIN_NOOP_EPS_PT: f64 = 1e-4;

/// How long after the latest `LeftMouseDragged` event an active manual fallback drag defers
/// `kCFRunLoopBeforeWaiting` app/redraw turns so main-thread frame work cannot stall
/// `setFrameOrigin:`. Pausing the pointer while still holding the button, releasing the button,
/// or yielding to WindowServer resumes turns immediately (and the run-loop waker bounds the hold
/// if `LeftMouseUp` is ever swallowed).
pub(crate) const MANUAL_DRAG_HOLD: Duration = Duration::from_millis(120);

/// Fallback state for a client-initiated window drag when WindowServer declines
/// `-[NSWindow performWindowDragWithEvent:]` (observed on macOS 27.2+ with AppKit logging
/// `Window move completed without beginning`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum FallbackDrag {
    #[default]
    Idle,
    AwaitingNative {
        view_addr: usize,
        start_mouse: (f64, f64),
        start_origin: (f64, f64),
        drags: u8,
    },
    Manual {
        view_addr: usize,
        start_mouse: (f64, f64),
        start_origin: (f64, f64),
        last_set_origin: (f64, f64),
    },
    NativeOwned {
        view_addr: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FallbackDragAction {
    Ignore,
    Consume,
    MoveTo(f64, f64),
}

/// Scoped `NSWindowWillMoveNotification` observer so the fallback yields as soon as WindowServer
/// begins a native move, before the client-side `NSWindow.frame` catches up.
struct WillMoveObserver {
    center: Retained<NSNotificationCenter>,
    token: Retained<AnyObject>,
}

impl WillMoveObserver {
    fn install(win: &NSWindow, view_addr: usize) -> Self {
        let center = NSNotificationCenter::default_center();
        let name = NSString::from_str("NSWindowWillMoveNotification");
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            if !NSThread::is_main_thread() {
                return;
            }
            note_window_will_move(view_addr);
        });
        // SAFETY: Main-thread synchronous observer scoped to `win` with a nil queue; the block
        // captures only `view_addr: usize` and checks `NSThread::is_main_thread()` before reading
        // `WINDOW_DRAG`. `Drop` unregisters `token` via `remove_observer`.
        let token = unsafe {
            center.add_observer_for_name(Some(&name), Some(win.as_any_object()), None, &block)
        };
        Self { center, token }
    }
}

impl Drop for WillMoveObserver {
    fn drop(&mut self) {
        self.center.remove_observer(&self.token);
    }
}

/// Unwind-safe guard marking our own `setFrameOrigin:` call so any synchronous
/// `NSWindowWillMoveNotification` it triggers is not mistaken for a WindowServer takeover.
struct ManualMoveGuard;

impl ManualMoveGuard {
    fn enter() -> Self {
        WINDOW_DRAG.with(|cell| cell.borrow_mut().applying_manual_move = true);
        Self
    }
}

impl Drop for ManualMoveGuard {
    fn drop(&mut self) {
        WINDOW_DRAG.with(|cell| {
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.applying_manual_move = false;
            }
        });
    }
}

struct WindowDragState {
    last_left_down: Option<Retained<NSEvent>>,
    fallback: FallbackDrag,
    last_manual_motion: Option<Instant>,
    applying_manual_move: bool,
    will_move_observer: Option<WillMoveObserver>,
}

impl WindowDragState {
    const fn new() -> Self {
        Self {
            last_left_down: None,
            fallback: FallbackDrag::Idle,
            last_manual_motion: None,
            applying_manual_move: false,
            will_move_observer: None,
        }
    }
}

thread_local! {
    /// Main-thread state for the single active mouse-driven window drag and latest left mouse-down.
    static WINDOW_DRAG: RefCell<WindowDragState> = const { RefCell::new(WindowDragState::new()) };
}

fn point_dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn point_finite(p: (f64, f64)) -> bool {
    p.0.is_finite() && p.1.is_finite()
}

/// Returns `true` when `target` is finite and differs from `current` beyond a sub-pixel no-op
/// tolerance, avoiding redundant `setFrameOrigin:` and `windowDidMove:` round trips.
#[inline]
pub(crate) fn should_apply_origin(current: (f64, f64), target: (f64, f64)) -> bool {
    point_finite(target)
        && ((target.0 - current.0).abs() > ORIGIN_NOOP_EPS_PT
            || (target.1 - current.1).abs() > ORIGIN_NOOP_EPS_PT)
}

/// Returns `true` when the next queued drag-or-release event is another `LeftMouseDragged` for
/// the same window, allowing the current manual fallback drag event to be skipped in favor of the
/// newer pointer position.
#[inline]
pub(crate) fn should_coalesce_queued_drag(
    window_number: isize,
    next_type: NSEventType,
    next_window_number: isize,
) -> bool {
    window_number > 0
        && next_type == NSEventType::LeftMouseDragged
        && next_window_number == window_number
}

/// Advances [`FallbackDrag`] when AppKit posts `NSWindowWillMoveNotification` for `view_addr`'s
/// window. Notifications fired inside our own `setFrameOrigin:` (`applying_manual_move`) are
/// ignored.
#[inline]
pub(crate) fn step_window_will_move(
    state: FallbackDrag,
    view_addr: usize,
    applying_manual_move: bool,
) -> FallbackDrag {
    if applying_manual_move {
        return state;
    }
    match state {
        FallbackDrag::AwaitingNative { view_addr: owner, .. }
        | FallbackDrag::Manual { view_addr: owner, .. }
            if owner == view_addr =>
        {
            FallbackDrag::NativeOwned { view_addr }
        }
        _ => state,
    }
}

/// Computes the deadline until which `kCFRunLoopBeforeWaiting` app/redraw turns should wait while
/// a manual fallback drag is actively moving.
#[inline]
pub(crate) fn manual_drag_hold_deadline(
    state: FallbackDrag,
    last_motion: Option<Instant>,
    now: Instant,
    left_button_held: bool,
) -> Option<Instant> {
    if !left_button_held || !matches!(state, FallbackDrag::Manual { .. }) {
        return None;
    }
    let until = last_motion? + MANUAL_DRAG_HOLD;
    (now < until).then_some(until)
}

/// Returns the active manual-drag redraw-hold deadline, or `None` when normal `cleared()` turns
/// should run. Performs zero Objective-C calls outside an active `FallbackDrag::Manual` drag, and
/// clears stale manual state immediately if the left mouse button is no longer held.
pub(crate) fn manual_drag_hold_until(now: Instant) -> Option<Instant> {
    let (state, last_motion) =
        WINDOW_DRAG.with(|cell| {
            let st = cell.borrow();
            (st.fallback, st.last_manual_motion)
        });
    if !matches!(state, FallbackDrag::Manual { .. }) {
        return None;
    }
    let held = (NSEvent::pressed_mouse_buttons() & 1) != 0;
    if !held {
        note_left_mouse_up();
        return None;
    }
    manual_drag_hold_deadline(state, last_motion, now, true)
}

/// Advances [`FallbackDrag`] for one `LeftMouseDragged` event delivered to `view_addr`.
pub(crate) fn step_fallback_drag(
    state: FallbackDrag,
    view_addr: usize,
    mouse: (f64, f64),
    current_origin: (f64, f64),
) -> (FallbackDrag, FallbackDragAction) {
    if !point_finite(mouse) || !point_finite(current_origin) {
        return (state, FallbackDragAction::Ignore);
    }
    match state {
        FallbackDrag::Idle => (state, FallbackDragAction::Ignore),
        FallbackDrag::AwaitingNative { view_addr: owner, start_mouse, start_origin, drags } => {
            if owner != view_addr {
                return (state, FallbackDragAction::Ignore);
            }
            if point_dist(current_origin, start_origin) > FALLBACK_NATIVE_MOVE_EPS_PT {
                return (FallbackDrag::NativeOwned { view_addr }, FallbackDragAction::Consume);
            }
            let drags = drags.saturating_add(1);
            if drags < FALLBACK_DRAG_WAIT_EVENTS
                || point_dist(mouse, start_mouse) < FALLBACK_DRAG_SLOP_PT
            {
                return (
                    FallbackDrag::AwaitingNative { view_addr, start_mouse, start_origin, drags },
                    FallbackDragAction::Consume,
                );
            }
            let target = (
                start_origin.0 + (mouse.0 - start_mouse.0),
                start_origin.1 + (mouse.1 - start_mouse.1),
            );
            (
                FallbackDrag::Manual {
                    view_addr,
                    start_mouse,
                    start_origin,
                    last_set_origin: target,
                },
                FallbackDragAction::MoveTo(target.0, target.1),
            )
        }
        FallbackDrag::Manual { view_addr: owner, start_mouse, start_origin, last_set_origin } => {
            if owner != view_addr {
                return (state, FallbackDragAction::Ignore);
            }
            if point_dist(current_origin, last_set_origin) > FALLBACK_NATIVE_TAKEOVER_PT {
                return (FallbackDrag::NativeOwned { view_addr }, FallbackDragAction::Consume);
            }
            let target = (
                start_origin.0 + (mouse.0 - start_mouse.0),
                start_origin.1 + (mouse.1 - start_mouse.1),
            );
            (
                FallbackDrag::Manual {
                    view_addr,
                    start_mouse,
                    start_origin,
                    last_set_origin: target,
                },
                FallbackDragAction::MoveTo(target.0, target.1),
            )
        }
        FallbackDrag::NativeOwned { view_addr: owner } => {
            let action = if owner == view_addr {
                FallbackDragAction::Consume
            } else {
                FallbackDragAction::Ignore
            };
            (state, action)
        }
    }
}

fn note_window_will_move(view_addr: usize) {
    let (dropped_observer, wake) = WINDOW_DRAG.with(|cell| {
        let Ok(mut st) = cell.try_borrow_mut() else {
            return (None, false);
        };
        let prev = st.fallback;
        let next = step_window_will_move(prev, view_addr, st.applying_manual_move);
        if next == prev {
            return (None, false);
        }
        st.fallback = next;
        let was_manual = matches!(prev, FallbackDrag::Manual { .. });
        if was_manual {
            st.last_manual_motion = None;
        }
        (st.will_move_observer.take(), was_manual)
    });
    drop(dropped_observer);
    if wake {
        CFRunLoop::main().wake_up();
    }
}

fn has_queued_left_mouse_drag(window_number: isize) -> bool {
    if window_number <= 0 || !super::hooks::has_shared_application() {
        return false;
    }
    autoreleasepool(|| {
        // SAFETY: `has_shared_application()` verified main-thread execution and initialized `NSApp`.
        let app = unsafe { NSApplication::shared_application() };
        // Peek with `untilDate: nil` and `dequeue: NO` in `NSEventTrackingRunLoopMode` so we never
        // block, drop events, or drain `kCFRunLoopDefaultMode`-only deferred closures.
        let mode = NSString::from_str("NSEventTrackingRunLoopMode");
        let mask = NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
        let Some(next) = app.next_event_matching_mask(mask, None, &mode, false) else {
            return false;
        };
        should_coalesce_queued_drag(window_number, next.event_type(), next.window_number())
    })
}

/// Records the latest `LeftMouseDown` event so deferred `drag_window()` calls still hand AppKit
/// the originating press event, and clears any stale fallback drag.
pub(crate) fn note_left_mouse_down(event: &NSEvent) {
    let retained = retain_obj::<NSEvent>(event);
    let dropped_observer = WINDOW_DRAG.with(|cell| {
        let mut st = cell.borrow_mut();
        st.last_left_down = Some(retained);
        st.fallback = FallbackDrag::Idle;
        st.last_manual_motion = None;
        st.will_move_observer.take()
    });
    drop(dropped_observer);
}

/// Clears the retained `LeftMouseDown` event and any active fallback window drag on release.
pub(crate) fn note_left_mouse_up() {
    let (dropped_observer, was_manual) = WINDOW_DRAG.with(|cell| {
        let mut st = cell.borrow_mut();
        let was_manual = matches!(st.fallback, FallbackDrag::Manual { .. });
        st.last_left_down = None;
        st.fallback = FallbackDrag::Idle;
        st.last_manual_motion = None;
        (st.will_move_observer.take(), was_manual)
    });
    drop(dropped_observer);
    if was_manual {
        CFRunLoop::main().wake_up();
    }
}

fn clear_fallback_drag() {
    let (dropped_observer, was_manual) = WINDOW_DRAG.with(|cell| {
        let mut st = cell.borrow_mut();
        let was_manual = matches!(st.fallback, FallbackDrag::Manual { .. });
        st.fallback = FallbackDrag::Idle;
        st.last_manual_motion = None;
        (st.will_move_observer.take(), was_manual)
    });
    drop(dropped_observer);
    if was_manual {
        CFRunLoop::main().wake_up();
    }
}

/// Handles `LeftMouseDragged` while a `drag_window()` call is active, moving the window manually
/// only if WindowServer declined `performWindowDragWithEvent:`. Returns `true` to consume the event.
pub(crate) fn handle_window_drag_motion(view: &RuneView, event: &NSEvent) -> bool {
    let state = WINDOW_DRAG.with(|cell| cell.borrow().fallback);
    if matches!(state, FallbackDrag::Idle) {
        return false;
    }
    if (NSEvent::pressed_mouse_buttons() & 1) == 0 {
        note_left_mouse_up();
        return false;
    }
    if event.event_type() != NSEventType::LeftMouseDragged {
        return false;
    }
    let Some(win) = NSView::window(view) else {
        clear_fallback_drag();
        return false;
    };
    if win.style_mask().contains(NSWindowStyleMask::FullScreen) {
        clear_fallback_drag();
        return false;
    }
    let view_addr = view.as_ptr().addr();
    if matches!(state, FallbackDrag::Manual { view_addr: owner, .. } if owner == view_addr)
        && has_queued_left_mouse_drag(win.window_number())
    {
        let now = time::now();
        WINDOW_DRAG.with(|cell| {
            let mut st = cell.borrow_mut();
            if matches!(st.fallback, FallbackDrag::Manual { view_addr: owner, .. } if owner == view_addr)
            {
                st.last_manual_motion = Some(now);
            }
        });
        return true;
    }
    let state = WINDOW_DRAG.with(|cell| cell.borrow().fallback);
    let mouse = NSEvent::mouse_location();
    let frame = win.frame();
    let (next, action) = step_fallback_drag(
        state,
        view_addr,
        (mouse.x, mouse.y),
        (frame.origin.x, frame.origin.y),
    );
    if action == FallbackDragAction::Ignore {
        return false;
    }
    let was_manual = matches!(state, FallbackDrag::Manual { .. });
    let is_manual = matches!(next, FallbackDrag::Manual { .. });
    let now = is_manual.then(time::now);
    let dropped_observer = WINDOW_DRAG.with(|cell| {
        let mut st = cell.borrow_mut();
        st.fallback = next;
        st.last_manual_motion = now;
        if matches!(next, FallbackDrag::Idle | FallbackDrag::NativeOwned { .. }) {
            st.will_move_observer.take()
        } else {
            None
        }
    });
    drop(dropped_observer);
    if was_manual && !is_manual {
        CFRunLoop::main().wake_up();
    }
    match action {
        FallbackDragAction::Ignore => false,
        FallbackDragAction::Consume => true,
        FallbackDragAction::MoveTo(tx, ty) => {
            let target = NSRect::new(NSPoint::new(tx, ty), frame.size);
            let screen = win.screen();
            let screen_ptr: *mut NSScreen =
                screen.as_ref().map_or(ptr::null_mut(), Retained::as_ptr);
            // SAFETY: `win` is a live main-thread `NSWindow` and `screen_ptr` is either null or a
            // retained `NSScreen *`; `constrainFrameRect:toScreen:` returns an `NSRect`.
            let constrained: NSRect = unsafe {
                msg_send![&*win, constrainFrameRect: target, toScreen: screen_ptr]
            };
            let current = (frame.origin.x, frame.origin.y);
            let desired = (constrained.origin.x, constrained.origin.y);
            if point_finite(desired) {
                let actual = if should_apply_origin(current, desired) {
                    let _guard = ManualMoveGuard::enter();
                    // SAFETY: `win` is a live main-thread `NSWindow` and `constrained.origin` is finite.
                    unsafe {
                        let (): () = msg_send![&*win, setFrameOrigin: constrained.origin];
                    }
                    win.frame().origin
                } else {
                    frame.origin
                };
                WINDOW_DRAG.with(|cell| {
                    let mut st = cell.borrow_mut();
                    if let FallbackDrag::Manual {
                        view_addr: owner,
                        last_set_origin,
                        ..
                    } = &mut st.fallback
                        && *owner == view_addr
                    {
                        *last_set_origin = (actual.x, actual.y);
                    }
                });
            }
            true
        }
    }
}

fn drag_event_for_window(
    current: Option<Retained<NSEvent>>,
    win: &NSWindow,
) -> Option<Retained<NSEvent>> {
    if current.as_ref().is_some_and(|ev| ev.event_type() == NSEventType::LeftMouseDown) {
        return current;
    }
    if (NSEvent::pressed_mouse_buttons() & 1) != 0 {
        let win_num = win.window_number();
        let saved = WINDOW_DRAG.with(|cell| {
            cell.borrow()
                .last_left_down
                .as_ref()
                .filter(|ev| win_num > 0 && ev.window_number() == win_num)
                .cloned()
        });
        if saved.is_some() {
            return saved;
        }
    }
    current
}

impl RuneWindowDelegate {
    pub(crate) fn drag_window(&self) -> Result<(), ExternalError> {
        // SAFETY: `RuneWindowDelegate` methods run exclusively on the AppKit main thread.
        let app = unsafe { NSApplication::shared_application() };
        let win = self.geometry_window();
        let event =
            drag_event_for_window(app.current_event(), &win).ok_or(ExternalError::Ignored)?;
        // SAFETY: `win` is a live main-thread `NSWindow`; `isMovable` returns `BOOL`.
        let movable: BOOL = unsafe { msg_send![&*win, isMovable] };
        let win_num = win.window_number();
        let start_mouse_pt = if win_num > 0 && event.window_number() == win_num {
            win.convert_point_to_screen(event.location_in_window())
        } else {
            NSEvent::mouse_location()
        };
        let start_mouse = (start_mouse_pt.x, start_mouse_pt.y);
        let origin = win.frame().origin;
        let start_origin = (origin.x, origin.y);
        let can_fallback = from_objc_bool(movable)
            && !win.style_mask().contains(NSWindowStyleMask::FullScreen)
            && point_finite(start_mouse)
            && point_finite(start_origin);
        if can_fallback {
            let view_addr = self.view().as_ptr().addr();
            let observer = WillMoveObserver::install(&win, view_addr);
            let prev_observer = WINDOW_DRAG.with(|cell| {
                let mut st = cell.borrow_mut();
                st.fallback = FallbackDrag::AwaitingNative {
                    view_addr,
                    start_mouse,
                    start_origin,
                    drags: 0,
                };
                st.last_manual_motion = None;
                st.will_move_observer.replace(observer)
            });
            drop(prev_observer);
        }
        // SAFETY: `win` and `event` are live AppKit objects on the main thread.
        unsafe {
            let (): () = msg_send![&*win, performWindowDragWithEvent: event.as_ptr()];
        }
        if can_fallback {
            let after = win.frame().origin;
            if (NSEvent::pressed_mouse_buttons() & 1) == 0
                || point_dist((after.x, after.y), start_origin) > FALLBACK_NATIVE_MOVE_EPS_PT
            {
                clear_fallback_drag();
            }
        }
        Ok(())
    }
}
