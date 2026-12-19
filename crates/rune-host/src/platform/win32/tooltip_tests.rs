use bytemuck::{Zeroable as _, bytes_of};
use rune_paint::{Instance, KIND_RECT, KIND_SHADOW, KIND_TRIANGLE, NO_CLIP};

use crate::Side;
use crate::runtime::input::help::Drawn;
use crate::runtime::input::help::machine::{Target, Tip};
use crate::runtime::types::NodePath;
use crate::runtime::{Env, HelpLook, RuntimeCore};
use crate::text::TextSystem;

use super::*;

fn test_rt() -> RuntimeCore {
    RuntimeCore::new((320.0, 200.0), Env::default(), TextSystem::default())
}

fn rect_instance(x: f32) -> Instance {
    let mut inst = Instance::zeroed();
    inst.rect = [x, 10.0, 20.0, 12.0];
    inst.params = [0.0, KIND_RECT, 0.0, 1.0];
    inst.clip = NO_CLIP;
    inst
}

fn dummy_drawn() -> Drawn {
    Drawn {
        text: "Help".into(),
        icons: Vec::new(),
        anchor: [0.0, 0.0, 20.0, 20.0],
        side: Side::Bottom,
        alpha: 1.0,
        scale: 1.0,
        secure: false,
    }
}

fn seed_open_tooltip(rt: &mut RuntimeCore) {
    let target = Target { path: NodePath::default(), link: None };
    rt.instances = vec![rect_instance(1.0), rect_instance(2.0), rect_instance(10.0), rect_instance(20.0)];
    rt.pointer.help.state = Tip::Open { target, since: 0.0 };
    rt.pointer.help.tip = Some(("Help".into(), [0.0, 0.0, 40.0, 20.0]));
    rt.pointer.help.drawn = Some(dummy_drawn());
    rt.pointer.help.instances_start = 2;
    rt.pointer.help.instances_end = 4;
}

#[test]
fn tooltip_ex_style_matches_owned_layered_contract() {
    assert_ne!(TOOLTIP_EX_STYLE & layered::WS_EX_LAYERED, 0);
    assert_ne!(TOOLTIP_EX_STYLE & layered::WS_EX_TRANSPARENT, 0);
    assert_ne!(TOOLTIP_EX_STYLE & layered::WS_EX_NOACTIVATE, 0);
    assert_ne!(TOOLTIP_EX_STYLE & layered::WS_EX_TOOLWINDOW, 0);
    assert_eq!(TOOLTIP_EX_STYLE & layered::WS_EX_TOPMOST, 0);
    assert_eq!(TOOLTIP_EX_STYLE & layered::WS_EX_NOREDIRECTIONBITMAP, 0);
}

#[test]
fn tooltip_slice_gating_switches_on_child_hwnds() {
    assert_eq!(tooltip_route(false, true), TooltipRoute::Inline);
    assert_eq!(tooltip_route(true, false), TooltipRoute::Inline);
    assert_eq!(tooltip_route(true, true), TooltipRoute::LayeredPopup);

    // Without child HWNDs, inline swapchain rendering stays completely untouched.
    assert_eq!(
        tooltip_slice_gate(false, true, (10, 14), false, true),
        TooltipSliceAction::KeepInline
    );
    // Transitioning away from child HWNDs restores any detached slice back inline.
    assert_eq!(
        tooltip_slice_gate(false, true, (10, 10), true, false),
        TooltipSliceAction::RestoreInline
    );
    // With child HWNDs and a successful popup present, omit the tooltip range from swapchain.
    assert_eq!(
        tooltip_slice_gate(true, true, (10, 14), false, true),
        TooltipSliceAction::OmitFromSwapchain(10, 14)
    );
    // Already-detached slice with popup still presented needs no further mutation.
    assert_eq!(
        tooltip_slice_gate(true, true, (10, 10), true, true),
        TooltipSliceAction::KeepInline
    );
    // If CPU paint / present fails, keep inline (or restore if previously detached).
    assert_eq!(
        tooltip_slice_gate(true, true, (10, 14), false, false),
        TooltipSliceAction::KeepInline
    );
    assert_eq!(
        tooltip_slice_gate(true, true, (10, 10), true, false),
        TooltipSliceAction::RestoreInline
    );
    // Empty tooltip slice never triggers omission.
    assert_eq!(
        tooltip_slice_gate(true, true, (10, 10), false, true),
        TooltipSliceAction::KeepInline
    );
}

#[test]
fn popup_bounds_and_work_area_clamping() {
    assert_eq!(popup_bounds_from_px([10.0, 10.0, 10.0, 20.0]), None);
    assert_eq!(popup_bounds_from_px([10.0, 20.0, 5.0, 25.0]), None);
    assert_eq!(popup_bounds_from_px([f32::NAN, 0.0, 10.0, 10.0]), None);
    assert_eq!(popup_bounds_from_px([0.0, 0.0, f32::INFINITY, 10.0]), None);

    // Fractional coordinates expand outward and negative shadow bleed is preserved.
    let bounds = popup_bounds_from_px([-4.2, 12.7, 95.3, 44.1]).expect("valid bounds");
    assert_eq!(bounds.client_origin, (-5, 12));
    assert_eq!(bounds.size, (101, 33));

    // Work-area clamping keeps the popup inside the target monitor work area.
    let work = Some([0, 0, 1920, 1040]);
    assert_eq!(clamp_popup_to_work_area((1860, 1020), bounds, work), (1819, 1007));
    assert_eq!(clamp_popup_to_work_area((2, 0), bounds, work), (0, 12));
    assert_eq!(clamp_popup_to_work_area((100, 200), bounds, None), (95, 212));

    // Oversized tooltip clamps cleanly to the layered surface cap.
    let huge = popup_bounds_from_px([0.0, 0.0, 50_000.0, 50_000.0]).expect("clamped bounds");
    assert!(huge.size.0 <= layered::MAX_LAYERED_DIM);
    assert!(huge.size.1 <= layered::MAX_LAYERED_DIM);
    assert!((huge.size.0 as usize) * (huge.size.1 as usize) * 4 <= layered::MAX_LAYERED_BYTES);
}

#[test]
fn premultiplied_bgra_conversion_and_clamping() {
    assert_eq!(premultiply_bgra_pixel(255, 128, 64, 0), [0, 0, 0, 0]);
    assert_eq!(premultiply_bgra_pixel(255, 128, 64, 255), [64, 128, 255, 255]);
    assert_eq!(premultiply_bgra_pixel(255, 200, 100, 128), [50, 100, 128, 128]);

    // Strided 2x1 row with 4 trailing padding bytes preserved untouched.
    let mut buf = [
        200, 50, 120, 100, // exceeds alpha on B and R
        10, 20, 30, 0, // non-zero RGB at alpha 0
        0xAA, 0xBB, 0xCC, 0xDD, // stride padding past width
    ];
    clamp_premultiplied_bgra(&mut buf, (2, 1), 12);
    assert_eq!(buf, [100, 50, 100, 100, 0, 0, 0, 0, 0xAA, 0xBB, 0xCC, 0xDD]);
}

#[test]
fn translate_instances_shifts_card_shadow_and_arrow_triangle() {
    let mut shadow = Instance::zeroed();
    shadow.rect = [100.0, 50.0, 80.0, 30.0];
    shadow.params = [0.0, KIND_SHADOW, 8.0, 1.0];
    shadow.clip = NO_CLIP;

    let mut card = Instance::zeroed();
    card.rect = [100.0, 50.0, 80.0, 30.0];
    card.params = [0.0, KIND_RECT, 0.0, 1.0];
    card.clip = NO_CLIP;

    let mut arrow = Instance::zeroed();
    arrow.rect = [135.0, 44.0, 10.0, 6.0];
    arrow.radii = [135.0, 50.0, 145.0, 50.0];
    arrow.uv = [140.0, 44.0, 0.0, 0.0];
    arrow.params = [6.0, KIND_TRIANGLE, 0.0, 1.0];
    arrow.clip = NO_CLIP;

    let src = [shadow, card, arrow];
    let mut out = Vec::new();
    translate_instances_into(&src, (80, 30), &mut out);
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].rect, [20.0, 20.0, 80.0, 30.0]);
    assert_eq!(out[1].rect, [20.0, 20.0, 80.0, 30.0]);
    assert_eq!(out[2].rect, [55.0, 14.0, 10.0, 6.0]);
    assert_eq!(out[2].radii, [55.0, 20.0, 65.0, 20.0]);
    assert_eq!(out[2].uv, [60.0, 14.0, 0.0, 0.0]);

    let bounds = PopupBounds { client_origin: (80, 30), size: (120, 60) };
    let h1 = tooltip_instances_hash(&src, bounds);
    let mut moved = src;
    moved[1].rect[0] += 1.0;
    assert_ne!(h1, tooltip_instances_hash(&moved, bounds));
}

#[test]
fn capture_exclusion_mirrors_owner_and_fails_closed() {
    let mut excl = CaptureExclusion::default();
    assert!(!excl.is_applied());

    // Unexcluded owner + non-secure tooltip skips SetWindowDisplayAffinity.
    assert!(excl.sync(false, false, |_| panic!("unexpected affinity call")));

    // Failed WDA_EXCLUDEFROMCAPTURE must fail closed and never be cached as applied.
    let mut calls = Vec::new();
    assert!(!excl.sync(true, false, |ex| {
        calls.push(ex);
        false
    }));
    assert_eq!(calls, [true]);
    assert!(!excl.is_applied());

    // Subsequent sync retries because the failure was not cached.
    assert!(excl.sync(true, false, |ex| {
        calls.push(ex);
        true
    }));
    assert_eq!(calls, [true, true]);
    assert!(excl.is_applied());

    // Steady excluded state or handoff from owner exclusion to secure tooltip avoids syscalls.
    assert!(excl.sync(true, false, |_| panic!("unexpected redundant call")));
    assert!(excl.sync(false, true, |_| panic!("secure tooltip keeps exclusion")));

    // Failed clear (WDA_NONE) keeps the popup protected and is not cached as cleared.
    assert!(excl.sync(false, false, |ex| {
        calls.push(ex);
        false
    }));
    assert_eq!(calls, [true, true, false]);
    assert!(excl.is_applied());

    // Successful clear updates cached state; secure tooltip failure also fails closed.
    assert!(excl.sync(false, false, |ex| {
        calls.push(ex);
        true
    }));
    assert!(!excl.is_applied());
    assert!(!excl.sync(false, true, |ex| {
        calls.push(ex);
        false
    }));
    assert_eq!(calls, [true, true, false, false, true]);
    assert!(!excl.is_applied());
}

#[test]
fn capture_exclusion_enables_before_present_and_clears_only_after() {
    let mut excl = CaptureExclusion::default();
    let mut events = Vec::new();

    // Unexcluded -> unexcluded touches neither hook.
    assert!(excl.enable_before_present(false, false, |_| panic!("unexpected enable")));
    assert!(!excl.needs_clear(false, false));
    excl.clear_after_present(false, false, |_| panic!("unexpected clear"));

    // Enabling (false -> true) runs before present and fails closed on error.
    assert!(!excl.enable_before_present(false, true, |ex| {
        assert!(ex);
        events.push("enable_fail");
        false
    }));
    assert!(!excl.is_applied());

    assert!(excl.enable_before_present(false, true, |ex| {
        assert!(ex);
        events.push("enable");
        true
    }));
    events.push("present_secure");
    excl.clear_after_present(false, true, |_| panic!("must not clear while secure"));
    assert!(excl.is_applied());

    // Switching to ordinary (true -> false) defers clear until replacement pixels succeed.
    assert!(excl.enable_before_present(false, false, |_| panic!("must not clear before present")));
    assert!(excl.needs_clear(false, false));
    assert!(excl.is_applied());

    // Simulated present failure skips clear_after_present, keeping exclusion enabled (caller hides).
    assert!(excl.is_applied());

    // Failed WDA_NONE after present keeps exclusion applied and pending retry.
    events.push("present_ordinary_1");
    excl.clear_after_present(false, false, |ex| {
        assert!(!ex);
        events.push("clear_fail");
        false
    });
    assert!(excl.is_applied());
    assert!(excl.needs_clear(false, false));

    // Successful present followed by successful WDA_NONE clears exclusion in strict order.
    events.push("present_ordinary_2");
    excl.clear_after_present(false, false, |ex| {
        assert!(!ex);
        events.push("clear");
        true
    });
    assert!(!excl.is_applied());
    assert!(!excl.needs_clear(false, false));
    assert_eq!(
        events,
        ["enable_fail", "enable", "present_secure", "present_ordinary_1", "clear_fail", "present_ordinary_2", "clear"]
    );
}

#[test]
fn help_instances_detach_and_restore_round_trip() {
    let mut rt = test_rt();
    rt.track_marks = true;
    seed_open_tooltip(&mut rt);
    rt.marks = vec![11, 12, 13, 14];
    let t0 = rt.instances[2];
    let t1 = rt.instances[3];

    assert!(rt.has_visible_help());
    assert_eq!(rt.help_instance_range(), 2..4);
    assert_eq!(rt.help_instances().len(), 2);

    assert!(rt.detach_help_instances());
    assert!(!rt.detach_help_instances());
    assert_eq!(rt.instances.len(), 2);
    assert_eq!(rt.marks, [11, 12]);
    assert_eq!(rt.help_instance_range(), 2..2);
    assert_eq!(rt.help_instances().len(), 2);
    assert_eq!(bytes_of(&rt.help_instances()[0]), bytes_of(&t0));
    assert_eq!(bytes_of(&rt.help_instances()[1]), bytes_of(&t1));

    assert!(rt.restore_detached_help_instances());
    assert!(!rt.restore_detached_help_instances());
    assert_eq!(rt.instances.len(), 4);
    assert_eq!(rt.marks, [11, 12, 0, 0]);
    assert_eq!(rt.help_instance_range(), 2..4);
    assert_eq!(bytes_of(&rt.instances[2]), bytes_of(&t0));
    assert_eq!(bytes_of(&rt.instances[3]), bytes_of(&t1));
}

#[test]
fn help_dismissal_clears_detached_instances_without_update_help() {
    // Scroll dismissal clears detached instances immediately (so PoseOnly never shows a stale popup).
    let mut rt = test_rt();
    seed_open_tooltip(&mut rt);
    assert!(rt.detach_help_instances());
    rt.dismiss_help_on_scroll();
    assert!(!rt.has_visible_help());
    assert!(rt.help_instances().is_empty());
    assert!(!rt.restore_detached_help_instances());
    assert_eq!(rt.instances.len(), 2);

    // Dismissing with reduced motion / zero exit fade also clears detached instances immediately.
    let mut rt = test_rt();
    rt.commit.defaults.help = Some(HelpLook::system(false).fade(0.0, 0.2, 0.96));
    rt.reduced_motion = true;
    seed_open_tooltip(&mut rt);
    assert!(rt.detach_help_instances());
    rt.dismiss_help();
    assert!(!rt.has_visible_help());
    assert!(rt.help_instances().is_empty());
    assert!(!rt.restore_detached_help_instances());

    // Dismissing with an active exit fade keeps the leaving slice until scroll cancels it.
    let mut rt = test_rt();
    rt.commit.defaults.help = Some(HelpLook::system(false).fade(0.0, 0.2, 0.96));
    seed_open_tooltip(&mut rt);
    assert!(rt.detach_help_instances());
    rt.dismiss_help();
    assert!(rt.has_visible_help());
    assert_eq!(rt.help_instances().len(), 2);
    rt.dismiss_help_on_scroll();
    assert!(!rt.has_visible_help());
    assert!(rt.help_instances().is_empty());
    assert!(!rt.restore_detached_help_instances());
}
