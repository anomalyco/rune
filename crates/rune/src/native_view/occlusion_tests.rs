//! Deterministic cross-platform tests for non-modal overlay occlusion over hosted
//! [`NativeView`](super::NativeView)s: anchored popovers, menus, `El::help` tooltips, toasts,
//! higher `paint_order` / `.raise()` elements, `Presented` invalidation, cutout geometry,
//! rounded-corner hit testing, and overlapping boolean subtraction.

use crate::{Align, Color, Cx, El, Env, NativeView, Occluder, Runtime, Side, el};

use super::cutout::{
    ClipCutout, ClipMask, MAX_SUBTRACT_RECTS, MaskPlan, clip_cutouts_from_draw, plan_mask,
    point_in_cutout, point_in_cutouts, point_occluded_by_mask, subtract_rects,
};
use super::{AppliedState, shown_matches_draws};
use super::windows::plan::{
    SlotDiff, SlotTransition, WinAppliedState, WinClipRegion, WinCutout, plan_visibility_step,
    shown_matches_win_draws,
};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

fn assert_rect_f32(actual: [f32; 4], expected: [f32; 4], label: &str) {
    assert!(
        approx(actual[0], expected[0])
            && approx(actual[1], expected[1])
            && approx(actual[2], expected[2])
            && approx(actual[3], expected[3]),
        "{label}: expected {expected:?}, got {actual:?}",
    );
}

#[test]
fn non_modal_anchored_popover_occludes_native_view_and_closing_restores_it() {
    struct State {
        slot: NativeView,
        popover_open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .size(300.0, 220.0)
            .child(el().key("trigger").absolute(20.0, 10.0).size(80.0, 24.0))
            .child(
                el().key("host")
                    .absolute(10.0, 40.0)
                    .size(200.0, 140.0)
                    .native_view(&s.slot),
            );
        if s.popover_open {
            root = root.child(
                el().key("popover")
                    .anchored("trigger", Side::Bottom, Align::Start, 4.0)
                    .size(120.0, 80.0)
                    .radius(8.0)
                    .fill(rgb(0.18, 0.19, 0.22)),
            );
        }
        root
    }

    let slot = NativeView::new();
    let mut rt = Runtime::new(
        State { slot: slot.clone(), popover_open: false },
        view,
        (300.0, 220.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Closed: native view is unoccluded with empty occluders, cutouts, and Win32 clip region.
    assert_eq!(rt.native_views().len(), 1);
    assert!(rt.native_views()[0].occluders.is_empty());
    let shown_apple: Vec<AppliedState> = rt
        .native_views()
        .iter()
        .map(|d| AppliedState::from_draw(d, rt.window_scale()))
        .collect();
    assert!(shown_apple[0].cutouts.is_empty());
    let (shown_win, _) = plan_visibility_step(&[], rt.native_views());
    assert_eq!(shown_win[0].clip_region, None);

    // Open anchored popover overlapping the native view: exact physical-pixel occluder is recorded.
    rt.state.popover_open = true;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.native_views().len(), 1);
    let draw = &rt.native_views()[0];
    assert_eq!(draw.view_id, slot.id());
    assert_eq!(draw.occluders.len(), 1, "anchored popover must occlude native view");
    // Trigger bottom is y=34pt + 4pt gap = 38pt; popover is [20, 38, 120, 80] pt = [40, 76, 240, 160] px.
    assert_rect_f32(draw.occluders[0].rect, [40.0, 76.0, 240.0, 160.0], "popover px rect");
    assert_rect_f32(draw.occluders[0].radii, [16.0; 4], "popover px radii");
    assert!(draw.occluders[0].is_opaque());

    let pt_occs = draw.occluders_points(rt.window_scale());
    assert_eq!(pt_occs.len(), 1);
    assert_rect_f32(pt_occs[0].rect, [20.0, 38.0, 120.0, 80.0], "popover pt rect");
    assert_rect_f32(pt_occs[0].radii, [8.0; 4], "popover pt radii");

    // Both Apple and Windows host planners detect the occlusion change.
    assert!(!shown_matches_draws(&shown_apple, rt.native_views(), rt.window_scale()));
    assert!(!shown_matches_win_draws(&shown_win, rt.native_views()));

    let next_apple = AppliedState::from_draw(draw, rt.window_scale());
    assert_eq!(next_apple.cutouts.len(), 1);
    // Clip frame is [10, 40, 200, 140] pt; popover [20, 38, 120, 80] pt clips top 2pt against clip_frame.
    assert!((next_apple.cutouts[0].rect[0] - 10.0).abs() < 0.05);
    assert!((next_apple.cutouts[0].rect[1] - 0.0).abs() < 0.05);
    assert!((next_apple.cutouts[0].rect[2] - 120.0).abs() < 0.05);
    assert!((next_apple.cutouts[0].rect[3] - 78.0).abs() < 0.05);
    // Top edge was trimmed -> top-left/top-right radii zeroed; bottom corners keep 8pt.
    assert_eq!(next_apple.cutouts[0].radii[0], 0.0);
    assert_eq!(next_apple.cutouts[0].radii[1], 0.0);
    assert!((next_apple.cutouts[0].radii[2] - 8.0).abs() < 0.05);
    assert!((next_apple.cutouts[0].radii[3] - 8.0).abs() < 0.05);

    let (shown_win2, tx_win) = plan_visibility_step(&shown_win, rt.native_views());
    assert_eq!(tx_win.len(), 1);
    assert!(matches!(
        tx_win[0],
        SlotTransition::Update {
            diff: SlotDiff { clip_region_changed: true, clip_changed: false, .. },
            ..
        }
    ));
    assert_eq!(
        shown_win2[0].clip_region,
        Some(WinClipRegion {
            width: 400,
            height: 280,
            cutouts: vec![WinCutout {
                left: 20,
                top: -4,
                right: 260,
                bottom: 156,
                ellipse: 32,
            }],
        })
    );

    // Close popover: native view immediately returns to unoccluded state.
    rt.state.popover_open = false;
    rt.invalidate();
    rt.frame(0.032);
    assert_eq!(rt.native_views().len(), 1);
    assert!(rt.native_views()[0].occluders.is_empty());
    assert!(shown_matches_draws(&shown_apple, rt.native_views(), rt.window_scale()));
    assert!(shown_matches_win_draws(&shown_win, rt.native_views()));
}

#[test]
fn non_overlapping_popover_beside_native_view_leaves_it_unoccluded() {
    let slot = NativeView::new();
    let mut rt = Runtime::new(
        slot,
        |s, _| {
            el().size(320.0, 200.0)
                .child(el().key("host").absolute(10.0, 10.0).size(120.0, 100.0).native_view(s))
                // Beside the native view (10pt gap)
                .child(
                    el().key("beside")
                        .absolute(140.0, 10.0)
                        .size(120.0, 100.0)
                        .fill(rgb(0.2, 0.2, 0.2)),
                )
                // Edge-touching right border (x = 130.0) without intersecting
                .child(
                    el().key("touching")
                        .absolute(130.0, 10.0)
                        .size(10.0, 100.0)
                        .fill(rgb(0.3, 0.3, 0.3)),
                )
        },
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    let draw = &rt.native_views()[0];
    assert!(draw.occluders.is_empty(), "non-overlapping overlays must leave native view untouched");
    assert!(!draw.inert);
    assert!(AppliedState::from_draw(draw, 1.0).cutouts.is_empty());
    assert_eq!(WinAppliedState::from_draw(draw).unwrap().clip_region, None);
}

#[test]
fn paint_order_raise_and_toast_occlude_while_earlier_siblings_do_not() {
    struct State {
        slot: NativeView,
        toast_order: i16,
        raised: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let toast = el()
            .key("toast")
            .absolute(20.0, 20.0)
            .size(100.0, 40.0)
            .radius(6.0)
            .fill(rgb(0.1, 0.1, 0.1))
            .paint_order(s.toast_order);
        let toast = if s.raised { toast.raise() } else { toast };
        el().size(240.0, 160.0)
            // Earlier sibling behind the native view -> must never occlude it.
            .child(
                el().key("bg")
                    .absolute(0.0, 0.0)
                    .size(200.0, 160.0)
                    .fill(rgb(0.9, 0.9, 0.9)),
            )
            // Earlier in tree order, but raised or given higher paint_order when active.
            .child(toast)
            .child(
                el().key("host")
                    .absolute(10.0, 10.0)
                    .size(160.0, 120.0)
                    .paint_order(0)
                    .native_view(&s.slot),
            )
    }

    let slot = NativeView::new();
    let mut rt = Runtime::new(
        State { slot, toast_order: -1, raised: false },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.native_views()[0].occluders.is_empty(),
        "earlier sibling / lower paint_order behind native view must not occlude it"
    );

    // Higher paint_order lifts toast above native view.
    rt.state.toast_order = 10;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.native_views()[0].occluders.len(), 1);
    assert_rect_f32(rt.native_views()[0].occluders[0].rect, [20.0, 20.0, 100.0, 40.0], "toast");

    // Lower paint_order again, then lift via `.raise()`.
    rt.state.toast_order = 0;
    rt.state.raised = true;
    rt.invalidate();
    rt.frame(0.032);
    assert_eq!(rt.native_views()[0].occluders.len(), 1);

    // Clear `.raise()` so toast returns behind native view in tree order.
    rt.state.raised = false;
    rt.invalidate();
    rt.frame(0.048);
    assert!(rt.native_views()[0].occluders.is_empty());
}

#[test]
fn help_tooltip_overlapping_native_view_occludes_and_dismissal_restores() {
    let slot = NativeView::new();
    let mut rt = Runtime::new(
        slot,
        |s, _| {
            el().size(300.0, 240.0)
                .child(el().key("btn").absolute(40.0, 10.0).size(60.0, 24.0).help("Save changes"))
                .child(el().key("host").absolute(0.0, 36.0).size(300.0, 180.0).native_view(s))
        },
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.native_views()[0].occluders.is_empty());

    // Hover button long enough for built-in tooltip to open over the native view below it.
    rt.pointer_move(70.0, 22.0);
    rt.frame(1.0 / 60.0);
    let delay = rt.help_delay;
    rt.frame(delay + 0.5);
    rt.frame(0.5);
    assert!(rt.help_tooltip().is_some(), "tooltip must be open");
    assert_eq!(
        rt.native_views()[0].occluders.len(),
        1,
        "built-in El::help tooltip over native_view must be reported as an occluder"
    );

    // Move away so tooltip dismisses and finishes any fade-out.
    rt.pointer_move(280.0, 220.0);
    rt.frame(1.0 / 60.0);
    rt.frame(2.0);
    assert!(rt.native_views()[0].occluders.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn presented_detects_non_modal_occlusion_open_move_and_close() {
    use crate::window::Presented;

    let cfg = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width: 240,
        height: 160,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
        color_space: Default::default(),
    };
    struct State {
        slot: NativeView,
        popover_x: Option<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .size(240.0, 160.0)
            .child(el().key("host").absolute(10.0, 10.0).size(180.0, 120.0).native_view(&s.slot));
        if let Some(x) = s.popover_x {
            root = root.child(
                el().key("pop")
                    .absolute(x, 20.0)
                    .size(60.0, 50.0)
                    .fill(rgb(0.2, 0.2, 0.25)),
            );
        }
        root
    }

    let slot = NativeView::new();
    let mut rt = Runtime::new(
        State { slot, popover_x: None },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);
    assert!(presented.as_ref().is_some_and(|p| p.unchanged(&rt, &cfg, false, None)));

    // Opening popover invalidates Presented.
    rt.state.popover_x = Some(30.0);
    rt.invalidate();
    rt.frame(0.016);
    assert!(presented.as_ref().is_some_and(|p| !p.unchanged(&rt, &cfg, false, None)));
    Presented::record(&mut presented, &rt, &cfg, false);
    assert!(presented.as_ref().is_some_and(|p| p.unchanged(&rt, &cfg, false, None)));

    // Moving popover invalidates Presented.
    rt.state.popover_x = Some(70.0);
    rt.invalidate();
    rt.frame(0.032);
    assert!(presented.as_ref().is_some_and(|p| !p.unchanged(&rt, &cfg, false, None)));
    Presented::record(&mut presented, &rt, &cfg, false);

    // Closing popover invalidates Presented and clears occluders.
    rt.state.popover_x = None;
    rt.invalidate();
    rt.frame(0.048);
    assert!(rt.native_views()[0].occluders.is_empty());
    assert!(presented.as_ref().is_some_and(|p| !p.unchanged(&rt, &cfg, false, None)));
}

#[test]
fn cutout_geometry_hit_testing_and_overlapping_boolean_subtraction() {
    let occ = Occluder {
        rect: [40.0, 40.0, 100.0, 80.0],
        radii: [20.0; 4],
        alpha: 1.0,
        color: Some(rgb(0.2, 0.2, 0.2)),
    };
    let cutouts = clip_cutouts_from_draw([10.0, 10.0, 100.0, 80.0], &[occ], 2.0);
    assert_eq!(cutouts.len(), 1);
    let c = cutouts[0];
    // At 2x scale: occ is [20, 20, 50, 40] pt -> local [10, 10, 50, 40] pt, radius 10 pt.
    assert_eq!(c.rect, [10.0, 10.0, 50.0, 40.0]);
    assert_eq!(c.radii, [10.0; 4]);

    // Hit testing respects rounded corners.
    assert!(point_in_cutout(35.0, 30.0, &c), "center of cutout must hit");
    assert!(!point_in_cutout(5.0, 5.0, &c), "outside bounding box must miss");
    assert!(
        !point_in_cutout(10.5, 10.5, &c),
        "transparent corner outside rounded arc must miss"
    );
    assert!(
        point_in_cutout(16.0, 16.0, &c),
        "point inside rounded corner arc must hit"
    );
    assert!(point_in_cutouts(35.0, 30.0, &cutouts));

    // Empty -> None, single -> EvenOddCutouts, full square cover -> FullyOccluded.
    assert_eq!(plan_mask(100.0, 80.0, &[]), MaskPlan::None);
    assert_eq!(plan_mask(100.0, 80.0, &cutouts), MaskPlan::EvenOddCutouts);
    let full = ClipCutout { rect: [0.0, 0.0, 100.0, 80.0], radii: [0.0; 4] };
    assert_eq!(plan_mask(100.0, 80.0, &[full]), MaskPlan::FullyOccluded);

    // Two overlapping cutouts use exact boolean subtraction (no even-odd double-overlap hole!).
    let a = ClipCutout { rect: [10.0, 10.0, 50.0, 50.0], radii: [0.0; 4] };
    let b = ClipCutout { rect: [40.0, 20.0, 50.0, 50.0], radii: [0.0; 4] };
    let MaskPlan::DisjointVisibleRects(vis) = plan_mask(100.0, 80.0, &[a, b]) else {
        panic!("overlapping cutouts must produce DisjointVisibleRects");
    };
    // Exact area check: 100*80 - (50*50 + 50*50 - 20*40) = 8000 - 4200 = 3800.
    let area: f64 = vis.iter().map(|r| r[2] * r[3]).sum();
    assert!((area - 3800.0).abs() < 1e-6, "expected exact uncovered area 3800, got {area}");

    // Every point inside the overlap `a ∩ b` (e.g. (50, 35)) must be excluded from all visible rects.
    let in_rect = |x: f64, y: f64, r: [f64; 4]| {
        x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3]
    };
    assert!(!vis.iter().any(|&r| in_rect(50.0, 35.0, r)), "a ∩ b must remain masked out");
    assert!(vis.iter().any(|&r| in_rect(5.0, 5.0, r)), "uncovered corner must remain visible");

    // Verify all visible rects are pairwise disjoint.
    for i in 0..vis.len() {
        for j in (i + 1)..vis.len() {
            let (p, q) = (vis[i], vis[j]);
            let overlap = p[0] < q[0] + q[2]
                && p[0] + p[2] > q[0]
                && p[1] < q[1] + q[3]
                && p[1] + p[3] > q[1];
            assert!(!overlap, "visible rects {p:?} and {q:?} must be pairwise disjoint");
        }
    }

    // Two overlapping holes that together cover the entire clip rect collapse to FullyOccluded.
    let left_half = ClipCutout { rect: [0.0, 0.0, 60.0, 80.0], radii: [0.0; 4] };
    let right_half = ClipCutout { rect: [40.0, 0.0, 60.0, 80.0], radii: [0.0; 4] };
    assert!(subtract_rects([0.0, 0.0, 100.0, 80.0], &[left_half, right_half]).is_empty());
    assert_eq!(plan_mask(100.0, 80.0, &[left_half, right_half]), MaskPlan::FullyOccluded);
}

#[test]
fn overlapping_rounded_cutouts_align_hit_test_with_disjoint_mask_bounds() {
    let a = ClipCutout { rect: [10.0, 10.0, 50.0, 50.0], radii: [12.0; 4] };
    let b = ClipCutout { rect: [40.0, 20.0, 50.0, 50.0], radii: [12.0; 4] };

    // Single non-overlapping rounded cutout keeps its outer rounded corner clickable.
    let single_mask = ClipMask::new(100.0, 80.0, vec![a]);
    assert_eq!(single_mask.plan, MaskPlan::EvenOddCutouts);
    assert!(
        !single_mask.occludes_point(10.5, 10.5),
        "single rounded cutout leaves outer rounded corner visible and clickable"
    );
    assert!(single_mask.occludes_point(20.0, 20.0));

    // Overlapping rounded cutouts fall back to square-subtracted DisjointVisibleRects; the
    // masked-out outer corner (10.5, 10.5) must ALSO be occluded in hit-testing.
    let overlap_mask = ClipMask::new(100.0, 80.0, vec![a, b]);
    assert!(matches!(overlap_mask.plan, MaskPlan::DisjointVisibleRects(_)));
    assert!(
        !point_in_cutouts(10.5, 10.5, &[a, b]),
        "sanity check: (10.5, 10.5) lies outside the rounded corner arc"
    );
    assert!(
        overlap_mask.occludes_point(10.5, 10.5),
        "masked-out corner of overlapping rounded cutout must never be clickable"
    );
    assert!(
        overlap_mask.occludes_point(89.5, 69.5),
        "masked-out bottom-right corner of second overlapping cutout must never be clickable"
    );
    assert!(overlap_mask.occludes_point(50.0, 35.0), "overlap intersection must be occluded");
    assert!(
        !overlap_mask.occludes_point(5.0, 5.0),
        "uncovered point outside both cutouts must remain clickable"
    );
    assert!(
        !overlap_mask.occludes_point(5.0, 10.0),
        "shared seam between adjacent visible strips must remain clickable"
    );

    // Overlapping rounded cutouts whose bounding boxes cover the whole clip rect collapse to
    // FullyOccluded and must block outer corners too.
    let full_a = ClipCutout { rect: [0.0, 0.0, 60.0, 80.0], radii: [12.0; 4] };
    let full_b = ClipCutout { rect: [40.0, 0.0, 60.0, 80.0], radii: [12.0; 4] };
    let full_mask = ClipMask::new(100.0, 80.0, vec![full_a, full_b]);
    assert_eq!(full_mask.plan, MaskPlan::FullyOccluded);
    assert!(full_mask.occludes_point(0.5, 0.5));
    assert!(point_occluded_by_mask(0.5, 0.5, &full_mask.cutouts, &full_mask.plan));
}

#[test]
fn subtract_rects_enforces_strict_1024_rect_cap_without_uncovering_holes() {
    // 32 vertical strips crossed by 32 horizontal strips split from 995 (< 1024) rects to 1027
    // (> 1024) rects on a single strip without a strict pre-push / fallback cap.
    for strips in [32usize, 36usize] {
        let mut holes = Vec::with_capacity(strips * 2);
        for i in 0..strips {
            let offset = 10.0 + (i as f64) * 20.0;
            holes.push(ClipCutout { rect: [offset, 10.0, 10.0, 980.0], radii: [0.0; 4] });
        }
        for j in 0..strips {
            let offset = 10.0 + (j as f64) * 20.0;
            holes.push(ClipCutout { rect: [10.0, offset, 980.0, 10.0], radii: [0.0; 4] });
        }

        let mask = ClipMask::new(1000.0, 1000.0, holes.clone());
        let MaskPlan::DisjointVisibleRects(ref vis) = mask.plan else {
            panic!("strip grid with uncovered 10pt border must yield DisjointVisibleRects");
        };
        assert!(
            vis.len() <= MAX_SUBTRACT_RECTS,
            "strips={strips}: DisjointVisibleRects must never exceed {MAX_SUBTRACT_RECTS}, got {}",
            vis.len()
        );
        assert!(
            !mask.occludes_point(5.0, 5.0),
            "strips={strips}: outer uncovered margin must stay visible and clickable"
        );
        for hole in &holes {
            let cx = hole.rect[0] + hole.rect[2] * 0.5;
            let cy = hole.rect[1] + hole.rect[3] * 0.5;
            assert!(
                mask.occludes_point(cx, cy),
                "strips={strips}: hole center ({cx}, {cy}) must stay occluded under strict cap"
            );
        }
        for i in 0..vis.len() {
            for j in (i + 1)..vis.len() {
                let (p, q) = (vis[i], vis[j]);
                let overlap = p[0] < q[0] + q[2]
                    && p[0] + p[2] > q[0]
                    && p[1] < q[1] + q[3]
                    && p[1] + p[3] > q[1];
                assert!(!overlap, "visible rects {p:?} and {q:?} must remain pairwise disjoint");
            }
        }
    }
}