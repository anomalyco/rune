//! macOS QuartzCore unit tests for [`DotCycleLayers`]: `CALayer` hierarchy creation,
//! `CAKeyframeAnimation` attachment & phase alignment, update-in-place without recreating layers,
//! and clean removal on fallback / unmount / drop.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use rune_motion::NodeId;
use rune_objc::core_graphics::CGColor;
use rune_objc::foundation::NSThread;
use rune_objc::quartz_core::CALayer;
use rune_objc::{
    AnyObject, BOOL, CGFloat, CGPoint, CGRect, CGSize, NO, NSString, Retained, YES, from_objc_bool,
    msg_send,
};

use super::background::{BackgroundColorSpace, cg_color, linear_color_to_srgb};

fn new_ca_layer() -> Retained<AnyObject> {
    // SAFETY: `CALayer` is an Objective-C object; `cast` preserves the `+1` retain count.
    unsafe { CALayer::new().cast::<AnyObject>() }
}

use super::{
    ANIMATION_KEY, DotCycleColorConfig, DotCycleLayers, HOST_Z_POSITION, phase_begin_time,
    set_layer_color,
};
use crate::runtime::HostDotCycleDraw;
use crate::system_material::PresentFlag;
use crate::{Color, Cycle, DotCycle, DotCycleDot, MacColorSpace};

const SRGB_SDR: DotCycleColorConfig =
    DotCycleColorConfig { color_space: MacColorSpace::Srgb, wide_color: false };
const SRGB_WIDE: DotCycleColorConfig =
    DotCycleColorConfig { color_space: MacColorSpace::Srgb, wide_color: true };
const UNMANAGED_SDR: DotCycleColorConfig =
    DotCycleColorConfig { color_space: MacColorSpace::Unmanaged, wide_color: false };

const STOPS: &[(f32, f32)] = &[(0.0, 1.0), (0.5, 0.2), (1.0, 1.0)];

const SAMPLE_DOTS: &[DotCycleDot] = &[
    DotCycleDot {
        x: 1.0,
        y: 1.0,
        size: 2.0,
        radius: 0.48,
        still: 0.5,
        cycle: Some(Cycle { period: 1.8, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 }),
    },
    DotCycleDot {
        x: 7.0,
        y: 7.0,
        size: 2.0,
        radius: 0.48,
        still: 0.64,
        cycle: None,
    },
    DotCycleDot {
        x: 13.0,
        y: 13.0,
        size: 2.0,
        radius: 0.48,
        still: 0.3,
        cycle: Some(Cycle { period: 1.8, phase: 0.25, stops: STOPS, still: 0.3, fps: 30.0 }),
    },
];

fn sample_draw(id: u64, rect: [f32; 4], clip: [f32; 4], color: Color) -> HostDotCycleDraw {
    HostDotCycleDraw {
        id: NodeId(id),
        rect,
        clip,
        color,
        opacity: 1.0,
        continuous: false,
        mirror_x: false,
        spec: DotCycle { view: 16.0, color, fps: 30.0, dots: SAMPLE_DOTS, essential: false },
    }
}

#[test]
fn phase_begin_time_shares_epoch_and_has_one_period_lead_in() {
    let period = 1.8;
    let epoch = 1000.0;
    for (rt_clock, phase) in [(0.0, 0.0), (0.0, 0.25), (0.0, 0.999), (5.0, 0.25), (12.34, 0.75)] {
        let media_now = epoch + rt_clock;
        let begin = phase_begin_time(epoch, media_now, period, phase);
        assert!(
            begin <= media_now - period + 1e-12,
            "begin_time {begin} must provide >= 1 period lead-in before media_now {media_now}"
        );
        let ca_frac = ((media_now - begin) / period).rem_euclid(1.0);
        let rune_frac = (rt_clock / period - phase).rem_euclid(1.0);
        let diff = (ca_frac - rune_frac).abs();
        let wrap_diff = diff.min(1.0 - diff);
        assert!(wrap_diff < 1e-9, "phase mismatch: ca={ca_frac} rune={rune_frac}");
    }
}

#[test]
fn calayer_creation_animation_update_in_place_and_removal() {
    // Runs on macOS main thread (via nextest/macos_harness or main test thread).
    if !NSThread::is_main_thread() {
        return;
    }
    let root = new_ca_layer();
    let root_bounds = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 200.0, height: 100.0 },
    };
    // SAFETY: `root` is a live `CALayer` owned by this test.
    unsafe {
        let _: () = msg_send![&*root, setBounds: root_bounds];
    }

    let flag = Rc::new(Cell::new(PresentFlag::default()));
    let mut host = DotCycleLayers::new(flag);
    let draw0 = sample_draw(1, [20.0, 20.0, 32.0, 32.0], [20.0, 20.0, 32.0, 32.0], Color::WHITE);
    host.sync_into_root_layer_for_test(&root, &[draw0.clone()], 2.0, SRGB_SDR, 0.0, 1000.0);

    assert!(host.matches(&[draw0.clone()], 2.0, SRGB_SDR));
    let host_layer = host.host_layer_for_test().expect("host layer created");
    let ptrs_before = host.slot_pointers_for_test();
    assert_eq!(ptrs_before.len(), 1);
    let (clip_ptr, body_ptr, dot_ptrs) = &ptrs_before[0];
    assert_eq!(dot_ptrs.len(), 3);

    let anim_key = NSString::from_str(ANIMATION_KEY);
    // SAFETY: querying live `CALayer` properties owned by `host` on the main thread.
    unsafe {
        let z: CGFloat = msg_send![host_layer, zPosition];
        assert_eq!(z, HOST_Z_POSITION);
        let flipped: BOOL = msg_send![host_layer, isGeometryFlipped];
        assert!(from_objc_bool(flipped));
        let contents_flipped: BOOL = msg_send![host_layer, contentsAreFlipped];
        assert!(from_objc_bool(contents_flipped));
        let host_super: *mut AnyObject = msg_send![host_layer, superlayer];
        assert_eq!(host_super, Retained::as_ptr(&root));

        let masks: BOOL = msg_send![*clip_ptr, masksToBounds];
        assert!(from_objc_bool(masks));
        let clip_frame: CGRect = msg_send![*clip_ptr, frame];
        assert_eq!(clip_frame.origin.x, 10.0);
        assert_eq!(clip_frame.origin.y, 10.0);
        assert_eq!(clip_frame.size.width, 16.0);
        assert_eq!(clip_frame.size.height, 16.0);

        // Dot 0 & Dot 2 carry repeating `CAKeyframeAnimation` on `"opacity"`; centre Dot 1 is steady.
        let a0: *mut AnyObject = msg_send![dot_ptrs[0], animationForKey: anim_key.as_objc_ptr()];
        let a1: *mut AnyObject = msg_send![dot_ptrs[1], animationForKey: anim_key.as_objc_ptr()];
        let a2: *mut AnyObject = msg_send![dot_ptrs[2], animationForKey: anim_key.as_objc_ptr()];
        assert!(!a0.is_null(), "animated dot 0 must attach opacity CAKeyframeAnimation");
        assert!(a1.is_null(), "steady centre dot must not attach CAKeyframeAnimation");
        assert!(!a2.is_null(), "animated dot 2 must attach opacity CAKeyframeAnimation");

        let dur: f64 = msg_send![a0, duration];
        let repeat: f32 = msg_send![a0, repeatCount];
        let begin: f64 = msg_send![a0, beginTime];
        assert!((dur - 1.8).abs() < 1e-9);
        assert!(repeat.is_infinite() && repeat.is_sign_positive());
        assert!(begin <= 1000.0 - 1.8 + 1e-9);

        let steady_op: f32 = msg_send![dot_ptrs[1], opacity];
        assert!((steady_op - 0.64).abs() < 1e-6);
    }

    // Identical state keeps every layer pointer intact without recreating layers.
    host.sync_into_root_layer_for_test(&root, &[draw0.clone()], 2.0, SRGB_SDR, 0.25, 1000.25);
    assert_eq!(host.slot_pointers_for_test(), ptrs_before);

    // Updating clip, position, and color mutates layers in place without recreating them.
    let draw_moved = sample_draw(
        1,
        [20.0, 20.0, 32.0, 32.0],
        [20.0, 28.0, 32.0, 24.0],
        Color { r: 0.2, g: 0.6, b: 1.0, a: 0.8 },
    );
    host.sync_into_root_layer_for_test(&root, &[draw_moved.clone()], 2.0, SRGB_SDR, 0.5, 1000.5);
    assert_eq!(host.slot_pointers_for_test(), ptrs_before);
    // SAFETY: reading updated frame on live owned layers.
    unsafe {
        let clip_frame: CGRect = msg_send![*clip_ptr, frame];
        let body_frame: CGRect = msg_send![*body_ptr, frame];
        assert_eq!(clip_frame.origin.y, 14.0);
        assert_eq!(clip_frame.size.height, 12.0);
        assert_eq!(body_frame.origin.y, -4.0);
    }

    // Fallback or unmount (empty draws) removes the spinner layers immediately.
    // SAFETY: retain clip_ptr briefly so we can assert its superlayer became nil after removal.
    let clip_retained: Retained<AnyObject> =
        unsafe { Retained::retain_raw(clip_ptr.cast_mut().cast()).unwrap() };
    host.sync_into_root_layer_for_test(&root, &[], 2.0, SRGB_SDR, 0.75, 1000.75);
    assert!(host.slot_pointers_for_test().is_empty());
    // SAFETY: `clip_retained` is alive; verify it was removed from its superlayer.
    unsafe {
        let sup: *mut AnyObject = msg_send![&*clip_retained, superlayer];
        assert!(sup.is_null(), "fallback/unmount must detach clip CALayer");
    }

    // Re-mounting then dropping detaches the host layer cleanly.
    // SAFETY: retain host layer briefly so we can assert its superlayer became nil after drop.
    let host_retained: Retained<AnyObject> = unsafe {
        Retained::retain_raw(std::ptr::from_ref(host.host_layer_for_test().unwrap()).cast_mut().cast()).unwrap()
    };
    host.sync_into_root_layer_for_test(&root, &[draw0], 2.0, SRGB_SDR, 1.0, 1001.0);
    drop(host);
    // SAFETY: `host_retained` is alive; verify `Drop` detached it from `root`.
    unsafe {
        let sup: *mut AnyObject = msg_send![&*host_retained, superlayer];
        assert!(sup.is_null(), "Drop must detach host CALayer");
    }
}

fn assert_approx(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "{label}: expected {expected}, got {actual}"
    );
}

/// Verifies `DotCycleLayers` produces top-down (`contentsAreFlipped == YES`) host and dot
/// coordinates regardless of whether `root` is already flipped (like `WinitView.layer`) or
/// unflipped (like a standalone `CALayer`).
fn assert_top_down_spinner_in_root(
    root: &AnyObject,
    root_h: f64,
    expected_root_flipped: bool,
    case: &str,
) {
    let flag = Rc::new(Cell::new(PresentFlag::default()));
    let mut host = DotCycleLayers::new(flag);
    // At scale 2.0: clip/rect in points = [10, 10, 16, 16]; dot 0 = [1, 1, 2, 2], dot 2 = [13, 13, 2, 2].
    let draw0 = sample_draw(1, [20.0, 20.0, 32.0, 32.0], [20.0, 20.0, 32.0, 32.0], Color::WHITE);
    host.sync_into_root_layer_for_test(root, &[draw0], 2.0, SRGB_SDR, 0.0, 1000.0);

    let host_layer = host.host_layer_for_test().expect("host layer created");
    let ptrs = host.slot_pointers_for_test();
    assert_eq!(ptrs.len(), 1);
    let (clip_ptr, body_ptr, dot_ptrs) = &ptrs[0];
    assert_eq!(dot_ptrs.len(), 3);

    let top_y = |r: CGRect| {
        if expected_root_flipped { r.origin.y } else { root_h - (r.origin.y + r.size.height) }
    };

    // SAFETY: `root`, `host_layer`, `clip_ptr`, `body_ptr`, and `dot_ptrs` are live main-thread
    // `CALayer`s owned by this test.
    unsafe {
        let root_flipped: BOOL = msg_send![root, contentsAreFlipped];
        assert_eq!(from_objc_bool(root_flipped), expected_root_flipped, "{case}: root contentsAreFlipped");

        let host_geom_flipped: BOOL = msg_send![host_layer, isGeometryFlipped];
        assert_eq!(
            from_objc_bool(host_geom_flipped),
            !expected_root_flipped,
            "{case}: host must only set geometryFlipped when root is unflipped"
        );
        let host_contents_flipped: BOOL = msg_send![host_layer, contentsAreFlipped];
        assert!(from_objc_bool(host_contents_flipped), "{case}: host.contentsAreFlipped must be true");

        let clip_contents_flipped: BOOL = msg_send![*clip_ptr, contentsAreFlipped];
        let body_contents_flipped: BOOL = msg_send![*body_ptr, contentsAreFlipped];
        let dot0_contents_flipped: BOOL = msg_send![dot_ptrs[0], contentsAreFlipped];
        assert!(from_objc_bool(clip_contents_flipped), "{case}: clip.contentsAreFlipped must be true");
        assert!(from_objc_bool(body_contents_flipped), "{case}: body.contentsAreFlipped must be true");
        assert!(from_objc_bool(dot0_contents_flipped), "{case}: dot.contentsAreFlipped must be true");

        let root_ptr = std::ptr::from_ref(root);
        let clip_bounds: CGRect = msg_send![*clip_ptr, bounds];
        let clip_in_root: CGRect = msg_send![*clip_ptr, convertRect: clip_bounds, toLayer: root_ptr];
        assert_approx(clip_in_root.origin.x, 10.0, &format!("{case}: clip x"));
        assert_approx(top_y(clip_in_root), 10.0, &format!("{case}: clip top y"));
        assert_approx(clip_in_root.size.width, 16.0, &format!("{case}: clip w"));
        assert_approx(clip_in_root.size.height, 16.0, &format!("{case}: clip h"));

        let d0_bounds: CGRect = msg_send![dot_ptrs[0], bounds];
        let d0_in_root: CGRect = msg_send![dot_ptrs[0], convertRect: d0_bounds, toLayer: root_ptr];
        assert_approx(d0_in_root.origin.x, 11.0, &format!("{case}: dot0 x"));
        assert_approx(top_y(d0_in_root), 11.0, &format!("{case}: dot0 top y"));
        assert_approx(d0_in_root.size.width, 2.0, &format!("{case}: dot0 w"));
        assert_approx(d0_in_root.size.height, 2.0, &format!("{case}: dot0 h"));

        let d2_bounds: CGRect = msg_send![dot_ptrs[2], bounds];
        let d2_in_root: CGRect = msg_send![dot_ptrs[2], convertRect: d2_bounds, toLayer: root_ptr];
        assert_approx(d2_in_root.origin.x, 23.0, &format!("{case}: dot2 x"));
        assert_approx(top_y(d2_in_root), 23.0, &format!("{case}: dot2 top y"));
        assert_approx(d2_in_root.size.width, 2.0, &format!("{case}: dot2 w"));
        assert_approx(d2_in_root.size.height, 2.0, &format!("{case}: dot2 h"));
    }
}

#[test]
fn host_keeps_top_down_coordinates_for_flipped_and_unflipped_roots() {
    if !NSThread::is_main_thread() {
        return;
    }
    let root_h = 100.0;
    let bounds = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 200.0, height: root_h },
    };

    // 1. Already-flipped root `CALayer` (matches `WinitView.layer` where `isFlipped == YES`).
    let flipped_root = new_ca_layer();
    // SAFETY: offscreen main-thread `CALayer` created and configured for this test.
    unsafe {
        let _: () = msg_send![&*flipped_root, setBounds: bounds];
        let _: () = msg_send![&*flipped_root, setGeometryFlipped: YES];
    }
    assert_top_down_spinner_in_root(&flipped_root, root_h, true, "flipped root (WinitView.layer)");

    // 2. Unflipped standalone `CALayer`.
    let unflipped_root = new_ca_layer();
    // SAFETY: offscreen main-thread `CALayer` created and configured for this test.
    unsafe {
        let _: () = msg_send![&*unflipped_root, setBounds: bounds];
        let _: () = msg_send![&*unflipped_root, setGeometryFlipped: NO];
    }
    assert_top_down_spinner_in_root(&unflipped_root, root_h, false, "unflipped root");

    // 3. Ancestor-flipped root (`root.isGeometryFlipped == NO`, `root.contentsAreFlipped == YES`).
    let _grandparent = new_ca_layer();
    let child_root = new_ca_layer();
    // SAFETY: offscreen main-thread `CALayer` hierarchy created and configured for this test.
    unsafe {
        let _: () = msg_send![&*_grandparent, setBounds: bounds];
        let _: () = msg_send![&*_grandparent, setGeometryFlipped: YES];
        let _: () = msg_send![&*child_root, setFrame: bounds];
        let _: () = msg_send![&*_grandparent, addSublayer: child_root.as_ptr()];
    }
    assert_top_down_spinner_in_root(&child_root, root_h, true, "ancestor-flipped root");

    // 4. Root orientation toggling across syncs keeps `host.contentsAreFlipped == YES`.
    let flag = Rc::new(Cell::new(PresentFlag::default()));
    let mut host = DotCycleLayers::new(flag);
    let draw0 = sample_draw(1, [20.0, 20.0, 32.0, 32.0], [20.0, 20.0, 32.0, 32.0], Color::WHITE);
    host.sync_into_root_layer_for_test(&unflipped_root, &[draw0], 2.0, SRGB_SDR, 0.0, 1000.0);
    // SAFETY: live main-thread `CALayer`s owned by this test.
    unsafe {
        let host_layer = host.host_layer_for_test().expect("host layer created");
        let geom_flipped: BOOL = msg_send![host_layer, isGeometryFlipped];
        let contents_flipped: BOOL = msg_send![host_layer, contentsAreFlipped];
        assert!(from_objc_bool(geom_flipped));
        assert!(from_objc_bool(contents_flipped));

        // Flip `unflipped_root` to top-down and sync a moved draw.
        let _: () = msg_send![&*unflipped_root, setGeometryFlipped: YES];
    }
    let draw1 = sample_draw(1, [20.0, 24.0, 32.0, 32.0], [20.0, 24.0, 32.0, 32.0], Color::WHITE);
    host.sync_into_root_layer_for_test(&unflipped_root, &[draw1], 2.0, SRGB_SDR, 0.25, 1000.25);
    let ptrs = host.slot_pointers_for_test();
    assert_eq!(ptrs.len(), 1);
    let (clip_ptr, _, dot_ptrs) = &ptrs[0];
    // SAFETY: live main-thread `CALayer`s owned by this test.
    unsafe {
        let host_layer = host.host_layer_for_test().expect("host layer created");
        let geom_flipped: BOOL = msg_send![host_layer, isGeometryFlipped];
        let contents_flipped: BOOL = msg_send![host_layer, contentsAreFlipped];
        assert!(!from_objc_bool(geom_flipped), "sync must clear geometryFlipped once root is flipped");
        assert!(from_objc_bool(contents_flipped), "host.contentsAreFlipped must stay true after root flip");

        let clip_bounds: CGRect = msg_send![*clip_ptr, bounds];
        let clip_in_root: CGRect = msg_send![*clip_ptr, convertRect: clip_bounds, toLayer: unflipped_root.as_ptr()];
        assert_approx(clip_in_root.origin.y, 12.0, "post-flip clip top y");
        let d0_bounds: CGRect = msg_send![dot_ptrs[0], bounds];
        let d0_in_root: CGRect = msg_send![dot_ptrs[0], convertRect: d0_bounds, toLayer: unflipped_root.as_ptr()];
        assert_approx(d0_in_root.origin.y, 13.0, "post-flip dot0 top y");
    }
}

/// Reads `[r, g, b, a]` components and `CGColorSpace::name` from `layer.backgroundColor`.
///
/// # Safety
/// `layer` must be a live main-thread `CALayer` with a non-null RGB `backgroundColor`.
unsafe fn layer_bg_color(layer: &AnyObject) -> (*const CGColor, [f64; 4], Option<String>) {
    // SAFETY: `layer` is a live main-thread `CALayer`; `backgroundColor` returns a borrowed
    // `CGColorRef` (`^{CGColor=}`).
    let bg_ptr: *const CGColor = unsafe { msg_send![layer, backgroundColor] };
    // SAFETY: `bg_ptr` is null or the `CGColor` borrowed from `layer` while alive.
    let bg = unsafe { bg_ptr.as_ref() }.expect("CALayer.backgroundColor must be set");
    let count = bg.number_of_components();
    assert_eq!(count, 4, "RGB CGColor must have 4 components (r, g, b, a)");
    let comps_ptr = bg.components();
    assert!(!comps_ptr.is_null(), "CGColorGetComponents must be non-null");
    // SAFETY: `CGColorGetComponents` points to `count` (`4`) `CGFloat`s while `bg` is alive.
    let comps = unsafe { std::slice::from_raw_parts(comps_ptr, count) };
    let space_name = bg
        .color_space()
        .and_then(|space| space.name())
        .map(|n| n.to_string_utf8());
    (bg_ptr, [comps[0], comps[1], comps[2], comps[3]], space_name)
}

/// Verifies `set_layer_color` sends typed `CGColor` (`^{CGColor=}`) rather than `*const c_void`
/// (`^v`) to `-[CALayer setBackgroundColor:]`.
#[test]
fn set_layer_srgb_color_uses_typed_cgcolor_encoding() {
    crate::testing::on_main();
}

fn set_layer_srgb_color_uses_typed_cgcolor_encoding_on_main(_mtm: crate::testing::MainThreadMarker) {
    let layer = new_ca_layer();
    let rgba = linear_color_to_srgb(Color { r: 0.2, g: 0.5, b: 0.8, a: 0.9 }, false);
    // SAFETY: `layer` is a live main-thread `CALayer` owned by this test; `backgroundColor`
    // returns a borrowed `CGColorRef` (`^{CGColor=}`).
    unsafe {
        set_layer_color(&layer, rgba, BackgroundColorSpace::Srgb);
        let bg: *const CGColor = msg_send![&*layer, backgroundColor];
        assert!(!bg.is_null(), "CALayer.backgroundColor must be set via typed CGColor");
    }
}

/// Verifies `DotCycleLayers` sRGB-encodes linear `Color` values onto dot `CALayer`s, preserves
/// extended-sRGB Display P3 channels on wide-color windows, selects `DeviceRgb` for
/// `MacColorSpace::Unmanaged`, re-syncs in place when color-space config changes, and sanitizes
/// non-finite colors so `matches` never traps `presentsWithTransaction` in a `NaN != NaN` loop.
#[test]
fn dot_layer_background_color_encodes_srgb_wide_color_unmanaged_and_sanitizes_nan() {
    crate::testing::on_main();
}

fn dot_layer_background_color_encodes_srgb_wide_color_unmanaged_and_sanitizes_nan_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    let root = new_ca_layer();
    let bounds = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 200.0, height: 100.0 },
    };
    // SAFETY: `root` is a live main-thread `CALayer`.
    unsafe {
        let _: () = msg_send![&*root, setBounds: bounds];
    }

    let flag = Rc::new(Cell::new(PresentFlag::default()));
    let mut host = DotCycleLayers::new(flag);

    // 1. SDR managed sRGB: `#808080` (linear ~0.216) must land on dot layers as ~128/255 (~0.502)
    //    with straight alpha 0.8 intact.
    let mid_grey = Color::srgb(0x808080).alpha(0.8);
    let expected_mid = linear_color_to_srgb(mid_grey, false);
    let draw_mid = sample_draw(1, [20.0, 20.0, 32.0, 32.0], [20.0, 20.0, 32.0, 32.0], mid_grey);
    host.sync_into_root_layer_for_test(&root, &[draw_mid.clone()], 2.0, SRGB_SDR, 0.0, 1000.0);
    assert!(host.matches(&[draw_mid.clone()], 2.0, SRGB_SDR));
    let ptrs = host.slot_pointers_for_test();
    let dot0 = ptrs[0].2[0];
    // SAFETY: `dot0` is a live `CALayer` owned by `host` on the main thread.
    unsafe {
        let (_, rgba, space_name) = layer_bg_color(&*dot0);
        let expected_grey = 128.0 / 255.0;
        assert!((rgba[0] - expected_grey).abs() < 1e-5, "sRGB #808080 r: got {}", rgba[0]);
        assert!((rgba[1] - expected_grey).abs() < 1e-5, "sRGB #808080 g: got {}", rgba[1]);
        assert!((rgba[2] - expected_grey).abs() < 1e-5, "sRGB #808080 b: got {}", rgba[2]);
        assert_approx(rgba[3], 0.8, "sRGB #808080 straight alpha");
        assert!(
            matches!(
                space_name.as_deref(),
                Some("kCGColorSpaceSRGB" | "kCGColorSpaceExtendedSRGB")
            ),
            "expected managed sRGB color space, got {space_name:?}",
        );
    }

    // 2. Switching `MacColorSpace::Srgb` -> `MacColorSpace::Unmanaged` invalidates `matches` and
    //    re-applies `DeviceRgb` in place (same layer pointers).
    assert!(!host.matches(&[draw_mid.clone()], 2.0, UNMANAGED_SDR));
    host.sync_into_root_layer_for_test(&root, &[draw_mid.clone()], 2.0, UNMANAGED_SDR, 0.1, 1000.1);
    assert!(host.matches(&[draw_mid.clone()], 2.0, UNMANAGED_SDR));
    assert_eq!(host.slot_pointers_for_test(), ptrs);
    // SAFETY: `dot0` is a live `CALayer` owned by `host` on the main thread.
    unsafe {
        let (bg_ptr, rgba, space_name) = layer_bg_color(&*dot0);
        let expected_grey = 128.0 / 255.0;
        assert!((rgba[0] - expected_grey).abs() < 1e-5, "unmanaged #808080 r: got {}", rgba[0]);
        assert!((rgba[1] - expected_grey).abs() < 1e-5, "unmanaged #808080 g: got {}", rgba[1]);
        assert!((rgba[2] - expected_grey).abs() < 1e-5, "unmanaged #808080 b: got {}", rgba[2]);
        assert_approx(rgba[3], 0.8, "unmanaged #808080 alpha");
        assert_eq!(
            space_name.as_deref(),
            Some("kCGColorSpaceDeviceRGB"),
            "unmanaged SDR dot layer must use kCGColorSpaceDeviceRGB",
        );
        let bg = bg_ptr.as_ref().expect("backgroundColor CGColor");
        let expected_dev =
            cg_color(expected_mid, BackgroundColorSpace::DeviceRgb).expect("DeviceRgb CGColor");
        assert!(
            bg.equal_to_color(&expected_dev),
            "unmanaged dot layer CGColor must match DeviceRgb CGColor",
        );
        let expected_srgb =
            cg_color(expected_mid, BackgroundColorSpace::Srgb).expect("Srgb CGColor");
        assert!(
            !bg.equal_to_color(&expected_srgb),
            "unmanaged dot layer CGColor must differ from managed sRGB CGColor",
        );
    }

    // 3. Wide-color Display P3 red preserves extended-sRGB components (>1 and <0) in
    //    `kCGColorSpaceExtendedSRGB`, and toggling `wide_color: false` clamps back to SDR in place.
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let expected_p3 = linear_color_to_srgb(p3_red, true);
    let draw_p3 = sample_draw(1, [20.0, 20.0, 32.0, 32.0], [20.0, 20.0, 32.0, 32.0], p3_red);
    host.sync_into_root_layer_for_test(&root, &[draw_p3.clone()], 2.0, SRGB_WIDE, 0.2, 1000.2);
    assert!(host.matches(&[draw_p3.clone()], 2.0, SRGB_WIDE));
    assert_eq!(host.slot_pointers_for_test(), ptrs);
    // SAFETY: `dot0` is a live `CALayer` owned by `host` on the main thread.
    unsafe {
        let (_, rgba, space_name) = layer_bg_color(&*dot0);
        assert!(rgba[0] > 1.0, "wide-color P3 red must keep r > 1.0: {rgba:?}");
        assert!(rgba[1] < 0.0, "wide-color P3 red must keep g < 0.0: {rgba:?}");
        assert!(rgba[2] < 0.0, "wide-color P3 red must keep b < 0.0: {rgba:?}");
        assert_approx(rgba[0], f64::from(expected_p3[0]), "P3 wide r");
        assert_approx(rgba[1], f64::from(expected_p3[1]), "P3 wide g");
        assert_approx(rgba[2], f64::from(expected_p3[2]), "P3 wide b");
        assert_approx(rgba[3], 1.0, "P3 wide a");
        assert_eq!(space_name.as_deref(), Some("kCGColorSpaceExtendedSRGB"));
    }

    assert!(!host.matches(&[draw_p3.clone()], 2.0, SRGB_SDR));
    host.sync_into_root_layer_for_test(&root, &[draw_p3.clone()], 2.0, SRGB_SDR, 0.3, 1000.3);
    assert!(host.matches(&[draw_p3], 2.0, SRGB_SDR));
    assert_eq!(host.slot_pointers_for_test(), ptrs);
    // SAFETY: `dot0` is a live `CALayer` owned by `host` on the main thread.
    unsafe {
        let (_, rgba, space_name) = layer_bg_color(&*dot0);
        assert_approx(rgba[0], 1.0, "SDR-clamped P3 r");
        assert_approx(rgba[1], 0.0, "SDR-clamped P3 g");
        assert_approx(rgba[2], 0.0, "SDR-clamped P3 b");
        assert_approx(rgba[3], 1.0, "SDR-clamped P3 a");
        assert_eq!(space_name.as_deref(), Some("kCGColorSpaceSRGB"));
    }

    // 4. Non-finite color channels sanitize to 0.0 and `matches` stabilizes on the next frame
    //    instead of holding `presentsWithTransaction = YES` forever via `NaN != NaN`.
    let nan_color = Color { r: f32::NAN, g: f32::INFINITY, b: f32::NEG_INFINITY, a: f32::NAN };
    let draw_nan = sample_draw(1, [20.0, 20.0, 32.0, 32.0], [20.0, 20.0, 32.0, 32.0], nan_color);
    host.sync_into_root_layer_for_test(&root, &[draw_nan.clone()], 2.0, SRGB_SDR, 0.4, 1000.4);
    assert!(
        host.matches(&[draw_nan], 2.0, SRGB_SDR),
        "sanitized NaN color must match steady-state draws without sync churn",
    );
    // SAFETY: `dot0` is a live `CALayer` owned by `host` on the main thread.
    unsafe {
        let (_, rgba, _) = layer_bg_color(&*dot0);
        assert_approx(rgba[0], 0.0, "sanitized NaN r");
        assert_approx(rgba[1], 0.0, "sanitized +Inf g");
        assert_approx(rgba[2], 0.0, "sanitized -Inf b");
        assert_approx(rgba[3], 0.0, "sanitized NaN a");
    }
}

crate::testing::register_main_thread_tests! {
    set_layer_srgb_color_uses_typed_cgcolor_encoding => set_layer_srgb_color_uses_typed_cgcolor_encoding_on_main,
    dot_layer_background_color_encodes_srgb_wide_color_unmanaged_and_sanitizes_nan => dot_layer_background_color_encodes_srgb_wide_color_unmanaged_and_sanitizes_nan_on_main,
    caret_layers_detaches_host_layer_when_empty_and_on_clear => caret_layers_detaches_host_layer_when_empty_and_on_clear_on_main,
}

#[test]
fn caret_blink_animation_timing_bounds_and_timeout() {
    use super::super::caret::{IDLE_TIMEOUT_SECS, blink_animation_timing};

    let (begin, dur, on_frac, rep) = blink_animation_timing(10.0, 0.56, 0.56, 100.0, 110.0).unwrap();
    assert!((begin - 110.0).abs() < 1e-9);
    assert!((dur - 1.12).abs() < 1e-9);
    assert!((on_frac - 0.5).abs() < 1e-9);
    assert!((rep - IDLE_TIMEOUT_SECS).abs() < 1e-9);

    let (_, dur_a, on_a, _) = blink_animation_timing(0.0, 0.6, 0.4, 50.0, 50.0).unwrap();
    assert!((dur_a - 1.0).abs() < 1e-9);
    assert!((on_a - 0.6).abs() < 1e-9);

    // At or past IDLE_TIMEOUT_SECS returns None so the layer rests solid.
    assert!(blink_animation_timing(10.0, 0.56, 0.56, 100.0, 110.0 + IDLE_TIMEOUT_SECS).is_none());
    assert!(blink_animation_timing(10.0, 0.0, 0.56, 100.0, 110.0).is_none());
    assert!(blink_animation_timing(10.0, 0.56, f64::NAN, 100.0, 110.0).is_none());
}

#[test]
fn caret_layers_marks_setup_failed_without_root_layer_and_resets_on_detach() {
    use super::super::caret::CaretLayers;
    use crate::runtime::HostCaretDraw;

    let flag = Rc::new(Cell::new(PresentFlag::default()));
    let mut layers = CaretLayers::new(flag);
    assert!(!layers.setup_failed());
    let draw = HostCaretDraw {
        id: NodeId(7),
        ordinal: 0,
        rect: [10.0, 10.0, 2.0, 16.0],
        clip: [0.0, 0.0, 100.0, 100.0],
        color: Color::WHITE,
        opacity: 1.0,
        radius: 1.0,
        started: 0.0,
        on_secs: 0.56,
        off_secs: 0.56,
    };
    let was_failed = layers.setup_failed();
    let mut presented = false;
    layers.present(&[draw], 1.0, SRGB_SDR, 0.0, || presented = true);
    assert!(presented, "Metal present closure must still run on setup failure");
    assert!(!was_failed && layers.setup_failed(), "first setup failure must transition false -> true");

    // Subsequent GPU-fallback presentation must not re-trigger the recovery transition.
    let was_failed_2 = layers.setup_failed();
    let mut presented_2 = false;
    layers.present(&[], 1.0, SRGB_SDR, 0.016, || presented_2 = true);
    assert!(presented_2);
    assert!(was_failed_2 && layers.setup_failed(), "setup_failed stays latched until detach_all");
    assert!(!(!was_failed_2 && layers.setup_failed()), "subsequent submit must not re-trigger recovery");
    layers.detach_all();
    assert!(!layers.setup_failed(), "detach_all must clear setup_failed for retry after recovery");
}

#[test]
fn ca_carets_env_defaults_off_and_parses_truthy_values() {
    use super::super::caret::{CA_CARETS_ENV, parse_ca_carets_env};

    assert_eq!(CA_CARETS_ENV, "RUNE_CA_CARETS");
    for v in [None, Some(""), Some("0"), Some("false"), Some("FALSE"), Some("no"), Some("NO"), Some("2")] {
        assert!(!parse_ca_carets_env(v), "expected false for {v:?}");
    }
    for v in ["1", " 1 ", "true", "TRUE", "yes", "YES"] {
        assert!(parse_ca_carets_env(Some(v)), "expected true for {v:?}");
    }
}

#[test]
fn caret_layers_detaches_host_layer_when_empty_and_on_clear() {
    crate::testing::on_main();
}

fn caret_layers_detaches_host_layer_when_empty_and_on_clear_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    use super::super::caret::CaretLayers;
    use crate::runtime::HostCaretDraw;
    use rune_objc::foundation::NSUInteger;

    let sublayer_count = |layer: &AnyObject| -> NSUInteger {
        // SAFETY: `layer` is a live main-thread `CALayer`; `sublayers` is nil or a borrowed `NSArray`.
        unsafe {
            let subs: *mut AnyObject = msg_send![layer, sublayers];
            if subs.is_null() { 0 } else { msg_send![subs, count] }
        }
    };
    let root = new_ca_layer();
    let draw = HostCaretDraw {
        id: NodeId(11),
        ordinal: 0,
        rect: [10.0, 10.0, 2.0, 16.0],
        clip: [0.0, 0.0, 100.0, 100.0],
        color: Color::WHITE,
        opacity: 1.0,
        radius: 1.0,
        started: 0.0,
        on_secs: 0.56,
        off_secs: 0.56,
    };
    let mut layers = CaretLayers::new(Rc::new(Cell::new(PresentFlag::default())));
    assert_eq!(sublayer_count(&root), 0);

    layers.sync_into_root_layer_for_test(&root, &[draw], 2.0, SRGB_SDR, 0.0, 1000.0);
    assert_eq!(layers.slot_count(), 1);
    assert_eq!(sublayer_count(&root), 1);
    // SAFETY: retain host layer briefly to confirm its `superlayer` clears after empty sync.
    let host_retained: Retained<AnyObject> = unsafe {
        Retained::retain_raw(std::ptr::from_ref(layers.host_layer_for_test().unwrap()).cast_mut())
            .unwrap()
    };

    layers.sync_into_root_layer_for_test(&root, &[], 2.0, SRGB_SDR, 0.1, 1000.1);
    assert_eq!(layers.slot_count(), 0);
    assert!(layers.host_layer_for_test().is_none());
    assert_eq!(sublayer_count(&root), 0);
    // SAFETY: `host_retained` is alive on the main thread.
    unsafe {
        let sup: *mut AnyObject = msg_send![&*host_retained, superlayer];
        assert!(sup.is_null(), "empty sync must detach host_layer from root_layer");
    }

    // Re-syncing after empty detach recreates and attaches host_layer cleanly.
    layers.sync_into_root_layer_for_test(&root, &[draw], 2.0, SRGB_SDR, 0.2, 1000.2);
    assert_eq!(layers.slot_count(), 1);
    assert!(layers.host_layer_for_test().is_some());
    assert_eq!(sublayer_count(&root), 1);

    // `clear()` also detaches host_layer, and a subsequent sync re-attaches it cleanly.
    layers.clear();
    assert_eq!(layers.slot_count(), 0);
    assert!(layers.host_layer_for_test().is_none());
    assert_eq!(sublayer_count(&root), 0);
    layers.clear();
    assert_eq!(sublayer_count(&root), 0);
    layers.sync_into_root_layer_for_test(&root, &[draw], 2.0, SRGB_SDR, 0.3, 1000.3);
    assert_eq!(layers.slot_count(), 1);
    assert_eq!(sublayer_count(&root), 1);
}
