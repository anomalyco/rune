//! Root 1D vertical `.scroll_fade(...)` `PoseOnly` certification tests:
//! - Prefix backdrop certification (opaque flat rect & touching adjacent sidebar pass;
//!   transparent, missing, rounded-corner-overlapping, gradient, shadow-above, bordered, slanted,
//!   image, closed layer, blur, stops, and horizontal/2D fail closed with `NonRectangularClip`
//!   fallback retry).
//! - Scrim quad evaluation for linear, smoothstep, and feather ramps at `scroll_y = 0`, mid-ramp,
//!   `full_at`, interior (`0` bytes delta), and `max_scroll`, matching `pack_fade` sign and offset
//!   conventions.
//! - `StickyBand` admission for `p == viewport_idx` (with `top_inset_px` and `rows_scissor_top_px`)
//!   versus fail-closed rejection for inner-section `StickyBand`s (`p != viewport_idx`).
//! - Short-viewport bottom fade overlapping a clamped top sticky header fails closed.
//! - `PoseOnly` admission and stepping on a sticky-header timeline topology
//!   (`header-spacer.sticky_top(0.0)` + `ScrollFade::strength(16.0).linear().full_at(0.01)
//!   .below_sticky().with_end(ScrollFade::strength(0.0))` + clamped `trigger.sticky_top(HEADER_H)`).

use std::cell::Cell;
use std::rc::Rc;

use bytemuck::Zeroable as _;
use rune_paint::{
    Instance, KIND_GRADIENT, KIND_IMAGE, KIND_RECT, KIND_SHADOW, NO_CLIP, shader_consts::CONTINUOUS_K,
    unpack_fade,
};

use super::scroll_fade::certify_prefix_backdrop_fill;
use crate::present::{
    FallbackReason, PopulatedRange, PresenterFeedback, RetainedLayerId, RetainedLayerSpec,
    RetainedScrollFadeEdge, RetainedScrollFadeSpec, ScrollConfig,
};
use crate::{Color, Cx, El, Env, GesturePhase, Runtime, ScrollFade, ScrollSpec, WheelEvent, col, el};

const BG: Color = Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 };
const BG_FILL: [f32; 4] = [0.08, 0.10, 0.14, 1.0];
const CARD_A: Color = Color { r: 0.18, g: 0.24, b: 0.34, a: 1.0 };
const CARD_B: Color = Color { r: 0.26, g: 0.34, b: 0.46, a: 1.0 };
const HEADER_BG: Color = Color { r: 0.12, g: 0.15, b: 0.20, a: 1.0 };

fn plain_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, fill[3]],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn settle<S>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
}

fn wheel_y<S>(rt: &mut Runtime<S>, dy: f32, phase: GesturePhase) {
    rt.wheel_event(
        WheelEvent::new(0.0, dy)
            .at(120.0, 140.0)
            .phase(phase)
            .precise(true)
            .notch(false),
    );
}

#[test]
fn backdrop_certification_accepts_flat_opaque_and_rejects_hazards() {
    let band = [100.0, 40.0, 300.0, 56.0];
    let bg = plain_rect([0.0, 0.0, 400.0, 300.0], BG_FILL);

    // 1. Plain opaque covering rect passes and copies `fill` verbatim.
    assert_eq!(certify_prefix_backdrop_fill(&[bg], band), Some(BG_FILL));

    // 2. Empty prefix fails closed.
    assert_eq!(certify_prefix_backdrop_fill(&[], band), None);

    // 3. Adjacent touching sidebar & top toolbar (sharp edges) do not falsely reject.
    let sidebar = plain_rect([0.0, 0.0, 100.0, 300.0], [0.5, 0.2, 0.2, 1.0]);
    let topbar = plain_rect([0.0, 0.0, 400.0, 40.0], [0.2, 0.5, 0.2, 1.0]);
    assert_eq!(certify_prefix_backdrop_fill(&[bg, sidebar, topbar], band), Some(BG_FILL));

    // 4. Invisible zero-alpha placeholder above `bg` is skipped.
    let invisible = plain_rect([100.0, 40.0, 200.0, 16.0], [0.0; 4]);
    assert_eq!(certify_prefix_backdrop_fill(&[bg, invisible], band), Some(BG_FILL));

    // 5. Higher opaque flat rect covering the band overrides an earlier translucent/gradient one.
    let mut grad = plain_rect([0.0, 0.0, 400.0, 300.0], BG_FILL);
    grad.params[1] = KIND_GRADIENT;
    let pane_fill = [0.14, 0.16, 0.20, 1.0];
    let pane = plain_rect([100.0, 40.0, 200.0, 200.0], pane_fill);
    assert_eq!(certify_prefix_backdrop_fill(&[grad, pane], band), Some(pane_fill));

    // 6. Translucent rect (alone or above opaque `bg`) fails closed.
    let trans = plain_rect([0.0, 0.0, 400.0, 300.0], [0.08, 0.10, 0.14, 0.9]);
    assert_eq!(certify_prefix_backdrop_fill(&[trans], band), None);
    let tint = plain_rect([150.0, 42.0, 20.0, 10.0], [1.0, 1.0, 1.0, 0.15]);
    assert_eq!(certify_prefix_backdrop_fill(&[bg, tint], band), None);

    // 7. Gradient, image, shadow above, and closed overlapping layer fail closed.
    assert_eq!(certify_prefix_backdrop_fill(&[grad], band), None);
    let mut img = plain_rect([120.0, 40.0, 40.0, 20.0], [1.0; 4]);
    img.params[1] = KIND_IMAGE;
    assert_eq!(certify_prefix_backdrop_fill(&[bg, img], band), None);
    let mut shadow = plain_rect([0.0, 0.0, 400.0, 38.0], [0.0, 0.0, 0.0, 0.4]);
    shadow.params[1] = KIND_SHADOW;
    shadow.params[2] = 6.0; // bleeds 3*6+1 = 19 px into `band`
    assert_eq!(certify_prefix_backdrop_fill(&[bg, shadow], band), None);
    let layer_begin = Instance::begin_layer([120.0, 42.0, 30.0, 12.0], NO_CLIP, Default::default());
    let layer_end = Instance::end_layer();
    assert_eq!(certify_prefix_backdrop_fill(&[bg, layer_begin, layer_end], band), None);

    // 8. Disjoint closed layer (e.g. inside sidebar) does not reject.
    let side_layer = Instance::begin_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, Default::default());
    assert_eq!(
        certify_prefix_backdrop_fill(&[bg, side_layer, tint, layer_end], band),
        Some(BG_FILL)
    );

    // 9. Rounded corner clearance (`CONTINUOUS_K * |r| + 1.0`): overlapping fails, clear passes.
    let r = 12.0_f32;
    let cut = CONTINUOUS_K * r + 1.0;
    let mut rounded_hit = plain_rect([100.0 - (cut - 0.5), 40.0 - (cut - 0.5), 400.0, 300.0], BG_FILL);
    rounded_hit.radii = [-r; 4];
    assert_eq!(certify_prefix_backdrop_fill(&[rounded_hit], band), None);
    let mut rounded_clear = plain_rect([100.0 - (cut + 1.0), 40.0 - (cut + 1.0), 400.0, 300.0], BG_FILL);
    rounded_clear.radii = [-r; 4];
    assert_eq!(certify_prefix_backdrop_fill(&[rounded_clear], band), Some(BG_FILL));

    // 10. Bordered, slanted, or faded covering rect fails closed.
    let mut bordered = bg;
    bordered.params[0] = 1.0;
    assert_eq!(certify_prefix_backdrop_fill(&[bordered], band), None);
    let mut slanted = bg;
    slanted.uv = [0.2, 0.0, 0.0, -1.0];
    assert_eq!(certify_prefix_backdrop_fill(&[slanted], band), None);
    let mut faded = bg;
    faded.fade = [1, 0, 0, 0];
    assert_eq!(certify_prefix_backdrop_fill(&[faded], band), None);
}

#[test]
fn runtime_backdrop_and_style_hazards_fail_closed_with_non_rectangular_clip() {
    #[derive(Clone, Copy)]
    enum Case {
        Transparent,
        RoundedCorner,
        ShadowAbove,
        Bordered,
        Blur,
        Stops,
        EndStops,
        Horizontal,
    }
    fn view(case: &Case, _: &mut Cx<Case>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(40)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 800.0),
            0.0,
        ));
        let mut fade = ScrollFade::strength(16.0);
        let mut scroller = col()
            .key("vp")
            .absolute(0.0, 0.0)
            .size(200.0, 140.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().size(180.0, 600.0).fill(CARD_A));
        let mut root = el().w_full().h_full().fill(BG);
        match *case {
            Case::Transparent => root = el().w_full().h_full().fill(Color { a: 0.6, ..BG }),
            Case::RoundedCorner => root = el().w_full().h_full().fill(BG).radius(20.0),
            Case::ShadowAbove => {
                scroller = scroller.absolute(0.0, 10.0);
                root = el().w_full().h_full().fill(BG).child(
                    el().key("sh").absolute(0.0, 0.0).size(200.0, 10.0).fill(HEADER_BG).shadow(
                        0.0,
                        8.0,
                        Color { r: 0.0, g: 0.0, b: 0.0, a: 0.5 },
                    ),
                );
            }
            Case::Bordered => scroller = scroller.fill(BG).border(2.0, CARD_B),
            Case::Blur => fade = ScrollFade::strength(16.0).blur(4.0),
            Case::Stops => fade = ScrollFade::strength(16.0).stops(&[(0.25, 0.2), (0.5, 0.5), (0.75, 0.8)]),
            Case::EndStops => {
                fade = ScrollFade::strength(16.0).with_end(
                    ScrollFade::strength(16.0).stops(&[(0.25, 0.2), (0.5, 0.5), (0.75, 0.8)]),
                );
            }
            Case::Horizontal => scroller = scroller.scroll_x(),
        }
        root.child(scroller.scroll_fade(fade).retained_layer(spec))
    }

    for case in [
        Case::Transparent,
        Case::RoundedCorner,
        Case::ShadowAbove,
        Case::Bordered,
        Case::Blur,
        Case::Stops,
        Case::EndStops,
        Case::Horizontal,
    ] {
        let mut rt = Runtime::new(case, view, (240.0, 180.0), Env::new(true, 1.0));
        let _ = rt.frame(0.0);
        assert!(rt.present_layer_content(RetainedLayerId(40)).is_none());
        let fb = rt.present_drain_feedback();
        assert!(fb.iter().any(|item| matches!(
            item,
            PresenterFeedback::LayerFallback(r)
                if r.layer == RetainedLayerId(40) && r.reason == FallbackReason::NonRectangularClip
        )));
    }
}

#[test]
fn scrim_evaluation_matches_linear_smoothstep_and_feather_ramps() {
    let rows = [0.0, 40.0, 200.0, 240.0];
    let make = |feather, linear, full_at_pt| RetainedScrollFadeSpec {
        top: RetainedScrollFadeEdge {
            width_pt: 16.0,
            full_at_pt,
            feather,
            linear,
            backdrop_fill: BG_FILL,
        },
        bottom: RetainedScrollFadeEdge {
            width_pt: 12.0,
            full_at_pt,
            feather,
            linear,
            backdrop_fill: BG_FILL,
        },
        top_hidden_origin_y: 0.0,
        scroll_max_y: 100.0,
        top_inset_px: 40.0,
        dpi_scale: 1.0,
    };
    let zero_bytes = bytemuck::bytes_of(&Instance::zeroed()).to_vec();

    // Linear strength ramp (full_at = 10.0).
    let lin = make(false, true, 10.0);
    let q0 = lin.evaluate(0.0, rows);
    assert_eq!(bytemuck::bytes_of(&q0[0]), zero_bytes.as_slice(), "top inactive at y=0");
    assert_eq!(unpack_fade(q0[1].fade).0, [0.0, -12.0, 0.0, 0.0], "bottom uses negative linear width on edge 1");
    assert_eq!(unpack_fade(q0[1].fade).1, [0.0; 4]);
    let q_mid = lin.evaluate(5.0, rows);
    assert!((q_mid[0].params[3] - 0.5).abs() < 1e-6);
    assert!((q_mid[0].fill[3] - 0.5).abs() < 1e-6);
    assert_eq!(unpack_fade(q_mid[0].fade).0, [0.0, 0.0, 0.0, -16.0], "top uses negative linear width on edge 3");
    let q_full = lin.evaluate(10.0, rows);
    let q_int = lin.evaluate(50.0, rows);
    assert_eq!(q_full[0].fill, BG_FILL);
    assert_eq!(q_full[0].params[3], 1.0);
    assert_eq!(bytemuck::bytes_of(&q_full), bytemuck::bytes_of(&q_int), "0 bytes delta on interior frames");
    let q_max = lin.evaluate(100.0, rows);
    assert_eq!(bytemuck::bytes_of(&q_max[1]), zero_bytes.as_slice(), "bottom inactive at max_scroll");

    // Smoothstep strength ramp (full_at = 10.0): positive width, off_u = 0, w_eff = 2*W at s = 0.5.
    let sm = make(false, false, 10.0);
    let s_mid = sm.evaluate(5.0, rows);
    let (sw, so) = unpack_fade(s_mid[0].fade);
    assert!((sw[3] - 32.0).abs() < 0.05, "smoothstep at s=0.5 widens to 2*W=32, got {sw:?}");
    assert_eq!(so, [0.0; 4], "smoothstep origin stays flush with interior edge (off_u=0)");
    assert_eq!(s_mid[0].fill, BG_FILL);
    assert_eq!(s_mid[0].params[3], 1.0);
    let s_full = sm.evaluate(10.0, rows);
    let s_int = sm.evaluate(60.0, rows);
    assert_eq!(bytemuck::bytes_of(&s_full), bytemuck::bytes_of(&s_int));

    // Feather ramp (width grows with min(width_pt, hidden_pt) * s).
    let fea = make(true, true, 0.0);
    let f0 = fea.evaluate(0.0, rows);
    assert_eq!(bytemuck::bytes_of(&f0[0]), zero_bytes.as_slice());
    let f6 = fea.evaluate(6.0, rows);
    assert!((unpack_fade(f6[0].fade).0[3] + 6.0).abs() < 0.05);
    assert_eq!(f6[0].fill, BG_FILL);
    let f_full = fea.evaluate(16.0, rows);
    let f_int = fea.evaluate(50.0, rows);
    assert_eq!(bytemuck::bytes_of(&f_full), bytemuck::bytes_of(&f_int));
}

#[test]
fn sticky_band_admits_root_child_zero_and_rejects_inner_section_and_bottom_overlap() {
    // 1. Direct child-0 `header-spacer.sticky_top(0.0)` with `below_sticky()` certifies with
    //    `top_inset_px == HEADER_H`.
    fn root_header_view(vp_h: &f32, _: &mut Cx<f32>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(51)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 900.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("vp")
                .absolute(0.0, 10.0)
                .size(220.0, *vp_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(
                    ScrollFade::strength(16.0)
                        .linear()
                        .full_at(0.01)
                        .below_sticky()
                        .with_end(ScrollFade::strength(20.0)),
                )
                .child(el().key("hdr0").size(200.0, 40.0).fill(HEADER_BG).sticky_top(0.0))
                .child(el().key("body").size(200.0, 700.0).fill(CARD_A))
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(200.0, root_header_view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    wheel_y(&mut rt, -30.0, GesturePhase::Began);
    settle(&mut rt);
    let content = rt
        .present_layer_content(RetainedLayerId(51))
        .expect("root child-0 sticky_top with below_sticky must certify");
    let sf = content.scroll_fade.expect("scroll_fade must be populated");
    assert_eq!(sf.top_inset_px, 40.0);
    let plan = rt.present_arm_pose_headless([240, 240]).expect("must arm PoseOnly");
    assert_eq!(plan.fade_count, 2);
    assert_eq!(plan.scissor_px[1], 10);
    assert_eq!(plan.rows_scissor_top_px, 50, "rows_scissor_top_px = sy(10) + top_inset(40)");

    // 2. Short viewport where clamped top header (height 40) overlaps bottom fade band (width 20)
    //    must fail closed (`10 + 40 > 10 + 50 - 20`).
    let mut short = Runtime::new(50.0, root_header_view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut short);
    short.wheel_event(
        WheelEvent::new(0.0, -30.0).at(120.0, 35.0).phase(GesturePhase::Began).precise(true).notch(false),
    );
    settle(&mut short);
    assert!(short.present_layer_content(RetainedLayerId(51)).is_none());

    // 3. Inner-section `StickyBand` (`p != viewport_idx`) stays fail-closed once stuck.
    fn inner_section_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(52)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 900.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("vp")
                .size(220.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(
                    ScrollFade::strength(16.0)
                        .linear()
                        .full_at(0.01)
                        .below_sticky()
                        .with_end(ScrollFade::strength(0.0)),
                )
                .child(el().key("lead").size(200.0, 40.0).fill(CARD_A))
                .child(
                    col()
                        .key("inner-sec")
                        .size(200.0, 400.0)
                        .child(el().key("inner-hdr").size(200.0, 30.0).fill(HEADER_BG).sticky_top(0.0))
                        .child(el().key("inner-body").size(200.0, 370.0).fill(CARD_B)),
                )
                .retained_layer(spec),
        )
    }

    let mut inner = Runtime::new((), inner_section_view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut inner);
    wheel_y(&mut inner, -100.0, GesturePhase::Began);
    settle(&mut inner);
    assert!(inner.present_layer_content(RetainedLayerId(52)).is_none());
}

#[test]
fn timeline_sticky_header_spacer_and_clamped_trigger_admit_pose_only() {
    const HEADER_H: f32 = 40.0;
    let views = Rc::new(Cell::new(0u64));
    fn view(views: &Rc<Cell<u64>>, _: &mut Cx<Rc<Cell<u64>>>) -> El {
        views.set(views.get() + 1);
        let spec = RetainedLayerSpec::new(RetainedLayerId(60)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 1200.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("timeline")
                .size(240.0, 220.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(
                    ScrollFade::strength(16.0)
                        .linear()
                        .full_at(0.01)
                        .below_sticky()
                        .with_end(ScrollFade::strength(0.0)),
                )
                .child(el().key("header-spacer").size(240.0, HEADER_H).sticky_top(0.0))
                .child(
                    col()
                        .key("turn-wrap")
                        .size(240.0, 800.0)
                        .child(el().key("pad").size(240.0, 20.0).fill(CARD_A))
                        .child(
                            el().key("trigger")
                                .size(240.0, 28.0)
                                .fill(HEADER_BG)
                                .sticky_top(HEADER_H),
                        )
                        .child(el().key("rows").size(240.0, 752.0).fill(CARD_B)),
                )
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(Rc::clone(&views), view, (260.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    // Scroll to y = 120: both `header-spacer` (y_stick=0) and `trigger` (y_stick=20) are strictly clamped.
    wheel_y(&mut rt, -120.0, GesturePhase::Began);
    settle(&mut rt);
    let content = rt
        .present_layer_content(RetainedLayerId(60))
        .expect("timeline with below_sticky spacer + clamped trigger must certify");
    let sf = content.scroll_fade.expect("scroll_fade must be certified");
    assert_eq!(sf.top_inset_px, HEADER_H);
    assert_eq!(sf.bottom.width_pt, 0.0);
    assert_eq!(content.stationary_span_count, 1, "clamped trigger must be in stationary_spans");
    let plan0 = rt.present_arm_pose_headless([260, 240]).expect("must arm PoseOnly");
    assert_eq!(plan0.fade_count, 2);
    assert_eq!(plan0.rows_scissor_top_px, HEADER_H as u32);
    assert_eq!(plan0.stationary_span_count, 1);

    let views_before = views.get();
    wheel_y(&mut rt, -24.0, GesturePhase::Moved);
    let plan1 = rt.present_step_pose_headless([260, 240]).expect("must step PoseOnly");
    assert_eq!(views.get(), views_before, "zero view rebuilds on PoseOnly step");
    assert_eq!(
        bytemuck::bytes_of(&plan0.fade_quads),
        bytemuck::bytes_of(&plan1.fade_quads),
        "saturated interior fade scrims must stay bit-identical across PoseOnly steps"
    );
    assert_eq!(
        bytemuck::bytes_of(&plan1.fade_quads[1]),
        bytemuck::bytes_of(&Instance::zeroed()),
        "disabled bottom edge must stay zeroed"
    );
}