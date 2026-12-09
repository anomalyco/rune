//! Live macOS AppKit tests for `RuneNativeViewClip::performKeyEquivalent:` gating.
//!
//! Runs on the process's real main thread via [`crate::testing::on_main`] against an offscreen
//! `NSWindow` (`defer: true`) without opening any visible GUI window.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::{ClassType, DefinedClass, MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSResponder,
    NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSPoint, NSString};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::system_material::PresentFlag;
use crate::{Env, NativeView, Runtime, el};

use super::NativeViews;

fn ns_view(slot: &NativeView) -> Retained<NSView> {
    let ptr = match slot.window_handle() {
        Ok(h) => match h.as_raw() {
            RawWindowHandle::AppKit(ak) => ak.ns_view.as_ptr().cast::<NSView>(),
            other => panic!("expected AppKit window handle, got {other:?}"),
        },
        Err(err) => panic!("expected live AppKit window handle on main thread, got {err:?}"),
    };
    // SAFETY: `slot` owns a live `ContainerView` (`NSView`) on the main thread while borrowed.
    unsafe { Retained::retain(ptr) }.unwrap_or_else(|| panic!("null AppKit NSView pointer"))
}

objc2::define_class!(
    /// Focusable offscreen `NSView` standing in for Rune's winit content view.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewKeyEquivRoot"]
    #[ivars = ()]
    struct KeyEquivRootView;

    impl KeyEquivRootView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeKeyView))]
        fn can_become_key_view(&self) -> bool {
            true
        }
    }
);

struct KeyEquivIvars {
    calls: Cell<usize>,
    focusable: bool,
}

objc2::define_class!(
    /// Offscreen `NSView` that counts and consumes `performKeyEquivalent:` calls, simulating an
    /// embedded `WKWebView` / `NSTextView` / `PDFView` handling `Cmd+*` shortcuts.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewKeyEquivSpy"]
    #[ivars = KeyEquivIvars]
    struct KeyEquivSpyView;

    impl KeyEquivSpyView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            self.ivars().focusable
        }

        #[unsafe(method(canBecomeKeyView))]
        fn can_become_key_view(&self) -> bool {
            self.ivars().focusable
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, _event: &NSEvent) -> bool {
            self.ivars().calls.set(self.ivars().calls.get() + 1);
            true
        }
    }
);

fn make_spy_view(
    mtm: MainThreadMarker,
    frame: [f64; 4],
    focusable: bool,
) -> Retained<KeyEquivSpyView> {
    let rect = CGRect {
        origin: CGPoint { x: frame[0], y: frame[1] },
        size: CGSize { width: frame[2], height: frame[3] },
    };
    // SAFETY: `mtm` proves AppKit main thread; `initWithFrame:` immediately follows `set_ivars`.
    unsafe {
        msg_send![
            super(mtm.alloc::<KeyEquivSpyView>().set_ivars(KeyEquivIvars {
                calls: Cell::new(0),
                focusable,
            })),
            initWithFrame: rect
        ]
    }
}

struct OffscreenWindow {
    window: Retained<NSWindow>,
    root: Retained<KeyEquivRootView>,
}

impl OffscreenWindow {
    fn new(mtm: MainThreadMarker, w: f64, h: f64) -> Self {
        let _app = NSApplication::sharedApplication(mtm);
        let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
        // SAFETY: `mtm` proves AppKit main thread; `initWithFrame:` immediately follows `set_ivars`.
        let root: Retained<KeyEquivRootView> = unsafe {
            msg_send![super(mtm.alloc::<KeyEquivRootView>().set_ivars(())), initWithFrame: rect]
        };
        // SAFETY: `defer: true` creates an offscreen window without ordering it front;
        // `setReleasedWhenClosed(false)` prevents double-release when `Retained` drops.
        let window = unsafe {
            let win = NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                rect,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                true,
            );
            win.setReleasedWhenClosed(false);
            win
        };
        window.setAutorecalculatesKeyViewLoop(false);
        window.setContentView(Some(root.as_super()));
        let _accepted = window.makeFirstResponder(Some(root.as_super().as_super()));
        Self { window, root }
    }

    fn root_view(&self) -> &NSView {
        self.root.as_super()
    }

    fn root_ptr(&self) -> Option<*const NSResponder> {
        Some(ptr::from_ref(self.root.as_super().as_super()))
    }

    fn first_responder(&self) -> Option<*const NSResponder> {
        self.window.firstResponder().map(|r| Retained::as_ptr(&r))
    }
}

impl Drop for OffscreenWindow {
    fn drop(&mut self) {
        self.window.close();
    }
}

fn make_cmd_key_event(
    window: &NSWindow,
    chars: &str,
    key_code: u16,
    shift: bool,
) -> Retained<NSEvent> {
    let s = NSString::from_str(chars);
    let mut flags = NSEventModifierFlags::Command;
    if shift {
        flags |= NSEventModifierFlags::Shift;
    }
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::new(0.0, 0.0),
        flags,
        0.0,
        window.windowNumber(),
        None,
        &s,
        &s,
        false,
        key_code,
    )
    .expect("synthetic Cmd key NSEvent")
}

fn send_key_equivalent(view: &NSView, event: &NSEvent) -> bool {
    // SAFETY: main-thread AppKit `NSView::performKeyEquivalent:` call with a live `NSEvent`.
    unsafe { msg_send![view, performKeyEquivalent: event] }
}

fn pump_focus<S: 'static>(rt: &mut Runtime<S>, host: &NativeViews) {
    if let Some(cmd) = rt.core_mut().take_native_view_focus_command() {
        host.schedule_focus(cmd);
    }
    host.flush_pending_focus();
    let events = host.take_focus_events();
    if !events.is_empty() {
        let (core, mut app) = rt.split_mut();
        let _changed = core.apply_native_view_focus_events(&mut app, events);
    }
    if let Some(cmd) = rt.core_mut().take_native_view_focus_command() {
        host.schedule_focus(cmd);
        host.flush_pending_focus();
    }
}

#[test]
fn perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused() {
    crate::testing::on_main();
}

fn perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused_on_main(
    mtm: MainThreadMarker,
) {
    struct State {
        a: NativeView,
        b: NativeView,
        inert_a: bool,
        show_a: bool,
    }

    let slot_a = NativeView::new();
    let slot_b = NativeView::new();
    let clip_a = slot_a.inner.backend.clip_view().expect("clip a");
    let before_a = slot_a.inner.backend.before_stop_view().expect("before stop a");
    let child_a = make_spy_view(mtm, [0.0, 0.0, 80.0, 40.0], true);
    let child_b = make_spy_view(mtm, [0.0, 0.0, 80.0, 40.0], true);
    ns_view(&slot_a).addSubview(child_a.as_super());
    ns_view(&slot_b).addSubview(child_b.as_super());

    let win = OffscreenWindow::new(mtm, 300.0, 200.0);
    let mut rt = Runtime::new(
        State { a: slot_a.clone(), b: slot_b.clone(), inert_a: false, show_a: true },
        |s, _| {
            let mut root = el().size(300.0, 200.0);
            if s.show_a {
                let mut ea = el().key("a").absolute(10.0, 10.0).size(80.0, 40.0).native_view(&s.a);
                if s.inert_a {
                    ea = el().inert().child(ea);
                }
                root = root.child(ea);
            }
            root.child(el().key("b").absolute(110.0, 10.0).size(80.0, 40.0).native_view(&s.b))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    let cmd_c = make_cmd_key_event(&win.window, "c", 8, false);

    // Unfocused (firstResponder is Rune's content view): neither native view consumes Cmd+C.
    assert_eq!(win.first_responder(), win.root_ptr());
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(child_a.ivars().calls.get(), 0);
    assert_eq!(child_b.ivars().calls.get(), 0);

    // Focused interactive slot_a forwards Cmd+C to child_a without waking sibling slot_b.
    assert!(win.window.makeFirstResponder(Some(child_a.as_super().as_super())));
    assert!(send_key_equivalent(win.root_view(), &cmd_c));
    assert_eq!(child_a.ivars().calls.get(), 1);
    assert_eq!(child_b.ivars().calls.get(), 0);

    // Focused sibling slot_b receives Cmd+C without earlier-mounted slot_a hijacking it.
    assert!(win.window.makeFirstResponder(Some(child_b.as_super().as_super())));
    assert!(send_key_equivalent(win.root_view(), &cmd_c));
    assert_eq!(child_a.ivars().calls.get(), 1);
    assert_eq!(child_b.ivars().calls.get(), 1);

    // El::inert suppresses performKeyEquivalent: immediately, even before deferred reclaim runs.
    assert!(win.window.makeFirstResponder(Some(child_a.as_super().as_super())));
    rt.state.inert_a = true;
    rt.invalidate();
    rt.frame(0.016);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(child_a.ivars().calls.get(), 1);
    assert_eq!(child_b.ivars().calls.get(), 1);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());

    // Restore interactivity, then hide/unmount slot_a while focused (before deferred reclaim).
    rt.state.inert_a = false;
    rt.invalidate();
    rt.frame(0.032);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(win.window.makeFirstResponder(Some(child_a.as_super().as_super())));
    rt.state.show_a = false;
    rt.invalidate();
    rt.frame(0.048);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(clip_a.isHidden());
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(child_a.ivars().calls.get(), 1);

    // Re-show slot_a: focusing a TabStopView sentinel must not forward into ContainerView.
    rt.state.show_a = true;
    rt.invalidate();
    rt.frame(0.064);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(win.window.makeFirstResponder(Some(before_a.as_super())));
    assert!(!send_key_equivalent(win.root_view(), &cmd_c));
    assert_eq!(child_a.ivars().calls.get(), 1);

    // Detached clip view (no window) returns false.
    host.detach_all();
    assert!(!send_key_equivalent(&clip_a, &cmd_c));
    assert_eq!(child_a.ivars().calls.get(), 1);
}

#[test]
fn perform_key_equivalent_allows_focused_nstextfield_field_editor() {
    crate::testing::on_main();
}

fn perform_key_equivalent_allows_focused_nstextfield_field_editor_on_main(mtm: MainThreadMarker) {
    let panel = NSView::initWithFrame(
        mtm.alloc(),
        CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 160.0, height: 60.0 } },
    );
    let tf = NSTextField::initWithFrame(
        mtm.alloc(),
        CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 160.0, height: 28.0 } },
    );
    tf.setEditable(true);
    tf.setSelectable(true);
    let spy = make_spy_view(mtm, [0.0, 30.0, 160.0, 28.0], false);
    panel.addSubview(tf.as_super().as_super());
    panel.addSubview(spy.as_super());

    let slot = NativeView::new();
    ns_view(&slot).addSubview(&panel);

    let win = OffscreenWindow::new(mtm, 260.0, 120.0);
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| el().size(260.0, 120.0).child(el().key("tf").size(160.0, 60.0).native_view(s)),
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    let cmd_shift_k = make_cmd_key_event(&win.window, "k", 40, true);

    // Unfocused: field editor is not active, so ClipView blocks key equivalents.
    assert!(!send_key_equivalent(win.root_view(), &cmd_shift_k));
    assert_eq!(spy.ivars().calls.get(), 0);

    // Focused NSTextField (field editor holds firstResponder): ClipView forwards to super.
    rt.update(|_, tx| tx.focus("tf", true));
    rt.frame(0.016);
    pump_focus(&mut rt, &host);
    assert!(host.has_hosted_first_responder());
    assert!(send_key_equivalent(win.root_view(), &cmd_shift_k));
    assert_eq!(spy.ivars().calls.get(), 1);

    // Blurred back to Rune: ClipView stops forwarding key equivalents again.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.032);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());
    assert!(!send_key_equivalent(win.root_view(), &cmd_shift_k));
    assert_eq!(spy.ivars().calls.get(), 1);

    host.detach_all();
}

crate::testing::register_main_thread_tests! {
    perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused => perform_key_equivalent_gates_unfocused_inert_hidden_and_forwards_focused_on_main,
    perform_key_equivalent_allows_focused_nstextfield_field_editor => perform_key_equivalent_allows_focused_nstextfield_field_editor_on_main,
}
