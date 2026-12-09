//! macOS QuartzCore unit tests for [`DotCycleLayers`]: `CALayer` hierarchy creation,
//! `CAKeyframeAnimation` attachment & phase alignment, update-in-place without recreating layers,
//! and clean removal on fallback / unmount / drop.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;
use rune_motion::NodeId;

use super::{ANIMATION_KEY, DotCycleLayers, HOST_Z_POSITION, phase_begin_time};
use crate::runtime::HostDotCycleDraw;
use crate::system_material::PresentFlag;
use crate::{Color, Cycle, DotCycle, DotCycleDot};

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
        spec: DotCycle { view: 16.0, color, fps: 30.0, dots: SAMPLE_DOTS },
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
    if objc2::MainThreadMarker::new().is_none() {
        return;
    }
    let layer_cls = AnyClass::get(c"CALayer").expect("QuartzCore CALayer");
    // SAFETY: offscreen `CALayer` created and mutated on the main thread for this test.
    let root: Retained<AnyObject> = unsafe { msg_send![layer_cls, new] };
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
    host.sync_into_root_layer_for_test(&root, &[draw0.clone()], 2.0, 0.0, 1000.0);

    assert!(host.matches(&[draw0.clone()], 2.0));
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
        let flipped: Bool = msg_send![host_layer, isGeometryFlipped];
        assert!(flipped.as_bool());
        let host_super: *mut AnyObject = msg_send![host_layer, superlayer];
        assert_eq!(host_super.cast_const(), Retained::as_ptr(&root));

        let masks: Bool = msg_send![*clip_ptr, masksToBounds];
        assert!(masks.as_bool());
        let clip_frame: CGRect = msg_send![*clip_ptr, frame];
        assert_eq!(clip_frame.origin.x, 10.0);
        assert_eq!(clip_frame.origin.y, 10.0);
        assert_eq!(clip_frame.size.width, 16.0);
        assert_eq!(clip_frame.size.height, 16.0);

        // Dot 0 & Dot 2 carry repeating `CAKeyframeAnimation` on `"opacity"`; centre Dot 1 is steady.
        let a0: *mut AnyObject = msg_send![dot_ptrs[0], animationForKey: &*anim_key];
        let a1: *mut AnyObject = msg_send![dot_ptrs[1], animationForKey: &*anim_key];
        let a2: *mut AnyObject = msg_send![dot_ptrs[2], animationForKey: &*anim_key];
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
    host.sync_into_root_layer_for_test(&root, &[draw0.clone()], 2.0, 0.25, 1000.25);
    assert_eq!(host.slot_pointers_for_test(), ptrs_before);

    // Updating clip, position, and color mutates layers in place without recreating them.
    let draw_moved = sample_draw(
        1,
        [20.0, 20.0, 32.0, 32.0],
        [20.0, 28.0, 32.0, 24.0],
        Color { r: 0.2, g: 0.6, b: 1.0, a: 0.8 },
    );
    host.sync_into_root_layer_for_test(&root, &[draw_moved.clone()], 2.0, 0.5, 1000.5);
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
    let clip_retained: Retained<AnyObject> = unsafe { Retained::retain(clip_ptr.cast_mut()).unwrap() };
    host.sync_into_root_layer_for_test(&root, &[], 2.0, 0.75, 1000.75);
    assert!(host.slot_pointers_for_test().is_empty());
    // SAFETY: `clip_retained` is alive; verify it was removed from its superlayer.
    unsafe {
        let sup: *mut AnyObject = msg_send![&*clip_retained, superlayer];
        assert!(sup.is_null(), "fallback/unmount must detach clip CALayer");
    }

    // Re-mounting then dropping detaches the host layer cleanly.
    let host_retained: Retained<AnyObject> = unsafe {
        Retained::retain((host.host_layer_for_test().unwrap() as *const AnyObject).cast_mut()).unwrap()
    };
    host.sync_into_root_layer_for_test(&root, &[draw0], 2.0, 1.0, 1001.0);
    drop(host);
    // SAFETY: `host_retained` is alive; verify `Drop` detached it from `root`.
    unsafe {
        let sup: *mut AnyObject = msg_send![&*host_retained, superlayer];
        assert!(sup.is_null(), "Drop must detach host CALayer");
    }
}