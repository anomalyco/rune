//! Regression tests for SVG filter hardening (`feDropShadow` overflow, non-finite attributes,
//! `hueRotate(NaN)`, primitive budgets, `FilterExecState::step` budget cleanup) and
//! `view_box_transform` non-finite / `0.0 * inf` guards.

use crate::blit::pixmap::{BlendMode, Pixmap, mul255, premul_rgba};
use crate::compile::defs::Units;
use crate::compile::{
    ColorInterp, ColorMatrixOp, CompositeOp, DrawCmd, FilterInput, FilterPlan, FilterPrim,
    FilterPrimKind,
};
use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgOptions};
use crate::xml::{AspectAlign, PreserveAspectRatio, ViewBox, view_box_transform};
use crate::{compile_svg, render_svg_rgba};

use super::{FilterExecState, FilterStep, MAX_FILTER_PRIMITIVES, blur, ops};

fn is_finite_tf(t: Transform) -> bool {
    t.xx.is_finite()
        && t.xy.is_finite()
        && t.yx.is_finite()
        && t.yy.is_finite()
        && t.x.is_finite()
        && t.y.is_finite()
}

fn empty_plan(prims: Vec<FilterPrim>) -> FilterPlan {
    FilterPlan {
        region_user: None,
        owner_ctm: Transform::IDENTITY,
        primitive_units: Units::UserSpaceOnUse,
        owner_bbox: None,
        prims,
    }
}

#[test]
fn drop_shadow_and_blur_guard_extreme_offsets_and_non_finite_params() {
    let src = Pixmap::from_premul_vec(4, 4, [255u8, 0, 0, 255].repeat(16)).unwrap();
    let plane = src.data().len() as u64;
    let mut budget = CompileBudget::root();

    // Extreme finite offsets (including values saturating to i32::MIN/MAX) must not panic on
    // `y - oy` / `x - ox` subtraction and leave the source graphic intact when shadow is offscreen.
    for (dx, dy) in [
        (-1e20, -1e20),
        (f32::MIN, f32::MIN),
        (1e20, f32::MAX),
        (i32::MIN as f32, i32::MAX as f32),
        (i32::MAX as f32, i32::MIN as f32),
    ] {
        let out = blur::drop_shadow(&src, dx, dy, 0.0, 0.0, [0, 0, 0, 255], &mut budget)
            .expect("extreme finite drop-shadow offset must not fail or overflow");
        assert_eq!(out.data(), src.data());
        budget.release_bytes(plane);
        assert_eq!(budget.live_alloc_bytes, 0);
    }

    // Non-finite drop-shadow and blur parameters are rejected without leaking budget bytes.
    for (dx, dy, sx, sy) in [
        (f32::NAN, 0.0, 0.0, 0.0),
        (0.0, f32::INFINITY, 0.0, 0.0),
        (0.0, f32::NEG_INFINITY, 0.0, 0.0),
        (0.0, 0.0, f32::NAN, 0.0),
        (0.0, 0.0, 0.0, f32::INFINITY),
    ] {
        assert!(blur::drop_shadow(&src, dx, dy, sx, sy, [0, 0, 0, 255], &mut budget).is_err());
        assert_eq!(budget.live_alloc_bytes, 0);
    }
    assert!(blur::gaussian_blur(&src, f32::NAN, 1.0, &mut budget).is_err());
    assert!(blur::gaussian_blur(&src, 1.0, f32::INFINITY, &mut budget).is_err());
    assert_eq!(budget.live_alloc_bytes, 0);

    // Huge finite or negative stdDeviation stays clamped and safe.
    let blurred = blur::gaussian_blur(&src, f32::MAX, -4.0, &mut budget).unwrap();
    assert_eq!(blurred.data().len(), src.data().len());
    budget.release_bytes(plane);
    assert_eq!(budget.live_alloc_bytes, 0);

    assert!(blur::checked_rgba_len(0, 4).is_err());
    assert!(blur::checked_rgba_len(4, 0).is_err());
    assert!(blur::checked_rgba_len(u32::MAX, u32::MAX).is_err());
    assert!(blur::try_alloc_zeroed(isize::MAX as usize + 1).is_err());
    assert!(blur::try_alloc_zeroed(usize::MAX).is_err());
    assert!(blur::try_alloc_zeroed(0).unwrap().is_empty());
    assert!(blur::try_new_pixmap(0, 4).is_err());
    assert!(blur::try_new_pixmap(4, 0).is_err());
    assert!(blur::try_new_pixmap(u32::MAX, u32::MAX).is_err());
    assert_eq!(
        ops::fe_flood(1, 1, [10, 20, 30, 255]).unwrap().data(),
        [10, 20, 30, 255].as_slice()
    );
    assert!(ops::fe_flood(0, 4, [0; 4]).is_err());
    assert!(ops::fe_flood(u32::MAX, u32::MAX, [0; 4]).is_err());
    assert_eq!(blur::try_clone_slice(&[1, 2, 3, 4]).unwrap(), [1, 2, 3, 4]);

    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <filter id="d"><feDropShadow dx="-1e20" dy="-1e20" stdDeviation="1"/></filter>
        </defs>
        <rect width="8" height="8" fill="#ff0000" filter="url(#d)"/>
    </svg>"##;
    let (w, h, _, rgba) = render_svg_rgba(svg, 16, &SvgOptions::default()).unwrap();
    assert_eq!((w, h), (16, 16));
    assert_eq!(rgba.len(), 16 * 16 * 4);
}

#[test]
fn color_matrix_composite_and_parsed_filter_attrs_reject_non_finite() {
    let src = Pixmap::from_straight_rgba(1, 1, &[120, 60, 200, 255]).unwrap();
    let other = Pixmap::from_straight_rgba(1, 1, &[10, 20, 30, 255]).unwrap();

    for op in [
        ColorMatrixOp::HueRotate(f32::NAN),
        ColorMatrixOp::HueRotate(f32::INFINITY),
        ColorMatrixOp::HueRotate(f32::NEG_INFINITY),
        ColorMatrixOp::Saturate(f32::NAN),
        ColorMatrixOp::Saturate(f32::INFINITY),
        ColorMatrixOp::Matrix([f32::NAN; 20]),
        ColorMatrixOp::Matrix([f32::INFINITY; 20]),
    ] {
        let out = ops::fe_color_matrix(&src, &op).unwrap();
        assert_eq!(out.data(), src.data(), "non-finite {op:?} must yield identity");
    }

    let comp = ops::fe_composite(
        &src,
        &other,
        CompositeOp::Arithmetic {
            k1: f32::NAN,
            k2: 1.0,
            k3: f32::INFINITY,
            k4: f32::NEG_INFINITY,
        },
    )
    .unwrap();
    assert_eq!(comp.data(), src.data());

    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
        <defs>
            <filter id="f" x="0" y="0" width="1e38in" height="10">
                <feDropShadow dx="NaN" dy="-inf" stdDeviation="NaN"/>
                <feOffset dx="inf" dy="NaN"/>
                <feColorMatrix type="hueRotate" values="NaN"/>
                <feComposite operator="arithmetic" k1="NaN" k2="1" k3="inf" k4="-inf"/>
            </filter>
        </defs>
        <rect width="8" height="8" fill="#783cc8" filter="url(#f)"/>
    </svg>"##;
    assert!(render_svg_rgba(svg, 8, &SvgOptions::default()).is_ok());
}

#[test]
fn filter_primitive_budget_and_step_error_cleanup_do_not_leak() {
    // 1. Parser enforces MAX_FILTER_PRIMITIVES and max_resource_refs on <filter> & CSS filters.
    let too_many_xml = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><defs><filter id=\"f\">{}</filter></defs><rect width=\"8\" height=\"8\" filter=\"url(#f)\"/></svg>",
        "<feOffset/>".repeat(MAX_FILTER_PRIMITIVES + 1)
    );
    assert!(compile_svg(too_many_xml.as_bytes(), &SvgOptions::default()).is_err());

    let too_many_css = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><rect width=\"8\" height=\"8\" filter=\"{}\"/></svg>",
        "blur(1px) ".repeat(MAX_FILTER_PRIMITIVES + 1)
    );
    assert!(compile_svg(too_many_css.as_bytes(), &SvgOptions::default()).is_err());

    // <feMergeNode> children count against MAX_FILTER_PRIMITIVES (1 <feMerge> + 255 nodes = 256).
    let at_cap_merge = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><defs><filter id=\"f\"><feMerge>{}</feMerge></filter></defs><rect width=\"8\" height=\"8\" filter=\"url(#f)\"/></svg>",
        "<feMergeNode/>".repeat(MAX_FILTER_PRIMITIVES - 1)
    );
    assert!(compile_svg(at_cap_merge.as_bytes(), &SvgOptions::default()).is_ok());

    for count in [MAX_FILTER_PRIMITIVES, 10_000] {
        let over_merge = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><defs><filter id=\"f\"><feMerge>{}</feMerge></filter></defs><rect width=\"8\" height=\"8\" filter=\"url(#f)\"/></svg>",
            "<feMergeNode/>".repeat(count)
        );
        let err = compile_svg(over_merge.as_bytes(), &SvgOptions::default()).unwrap_err();
        assert!(
            err.as_str().contains("maximum primitive count"),
            "expected primitive-cap error for {count} feMergeNode children, got: {err}"
        );
    }

    let merge_plus_prim = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><defs><filter id=\"f\"><feMerge>{}</feMerge><feOffset/></filter></defs><rect width=\"8\" height=\"8\" filter=\"url(#f)\"/></svg>",
        "<feMergeNode/>".repeat(MAX_FILTER_PRIMITIVES - 1)
    );
    assert!(compile_svg(merge_plus_prim.as_bytes(), &SvgOptions::default()).is_err());

    let small_xml = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
        <defs><filter id="f"><feOffset/><feOffset/><feOffset/><feOffset/></filter></defs>
        <rect width="8" height="8" filter="url(#f)"/>
    </svg>"#;
    let mut tight_refs = SvgOptions::default();
    tight_refs.budget.max_resource_refs = 2;
    assert!(compile_svg(small_xml, &tight_refs).is_err());

    // 2. FilterExecState::step releases extra_live_bytes on ensure_input_ready failure.
    let src = Pixmap::new(4, 4).unwrap();
    let plane = src.data().len() as u64;
    let plan_alpha = empty_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::Flood {
                color: [255, 0, 0, 255],
            },
            result: Some("a".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset {
                input: FilterInput::SourceAlpha,
                dx: 0.0,
                dy: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset {
                input: FilterInput::Named("a".into()),
                dx: 0.0,
                dy: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
    ]);
    let mut b1 = CompileBudget::root();
    b1.max_alloc_bytes = plane;
    let st1 = Box::new(FilterExecState::new(
        src.clone(),
        &plan_alpha,
        Transform::IDENTITY,
        [4.0, 4.0],
    ));
    assert!(st1.step(&mut b1).is_err());
    assert_eq!(b1.live_alloc_bytes, 0);

    // 3. FilterExecState::step releases outer plane on LinearRgb feMerge inner charge failure.
    let plan_merge = empty_plan(vec![FilterPrim {
        kind: FilterPrimKind::Merge {
            inputs: vec![FilterInput::SourceGraphic],
        },
        result: None,
        interp: ColorInterp::LinearRgb,
    }]);
    let mut b2 = CompileBudget::root();
    b2.max_alloc_bytes = plane;
    let st2 = Box::new(FilterExecState::new(
        src.clone(),
        &plan_merge,
        Transform::IDENTITY,
        [4.0, 4.0],
    ));
    assert!(st2.step(&mut b2).is_err());
    assert_eq!(b2.live_alloc_bytes, 0);

    // 4. LinearRgb GaussianBlur blurs `lin` and converts back to sRGB in place (2 planes:
    // lin + tmp), succeeding at 2 planes and leaking nothing when the 2nd plane charge fails.
    let plan_blur = empty_plan(vec![FilterPrim {
        kind: FilterPrimKind::GaussianBlur {
            input: FilterInput::SourceGraphic,
            std_x: 1.0,
            std_y: 1.0,
        },
        result: None,
        interp: ColorInterp::LinearRgb,
    }]);
    let blur_px = [0u8, 0, 0, 0, 255, 0, 0, 0, 50, 100, 25, 128, 200, 80, 240, 255].repeat(4);
    let blur_src = Pixmap::from_premul_vec(4, 4, blur_px).unwrap();
    let mut ref_b = CompileBudget::root();
    let ref_lin = ops::srgb_to_linear_pixmap(&blur_src).unwrap();
    let ref_blur = blur::gaussian_blur(&ref_lin, 1.0, 1.0, &mut ref_b).unwrap();
    let expected_blur = ops::linear_to_srgb_pixmap(&ref_blur).unwrap();
    let blur_cap = plane * 2;
    let blur_churn = blur_cap * 4;
    let mut b3 = CompileBudget::root();
    b3.max_alloc_bytes = blur_cap;
    // Allow exactly lin + tmp (2 * plane); row_acc falls back and blur/sRGB run in place.
    b3.alloc_bytes_used = blur_churn - plane * 2;
    let mut st3 = Box::new(FilterExecState::new(
        blur_src,
        &plan_blur,
        Transform::IDENTITY,
        [4.0, 4.0],
    ));
    assert!(matches!(st3.step_inner(&mut b3), Ok(None)));
    assert_eq!((st3.extra_live_bytes, b3.live_alloc_bytes), (plane, plane));
    assert_eq!((b3.peak_alloc_bytes, b3.alloc_bytes_used), (blur_cap, blur_churn));
    assert_eq!(st3.step(&mut b3).unwrap().ok(), Some(expected_blur));
    assert_eq!((b3.live_alloc_bytes, b3.alloc_bytes_used), (0, blur_churn));

    let mut b3_fail = CompileBudget::root();
    b3_fail.max_alloc_bytes = blur_cap;
    // Allow only lin (1 * plane), failing on the 2nd plane charge (blur tmp) with zero leak.
    b3_fail.alloc_bytes_used = blur_churn - plane;
    let mut st3_fail = FilterExecState::new(
        src.clone(),
        &plan_blur,
        Transform::IDENTITY,
        [4.0, 4.0],
    );
    assert!(st3_fail.step_inner(&mut b3_fail).is_err());
    assert_eq!((st3_fail.extra_live_bytes, b3_fail.live_alloc_bytes), (0, 0));
    assert_eq!((b3_fail.peak_alloc_bytes, b3_fail.alloc_bytes_used), (plane, blur_churn));

    let mut b3_live = CompileBudget::root();
    b3_live.max_alloc_bytes = plane;
    let st3_live = Box::new(FilterExecState::new(
        src.clone(),
        &plan_blur,
        Transform::IDENTITY,
        [4.0, 4.0],
    ));
    assert!(st3_live.step(&mut b3_live).is_err());
    assert_eq!((b3_live.live_alloc_bytes, b3_live.peak_alloc_bytes), (0, plane));

    // 5. FilterExecState::step rejects plans exceeding MAX_FILTER_PRIMITIVES cleanly.
    let over_plan = empty_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::Offset {
                input: FilterInput::SourceGraphic,
                dx: 0.0,
                dy: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        };
        MAX_FILTER_PRIMITIVES + 1
    ]);
    let mut b4 = CompileBudget::root();
    let st4 = Box::new(FilterExecState::new(
        src.clone(),
        &over_plan,
        Transform::IDENTITY,
        [4.0, 4.0],
    ));
    assert!(st4.step(&mut b4).is_err());
    assert_eq!(b4.live_alloc_bytes, 0);

    let over_merge_plan = empty_plan(vec![FilterPrim {
        kind: FilterPrimKind::Merge {
            inputs: vec![FilterInput::SourceGraphic; MAX_FILTER_PRIMITIVES],
        },
        result: None,
        interp: ColorInterp::SRgb,
    }]);
    let mut b5 = CompileBudget::root();
    let st5 = Box::new(FilterExecState::new(
        src,
        &over_merge_plan,
        Transform::IDENTITY,
        [4.0, 4.0],
    ));
    assert!(st5.step(&mut b5).is_err());
    assert_eq!(b5.live_alloc_bytes, 0);
}

#[test]
fn view_box_transform_guards_zero_times_inf_and_non_finite_inputs() {
    let par_none = PreserveAspectRatio {
        align: AspectAlign::None,
        slice: false,
    };
    let par_meet = PreserveAspectRatio::default();
    let par_slice = PreserveAspectRatio {
        align: AspectAlign::XMinYMin,
        slice: true,
    };

    // Overflowing dw / vb.w = +Inf with vb.x = 0.0 must not yield `0.0 * inf = NaN`.
    let tiny_vb = ViewBox {
        x: 0.0,
        y: 0.0,
        w: 1e-38,
        h: 1e-38,
    };
    for par in [par_none, par_meet, par_slice] {
        let tf = view_box_transform(tiny_vb, 0.0, 0.0, 1e38, 1e38, par);
        assert!(is_finite_tf(tf));
        assert_eq!(tf, Transform::IDENTITY);
    }

    // Overflowing `vb.h * scale` in slice mode with `ay = 0.0` must not yield `-inf * 0.0 = NaN`.
    let skew_vb = ViewBox {
        x: 0.0,
        y: 0.0,
        w: 1e-20,
        h: 1e20,
    };
    assert_eq!(
        view_box_transform(skew_vb, 0.0, 0.0, 1e10, 1.0, par_slice),
        Transform::IDENTITY
    );

    // Zero, negative, NaN, and Inf dimensions/origins fall back cleanly to identity.
    let valid = ViewBox {
        x: 10.0,
        y: 20.0,
        w: 40.0,
        h: 20.0,
    };
    for bad in [
        view_box_transform(ViewBox { w: 0.0, ..valid }, 0.0, 0.0, 80.0, 40.0, par_meet),
        view_box_transform(ViewBox { h: -1.0, ..valid }, 0.0, 0.0, 80.0, 40.0, par_meet),
        view_box_transform(ViewBox { w: f32::NAN, ..valid }, 0.0, 0.0, 80.0, 40.0, par_meet),
        view_box_transform(ViewBox { x: f32::INFINITY, ..valid }, 0.0, 0.0, 80.0, 40.0, par_none),
        view_box_transform(valid, f32::NAN, 0.0, 80.0, 40.0, par_meet),
        view_box_transform(valid, 0.0, 0.0, 0.0, 40.0, par_meet),
        view_box_transform(valid, 0.0, 0.0, 80.0, f32::INFINITY, par_meet),
    ] {
        assert!(is_finite_tf(bad));
        assert_eq!(bad, Transform::IDENTITY);
    }

    assert_eq!(
        view_box_transform(valid, 0.0, 0.0, 80.0, 40.0, par_meet),
        Transform::new(2.0, 0.0, 0.0, 2.0, -20.0, -40.0)
    );
}

#[test]
fn srgb_previous_gaussian_blur_reuses_last_plane_and_balances_budget() {
    let raw: Vec<u8> = (0..30u8)
        .flat_map(|i| {
            premul_rgba(
                i.wrapping_mul(53),
                i.wrapping_mul(97),
                i.wrapping_mul(131),
                i.wrapping_mul(37),
            )
        })
        .collect();
    let src = Pixmap::from_premul_vec(6, 5, raw).unwrap();
    let plane = src.data().len() as u64;
    let mut rb = CompileBudget::root();
    let ref1 = blur::gaussian_blur(&src, 1.5, 0.0, &mut rb).unwrap();
    let ref2 = blur::gaussian_blur(&ref1, 0.0, 1.5, &mut rb).unwrap();

    // Chained sRGB `Previous` blurs in place: peak stays at 2 planes and churn is 3 planes.
    let chain = empty_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::SourceGraphic,
                std_x: 1.5,
                std_y: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::Previous,
                std_x: 0.0,
                std_y: 1.5,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
    ]);
    let mut b = CompileBudget::root();
    b.max_alloc_bytes = plane * 2;
    let st = Box::new(FilterExecState::new(src.clone(), &chain, Transform::IDENTITY, [6.0, 5.0]));
    assert_eq!(st.step(&mut b).unwrap().ok(), Some(ref2));
    assert_eq!((b.live_alloc_bytes, b.peak_alloc_bytes, b.alloc_bytes_used), (0, plane * 2, plane * 3));

    // Donating `self.last` does not mutate a prior named copy.
    let named_chain = empty_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::SourceGraphic,
                std_x: 1.5,
                std_y: 0.0,
            },
            result: Some("first".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::Previous,
                std_x: 1.0,
                std_y: 1.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset {
                input: FilterInput::Named("first".into()),
                dx: 0.0,
                dy: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
    ]);
    let mut bn = CompileBudget::root();
    let stn = Box::new(FilterExecState::new(src.clone(), &named_chain, Transform::IDENTITY, [6.0, 5.0]));
    assert_eq!(stn.step(&mut bn).unwrap().ok(), Some(ref1));
    assert_eq!(bn.live_alloc_bytes, 0);

    // `Previous` at index 0 falls back to `SourceGraphic` without mutating it.
    let first_prev = empty_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::Previous,
                std_x: 1.5,
                std_y: 0.0,
            },
            result: Some("blurred".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset {
                input: FilterInput::SourceGraphic,
                dx: 0.0,
                dy: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
    ]);
    let mut bf = CompileBudget::root();
    let stf = Box::new(FilterExecState::new(src.clone(), &first_prev, Transform::IDENTITY, [6.0, 5.0]));
    assert_eq!(stf.step(&mut bf).unwrap().ok(), Some(src.clone()));
    assert_eq!(bf.live_alloc_bytes, 0);

    // Failing on `tmp` after taking `self.last` neither leaks nor double-releases caller bytes.
    let fail_plan = empty_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::Flood {
                color: [200, 100, 50, 255],
            },
            result: Some("keep".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::Previous,
                std_x: 1.0,
                std_y: 1.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
    ]);
    let mut be = CompileBudget::root();
    be.max_alloc_bytes = plane * 2;
    be.charge_bytes(plane).unwrap();
    let ste = Box::new(FilterExecState::new(src, &fail_plan, Transform::IDENTITY, [6.0, 5.0]));
    assert!(ste.step(&mut be).is_err());
    assert_eq!((be.live_alloc_bytes, be.peak_alloc_bytes), (plane, plane * 2));
}

#[test]
fn drop_shadow_preclipped_offsets_match_reference() {
    let (w, h) = (5usize, 4usize);
    let raw: Vec<u8> = (0..(w * h) as u8)
        .flat_map(|i| {
            let a = if i % 4 == 0 { 0 } else if i % 3 == 0 { 128 } else { 255 };
            premul_rgba(i.wrapping_mul(41), i.wrapping_mul(73), i.wrapping_mul(109), a)
        })
        .collect();
    let src = Pixmap::from_premul_vec(w as u32, h as u32, raw).unwrap();
    let plane = src.data().len() as u64;
    let color = [30, 90, 200, 180];
    let tint = premul_rgba(color[0], color[1], color[2], color[3]);
    let offsets = [
        -100.0f32, -6.0, -5.0, -4.0, -2.0, -1.0, -0.6, -0.4, 0.0, 0.4, 0.6, 1.0, 2.0, 4.0, 5.0,
        6.0, 100.0, i32::MIN as f32, i32::MAX as f32,
    ];
    let mut budget = CompileBudget::root();
    for &dy in &offsets {
        for &dx in &offsets {
            let (ox, oy) = (i64::from(dx.round() as i32), i64::from(dy.round() as i32));
            let mut want_data = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let (sx, sy) = (x as i64 - ox, y as i64 - oy);
                    if sx >= 0 && sx < w as i64 && sy >= 0 && sy < h as i64 {
                        let a = src.data()[(sy as usize * w + sx as usize) * 4 + 3];
                        if a != 0 {
                            let k = u16::from(a);
                            let d = (y * w + x) * 4;
                            want_data[d..d + 4].copy_from_slice(&tint.map(|c| mul255(c, k)));
                        }
                    }
                }
            }
            let mut want = Pixmap::from_premul_vec(w as u32, h as u32, want_data).unwrap();
            want.composite_pixmap(&src, 0, 0, 1.0, BlendMode::Normal);
            let got = blur::drop_shadow(&src, dx, dy, 0.0, 0.0, color, &mut budget).unwrap();
            assert_eq!(got.data(), want.data(), "drop_shadow mismatch at ({dx}, {dy})");
            budget.release_bytes(plane);
            assert_eq!(budget.live_alloc_bytes, 0);
        }
    }
}

#[test]
fn named_filter_results_overwrite_and_resume_sub_render_without_extra_charge() {
    let src = Pixmap::new(2, 2).unwrap();
    let plane = src.data().len() as u64;
    let plan = empty_plan(vec![
        FilterPrim {
            kind: FilterPrimKind::Flood { color: [10, 0, 0, 255] },
            result: Some("dup".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Flood { color: [0, 20, 0, 255] },
            result: Some("dup".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Image { pixmap: None, cmds: vec![DrawCmd::PopLayer] },
            result: Some("dup".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Flood { color: [0, 0, 30, 255] },
            result: Some("other".into()),
            interp: ColorInterp::SRgb,
        },
        FilterPrim {
            kind: FilterPrimKind::Offset {
                input: FilterInput::Named("dup".into()),
                dx: 0.0,
                dy: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        },
    ]);
    let mut b = CompileBudget::root();
    let st = Box::new(FilterExecState::new(src, &plan, Transform::IDENTITY, [2.0, 2.0]));
    let (mut paused, step) = st.step(&mut b).unwrap().err().expect("expected sub-render");
    assert!(matches!(step, FilterStep::NeedSubRender { width: 2, height: 2, .. }));
    assert_eq!((paused.extra_live_bytes, b.live_alloc_bytes), (0, 0));

    let sub = Pixmap::from_premul_vec(2, 2, [40u8, 50, 60, 255].repeat(4)).unwrap();
    b.charge_bytes(plane).unwrap();
    paused.supply_sub_render(sub.clone(), plane, &mut b).unwrap();
    assert_eq!((paused.extra_live_bytes, b.live_alloc_bytes), (plane, plane));

    let out = paused.step(&mut b).unwrap().ok().expect("expected finished pixmap");
    assert_eq!(out, sub);
    assert_eq!(b.live_alloc_bytes, 0);
}

#[test]
fn short_surface_srgb_previous_blur_skips_oversized_row_acc() {
    let color = [200, 120, 40, 255];
    for h in [2u32, 3] {
        let src = Pixmap::new(2, h).unwrap();
        let plane = src.data().len() as u64;
        let mut rb = CompileBudget::root();
        let flooded = ops::fe_flood(2, h, color).unwrap();
        let expected = blur::gaussian_blur(&flooded, 0.0, 1.0, &mut rb).unwrap();

        let mut prims: Vec<FilterPrim> = (0..13)
            .map(|_| FilterPrim {
                kind: FilterPrimKind::Flood { color },
                result: None,
                interp: ColorInterp::SRgb,
            })
            .collect();
        prims.push(FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::Previous,
                std_x: 0.0,
                std_y: 1.0,
            },
            result: Some("blurred".into()),
            interp: ColorInterp::SRgb,
        });
        let plan = empty_plan(prims);
        let mut b = CompileBudget::root();
        b.max_alloc_bytes = plane * 4;
        let st = Box::new(FilterExecState::new(src, &plan, Transform::IDENTITY, [2.0, h as f32]));
        assert_eq!(st.step(&mut b).unwrap().ok(), Some(expected));
        assert_eq!(b.live_alloc_bytes, 0);
        assert!(b.alloc_bytes_used <= plane * 16);
    }
}

#[test]
fn short_surface_mixed_blur_chain_skips_oversized_row_acc() {
    let color = [200, 120, 40, 255];
    for h in [2u32, 3] {
        let src_px: Vec<u8> = (0..(2 * h) as u8)
            .flat_map(|i| premul_rgba(i.wrapping_mul(47), i.wrapping_mul(83), 120, 255))
            .collect();
        let src = Pixmap::from_premul_vec(2, h, src_px).unwrap();
        let plane = src.data().len() as u64;
        let mut rb = CompileBudget::root();
        let expected = blur::gaussian_blur(&src, 0.0, 1.0, &mut rb).unwrap();

        let mut prims: Vec<FilterPrim> = (0..15)
            .map(|_| FilterPrim {
                kind: FilterPrimKind::Flood { color },
                result: None,
                interp: ColorInterp::SRgb,
            })
            .collect();
        prims.push(FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::Previous,
                std_x: 1.0,
                std_y: 0.0,
            },
            result: None,
            interp: ColorInterp::SRgb,
        });
        prims.push(FilterPrim {
            kind: FilterPrimKind::GaussianBlur {
                input: FilterInput::SourceGraphic,
                std_x: 0.0,
                std_y: 1.0,
            },
            result: Some("blurred".into()),
            interp: ColorInterp::SRgb,
        });
        let plan = empty_plan(prims);
        let mut b = CompileBudget::root();
        b.max_alloc_bytes = plane * 5;
        let st = Box::new(FilterExecState::new(src, &plan, Transform::IDENTITY, [2.0, h as f32]));
        assert_eq!(st.step(&mut b).unwrap().ok(), Some(expected));
        assert_eq!(b.live_alloc_bytes, 0);
        assert!(b.alloc_bytes_used <= plane * 20);
    }
}

fn must_ok<T, E: std::fmt::Debug>(res: Result<T, E>) -> T {
    match res { Ok(v) => v, Err(e) => panic!("unexpected filter test error: {e:?}") }
}

fn must_some<T>(opt: Option<T>) -> T {
    match opt { Some(v) => v, None => panic!("unexpected None in filter test") }
}

fn mk_prim(kind: FilterPrimKind, result: Option<&str>, interp: ColorInterp) -> FilterPrim {
    FilterPrim { kind, result: result.map(Into::into), interp }
}

fn run_plan(src: &Pixmap, plan: &FilterPlan, max_bytes: Option<u64>) -> (Pixmap, CompileBudget) {
    let mut b = CompileBudget::root();
    if let Some(cap) = max_bytes { b.max_alloc_bytes = cap; }
    let st = Box::new(FilterExecState::new(src.clone(), plan, Transform::IDENTITY, [src.width() as f32, src.height() as f32]));
    let out = must_some(must_ok(st.step(&mut b)).ok());
    assert_eq!(b.live_alloc_bytes, 0);
    (out, b)
}

#[test]
fn liveness_shadowing_fallback_and_empty_plan() {
    let src = must_some(Pixmap::from_premul_vec(2, 2, [90, 40, 20, 255].repeat(4)));
    let plane = src.data().len() as u64;
    let inv = ColorMatrixOp::Matrix([0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    // `tmp` at idx 1 dies at idx 2 (reused in place by ColorMatrix), then shadows at idx 3.
    let shadow_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::Flood { color: [10, 20, 30, 255] }, Some("dead"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Flood { color: [100, 150, 200, 255] }, Some("tmp"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::Named("tmp".into()), op: inv.clone() }, Some("tmp"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Flood { color: [12, 34, 56, 255] }, Some("tmp"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::Named("tmp".into()), dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
    ]);
    let (out, b) = run_plan(&src, &shadow_plan, Some(plane * 2));
    assert_eq!((out.data(), b.peak_alloc_bytes, b.alloc_bytes_used), ([12u8, 34, 56, 255].repeat(4).as_slice(), plane, plane * 3));
    // Self-shadowing `ColorMatrix(in="tmp", result="tmp")` preserves updated pixels for idx 2.
    let self_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::Flood { color: [100, 150, 200, 255] }, Some("tmp"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::Named("tmp".into()), op: inv.clone() }, Some("tmp"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::Named("tmp".into()), dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
    ]);
    let want_self = must_ok(ops::fe_color_matrix(&must_ok(ops::fe_flood(2, 2, [100, 150, 200, 255])), &inv));
    let (out_self, bs) = run_plan(&src, &self_plan, Some(plane * 2));
    assert_eq!((out_self, bs.alloc_bytes_used), (want_self, plane));
    // Unresolved `Named` falls back to `Previous`, so idx 0's `last` must stay retained.
    let fallback_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::Flood { color: [77, 88, 99, 255] }, None, ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::Named("later".into()), dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
    ]);
    assert_eq!(run_plan(&src, &fallback_plan, Some(plane * 2)).0.data(), [77u8, 88, 99, 255].repeat(4).as_slice());
    // Empty primitive list returns `SourceGraphic` unchanged with zero budget usage.
    let (out_empty, be) = run_plan(&src, &empty_plan(vec![]), Some(0));
    assert_eq!((out_empty, be.peak_alloc_bytes, be.alloc_bytes_used), (src.clone(), 0, 0));
    // Dead named result before `SourceAlpha` succeeds at `2 * plane`; shared `last` + `named` uses 1 plane.
    let dead_alpha = empty_plan(vec![
        mk_prim(FilterPrimKind::Flood { color: [255, 0, 0, 255] }, Some("unused"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::SourceAlpha, dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
    ]);
    assert_eq!(run_plan(&src, &dead_alpha, Some(plane * 2)).0, must_ok(ops::source_alpha(&src)));
    let shared_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::Flood { color: [5, 15, 25, 255] }, Some("s"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::Previous, dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::Named("s".into()), dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
    ]);
    let (out_sh, bsh) = run_plan(&src, &shared_plan, Some(plane * 2));
    assert_eq!((out_sh.data(), bsh.peak_alloc_bytes, bsh.alloc_bytes_used), ([5u8, 15, 25, 255].repeat(4).as_slice(), plane * 2, plane * 2));
}

#[test]
fn merge_duplicate_operands_and_source_graphic_isolation() {
    let raw = [0u8, 0, 0, 0, 40, 80, 100, 128, 180, 60, 20, 200, 220, 140, 50, 255].to_vec();
    let src = must_some(Pixmap::from_premul_vec(2, 2, raw));
    let plane = src.data().len() as u64;
    let a_pm = must_ok(ops::fe_color_matrix(&src, &ColorMatrixOp::Saturate(0.25)));
    // `feMerge` reuses dead `a` in place (peak = 1 plane) and leaves `SourceGraphic` untouched.
    let merge_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::SourceGraphic, op: ColorMatrixOp::Saturate(0.25) }, Some("a"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Merge { inputs: vec![FilterInput::Named("a".into()), FilterInput::SourceGraphic] }, None, ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::SourceGraphic, dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
    ]);
    let (iso, bm) = run_plan(&src, &merge_plan, Some(plane));
    assert_eq!((iso, bm.peak_alloc_bytes), (src.clone(), plane));
    // Reusing `first_rc` in `feMerge` zeroes non-zero RGB bytes where alpha is 0.
    let dirty = must_some(Pixmap::from_premul_vec(1, 1, vec![255, 10, 20, 0]));
    let dirty_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::GaussianBlur { input: FilterInput::SourceGraphic, std_x: 0.0, std_y: 0.0 }, None, ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Merge { inputs: vec![FilterInput::Previous] }, None, ColorInterp::SRgb),
    ]);
    assert_eq!(run_plan(&dirty, &dirty_plan, None).0.data(), &[0, 0, 0, 0]);
    // Duplicate `in="a" in2="a"` (and `in="a" in2=Previous`) preserve parity and live `a`.
    let want_comp_srgb = must_ok(ops::fe_composite(&a_pm, &a_pm, CompositeOp::Xor));
    let want_blend_srgb = must_ok(ops::fe_blend(&a_pm, &a_pm, BlendMode::Multiply));
    let a_lin = must_ok(ops::srgb_to_linear_pixmap(&a_pm));
    let mut comp_lin = must_ok(ops::fe_composite(&a_lin, &a_lin, CompositeOp::Xor));
    ops::linear_to_srgb_in_place(&mut comp_lin);
    for (interp, kind, want) in [
        (ColorInterp::SRgb, FilterPrimKind::Composite { in1: FilterInput::Named("a".into()), in2: FilterInput::Named("a".into()), op: CompositeOp::Xor }, want_comp_srgb.clone()),
        (ColorInterp::SRgb, FilterPrimKind::Composite { in1: FilterInput::Named("a".into()), in2: FilterInput::Previous, op: CompositeOp::Xor }, want_comp_srgb),
        (ColorInterp::SRgb, FilterPrimKind::Blend { in1: FilterInput::Named("a".into()), in2: FilterInput::Named("a".into()), mode: BlendMode::Multiply }, want_blend_srgb),
        (ColorInterp::LinearRgb, FilterPrimKind::Composite { in1: FilterInput::Named("a".into()), in2: FilterInput::Named("a".into()), op: CompositeOp::Xor }, comp_lin),
    ] {
        let p_dead = empty_plan(vec![
            mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::SourceGraphic, op: ColorMatrixOp::Saturate(0.25) }, Some("a"), ColorInterp::SRgb),
            mk_prim(kind.clone(), None, interp),
        ]);
        assert_eq!(run_plan(&src, &p_dead, Some(plane * 2)).0, want);
        let p_live = empty_plan(vec![
            mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::SourceGraphic, op: ColorMatrixOp::Saturate(0.25) }, Some("a"), ColorInterp::SRgb),
            mk_prim(kind, None, interp),
            mk_prim(FilterPrimKind::Offset { input: FilterInput::Named("a".into()), dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb),
        ]);
        assert_eq!(run_plan(&src, &p_live, None).0, a_pm);
    }
    // `sRGB` `Blend` reuses dead `in2` and `Composite` reuses dead `in1` with zero extra churn.
    let blend_reuse = empty_plan(vec![
        mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::SourceGraphic, op: ColorMatrixOp::Saturate(0.25) }, Some("a"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Blend { in1: FilterInput::SourceGraphic, in2: FilterInput::Named("a".into()), mode: BlendMode::Multiply }, None, ColorInterp::SRgb),
    ]);
    let (br_out, br_b) = run_plan(&src, &blend_reuse, Some(plane));
    assert_eq!((br_out, br_b.alloc_bytes_used), (must_ok(ops::fe_blend(&src, &a_pm, BlendMode::Multiply)), plane));
    let comp_reuse = empty_plan(vec![
        mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::SourceGraphic, op: ColorMatrixOp::Saturate(0.25) }, Some("a"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Composite { in1: FilterInput::Named("a".into()), in2: FilterInput::SourceGraphic, op: CompositeOp::Atop }, None, ColorInterp::SRgb),
    ]);
    let (cr_out, cr_b) = run_plan(&src, &comp_reuse, Some(plane));
    assert_eq!((cr_out, cr_b.alloc_bytes_used), (must_ok(ops::fe_composite(&a_pm, &src, CompositeOp::Atop)), plane));
}

#[test]
fn linear_rgb_chain_drop_shadow_parity_and_sub_render_liveness() {
    let raw: Vec<u8> = (0..16u8).flat_map(|i| premul_rgba(i.wrapping_mul(59), i.wrapping_mul(97), i.wrapping_mul(131), if i % 4 == 0 { 0 } else { 180 })).collect();
    let src = must_some(Pixmap::from_premul_vec(4, 4, raw));
    let plane = src.data().len() as u64;
    let sat = ColorMatrixOp::Saturate(0.4);
    let mut rb = CompileBudget::root();
    // LinearRgb `GaussianBlur` + `ColorMatrix` over a dead `Previous` plane reuse it in place.
    let f_lin = must_ok(ops::srgb_to_linear_pixmap(&must_ok(ops::fe_flood(4, 4, [180, 90, 40, 220]))));
    let mut b_lin = must_ok(blur::gaussian_blur(&f_lin, 1.0, 1.0, &mut rb));
    ops::linear_to_srgb_in_place(&mut b_lin);
    let mut c_lin = must_ok(ops::fe_color_matrix(&must_ok(ops::srgb_to_linear_pixmap(&b_lin)), &sat));
    ops::linear_to_srgb_in_place(&mut c_lin);
    let lin_chain = empty_plan(vec![
        mk_prim(FilterPrimKind::Flood { color: [180, 90, 40, 220] }, None, ColorInterp::SRgb),
        mk_prim(FilterPrimKind::GaussianBlur { input: FilterInput::Previous, std_x: 1.0, std_y: 1.0 }, None, ColorInterp::LinearRgb),
        mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::Previous, op: sat.clone() }, None, ColorInterp::LinearRgb),
    ]);
    let (lin_out, lin_b) = run_plan(&src, &lin_chain, Some(plane * 2));
    assert_eq!((lin_out, lin_b.peak_alloc_bytes, lin_b.alloc_bytes_used), (c_lin, plane * 2, plane * 2));
    // LinearRgb `Blend` with two distinct dead named planes converts both in place (0 extra churn).
    let g_lin = must_ok(ops::srgb_to_linear_pixmap(&must_ok(ops::fe_flood(4, 4, [40, 160, 200, 190]))));
    let mut want_lb = must_ok(ops::fe_blend(&f_lin, &g_lin, BlendMode::Screen));
    ops::linear_to_srgb_in_place(&mut want_lb);
    let lin_dual = empty_plan(vec![
        mk_prim(FilterPrimKind::Flood { color: [180, 90, 40, 220] }, Some("x"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Flood { color: [40, 160, 200, 190] }, Some("y"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Blend { in1: FilterInput::Named("x".into()), in2: FilterInput::Named("y".into()), mode: BlendMode::Screen }, None, ColorInterp::LinearRgb),
    ]);
    let (ld_out, ld_b) = run_plan(&src, &lin_dual, Some(plane * 2));
    assert_eq!((ld_out, ld_b.peak_alloc_bytes, ld_b.alloc_bytes_used), (want_lb, plane * 2, plane * 2));
    // 4-primitive drop-shadow chain: 2 planes peak, 2 planes churn (Offset and Merge reuse dead planes).
    let sa = must_ok(ops::source_alpha(&src));
    let bl = must_ok(blur::gaussian_blur(&sa, 1.0, 1.0, &mut rb));
    let sh = must_ok(ops::fe_offset(&must_ok(ops::fe_color_matrix(&bl, &sat)), 1.0, 1.0));
    let mut want_ds = must_some(Pixmap::new(4, 4));
    want_ds.composite_pixmap(&sh, 0, 0, 1.0, BlendMode::Normal);
    want_ds.composite_pixmap(&src, 0, 0, 1.0, BlendMode::Normal);
    let ds_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::GaussianBlur { input: FilterInput::SourceAlpha, std_x: 1.0, std_y: 1.0 }, Some("blur"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::ColorMatrix { input: FilterInput::Named("blur".into()), op: sat }, Some("colored"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Offset { input: FilterInput::Named("colored".into()), dx: 1.0, dy: 1.0 }, Some("shadow"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Merge { inputs: vec![FilterInput::Named("shadow".into()), FilterInput::SourceGraphic] }, None, ColorInterp::SRgb),
    ]);
    let (ds_out, ds_b) = run_plan(&src, &ds_plan, Some(plane * 2));
    assert_eq!((ds_out, ds_b.peak_alloc_bytes, ds_b.alloc_bytes_used), (want_ds, plane * 2, plane * 2));
    // Live `SourceAlpha` + named entry survive `NeedSubRender`; dead sub-render drops immediately.
    let sub_plan = empty_plan(vec![
        mk_prim(FilterPrimKind::Offset { input: FilterInput::SourceAlpha, dx: 0.0, dy: 0.0 }, Some("keep"), ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Image { pixmap: None, cmds: vec![DrawCmd::PopLayer] }, None, ColorInterp::SRgb),
        mk_prim(FilterPrimKind::Blend { in1: FilterInput::SourceAlpha, in2: FilterInput::Named("keep".into()), mode: BlendMode::Normal }, None, ColorInterp::SRgb),
    ]);
    let mut bs = CompileBudget::root();
    let (mut paused, _) = must_some(must_ok(Box::new(FilterExecState::new(src.clone(), &sub_plan, Transform::IDENTITY, [4.0, 4.0])).step(&mut bs)).err());
    assert_eq!((paused.extra_live_bytes, bs.live_alloc_bytes, paused.suspended_saved_live()), (plane * 2, plane * 2, plane));
    must_ok(bs.charge_bytes(plane));
    must_ok(paused.supply_sub_render(must_some(Pixmap::new(4, 4)), plane, &mut bs));
    assert_eq!((paused.extra_live_bytes, bs.live_alloc_bytes), (plane * 2, plane * 2));
    let got = must_some(must_ok(paused.step(&mut bs)).ok());
    assert_eq!((got, bs.live_alloc_bytes), (must_ok(ops::fe_blend(&sa, &sa, BlendMode::Normal)), 0));
    let mut bm = CompileBudget::root();
    let (mut pm_state, _) = must_some(must_ok(Box::new(FilterExecState::new(src, &sub_plan, Transform::IDENTITY, [4.0, 4.0])).step(&mut bm)).err());
    must_ok(bm.charge_bytes(plane * 2));
    assert!(pm_state.supply_sub_render(must_some(Pixmap::new(4, 4)), plane * 2, &mut bm).is_err());
    assert_eq!((pm_state.extra_live_bytes, bm.live_alloc_bytes), (0, 0));
}

#[test]
fn early_retirement_preserves_cumulative_blur_and_nested_feimage_budgets() {
    let src = must_some(Pixmap::from_premul_vec(4, 4, [120, 80, 40, 255].repeat(16)));
    let plane = src.data().len() as u64;
    let cap = plane * 3; // 192 B live, 768 B cumulative churn cap
    let mut rb = CompileBudget::root();
    let blurs = empty_plan(vec![mk_prim(FilterPrimKind::GaussianBlur { input: FilterInput::SourceGraphic, std_x: 0.0, std_y: 1.0 }, None, ColorInterp::SRgb); 5]);
    let (out, b) = run_plan(&src, &blurs, Some(cap));
    assert_eq!((out, b.peak_alloc_bytes, b.alloc_bytes_used), (must_ok(blur::gaussian_blur(&src, 0.0, 1.0, &mut rb)), cap, 704));
    let shadows = empty_plan(vec![mk_prim(FilterPrimKind::DropShadow { input: FilterInput::SourceGraphic, dx: 0.0, dy: 0.0, std_x: 0.0, std_y: 1.0, color: [0, 0, 0, 255] }, None, ColorInterp::SRgb); 5]);
    let (ds_out, bds) = run_plan(&src, &shadows, Some(cap));
    assert_eq!((ds_out, bds.peak_alloc_bytes, bds.alloc_bytes_used), (must_ok(blur::drop_shadow(&src, 0.0, 0.0, 0.0, 1.0, [0, 0, 0, 255], &mut rb)), cap, 704));
    // Repeated shadowing with Merge and trailing Offset reusing `Previous` stays at 576 B (<= 704 B legacy, <= 768 B cap).
    let mut cyc = Vec::new();
    for _ in 0..3 {
        cyc.push(mk_prim(FilterPrimKind::Offset { input: FilterInput::SourceGraphic, dx: 0.0, dy: 0.0 }, Some("a"), ColorInterp::SRgb));
        cyc.push(mk_prim(FilterPrimKind::GaussianBlur { input: FilterInput::Previous, std_x: 1.0, std_y: 0.0 }, None, ColorInterp::SRgb));
        cyc.push(mk_prim(FilterPrimKind::Merge { inputs: vec![FilterInput::Previous, FilterInput::Named("a".into())] }, None, ColorInterp::SRgb));
    }
    cyc.push(mk_prim(FilterPrimKind::Offset { input: FilterInput::Previous, dx: 0.0, dy: 0.0 }, None, ColorInterp::SRgb));
    let (_, bc) = run_plan(&src, &empty_plan(cyc), Some(cap));
    assert_eq!((bc.peak_alloc_bytes, bc.alloc_bytes_used), (cap, 576));
    // Nested `<feImage>` child inherits parent's retired 1-plane live savings (7-plane live / 28-plane cap).
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"><defs><filter id=\"cf\" x=\"0\" y=\"0\" width=\"4\" height=\"4\" filterUnits=\"userSpaceOnUse\"><feGaussianBlur in=\"SourceGraphic\" stdDeviation=\"0 1\"/>{}</filter><g id=\"ch\" filter=\"url(#cf)\"><rect width=\"4\" height=\"4\" fill=\"#00ff00\"/></g><filter id=\"pf\" x=\"0\" y=\"0\" width=\"4\" height=\"4\" filterUnits=\"userSpaceOnUse\"><feFlood flood-color=\"#ff0000\"/><feImage href=\"#ch\"/></filter></defs><g filter=\"url(#pf)\"><rect width=\"4\" height=\"4\" fill=\"#0000ff\"/></g></svg>",
        "<feOffset in=\"SourceGraphic\"/>".repeat(21)
    );
    let compiled = must_ok(compile_svg(svg.as_bytes(), &SvgOptions::default()));
    let mut bn = CompileBudget::root();
    bn.max_alloc_bytes = plane * 7;
    assert!(crate::blit::render_compiled(&compiled, 4, 4, Transform::IDENTITY, [4.0, 4.0], [0, 0, 0, 255], 1.0, &mut bn).is_ok());
    assert_eq!((bn.live_alloc_bytes, bn.alloc_bytes_used), (plane, plane * 28));
}
