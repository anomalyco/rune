use super::session::{
    Ivars, PassthroughState, SessionPhase, hold_mouse_passthrough_on,
};
use super::{arm_panel_passthrough, should_pass_through_panel, window_ignores_mouse_events};
use crate::drag_out::DragOutcome;
use rune_objc::app_kit::{
    NSApplication, NSBackingStoreType, NSDragOperation, NSWindow, NSWindowStyleMask,
};
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, NSPoint, NSRect, NSSize, Retained, class, msg_send, objc_bool};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, atomic::AtomicBool};

#[test]
fn passthrough_applies_only_to_live_external_drags_from_hit_testable_nonactivating_panels() {
    let panel = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let titled_panel =
        NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::NonactivatingPanel;

    assert!(should_pass_through_panel(
        SessionPhase::Active,
        NSWindowStyleMask::NonactivatingPanel,
        false,
        false,
    ));
    assert!(should_pass_through_panel(SessionPhase::Active, panel, false, false));
    assert!(should_pass_through_panel(SessionPhase::Active, titled_panel, false, false));
    assert!(should_pass_through_panel(SessionPhase::Escaped, panel, false, false));

    // Ended sessions, in-app drags, already click-through panels, and ordinary windows stay put.
    assert!(!should_pass_through_panel(SessionPhase::Ended, panel, false, false));
    assert!(!should_pass_through_panel(SessionPhase::Active, panel, true, false));
    assert!(!should_pass_through_panel(SessionPhase::Active, panel, false, true));
    assert!(!should_pass_through_panel(
        SessionPhase::Active,
        NSWindowStyleMask::Titled,
        false,
        false,
    ));
    assert!(!should_pass_through_panel(
        SessionPhase::Active,
        NSWindowStyleMask::Borderless,
        false,
        false,
    ));
    assert!(!should_pass_through_panel(
        SessionPhase::Active,
        NSWindowStyleMask::empty(),
        false,
        false,
    ));
}

#[test]
fn passthrough_state_holds_matching_live_window_and_tracks_latest_restore_value() {
    let mut state = PassthroughState {
        window_addr: 0x1000,
        restore_ignores_mouse: false,
    };

    // Unrelated window is not held and does not overwrite the restore value.
    assert!(!state.hold(SessionPhase::Active, 0x2000, true));
    assert!(!state.restore_ignores_mouse);

    // Matching window stays held across Active and Escaped, tracking mid-drag updates.
    assert!(state.hold(SessionPhase::Active, 0x1000, false));
    assert!(!state.restore_ignores_mouse);
    assert!(state.hold(SessionPhase::Active, 0x1000, true));
    assert!(state.restore_ignores_mouse);
    assert!(state.hold(SessionPhase::Escaped, 0x1000, false));
    assert!(!state.restore_ignores_mouse);

    // Once ended, the hold releases and ignores further updates.
    assert!(!state.hold(SessionPhase::Ended, 0x1000, true));
    assert!(!state.restore_ignores_mouse);
}

fn make_deferred_window(is_panel: bool, style: NSWindowStyleMask) -> Retained<NSWindow> {
    let cls = if is_panel {
        class!(NSPanel)
    } else {
        class!(NSWindow)
    };
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(120.0, 80.0));
    // SAFETY: Caller verified the macOS main thread and initialized `NSApplication`;
    // `initWithContentRect:styleMask:backing:defer:` returns a `+1` retained window/panel.
    let raw: *mut NSWindow = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let obj: *mut AnyObject = msg_send![
            alloc,
            initWithContentRect: rect,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: objc_bool(true),
        ];
        obj.cast()
    };
    // SAFETY: `raw` is `+1` retained per the `init` method family.
    let window = unsafe { Retained::from_retained(raw) }.expect("deferred window init failed");
    // SAFETY: `window` is a freshly created `NSWindow` owned by `Retained` on the main thread.
    unsafe { window.set_released_when_closed(false) };
    window
}

fn make_ivars(
    passthrough: Option<super::session::PanelPassthrough>,
    done: impl FnOnce(DragOutcome) + 'static,
) -> Ivars {
    Ivars {
        done: RefCell::new(Some(Box::new(done))),
        mask: Cell::new(NSDragOperation::Copy),
        within_app: Cell::new(false),
        muted: RefCell::default(),
        passthrough: RefCell::new(passthrough),
        phase: Cell::new(SessionPhase::Active),
        cancelled: Arc::new(AtomicBool::new(false)),
        monitor: RefCell::default(),
        session: RefCell::default(),
        origin_view: Cell::new(0),
        bounds: Cell::new([0.0; 4]),
        press: Cell::new((0.0, 0.0)),
        backing: Cell::new(None),
    }
}

#[test]
fn nonactivating_panel_passthrough_arms_holds_and_restores_on_main_thread() {
    if !NSThread::is_main_thread() {
        return;
    }
    // SAFETY: Verified on the macOS main thread above.
    let _app = unsafe { NSApplication::shared_application() };
    let panel_style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel = make_deferred_window(true, panel_style);
    let other = make_deferred_window(true, panel_style);
    let ordinary = make_deferred_window(false, NSWindowStyleMask::Titled);

    // Ordinary windows, within_app drags, and ended sessions are untouched.
    assert!(arm_panel_passthrough(ordinary.clone(), SessionPhase::Active, false).is_none());
    assert!(!window_ignores_mouse_events(&ordinary));
    assert!(arm_panel_passthrough(panel.clone(), SessionPhase::Active, true).is_none());
    assert!(!window_ignores_mouse_events(&panel));
    assert!(arm_panel_passthrough(panel.clone(), SessionPhase::Ended, false).is_none());
    assert!(!window_ignores_mouse_events(&panel));

    // Already click-through panels are left alone.
    panel.set_ignores_mouse_events(true);
    assert!(arm_panel_passthrough(panel.clone(), SessionPhase::Active, false).is_none());
    assert!(window_ignores_mouse_events(&panel));
    panel.set_ignores_mouse_events(false);

    // 1. Normal finish restores `ignoresMouseEvents = false` before invoking `done`.
    let armed = arm_panel_passthrough(panel.clone(), SessionPhase::Active, false)
        .expect("non-activating panel should arm passthrough");
    assert!(window_ignores_mouse_events(&panel));
    let observed_in_done = Rc::new(Cell::new(None));
    let seen = Rc::clone(&observed_in_done);
    let panel_in_done = panel.clone();
    let iv = Rc::new(make_ivars(Some(armed), move |_| {
        seen.set(Some(window_ignores_mouse_events(&panel_in_done)));
    }));
    let slot = RefCell::new(Some(Rc::clone(&iv)));
    assert!(hold_mouse_passthrough_on(&slot, &panel, false));
    assert!(!hold_mouse_passthrough_on(&slot, &other, false));
    iv.finish(NSDragOperation::Copy);
    assert_eq!(observed_in_done.get(), Some(false));
    assert!(!window_ignores_mouse_events(&panel));
    assert!(!hold_mouse_passthrough_on(&slot, &panel, false));

    // 2. Mid-drag update to `desired_ignore = true` (e.g. overlay hide/region exit) is preserved.
    let armed = arm_panel_passthrough(panel.clone(), SessionPhase::Active, false).unwrap();
    let iv = Rc::new(make_ivars(Some(armed), |_| {}));
    let slot = RefCell::new(Some(Rc::clone(&iv)));
    assert!(hold_mouse_passthrough_on(&slot, &panel, true));
    iv.finish(NSDragOperation::None);
    assert!(window_ignores_mouse_events(&panel));
    panel.set_ignores_mouse_events(false);

    // 3. Stale cancel and Drop both restore `ignoresMouseEvents = false`.
    let armed = arm_panel_passthrough(panel.clone(), SessionPhase::Active, false).unwrap();
    assert!(window_ignores_mouse_events(&panel));
    let iv = make_ivars(Some(armed), |_| {});
    iv.cancel_stale();
    assert!(!window_ignores_mouse_events(&panel));

    let armed = arm_panel_passthrough(panel.clone(), SessionPhase::Active, false).unwrap();
    assert!(window_ignores_mouse_events(&panel));
    drop(make_ivars(Some(armed), |_| {}));
    assert!(!window_ignores_mouse_events(&panel));
}
