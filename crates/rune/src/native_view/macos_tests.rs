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

crate::testing::register_main_thread_tests! {
    container_creation_clone_sharing_and_child_autosize => container_creation_clone_sharing_and_child_autosize_on_main,
    scroll_clip_keeps_full_child_size_and_shifts_inner_origin => scroll_clip_keeps_full_child_size_and_shifts_inner_origin_on_main,
    inert_hit_test_unmount_hide_reparent_and_drop_teardown => inert_hit_test_unmount_hide_reparent_and_drop_teardown_on_main,
    z_order_reorders_subviews_to_match_paint_order => z_order_reorders_subviews_to_match_paint_order_on_main,
}