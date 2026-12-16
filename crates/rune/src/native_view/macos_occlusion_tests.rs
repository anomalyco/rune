//! Live macOS AppKit (`NSView` / `CAShapeLayer`) tests for non-modal overlay occlusion over hosted
//! [`NativeView`]s.
//!
//! Runs on the process's real main thread via [`crate::testing::on_main`] against offscreen
//! `NSView` parents without opening any visible GUI window.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use rune_objc::app_kit::NSView;
use rune_objc::{AnyObject, CGPoint, CGRect, CGSize, Retained, msg_send};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::system_material::PresentFlag;
use crate::{Color, Cx, El, Env, NativeView, Runtime, el};

use super::macos::NativeViews;

fn make_offscreen_nsview(w: f64, h: f64) -> Retained<NSView> {
    let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w, height: h } };
    // SAFETY: invoked on AppKit's real main thread via `crate::testing::on_main`.
    let view = unsafe { NSView::with_frame(frame) };
    view.set_wants_layer(true);
    view
}

fn hit_test(view: &NSView, point: CGPoint) -> Option<Retained<NSView>> {
    // SAFETY: main-thread `-[NSView hitTest:]` on a live `NSView`.
    let raw: *mut NSView = unsafe { msg_send![view, hitTest: point] };
    // SAFETY: retains borrowed `+0` `NSView *` if non-null.
    unsafe { Retained::retain_raw(raw) }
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
    unsafe { Retained::retain_raw(ptr) }.unwrap_or_else(|| panic!("null AppKit NSView pointer"))
}

#[test]
fn non_modal_overlay_masks_clip_layer_and_passes_hit_tests_through() {
    crate::testing::on_main();
}

// TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
fn non_modal_overlay_masks_clip_layer_and_passes_hit_tests_through_on_main(
    _mtm: objc2::MainThreadMarker,
) {
    struct State {
        slot: NativeView,
        popover_open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .size(240.0, 180.0)
            .child(el().key("host").absolute(10.0, 10.0).size(180.0, 120.0).native_view(&s.slot));
        if s.popover_open {
            root = root.child(
                el().key("popover")
                    .absolute(30.0, 30.0)
                    .size(80.0, 60.0)
                    .radius(8.0)
                    .fill(Color { r: 0.2, g: 0.2, b: 0.24, a: 1.0 }),
            );
        }
        root
    }

    let slot = NativeView::new();
    let container = ns_view(&slot);
    let child = make_offscreen_nsview(20.0, 20.0);
    container.add_subview(&child);
    let clip = slot.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip view"));

    let root = make_offscreen_nsview(240.0, 180.0);
    let mut rt = Runtime::new(
        State { slot: slot.clone(), popover_open: false },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), 1.0);

    // Unoccluded: no mask layer; both points inside the native view hit the child NSView.
    // SAFETY: main-thread `CALayer` property query on live `ClipView`.
    let mask_before: *mut AnyObject = unsafe {
        let layer: *mut AnyObject = msg_send![&*clip, layer];
        msg_send![layer, mask]
    };
    assert!(mask_before.is_null(), "unoccluded clip layer must have no mask");
    assert_eq!(
        hit_test(&clip, CGPoint { x: 60.0, y: 60.0 }).as_deref().map(ptr::from_ref),
        Some(ptr::from_ref(&*child))
    );

    // Open popover at [30, 30, 80, 60]: installs CAShapeLayer mask and passes hits in [30..110, 30..90] through.
    rt.update(|s, tx| {
        s.popover_open = true;
        tx.instant();
    });
    rt.frame(0.016);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    // SAFETY: main-thread `CALayer` property query on live `ClipView`.
    let mask_open: *mut AnyObject = unsafe {
        let layer: *mut AnyObject = msg_send![&*clip, layer];
        msg_send![layer, mask]
    };
    assert!(!mask_open.is_null(), "occluded clip layer must install a CAShapeLayer mask");
    assert!(
        hit_test(&clip, CGPoint { x: 60.0, y: 60.0 }).is_none(),
        "click inside overlapping popover must pass through ClipView"
    );
    assert_eq!(
        hit_test(&clip, CGPoint { x: 150.0, y: 100.0 }).as_deref().map(ptr::from_ref),
        Some(ptr::from_ref(&*child)),
        "click outside overlapping popover must still hit hosted subview"
    );

    // Close popover: clears mask and restores hit-testing immediately.
    rt.update(|s, tx| {
        s.popover_open = false;
        tx.instant();
    });
    rt.frame(0.032);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    // SAFETY: main-thread `CALayer` property query on live `ClipView`.
    let mask_after: *mut AnyObject = unsafe {
        let layer: *mut AnyObject = msg_send![&*clip, layer];
        msg_send![layer, mask]
    };
    assert!(mask_after.is_null(), "closing popover must clear the clip layer mask");
    assert_eq!(
        hit_test(&clip, CGPoint { x: 60.0, y: 60.0 }).as_deref().map(ptr::from_ref),
        Some(ptr::from_ref(&*child))
    );

    host.detach_all();
}

#[test]
fn overlapping_rounded_overlays_block_hit_tests_on_masked_corners() {
    crate::testing::on_main();
}

// TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
fn overlapping_rounded_overlays_block_hit_tests_on_masked_corners_on_main(
    _mtm: objc2::MainThreadMarker,
) {
    fn view(slot: &NativeView, _: &mut Cx<NativeView>) -> El {
        el().size(240.0, 180.0)
            .child(el().key("host").absolute(10.0, 10.0).size(180.0, 120.0).native_view(slot))
            .child(
                el().key("ov_a")
                    .absolute(30.0, 30.0)
                    .size(60.0, 60.0)
                    .radius(16.0)
                    .fill(Color { r: 0.2, g: 0.2, b: 0.25, a: 1.0 }),
            )
            .child(
                el().key("ov_b")
                    .absolute(60.0, 45.0)
                    .size(60.0, 60.0)
                    .radius(16.0)
                    .fill(Color { r: 0.25, g: 0.2, b: 0.2, a: 1.0 }),
            )
    }

    let slot = NativeView::new();
    let container = ns_view(&slot);
    let child = make_offscreen_nsview(20.0, 20.0);
    container.add_subview(&child);
    let clip = slot.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip view"));

    let root = make_offscreen_nsview(240.0, 180.0);
    let mut rt = Runtime::new(slot, view, (240.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), 1.0);

    // `ov_a` [30..90, 30..90] (radius 16) and `ov_b` [60..120, 45..105] (radius 16) overlap, so the
    // visual mask falls back to square-subtracted `DisjointVisibleRects`. Point (31, 31) lies in
    // `ov_a`'s masked-out top-left rounded corner (outside the r=16 arc) and must NOT be clickable.
    assert!(
        hit_test(&clip, CGPoint { x: 31.0, y: 31.0 }).is_none(),
        "masked-out rounded corner under DisjointVisibleRects must pass hit-tests through"
    );
    assert!(
        hit_test(&clip, CGPoint { x: 75.0, y: 65.0 }).is_none(),
        "overlap intersection must pass hit-tests through"
    );
    assert_eq!(
        hit_test(&clip, CGPoint { x: 160.0, y: 110.0 }).as_deref().map(ptr::from_ref),
        Some(ptr::from_ref(&*child)),
        "uncovered native view area must still receive hit-tests"
    );

    host.detach_all();
}

#[test]
fn under_host_non_modal_occluder_clears_layer_mask_and_cuts_hit_tests() {
    crate::testing::on_main();
}

// TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
fn under_host_non_modal_occluder_clears_layer_mask_and_cuts_hit_tests_on_main(
    _mtm: objc2::MainThreadMarker,
) {
    struct State {
        slot: NativeView,
        under: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host = el().key("host").absolute(10.0, 10.0).size(180.0, 120.0);
        let host = if s.under { host.native_view_under(&s.slot) } else { host.native_view(&s.slot) };
        el().size(240.0, 180.0).child(host).child(
            el().key("popover")
                .absolute(30.0, 30.0)
                .size(80.0, 60.0)
                .radius(8.0)
                .fill(Color { r: 0.2, g: 0.2, b: 0.24, a: 0.8 }),
        )
    }

    let slot = NativeView::new();
    let container = ns_view(&slot);
    let child = make_offscreen_nsview(20.0, 20.0);
    container.add_subview(&child);
    let clip = slot.inner.backend.clip_view().unwrap_or_else(|| panic!("missing clip view"));

    let root = make_offscreen_nsview(240.0, 180.0);
    let mut rt = Runtime::new(State { slot: slot.clone(), under: true }, view, (240.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut host = NativeViews::new(Rc::new(Cell::new(PresentFlag::default())));
    host.sync_into_view(&root, rt.native_views(), 1.0);

    // Under-hosted: CALayer.mask MUST stay nil so Rune's canvas/glass composites over the unmasked
    // native view, while ClipView::hitTest: still cuts out the overlapping popover.
    // SAFETY: main-thread CALayer mask read on live ClipView.
    let mask_under: *mut AnyObject = unsafe {
        let layer: *mut AnyObject = msg_send![&*clip, layer];
        msg_send![layer, mask]
    };
    assert!(mask_under.is_null(), "under-host clip layer must keep mask == nil when occluded");
    assert!(
        hit_test(&clip, CGPoint { x: 60.0, y: 60.0 }).is_none(),
        "click inside overlapping popover over under-host must pass through to Rune"
    );
    assert_eq!(
        hit_test(&clip, CGPoint { x: 150.0, y: 100.0 }).as_deref().map(ptr::from_ref),
        Some(ptr::from_ref(&*child)),
        "uncovered under-host region must still hit hosted subview"
    );

    // Flipping to Above installs CAShapeLayer mask; flipping back to Under clears it to nil again.
    rt.state.under = false;
    rt.invalidate();
    rt.frame(0.016);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    // SAFETY: main-thread CALayer mask read on live ClipView.
    let mask_above: *mut AnyObject = unsafe {
        let layer: *mut AnyObject = msg_send![&*clip, layer];
        msg_send![layer, mask]
    };
    assert!(!mask_above.is_null(), "switching occluded slot to Above must install CAShapeLayer mask");

    rt.state.under = true;
    rt.invalidate();
    rt.frame(0.032);
    host.sync_into_view(&root, rt.native_views(), 1.0);
    // SAFETY: main-thread CALayer mask read on live ClipView.
    let mask_back_under: *mut AnyObject = unsafe {
        let layer: *mut AnyObject = msg_send![&*clip, layer];
        msg_send![layer, mask]
    };
    assert!(mask_back_under.is_null(), "switching back to Under must clear CALayer.mask to nil");

    host.detach_all();
}

crate::testing::register_main_thread_tests! {
    non_modal_overlay_masks_clip_layer_and_passes_hit_tests_through => non_modal_overlay_masks_clip_layer_and_passes_hit_tests_through_on_main,
    overlapping_rounded_overlays_block_hit_tests_on_masked_corners => overlapping_rounded_overlays_block_hit_tests_on_masked_corners_on_main,
    under_host_non_modal_occluder_clears_layer_mask_and_cuts_hit_tests => under_host_non_modal_occluder_clears_layer_mask_and_cuts_hit_tests_on_main,
}