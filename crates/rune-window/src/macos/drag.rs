//! macOS client-initiated window dragging and fallback tracking when WindowServer declines
//! `-[NSWindow performWindowDragWithEvent:]`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ptr;

use rune_objc::app_kit::{
    NSApplication, NSEvent, NSEventType, NSScreen, NSView, NSWindow, NSWindowStyleMask,
};
use rune_objc::{BOOL, NSPoint, NSRect, Retained, from_objc_bool, msg_send};

use super::objc::retain_obj;
use super::view::RuneView;
use super::window_delegate::RuneWindowDelegate;
use crate::event_loop::ExternalError;

const FALLBACK_DRAG_SLOP_PT: f64 = 3.0;
const FALLBACK_DRAG_WAIT_EVENTS: u8 = 3;
const FALLBACK_NATIVE_MOVE_EPS_PT: f64 = 0.5;
const FALLBACK_NATIVE_TAKEOVER_PT: f64 = 2.0;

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

struct WindowDragState {
    last_left_down: Option<Retained<NSEvent>>,
    fallback: FallbackDrag,
}

impl WindowDragState {
    const fn new() -> Self {
        Self { last_left_down: None, fallback: FallbackDrag::Idle }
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

/// Records the latest `LeftMouseDown` event so deferred `drag_window()` calls still hand AppKit
/// the originating press event, and clears any stale fallback drag.
pub(crate) fn note_left_mouse_down(event: &NSEvent) {
    let retained = retain_obj::<NSEvent>(event);
    WINDOW_DRAG.with(|cell| {
        let mut st = cell.borrow_mut();
        st.last_left_down = Some(retained);
        st.fallback = FallbackDrag::Idle;
    });
}

/// Clears the retained `LeftMouseDown` event and any active fallback window drag on release.
pub(crate) fn note_left_mouse_up() {
    WINDOW_DRAG.with(|cell| {
        let mut st = cell.borrow_mut();
        st.last_left_down = None;
        st.fallback = FallbackDrag::Idle;
    });
}

fn clear_fallback_drag() {
    WINDOW_DRAG.with(|cell| cell.borrow_mut().fallback = FallbackDrag::Idle);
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
    let mouse = NSEvent::mouse_location();
    let frame = win.frame();
    let (next, action) = step_fallback_drag(
        state,
        view_addr,
        (mouse.x, mouse.y),
        (frame.origin.x, frame.origin.y),
    );
    WINDOW_DRAG.with(|cell| cell.borrow_mut().fallback = next);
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
            if point_finite((constrained.origin.x, constrained.origin.y)) {
                // SAFETY: `win` is a live main-thread `NSWindow` and `constrained.origin` is finite.
                unsafe {
                    let (): () = msg_send![&*win, setFrameOrigin: constrained.origin];
                }
                let actual = win.frame().origin;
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
            WINDOW_DRAG.with(|cell| {
                cell.borrow_mut().fallback = FallbackDrag::AwaitingNative {
                    view_addr,
                    start_mouse,
                    start_origin,
                    drags: 0,
                };
            });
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
