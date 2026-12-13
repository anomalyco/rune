//! Live macOS AppKit (`NSView`) tests for [`NativeView`] and [`macos::NativeViews`].
//!
//! Runs on the process's real main thread via [`crate::testing::on_main`] against offscreen
//! `NSView` parents without opening any visible GUI window.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType, MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSBackingStoreType, NSResponder, NSTextField, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSObject;
use winit::raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle};

use crate::system_material::PresentFlag;
use crate::{Color, Env, NativeView, NativeViewPlacement, Runtime, ScrollSpec, col, el};

use super::macos::NativeViews;

fn make_offscreen_nsview(mtm: MainThreadMarker, w: f64, h: f64) -> Retained<NSView> {
    let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
    let view = NSView::initWithFrame(mtm.alloc(), frame);
    view.setWantsLayer(true);
    view
}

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

fn read_frame(view: &NSView) -> [f64; 4] {
    let r = view.frame();
    [r.origin.x, r.origin.y, r.size.width, r.size.height]
}

#[test]
fn off_main_thread_slot_is_unbacked_and_safe() {
    if MainThreadMarker::new().is_some() {
        // When run directly on main thread, skip the worker-thread assertion.
        return;
    }
    let slot = NativeView::new();
    assert!(!slot.is_backed());
    assert!(!slot.in_window());
    assert!(!slot.has_subviews());
    assert!(matches!(slot.window_handle(), Err(HandleError::Unavailable)));
}

#[test]
fn container_creation_clone_sharing_and_child_autosize() {
    crate::testing::on_main();
}

fn container_creation_clone_sharing_and_child_autosize_on_main(mtm: MainThreadMarker) {
    let slot = NativeView::new();
    let clone = slot.clone();
    assert!(slot.is_backed());
    assert!(!slot.in_window(), "fresh offscreen slot is not in an NSWindow");
    assert!(!slot.has_subviews());

    let p1 = ns_view(&slot);
    let p2 = ns_view(&clone);
    assert!(ptr::eq(&*p1, &*p2), "clones must expose the exact same NSView container");

    // Adding a child NSView flips `has_subviews()` and sizes it to the container's bounds.
    let child = make_offscreen_nsview(mtm, 10.0, 10.0);
    p1.addSubview(&child);
    assert!(slot.has_subviews());

    let root = make_offscreen_nsview(mtm, 400.0, 300.0);
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| {
            el().size(400.0, 300.0).child(
                el().absolute(20.0, 40.0)
                    .size(180.0, 90.0)
                    .radius(12.0)
                    .continuous_corners()
                    .opacity(0.6)
                    .native_view(s),
            )
        },
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), rt.window_scale());

    let clip = slot.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip view"));
    assert_eq!(read_frame(&clip), [20.0, 40.0, 180.0, 90.0]);
    assert_eq!(read_frame(&p1), [0.0, 0.0, 180.0, 90.0]);
    assert_eq!(
        read_frame(&child),
        [0.0, 0.0, 180.0, 90.0],
        "child subview must auto-resize to fill container bounds"
    );

    assert!(!clip.isHidden());
    assert!((clip.alphaValue() - 0.6).abs() < 1e-4);
    // SAFETY: live main-thread `CALayer` property queries on `ContainerView`'s backing layer.
    unsafe {
        let layer: *mut AnyObject = msg_send![&*p1, layer];
        let radius: f64 = msg_send![layer, cornerRadius];
        let masks: bool = msg_send![layer, masksToBounds];
        assert!((radius - 12.0).abs() < 1e-4);
        assert!(masks);
    }

    host.detach_all();
}

#[test]
fn scroll_clip_keeps_full_child_size_and_shifts_inner_origin() {
    crate::testing::on_main();
}

fn scroll_clip_keeps_full_child_size_and_shifts_inner_origin_on_main(mtm: MainThreadMarker) {
    let slot = NativeView::new();
    let container = ns_view(&slot);
    let child = make_offscreen_nsview(mtm, 1.0, 1.0);
    container.addSubview(&child);

    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| {
            col().size(200.0, 100.0).scroll(ScrollSpec::default()).child(
                col().w_full()
                    .child(el().size(120.0, 40.0))
                    .child(el().size(120.0, 100.0).native_view(s))
                    .child(el().size(120.0, 80.0)),
            )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let root = make_offscreen_nsview(mtm, 200.0, 100.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), 1.0);

    let clip = slot.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip view"));
    // Visible [40..100], full height stays 100.
    assert_eq!(read_frame(&clip), [0.0, 40.0, 120.0, 60.0]);
    assert_eq!(read_frame(&container), [0.0, 0.0, 120.0, 100.0]);
    assert_eq!(read_frame(&child), [0.0, 0.0, 120.0, 100.0]);

    // Scroll down 65pt -> element rect y = -25, clip [0..75], inner origin y = -25, full size preserved.
    rt.wheel(50.0, 50.0, -65.0);
    rt.frame(0.016);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    assert_eq!(read_frame(&clip), [0.0, 0.0, 120.0, 75.0]);
    assert_eq!(read_frame(&container), [0.0, -25.0, 120.0, 100.0]);
    assert_eq!(read_frame(&child), [0.0, 0.0, 120.0, 100.0]);

    host.detach_all();
}

#[test]
fn inert_hit_test_unmount_hide_reparent_and_drop_teardown() {
    crate::testing::on_main();
}

fn inert_hit_test_unmount_hide_reparent_and_drop_teardown_on_main(mtm: MainThreadMarker) {
    struct State {
        slot: Option<NativeView>,
        inert: bool,
        shown: bool,
    }
    let slot = NativeView::new();
    let container = ns_view(&slot);
    let clip = slot.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip view"));
    let child = make_offscreen_nsview(mtm, 10.0, 10.0);
    container.addSubview(&child);

    let mut rt = Runtime::new(
        State { slot: Some(slot.clone()), inert: false, shown: true },
        |s, _| {
            let mut r = el().size(200.0, 200.0);
            if s.shown
                && let Some(nv) = &s.slot
            {
                let mut h = el().absolute(10.0, 10.0).size(80.0, 60.0).native_view(nv);
                if s.inert {
                    h = el().inert().child(h);
                }
                r = r.child(h);
            }
            r
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let root_a = make_offscreen_nsview(mtm, 200.0, 200.0);
    let mut host_a = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host_a.sync_into_view(&root_a, rt.native_views(), 1.0);
    let host_a_view = host_a.host_view().unwrap_or_else(|| panic!("missing host view"));

    // Interactive: `root_a` is an unflipped NSView (height 200), so top-left y=25 inside flipped
    // `host_a` is bottom-left y=175 in `root_a`'s coordinate space; inside `host_a` itself, `clip`
    // takes top-left coordinates directly.
    let inside_host = host_a_view.hitTest(CGPoint { x: 25.0, y: 175.0 });
    let inside_clip = clip.hitTest(CGPoint { x: 25.0, y: 25.0 });
    let outside_host = host_a_view.hitTest(CGPoint { x: 25.0, y: 25.0 });
    assert_eq!(inside_host.as_deref().map(ptr::from_ref), Some(ptr::from_ref(&*child)));
    assert_eq!(inside_clip.as_deref().map(ptr::from_ref), Some(ptr::from_ref(&*child)));
    assert!(outside_host.is_none());

    // Inert: stays visible, hitTest returns nil, accessibilityIsIgnored == true.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.016);
    host_a.sync_into_view(&root_a, rt.native_views(), 1.0);
    assert!(!clip.isHidden(), "inert must keep native view visible");
    assert!(
        host_a_view.hitTest(CGPoint { x: 25.0, y: 175.0 }).is_none(),
        "inert must suppress hitTest: via host"
    );
    assert!(
        clip.hitTest(CGPoint { x: 25.0, y: 25.0 }).is_none(),
        "inert must suppress hitTest: via clip"
    );
    // SAFETY: main-thread query of legacy `accessibilityIsIgnored` override on live `ClipView`.
    let ignored: bool = unsafe { msg_send![&*clip, accessibilityIsIgnored] };
    assert!(ignored, "inert must ignore accessibility");

    // Unmount element: clip is hidden but remains attached to host_a.
    rt.state.shown = false;
    rt.invalidate();
    rt.frame(0.032);
    host_a.sync_into_view(&root_a, rt.native_views(), 1.0);
    assert!(clip.isHidden(), "unmounting element must hide clip view");
    // SAFETY: `clip` and its `host_a` superview are both retained live on the main thread.
    let sup = unsafe { clip.superview() };
    assert_eq!(
        sup.as_deref().map(ptr::from_ref),
        Some(ptr::from_ref(&*host_a_view)),
        "unmounting must keep clip attached for in_window()"
    );

    // Remount into host_b: closing host_a must not detach or hide clip inside host_b.
    rt.state.inert = false;
    rt.state.shown = true;
    rt.invalidate();
    rt.frame(0.048);
    let root_b = make_offscreen_nsview(mtm, 200.0, 200.0);
    let mut host_b = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host_b.sync_into_view(&root_b, rt.native_views(), 1.0);
    let host_b_view = host_b.host_view().unwrap_or_else(|| panic!("missing host_b view"));
    host_a.detach_all();
    assert!(!clip.isHidden());
    // SAFETY: `clip` is still owned by `slot` and retained inside `host_b`.
    let sup = unsafe { clip.superview() };
    assert_eq!(sup.as_deref().map(ptr::from_ref), Some(ptr::from_ref(&*host_b_view)));

    // Dropping the last strong NativeView clone detaches clip immediately and host_b prunes it.
    drop(clip);
    drop(container);
    let weak = slot.downgrade();
    rt.state.slot = None;
    rt.invalidate();
    rt.frame(0.064);
    drop(slot);
    assert_eq!(weak.strong_count(), 0);
    assert_eq!(
        host_b_view.subviews().count(),
        0,
        "dropping last NativeView clone must remove clip from superview"
    );
    host_b.sync_into_view(&root_b, &[], 1.0);
    assert_eq!(host_b.tracked_len(), 0);
    host_b.detach_all();
}

#[test]
fn z_order_reorders_subviews_to_match_paint_order() {
    crate::testing::on_main();
}

fn z_order_reorders_subviews_to_match_paint_order_on_main(mtm: MainThreadMarker) {
    let a = NativeView::new();
    let b = NativeView::new();
    let clip_a = a.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip a"));
    let clip_b = b.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip b"));

    let mut rt = Runtime::new(
        (a.clone(), b.clone(), false),
        |s, _| {
            let ea = el().key("a").absolute(0.0, 0.0).size(60.0, 60.0).native_view(&s.0);
            let ea = if s.2 { ea.raise() } else { ea };
            el().size(200.0, 200.0)
                .child(ea)
                .child(el().key("b").absolute(10.0, 10.0).size(60.0, 60.0).native_view(&s.1))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let root = make_offscreen_nsview(mtm, 200.0, 200.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), 1.0);
    let host_view = host.host_view().unwrap_or_else(|| panic!("missing host"));

    let order = || -> Vec<*const NSView> {
        let subs = host_view.subviews();
        (0..subs.count()).map(|i| Retained::as_ptr(&subs.objectAtIndex(i))).collect()
    };
    assert_eq!(order(), vec![Retained::as_ptr(&clip_a), Retained::as_ptr(&clip_b)]);

    rt.state.2 = true;
    rt.invalidate();
    rt.frame(0.016);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    assert_eq!(order(), vec![Retained::as_ptr(&clip_b), Retained::as_ptr(&clip_a)]);

    host.detach_all();
}

objc2::define_class!(
    /// Focusable offscreen `NSView` used as simulated Rune content view and hosted key views.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[name = "RuneNativeViewTestFocusable"]
    #[ivars = ()]
    struct FocusableTestView;

    impl FocusableTestView {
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

fn make_focusable_view(mtm: MainThreadMarker, frame: [f64; 4]) -> Retained<FocusableTestView> {
    let rect = CGRect {
        origin: CGPoint { x: frame[0], y: frame[1] },
        size: CGSize { width: frame[2], height: frame[3] },
    };
    // SAFETY: `mtm` proves AppKit main thread; `initWithFrame:` immediately follows `set_ivars`.
    unsafe {
        msg_send![super(mtm.alloc::<FocusableTestView>().set_ivars(())), initWithFrame: rect]
    }
}

/// Offscreen, never-ordered-front `NSWindow` (`defer: true`) safe for headless SSH test runs.
struct OffscreenWindow {
    window: Retained<NSWindow>,
    root: Retained<FocusableTestView>,
}

impl OffscreenWindow {
    fn new(mtm: MainThreadMarker, w: f64, h: f64) -> Self {
        let _app = NSApplication::sharedApplication(mtm);
        let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
        let root = make_focusable_view(mtm, [0.0, 0.0, w, h]);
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

fn focused_key_mac<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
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
fn keyboard_tab_forward_reverse_internal_and_exit_back_to_rune() {
    crate::testing::on_main();
}

fn keyboard_tab_forward_reverse_internal_and_exit_back_to_rune_on_main(mtm: MainThreadMarker) {
    use crate::{Key, KeyEvent, Mods};
    use super::focus::{FocusDir, PlatformFocusEvent};

    let slot = NativeView::new();
    // Sentinels live in `ClipView`, so `ContainerView` reports empty before app adds subviews.
    assert!(!slot.has_subviews());
    let before_stop = slot.inner.backend.before_stop_view().expect("before stop");
    let after_stop = slot.inner.backend.after_stop_view().expect("after stop");
    assert_eq!(read_frame(&before_stop), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(read_frame(&after_stop), [0.0, 0.0, 0.0, 0.0]);
    assert!(before_stop.hitTest(CGPoint { x: 0.0, y: 0.0 }).is_none());
    assert!(after_stop.hitTest(CGPoint { x: 0.0, y: 0.0 }).is_none());
    assert!(!before_stop.isAccessibilityElement());
    // SAFETY: main-thread query of legacy `accessibilityIsIgnored` override on live sentinel.
    let ax_ig_a: bool = unsafe { msg_send![&*after_stop, accessibilityIsIgnored] };
    assert!(ax_ig_a);

    // Build a hosted panel containing two focusable subviews (`field_a`, `field_b`).
    let container = ns_view(&slot);
    let panel = make_offscreen_nsview(mtm, 160.0, 80.0);
    let field_a = make_focusable_view(mtm, [0.0, 0.0, 160.0, 30.0]);
    let field_b = make_focusable_view(mtm, [0.0, 40.0, 160.0, 30.0]);
    let ptr_a = Some(ptr::from_ref(field_a.as_super().as_super()));
    let ptr_b = Some(ptr::from_ref(field_b.as_super().as_super()));
    panel.addSubview(field_a.as_super());
    panel.addSubview(field_b.as_super());
    container.addSubview(&panel);
    assert_eq!(container.subviews().count(), 1, "ContainerView must only contain app-owned subviews");
    assert!(slot.has_subviews());

    let win = OffscreenWindow::new(mtm, 300.0, 200.0);
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| {
            col()
                .size(300.0, 200.0)
                .child(el().key("before").role("button").label("Before").size(80.0, 24.0).focusable(true))
                .child(el().key("host").size(160.0, 80.0).native_view(s))
                .child(el().key("after").role("button").label("After").size(80.0, 24.0).focusable(true))
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    assert!(slot.in_window());
    assert_eq!(win.first_responder(), win.root_ptr());

    // Tab -> before -> host (forward).
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.016);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.032);
    assert_eq!(focused_key_mac(&rt).as_deref(), Some("host"));

    // Scheduling MUST be deferred (never synchronously mutates firstResponder during frame).
    let cmd = rt.core_mut().take_native_view_focus_command().expect("pending Enter Forward");
    host.schedule_focus(cmd);
    assert_eq!(win.first_responder(), win.root_ptr(), "handoff must stay deferred until flush");
    host.flush_pending_focus();
    assert_eq!(win.first_responder(), ptr_a, "forward Tab must focus first key view");
    let evs = host.take_focus_events();
    assert!(matches!(evs.as_slice(), [PlatformFocusEvent::Entered { view, .. }] if *view == slot.id()));
    let (core, mut app) = rt.split_mut();
    assert!(core.apply_native_view_focus_events(&mut app, evs));

    // Internal Tab advances `field_a` -> `field_b` without exiting to Rune.
    win.window.selectKeyViewFollowingView(field_a.as_super());
    assert_eq!(win.first_responder(), ptr_b);
    assert!(host.take_focus_events().is_empty(), "internal Tab inside container must not emit exit or click-in");

    // Tab past `field_b` lands on `after` sentinel -> reports TabbedOut(Forward) -> Rune focuses `after` & reclaims.
    win.window.selectKeyViewFollowingView(field_b.as_super());
    let exit_evs = host.take_focus_events();
    assert_eq!(
        exit_evs,
        vec![PlatformFocusEvent::TabbedOut { view: slot.id(), dir: FocusDir::Forward }]
    );
    let (core, mut app) = rt.split_mut();
    assert!(core.apply_native_view_focus_events(&mut app, exit_evs));
    assert_eq!(focused_key_mac(&rt).as_deref(), Some("after"));
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr(), "first responder must return to Rune root view");

    // Shift+Tab from `after` enters `host` Backward -> focuses `field_b` (last key view!).
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.048);
    pump_focus(&mut rt, &host);
    assert_eq!(focused_key_mac(&rt).as_deref(), Some("host"));
    assert_eq!(win.first_responder(), ptr_b, "Shift+Tab must focus last key view");

    // Shift+Tab internally: `field_b` -> `field_a`, then past `field_a` -> `before` button & reclaim.
    win.window.selectKeyViewPrecedingView(field_b.as_super());
    assert_eq!(win.first_responder(), ptr_a);
    win.window.selectKeyViewPrecedingView(field_a.as_super());
    let back_evs = host.take_focus_events();
    assert_eq!(
        back_evs,
        vec![PlatformFocusEvent::TabbedOut { view: slot.id(), dir: FocusDir::Backward }]
    );
    let (core, mut app) = rt.split_mut();
    assert!(core.apply_native_view_focus_events(&mut app, back_evs));
    assert_eq!(focused_key_mac(&rt).as_deref(), Some("before"));
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());

    host.detach_all();
}

#[test]
fn keyboard_reclaim_on_blur_modal_inert_unmount_click_in_and_refusal() {
    crate::testing::on_main();
}

fn keyboard_reclaim_on_blur_modal_inert_unmount_click_in_and_refusal_on_main(mtm: MainThreadMarker) {
    use crate::{TextEdit, TextStyle, text_input};
    use super::focus::PlatformFocusEvent;

    struct State {
        field: TextEdit,
        slot: NativeView,
        modal: bool,
        inert: bool,
        shown: bool,
    }
    let slot = NativeView::new();
    let container = ns_view(&slot);
    let panel = make_offscreen_nsview(mtm, 160.0, 80.0);
    let view_1 = make_focusable_view(mtm, [0.0, 0.0, 80.0, 30.0]);
    let view_2 = make_focusable_view(mtm, [80.0, 0.0, 80.0, 30.0]);
    let ptr_1 = Some(ptr::from_ref(view_1.as_super().as_super()));
    let ptr_2 = Some(ptr::from_ref(view_2.as_super().as_super()));
    // Explicit reversed app key-view chain (`view_2 -> view_1`) must be preserved.
    panel.addSubview(view_1.as_super());
    panel.addSubview(view_2.as_super());
    // SAFETY: `view_1` and `view_2` are both retained siblings inside `panel` for this test.
    unsafe {
        view_2.setNextKeyView(Some(view_1.as_super()));
    }
    container.addSubview(&panel);

    let win = OffscreenWindow::new(mtm, 300.0, 220.0);
    let mut rt = Runtime::new(
        State {
            field: TextEdit::new("abc"),
            slot: slot.clone(),
            modal: false,
            inert: false,
            shown: true,
        },
        |s, _| {
            let mut root = col().size(300.0, 220.0).child(
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("search")
                    .size(160.0, 28.0)
                    .on_edit(|st: &mut State| &mut st.field),
            );
            if s.shown {
                let mut h = el().key("host").size(160.0, 80.0).native_view(&s.slot);
                if s.inert {
                    h = el().inert().child(h);
                }
                root = root.child(h);
            }
            if s.modal {
                root = root.child(
                    el().key("dlg")
                        .size(180.0, 100.0)
                        .modal(true, |_: &mut State| {})
                        .child(el().key("ok").role("button").label("OK").size(60.0, 24.0).focusable(true)),
                );
            }
            root
        },
        (300.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);

    // Programmatic focus enters head of custom chain (`view_2`).
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.016);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), ptr_2, "custom nextKeyView chain head must be entered first");

    // Modal opening hides `clip` and restores first responder to Rune root (even if AppKit resets to window).
    rt.state.modal = true;
    rt.invalidate();
    rt.frame(0.032);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(focused_key_mac(&rt).as_deref(), Some("ok"));
    assert_eq!(win.first_responder(), win.root_ptr(), "modal must reclaim first responder");

    // Closing modal restores focus back to `host`.
    rt.state.modal = false;
    rt.invalidate();
    rt.frame(0.048);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), ptr_2);

    // Toggling `El::inert` reclaims first responder and disables sentinel `canBecomeKeyView`.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.064);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());
    let after_stop = slot.inner.backend.after_stop_view().expect("after stop");
    assert!(!after_stop.canBecomeKeyView(), "inert host must disable sentinel key view");
    rt.state.inert = false;
    rt.invalidate();
    rt.frame(0.080);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);

    // Focus Rune text field, then simulate direct user click into `view_1` (NOT chain head `view_2`).
    rt.update(|_, tx| tx.focus("search", true));
    rt.frame(0.096);
    pump_focus(&mut rt, &host);
    assert!(rt.state.field.focused);
    assert!(win.window.makeFirstResponder(Some(view_1.as_super().as_super())));
    let click_evs = host.take_focus_events();
    assert_eq!(click_evs, vec![PlatformFocusEvent::ClickedIn { view: slot.id() }]);
    let (core, mut app) = rt.split_mut();
    assert!(core.apply_native_view_focus_events(&mut app, click_evs));
    assert!(!rt.state.field.focused, "click-in must blur Rune text field");
    assert_eq!(focused_key_mac(&rt).as_deref(), Some("host"));
    assert_eq!(win.first_responder(), ptr_1, "click-in must keep exact clicked subview focused");

    // Unmounting host while focused restores first responder to Rune root.
    rt.state.shown = false;
    rt.invalidate();
    rt.frame(0.112);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());
    host.detach_all();

    // Non-focusable subview emits `Refused` and leaves first responder on Rune root.
    let plain_slot = NativeView::new();
    let plain_cont = ns_view(&plain_slot);
    let deco = make_offscreen_nsview(mtm, 60.0, 40.0);
    plain_cont.addSubview(&deco);
    let mut rt_plain = Runtime::new(
        plain_slot.clone(),
        |s, _| el().size(200.0, 120.0).child(el().key("deco").size(60.0, 40.0).native_view(s)),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_plain.frame(0.0);
    let mut host_plain = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host_plain.sync_into_view(win.root_view(), rt_plain.native_views(), 1.0);
    rt_plain.update(|_, tx| tx.focus("deco", true));
    rt_plain.frame(0.016);
    let cmd = rt_plain.core_mut().take_native_view_focus_command().expect("Enter");
    host_plain.schedule_focus(cmd);
    host_plain.flush_pending_focus();
    let evs = host_plain.take_focus_events();
    assert!(matches!(evs.as_slice(), [PlatformFocusEvent::Refused { view, .. }] if *view == plain_slot.id()));
    assert_eq!(win.first_responder(), win.root_ptr());
    host_plain.detach_all();
}

#[test]
fn keyboard_nstextfield_field_editor_entry_and_reclaim() {
    crate::testing::on_main();
}

fn keyboard_nstextfield_field_editor_entry_and_reclaim_on_main(mtm: MainThreadMarker) {
    use super::focus::PlatformFocusEvent;

    let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 160.0, height: 28.0 } };
    let tf = NSTextField::initWithFrame(mtm.alloc(), frame);
    tf.setEditable(true);
    tf.setSelectable(true);

    let slot = NativeView::new();
    let container = ns_view(&slot);
    container.addSubview(tf.as_super().as_super());

    let win = OffscreenWindow::new(mtm, 260.0, 120.0);
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| el().size(260.0, 120.0).child(el().key("tf").size(160.0, 28.0).native_view(s)),
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);

    rt.update(|_, tx| tx.focus("tf", true));
    rt.frame(0.016);
    let cmd = rt.core_mut().take_native_view_focus_command().expect("Enter for NSTextField");
    host.schedule_focus(cmd);
    host.flush_pending_focus();
    let evs = host.take_focus_events();
    assert!(
        matches!(evs.as_slice(), [PlatformFocusEvent::Entered { view, .. }] if *view == slot.id()),
        "expected single Entered event without spurious ClickedIn, got {evs:?}"
    );
    let (core, mut app) = rt.split_mut();
    let _ = core.apply_native_view_focus_events(&mut app, evs);
    assert!(host.has_hosted_first_responder(), "NSTextField or its field editor must hold first responder");

    // Blurring in Rune cleanly resigns the field editor and restores Rune's root view.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.032);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());
    assert!(!host.has_hosted_first_responder());

    host.detach_all();
}

#[test]
fn under_host_z_position_subview_order_modal_inert_and_reparent() {
    crate::testing::on_main();
}

fn under_host_z_position_subview_order_modal_inert_and_reparent_on_main(mtm: MainThreadMarker) {
    struct State {
        above: NativeView,
        under: NativeView,
        modal_open: bool,
        swap_under_to_above: bool,
    }
    let above = NativeView::new();
    let under = NativeView::new();
    let tf = NSTextField::initWithFrame(
        mtm.alloc(),
        CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 100.0, height: 28.0 } },
    );
    tf.setEditable(true);
    tf.setSelectable(true);
    ns_view(&under).addSubview(tf.as_super().as_super());
    let above_child = make_offscreen_nsview(mtm, 40.0, 40.0);
    ns_view(&above).addSubview(&above_child);

    let win = OffscreenWindow::new(mtm, 260.0, 180.0);
    let mut rt = Runtime::new(
        State {
            above: above.clone(),
            under: under.clone(),
            modal_open: false,
            swap_under_to_above: false,
        },
        |s, _| {
            let under_el = el().key("under").absolute(10.0, 10.0).size(120.0, 80.0);
            let under_el = if s.swap_under_to_above {
                under_el.native_view(&s.under)
            } else {
                under_el.native_view_under(&s.under)
            };
            let mut root = el()
                .size(260.0, 180.0)
                .child(el().key("above").absolute(140.0, 10.0).size(80.0, 80.0).native_view(&s.above))
                .child(under_el);
            if s.modal_open {
                root = root.child(
                    el().key("modal")
                        .modal(true, |_: &mut State| {})
                        .absolute(20.0, 20.0)
                        .size(200.0, 120.0)
                        .fill(Color { r: 0.15, g: 0.15, b: 0.18, a: 1.0 }),
                );
            }
            root
        },
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);

    // 1. 4-tier zPosition: under_host = 0.5 < CONTENT_LAYER_Z_POSITION (1.0) < host = 2.0.
    let above_host = host.host_view().expect("above host view");
    let under_host = host.under_host_view().expect("under host view");
    // SAFETY: main-thread CALayer zPosition reads on our own host views.
    let (under_z, above_z): (f64, f64) = unsafe {
        let ul: *mut AnyObject = msg_send![&*under_host, layer];
        let al: *mut AnyObject = msg_send![&*above_host, layer];
        (msg_send![ul, zPosition], msg_send![al, zPosition])
    };
    assert_eq!(under_z, 0.5);
    assert!(under_z > 0.0 && under_z < crate::system_material::CONTENT_LAYER_Z_POSITION);
    assert_eq!(above_z, 2.0);
    assert!(above_z > crate::system_material::CONTENT_LAYER_Z_POSITION);

    // 2. `under_host` is ordered below `host` in `contentView.subviews` for hitTest: priority.
    let subs = win.root_view().subviews();
    let pos = |v: &NSView| -> usize {
        (0..subs.count())
            .find(|&k| ptr::eq(Retained::as_ptr(&subs.objectAtIndex(k)), ptr::from_ref(v)))
            .expect("host present in contentView.subviews")
    };
    assert!(pos(&under_host) < pos(&above_host), "under_host must precede above host in subviews");

    // 3. Focus under-host, then open modal: clip stays visible (!isHidden), inert hitTest -> contentView,
    //    and first responder is reclaimed cleanly back to Rune's contentView.
    rt.update(|_, tx| tx.focus("under", true));
    rt.frame(0.016);
    pump_focus(&mut rt, &host);
    assert!(host.has_hosted_first_responder(), "under-host must hold first responder before modal");

    rt.state.modal_open = true;
    rt.invalidate();
    rt.frame(0.032);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].placement, NativeViewPlacement::Under);
    assert!(rt.native_views()[0].inert);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);

    let under_clip = under.inner.backend.clip_view().expect("under clip view");
    assert!(!under_clip.isHidden(), "modal must keep under-host visible beneath canvas");
    assert!(under_clip.hitTest(CGPoint { x: 40.0, y: 24.0 }).is_none());
    let root_hit = win.root_view().hitTest(CGPoint { x: 40.0, y: 24.0 });
    assert_eq!(
        root_hit.as_deref().map(ptr::from_ref),
        Some(ptr::from_ref(win.root_view())),
        "inert modal under-host must pass hitTest: through to contentView"
    );
    assert_eq!(win.first_responder(), win.root_ptr(), "modal opening must reclaim first responder");

    // 4. Close modal and switch slot from Under -> Above: reparents cleanly from under_host to host.
    rt.state.modal_open = false;
    rt.state.swap_under_to_above = true;
    rt.invalidate();
    rt.frame(0.048);
    host.sync_into_view(win.root_view(), rt.native_views(), 1.0);
    // SAFETY: main-thread superview query on live clip view.
    let sup = unsafe { under_clip.superview() }.expect("reparented superview");
    assert!(ptr::eq(Retained::as_ptr(&sup), Retained::as_ptr(&above_host)));

    host.detach_all();
}

crate::testing::register_main_thread_tests! {
    container_creation_clone_sharing_and_child_autosize => container_creation_clone_sharing_and_child_autosize_on_main,
    scroll_clip_keeps_full_child_size_and_shifts_inner_origin => scroll_clip_keeps_full_child_size_and_shifts_inner_origin_on_main,
    inert_hit_test_unmount_hide_reparent_and_drop_teardown => inert_hit_test_unmount_hide_reparent_and_drop_teardown_on_main,
    z_order_reorders_subviews_to_match_paint_order => z_order_reorders_subviews_to_match_paint_order_on_main,
    keyboard_tab_forward_reverse_internal_and_exit_back_to_rune => keyboard_tab_forward_reverse_internal_and_exit_back_to_rune_on_main,
    keyboard_reclaim_on_blur_modal_inert_unmount_click_in_and_refusal => keyboard_reclaim_on_blur_modal_inert_unmount_click_in_and_refusal_on_main,
    keyboard_nstextfield_field_editor_entry_and_reclaim => keyboard_nstextfield_field_editor_entry_and_reclaim_on_main,
    under_host_z_position_subview_order_modal_inert_and_reparent => under_host_z_position_subview_order_modal_inert_and_reparent_on_main,
}