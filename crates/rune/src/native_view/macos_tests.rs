//! Live macOS AppKit (`NSView`) tests for [`NativeView`] and [`macos::NativeViews`].
//!
//! Runs on the process's real main thread via [`crate::testing::on_main`] against offscreen
//! `NSView` parents without opening any visible GUI window.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use winit::raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle};

use crate::system_material::PresentFlag;
use crate::{Env, NativeView, Runtime, ScrollSpec, col, el};

use super::macos::NativeViews;

fn make_offscreen_nsview(w: f64, h: f64) -> Retained<AnyObject> {
    let cls = AnyClass::get(c"NSView").unwrap_or_else(|| panic!("NSView class missing"));
    let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
    // SAFETY: main-thread `NSView` allocation with `initWithFrame:`.
    unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
        let view = Retained::from_raw(raw).unwrap_or_else(|| panic!("initWithFrame returned nil"));
        let _: () = msg_send![&*view, setWantsLayer: true];
        view
    }
}

fn ns_view_ptr(slot: &NativeView) -> *mut AnyObject {
    match slot.window_handle() {
        Ok(h) => match h.as_raw() {
            RawWindowHandle::AppKit(ak) => ak.ns_view.as_ptr().cast::<AnyObject>(),
            other => panic!("expected AppKit window handle, got {other:?}"),
        },
        Err(err) => panic!("expected live AppKit window handle on main thread, got {err:?}"),
    }
}

fn read_frame(view: *mut AnyObject) -> [f64; 4] {
    // SAFETY: test passes a live `NSView *` on the main thread.
    let r: CGRect = unsafe { msg_send![view, frame] };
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

fn container_creation_clone_sharing_and_child_autosize_on_main(_mtm: MainThreadMarker) {
    let slot = NativeView::new();
    let clone = slot.clone();
    assert!(slot.is_backed());
    assert!(!slot.in_window(), "fresh offscreen slot is not in an NSWindow");
    assert!(!slot.has_subviews());

    let p1 = ns_view_ptr(&slot);
    let p2 = ns_view_ptr(&clone);
    assert_eq!(p1, p2, "clones must expose the exact same NSView container");

    // Adding a child NSView flips `has_subviews()` and sizes it to the container's bounds.
    let child = make_offscreen_nsview(10.0, 10.0);
    // SAFETY: both `p1` and `child` are live `NSView`s on the main thread.
    unsafe {
        let _: () = msg_send![p1, addSubview: &*child];
    }
    assert!(slot.has_subviews());

    let root = make_offscreen_nsview(400.0, 300.0);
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

    let clip = slot.inner.backend.clip_ptr().unwrap_or_else(|| panic!("missing clip view"));
    assert_eq!(read_frame(clip), [20.0, 40.0, 180.0, 90.0]);
    assert_eq!(read_frame(p1), [0.0, 0.0, 180.0, 90.0]);
    assert_eq!(
        read_frame(Retained::as_ptr(&child).cast_mut()),
        [0.0, 0.0, 180.0, 90.0],
        "child subview must auto-resize to fill container bounds"
    );

    // SAFETY: live main-thread `NSView` / `CALayer` property queries.
    unsafe {
        let hidden: bool = msg_send![clip, isHidden];
        let alpha: f64 = msg_send![clip, alphaValue];
        let layer: *mut AnyObject = msg_send![p1, layer];
        let radius: f64 = msg_send![layer, cornerRadius];
        let masks: bool = msg_send![layer, masksToBounds];
        assert!(!hidden);
        assert!((alpha - 0.6).abs() < 1e-4);
        assert!((radius - 12.0).abs() < 1e-4);
        assert!(masks);
    }

    host.detach_all();
}

#[test]
fn scroll_clip_keeps_full_child_size_and_shifts_inner_origin() {
    crate::testing::on_main();
}

fn scroll_clip_keeps_full_child_size_and_shifts_inner_origin_on_main(_mtm: MainThreadMarker) {
    let slot = NativeView::new();
    let container = ns_view_ptr(&slot);
    let child = make_offscreen_nsview(1.0, 1.0);
    // SAFETY: main-thread `addSubview:` on live `NSView`s.
    unsafe {
        let _: () = msg_send![container, addSubview: &*child];
    }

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

    let root = make_offscreen_nsview(200.0, 100.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), 1.0);

    let clip = slot.inner.backend.clip_ptr().unwrap_or_else(|| panic!("missing clip view"));
    // Visible [40..100], full height stays 100.
    assert_eq!(read_frame(clip), [0.0, 40.0, 120.0, 60.0]);
    assert_eq!(read_frame(container), [0.0, 0.0, 120.0, 100.0]);
    assert_eq!(read_frame(Retained::as_ptr(&child).cast_mut()), [0.0, 0.0, 120.0, 100.0]);

    // Scroll down 65pt -> element rect y = -25, clip [0..75], inner origin y = -25, full size preserved.
    rt.wheel(50.0, 50.0, -65.0);
    rt.frame(0.016);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    assert_eq!(read_frame(clip), [0.0, 0.0, 120.0, 75.0]);
    assert_eq!(read_frame(container), [0.0, -25.0, 120.0, 100.0]);
    assert_eq!(read_frame(Retained::as_ptr(&child).cast_mut()), [0.0, 0.0, 120.0, 100.0]);

    host.detach_all();
}

#[test]
fn inert_hit_test_unmount_hide_reparent_and_drop_teardown() {
    crate::testing::on_main();
}

fn inert_hit_test_unmount_hide_reparent_and_drop_teardown_on_main(_mtm: MainThreadMarker) {
    struct State {
        slot: Option<NativeView>,
        inert: bool,
        shown: bool,
    }
    let slot = NativeView::new();
    let container = ns_view_ptr(&slot);
    let clip = slot.inner.backend.clip_ptr().unwrap_or_else(|| panic!("missing clip view"));
    let child = make_offscreen_nsview(10.0, 10.0);
    // SAFETY: live `NSView`s on main thread.
    unsafe {
        let _: () = msg_send![container, addSubview: &*child];
    }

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

    let root_a = make_offscreen_nsview(200.0, 200.0);
    let mut host_a = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host_a.sync_into_view(&root_a, rt.native_views(), 1.0);
    let host_a_ptr = host_a.host_ptr().unwrap_or_else(|| panic!("missing host view"));

    // Interactive: `root_a` is an unflipped NSView (height 200), so top-left y=25 inside flipped
    // `host_a` is bottom-left y=175 in `root_a`'s coordinate space; inside `host_a` itself, `clip`
    // takes top-left coordinates directly.
    // SAFETY: main-thread `-[NSView hitTest:]` on live host and clip views.
    unsafe {
        let inside_host: *mut AnyObject = msg_send![host_a_ptr, hitTest: CGPoint { x: 25.0, y: 175.0 }];
        let inside_clip: *mut AnyObject = msg_send![clip, hitTest: CGPoint { x: 25.0, y: 25.0 }];
        let outside_host: *mut AnyObject = msg_send![host_a_ptr, hitTest: CGPoint { x: 25.0, y: 25.0 }];
        assert_eq!(inside_host, Retained::as_ptr(&child).cast_mut());
        assert_eq!(inside_clip, Retained::as_ptr(&child).cast_mut());
        assert!(outside_host.is_null());
    }

    // Inert: stays visible, hitTest returns nil, accessibilityIsIgnored == true.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.016);
    host_a.sync_into_view(&root_a, rt.native_views(), 1.0);
    // SAFETY: main-thread AppKit queries on live views.
    unsafe {
        let hidden: bool = msg_send![clip, isHidden];
        let inside_host: *mut AnyObject = msg_send![host_a_ptr, hitTest: CGPoint { x: 25.0, y: 175.0 }];
        let inside_clip: *mut AnyObject = msg_send![clip, hitTest: CGPoint { x: 25.0, y: 25.0 }];
        let ignored: bool = msg_send![clip, accessibilityIsIgnored];
        assert!(!hidden, "inert must keep native view visible");
        assert!(inside_host.is_null(), "inert must suppress hitTest: via host");
        assert!(inside_clip.is_null(), "inert must suppress hitTest: via clip");
        assert!(ignored, "inert must ignore accessibility");
    }

    // Unmount element: clip is hidden but remains attached to host_a.
    rt.state.shown = false;
    rt.invalidate();
    rt.frame(0.032);
    host_a.sync_into_view(&root_a, rt.native_views(), 1.0);
    // SAFETY: main-thread `isHidden` / `superview` reads.
    unsafe {
        let hidden: bool = msg_send![clip, isHidden];
        let sup: *mut AnyObject = msg_send![clip, superview];
        assert!(hidden, "unmounting element must hide clip view");
        assert_eq!(sup, host_a_ptr, "unmounting must keep clip attached for in_window()");
    }

    // Remount into host_b: closing host_a must not detach or hide clip inside host_b.
    rt.state.inert = false;
    rt.state.shown = true;
    rt.invalidate();
    rt.frame(0.048);
    let root_b = make_offscreen_nsview(200.0, 200.0);
    let mut host_b = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host_b.sync_into_view(&root_b, rt.native_views(), 1.0);
    let host_b_ptr = host_b.host_ptr().unwrap_or_else(|| panic!("missing host_b view"));
    host_a.detach_all();
    // SAFETY: clip is still owned by `slot` and inside `host_b`.
    unsafe {
        let hidden: bool = msg_send![clip, isHidden];
        let sup: *mut AnyObject = msg_send![clip, superview];
        assert!(!hidden);
        assert_eq!(sup, host_b_ptr);
    }

    // Dropping the last strong NativeView clone detaches clip immediately and host_b prunes it.
    let weak = slot.downgrade();
    rt.state.slot = None;
    rt.invalidate();
    rt.frame(0.064);
    drop(slot);
    assert_eq!(weak.strong_count(), 0);
    // SAFETY: main-thread `subviews.count` check on `host_b`.
    unsafe {
        let subs: *mut AnyObject = msg_send![host_b_ptr, subviews];
        let count: usize = msg_send![subs, count];
        assert_eq!(count, 0, "dropping last NativeView clone must remove clip from superview");
    }
    host_b.sync_into_view(&root_b, &[], 1.0);
    assert_eq!(host_b.tracked_len(), 0);
    host_b.detach_all();
}

#[test]
fn z_order_reorders_subviews_to_match_paint_order() {
    crate::testing::on_main();
}

fn z_order_reorders_subviews_to_match_paint_order_on_main(_mtm: MainThreadMarker) {
    let a = NativeView::new();
    let b = NativeView::new();
    let clip_a = a.inner.backend.clip_ptr().unwrap_or_else(|| panic!("missing clip a"));
    let clip_b = b.inner.backend.clip_ptr().unwrap_or_else(|| panic!("missing clip b"));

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

    let root = make_offscreen_nsview(200.0, 200.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), 1.0);
    let host_ptr = host.host_ptr().unwrap_or_else(|| panic!("missing host"));

    let order = || -> Vec<*mut AnyObject> {
        // SAFETY: main-thread read of `-[NSView subviews]`.
        unsafe {
            let subs: *mut AnyObject = msg_send![host_ptr, subviews];
            let count: usize = msg_send![subs, count];
            (0..count).map(|i| msg_send![subs, objectAtIndex: i]).collect()
        }
    };
    assert_eq!(order(), vec![clip_a, clip_b]);

    rt.state.2 = true;
    rt.invalidate();
    rt.frame(0.016);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    assert_eq!(order(), vec![clip_b, clip_a]);

    host.detach_all();
}

objc2::define_class!(
    /// Focusable offscreen `NSView` used as simulated Rune content view and hosted key views.
    #[unsafe(super(objc2_app_kit::NSView, objc2_app_kit::NSResponder, objc2_foundation::NSObject))]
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
    window: Retained<AnyObject>,
    root: Retained<FocusableTestView>,
}

impl OffscreenWindow {
    fn new(mtm: MainThreadMarker, w: f64, h: f64) -> Self {
        let _app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        let win_cls = AnyClass::get(c"NSWindow").unwrap_or_else(|| panic!("NSWindow class missing"));
        let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
        let root = make_focusable_view(mtm, [0.0, 0.0, w, h]);
        // SAFETY: `defer: true` creates an offscreen window without ordering it front;
        // `setReleasedWhenClosed: false` prevents double-release when `Retained` drops.
        let window = unsafe {
            let alloc: *mut AnyObject = msg_send![win_cls, alloc];
            let style: usize = 1 | 2; // Titled | Closable
            let backing: usize = 2; // NSBackingStoreBuffered
            let raw: *mut AnyObject = msg_send![
                alloc,
                initWithContentRect: rect,
                styleMask: style,
                backing: backing,
                defer: true
            ];
            let win = Retained::from_raw(raw)
                .unwrap_or_else(|| panic!("NSWindow initWithContentRect returned nil"));
            let _: () = msg_send![&*win, setReleasedWhenClosed: false];
            let _: () = msg_send![&*win, setAutorecalculatesKeyViewLoop: false];
            let _: () = msg_send![&*win, setContentView: &*root];
            let _: bool = msg_send![&*win, makeFirstResponder: &*root];
            win
        };
        Self { window, root }
    }

    fn root_obj(&self) -> &AnyObject {
        // SAFETY: `FocusableTestView` is an Objective-C `NSView` subclass sharing `AnyObject` layout.
        unsafe { &*Retained::as_ptr(&self.root).cast::<AnyObject>() }
    }

    fn root_ptr(&self) -> *mut AnyObject {
        Retained::as_ptr(&self.root).cast::<AnyObject>().cast_mut()
    }

    fn first_responder(&self) -> *mut AnyObject {
        // SAFETY: main-thread `-[NSWindow firstResponder]` read on retained offscreen window.
        unsafe { msg_send![&*self.window, firstResponder] }
    }
}

impl Drop for OffscreenWindow {
    fn drop(&mut self) {
        // SAFETY: closes our offscreen `NSWindow` (never double-freed because `releasedWhenClosed` is false).
        unsafe {
            let _: () = msg_send![&*self.window, close];
        }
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
    let before_stop = slot.inner.backend.before_stop_ptr().expect("before stop");
    let after_stop = slot.inner.backend.after_stop_ptr().expect("after stop");
    assert_eq!(read_frame(before_stop), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(read_frame(after_stop), [0.0, 0.0, 0.0, 0.0]);
    // SAFETY: main-thread hit-test and accessibility transparency checks on sentinels.
    unsafe {
        let hit_b: *mut AnyObject = msg_send![before_stop, hitTest: CGPoint { x: 0.0, y: 0.0 }];
        let hit_a: *mut AnyObject = msg_send![after_stop, hitTest: CGPoint { x: 0.0, y: 0.0 }];
        let ax_b: bool = msg_send![before_stop, isAccessibilityElement];
        let ax_ig_a: bool = msg_send![after_stop, accessibilityIsIgnored];
        assert!(hit_b.is_null() && hit_a.is_null());
        assert!(!ax_b && ax_ig_a);
    }

    // Build a hosted panel containing two focusable subviews (`field_a`, `field_b`).
    let container = ns_view_ptr(&slot);
    let panel = make_offscreen_nsview(160.0, 80.0);
    let field_a = make_focusable_view(mtm, [0.0, 0.0, 160.0, 30.0]);
    let field_b = make_focusable_view(mtm, [0.0, 40.0, 160.0, 30.0]);
    let ptr_a = Retained::as_ptr(&field_a).cast::<AnyObject>().cast_mut();
    let ptr_b = Retained::as_ptr(&field_b).cast::<AnyObject>().cast_mut();
    // SAFETY: main-thread `NSView` hierarchy setup.
    unsafe {
        let _: () = msg_send![&*panel, addSubview: &*field_a];
        let _: () = msg_send![&*panel, addSubview: &*field_b];
        let _: () = msg_send![container, addSubview: &*panel];
        let subs: *mut AnyObject = msg_send![container, subviews];
        let count: usize = msg_send![subs, count];
        assert_eq!(count, 1, "ContainerView must only contain app-owned subviews");
    }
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
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);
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
    // SAFETY: main-thread `-[NSWindow selectKeyViewFollowingView:]` on live offscreen window.
    unsafe {
        let _: () = msg_send![&*win.window, selectKeyViewFollowingView: ptr_a];
    }
    assert_eq!(win.first_responder(), ptr_b);
    assert!(host.take_focus_events().is_empty(), "internal Tab inside container must not emit exit or click-in");

    // Tab past `field_b` lands on `after` sentinel -> reports TabbedOut(Forward) -> Rune focuses `after` & reclaims.
    // SAFETY: main-thread `-[NSWindow selectKeyViewFollowingView:]` past last hosted key view.
    unsafe {
        let _: () = msg_send![&*win.window, selectKeyViewFollowingView: ptr_b];
    }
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
    // SAFETY: main-thread `-[NSWindow selectKeyViewPrecedingView:]` on live offscreen window.
    unsafe {
        let _: () = msg_send![&*win.window, selectKeyViewPrecedingView: ptr_b];
        assert_eq!(win.first_responder(), ptr_a);
        let _: () = msg_send![&*win.window, selectKeyViewPrecedingView: ptr_a];
    }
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
    let container = ns_view_ptr(&slot);
    let panel = make_offscreen_nsview(160.0, 80.0);
    let view_1 = make_focusable_view(mtm, [0.0, 0.0, 80.0, 30.0]);
    let view_2 = make_focusable_view(mtm, [80.0, 0.0, 80.0, 30.0]);
    let ptr_1 = Retained::as_ptr(&view_1).cast::<AnyObject>().cast_mut();
    let ptr_2 = Retained::as_ptr(&view_2).cast::<AnyObject>().cast_mut();
    // Explicit reversed app key-view chain (`view_2 -> view_1`) must be preserved.
    // SAFETY: main-thread `NSView` hierarchy and `setNextKeyView:` setup.
    unsafe {
        let _: () = msg_send![&*panel, addSubview: &*view_1];
        let _: () = msg_send![&*panel, addSubview: &*view_2];
        let _: () = msg_send![&*view_2, setNextKeyView: &*view_1];
        let _: () = msg_send![container, addSubview: &*panel];
    }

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
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);

    // Programmatic focus enters head of custom chain (`view_2`).
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.016);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), ptr_2, "custom nextKeyView chain head must be entered first");

    // Modal opening hides `clip` and restores first responder to Rune root (even if AppKit resets to window).
    rt.state.modal = true;
    rt.invalidate();
    rt.frame(0.032);
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(focused_key_mac(&rt).as_deref(), Some("ok"));
    assert_eq!(win.first_responder(), win.root_ptr(), "modal must reclaim first responder");

    // Closing modal restores focus back to `host`.
    rt.state.modal = false;
    rt.invalidate();
    rt.frame(0.048);
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), ptr_2);

    // Toggling `El::inert` reclaims first responder and disables sentinel `canBecomeKeyView`.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.064);
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());
    let after_stop = slot.inner.backend.after_stop_ptr().expect("after stop");
    // SAFETY: main-thread `canBecomeKeyView` query on owned sentinel.
    let stop_can_key: bool = unsafe { msg_send![after_stop, canBecomeKeyView] };
    assert!(!stop_can_key, "inert host must disable sentinel key view");
    rt.state.inert = false;
    rt.invalidate();
    rt.frame(0.080);
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);

    // Focus Rune text field, then simulate direct user click into `view_1` (NOT chain head `view_2`).
    rt.update(|_, tx| tx.focus("search", true));
    rt.frame(0.096);
    pump_focus(&mut rt, &host);
    assert!(rt.state.field.focused);
    // SAFETY: simulates AppKit making `view_1` first responder on direct mouse click.
    unsafe {
        let ok: bool = msg_send![&*win.window, makeFirstResponder: ptr_1];
        assert!(ok);
    }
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
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);
    pump_focus(&mut rt, &host);
    assert_eq!(win.first_responder(), win.root_ptr());
    host.detach_all();

    // Non-focusable subview emits `Refused` and leaves first responder on Rune root.
    let plain_slot = NativeView::new();
    let plain_cont = ns_view_ptr(&plain_slot);
    let deco = make_offscreen_nsview(60.0, 40.0);
    // SAFETY: main-thread `addSubview:` with plain non-focusable `NSView`.
    unsafe {
        let _: () = msg_send![plain_cont, addSubview: &*deco];
    }
    let mut rt_plain = Runtime::new(
        plain_slot.clone(),
        |s, _| el().size(200.0, 120.0).child(el().key("deco").size(60.0, 40.0).native_view(s)),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_plain.frame(0.0);
    let mut host_plain = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host_plain.sync_into_view(win.root_obj(), rt_plain.native_views(), 1.0);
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

    let tf_cls = AnyClass::get(c"NSTextField").expect("NSTextField class");
    let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 160.0, height: 28.0 } };
    // SAFETY: main-thread `NSTextField` allocation and configuration.
    let tf: Retained<AnyObject> = unsafe {
        let alloc: *mut AnyObject = msg_send![tf_cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
        let tf = Retained::from_raw(raw).expect("NSTextField initWithFrame");
        let _: () = msg_send![&*tf, setEditable: true];
        let _: () = msg_send![&*tf, setSelectable: true];
        tf
    };

    let slot = NativeView::new();
    let container = ns_view_ptr(&slot);
    // SAFETY: main-thread `addSubview:` into owned `ContainerView`.
    unsafe {
        let _: () = msg_send![container, addSubview: &*tf];
    }

    let win = OffscreenWindow::new(mtm, 260.0, 120.0);
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| el().size(260.0, 120.0).child(el().key("tf").size(160.0, 28.0).native_view(s)),
        (260.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(win.root_obj(), rt.native_views(), 1.0);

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

crate::testing::register_main_thread_tests! {
    container_creation_clone_sharing_and_child_autosize => container_creation_clone_sharing_and_child_autosize_on_main,
    scroll_clip_keeps_full_child_size_and_shifts_inner_origin => scroll_clip_keeps_full_child_size_and_shifts_inner_origin_on_main,
    inert_hit_test_unmount_hide_reparent_and_drop_teardown => inert_hit_test_unmount_hide_reparent_and_drop_teardown_on_main,
    z_order_reorders_subviews_to_match_paint_order => z_order_reorders_subviews_to_match_paint_order_on_main,
    keyboard_tab_forward_reverse_internal_and_exit_back_to_rune => keyboard_tab_forward_reverse_internal_and_exit_back_to_rune_on_main,
    keyboard_reclaim_on_blur_modal_inert_unmount_click_in_and_refusal => keyboard_reclaim_on_blur_modal_inert_unmount_click_in_and_refusal_on_main,
    keyboard_nstextfield_field_editor_entry_and_reclaim => keyboard_nstextfield_field_editor_entry_and_reclaim_on_main,
}