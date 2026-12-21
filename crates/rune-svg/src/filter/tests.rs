//! Regression tests for SVG filter hardening (`feDropShadow` overflow, non-finite attributes,
//! `hueRotate(NaN)`, primitive budgets, `FilterExecState::step` budget cleanup) and
//! `view_box_transform` non-finite / `0.0 * inf` guards.

use crate::blit::pixmap::Pixmap;
use crate::compile::defs::Units;
use crate::compile::{
    ColorInterp, ColorMatrixOp, CompositeOp, FilterInput, FilterPlan, FilterPrim, FilterPrimKind,
};
use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgOptions};
use crate::xml::{AspectAlign, PreserveAspectRatio, ViewBox, view_box_transform};
use crate::{compile_svg, render_svg_rgba};

use super::{FilterExecState, MAX_FILTER_PRIMITIVES, blur, ops};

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
    ]);
    let mut b1 = CompileBudget::root();
    b1.max_alloc_bytes = plane * 2;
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

    // 4. LinearRgb GaussianBlur converts to sRGB in place (3 planes: lin + buf + tmp),
    // succeeding at 3 planes and leaking nothing when the 3rd plane charge fails.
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
    let blur_cap = plane * 3;
    let blur_churn = blur_cap * 4;
    let mut b3 = CompileBudget::root();
    b3.max_alloc_bytes = blur_cap;
    // Allow exactly lin + buf + tmp (3 * plane); row_acc falls back and sRGB converts in place.
    b3.alloc_bytes_used = blur_churn - plane * 3;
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
    // Allow lin + buf (2 * plane), failing on the 3rd plane charge (blur tmp) with zero leak.
    b3_fail.alloc_bytes_used = blur_churn - plane * 2;
    let mut st3_fail = FilterExecState::new(
        src.clone(),
        &plan_blur,
        Transform::IDENTITY,
        [4.0, 4.0],
    );
    assert!(st3_fail.step_inner(&mut b3_fail).is_err());
    assert_eq!((st3_fail.extra_live_bytes, b3_fail.live_alloc_bytes), (0, 0));
    assert_eq!((b3_fail.peak_alloc_bytes, b3_fail.alloc_bytes_used), (plane * 2, blur_churn));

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