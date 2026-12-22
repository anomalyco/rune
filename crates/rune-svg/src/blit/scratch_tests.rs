//! Scratch-buffer reuse and zero-bleed regression tests for `blit` rasterization helpers.

use std::sync::Arc;

use crate::aaa::{Rule, Scratch};
use crate::blit::gradient::{GradientLut, GradientSampler};
use crate::blit::layer::apply_rect_clip;
use crate::blit::mask::{
    apply_clip_plan, ensure_zeroed_mask, rasterize_path_mask_bounded, rasterize_path_mask_tight,
};
use crate::blit::pixmap::{Pixmap, premul_rgba, src_over_pixel};
use crate::compile::defs::{
    GradientDef, GradientStop, LinearGradient, RadialGradient, SpreadMethod, Units,
};
use crate::compile::{ClipPlan, ClipShape};
use crate::geom::Transform;
use crate::path_stroke::{PathBuf, PathBuilder};
use crate::xml::Length;
use crate::{CompileBudget, SvgOptions, compile_svg, render_compiled_svg_pixmap, render_svg_rgba};

fn pixel(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * w + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn gradient_sampler_reuses_lut_and_skips_alloc_on_invalid_inputs() {
    let mut slot: Option<Box<GradientLut>> = None;
    let empty_lin = GradientDef::Linear(LinearGradient {
        x1: Length::Number(0.0),
        y1: Length::Number(0.0),
        x2: Length::Number(16.0),
        y2: Length::Number(0.0),
        units: Units::UserSpaceOnUse,
        transform: Transform::IDENTITY,
        spread: SpreadMethod::Pad,
        stops: Arc::from([]),
    });
    assert!(
        GradientSampler::new(
            &empty_lin,
            [0.0, 0.0, 16.0, 16.0],
            Transform::IDENTITY,
            1.0,
            [0; 4],
            [16.0, 16.0],
            &mut slot,
        )
        .is_none()
    );
    assert!(slot.is_none());

    let one_stop: Arc<[GradientStop]> = Arc::from([GradientStop {
        offset: 0.4,
        color: [20, 180, 90, 255],
        is_current_color: false,
        stop_opacity: 1.0,
    }]);
    let zero_bbox_lin = GradientDef::Linear(LinearGradient {
        x1: Length::Number(0.0),
        y1: Length::Number(0.0),
        x2: Length::Number(1.0),
        y2: Length::Number(0.0),
        units: Units::ObjectBoundingBox,
        transform: Transform::IDENTITY,
        spread: SpreadMethod::Pad,
        stops: Arc::clone(&one_stop),
    });
    assert!(
        GradientSampler::new(
            &zero_bbox_lin,
            [4.0, 4.0, 4.0, 10.0],
            Transform::IDENTITY,
            1.0,
            [0; 4],
            [16.0, 16.0],
            &mut slot,
        )
        .is_none()
    );
    assert!(slot.is_none());

    let five_stops: Arc<[GradientStop]> = Arc::from([
        GradientStop { offset: 0.1, color: [255, 0, 0, 255], is_current_color: false, stop_opacity: 1.0 },
        GradientStop { offset: 0.35, color: [0, 0, 0, 255], is_current_color: true, stop_opacity: 0.8 },
        GradientStop { offset: 0.5, color: [0, 255, 0, 200], is_current_color: false, stop_opacity: 1.0 },
        GradientStop { offset: 0.5, color: [0, 0, 255, 255], is_current_color: false, stop_opacity: 1.0 },
        GradientStop { offset: 0.9, color: [255, 255, 0, 128], is_current_color: false, stop_opacity: 1.0 },
    ]);
    let defs = [
        GradientDef::Linear(LinearGradient {
            x1: Length::Number(0.0),
            y1: Length::Number(0.0),
            x2: Length::Number(16.0),
            y2: Length::Number(0.0),
            units: Units::UserSpaceOnUse,
            transform: Transform::IDENTITY,
            spread: SpreadMethod::Pad,
            stops: Arc::clone(&five_stops),
        }),
        GradientDef::Linear(LinearGradient {
            x1: Length::Number(2.0),
            y1: Length::Number(0.0),
            x2: Length::Number(10.0),
            y2: Length::Number(4.0),
            units: Units::UserSpaceOnUse,
            transform: Transform::IDENTITY,
            spread: SpreadMethod::Reflect,
            stops: Arc::clone(&one_stop),
        }),
        GradientDef::Radial(RadialGradient {
            cx: Length::Number(8.0),
            cy: Length::Number(8.0),
            r: Length::Number(8.0),
            fx: Some(Length::Number(5.0)),
            fy: Some(Length::Number(5.0)),
            fr: Length::Number(1.0),
            units: Units::UserSpaceOnUse,
            transform: Transform::IDENTITY,
            spread: SpreadMethod::Repeat,
            stops: Arc::clone(&five_stops),
        }),
    ];

    let mut first_ptr = None;
    for (idx, def) in defs.iter().enumerate() {
        for &(opacity, cc) in &[(1.0f32, [30u8, 60, 220, 255]), (0.5, [200, 40, 10, 180])] {
            let mut fresh_slot = None;
            let exp = GradientSampler::new(
                def,
                [0.0, 0.0, 16.0, 16.0],
                Transform::IDENTITY,
                opacity,
                cc,
                [16.0, 16.0],
                &mut fresh_slot,
            )
            .expect("valid gradient");
            let act = GradientSampler::new(
                def,
                [0.0, 0.0, 16.0, 16.0],
                Transform::IDENTITY,
                opacity,
                cc,
                [16.0, 16.0],
                &mut slot,
            )
            .expect("valid gradient");
            for y in 0..16 {
                for x in 0..16 {
                    assert_eq!(act.sample(x, y), exp.sample(x, y), "def={idx} op={opacity} ({x},{y})");
                }
            }
            drop(act);
            let cur_ptr = slot.as_deref().map(std::ptr::from_ref).expect("allocated lut");
            match first_ptr {
                None => first_ptr = Some(cur_ptr),
                Some(prev) => assert_eq!(cur_ptr, prev, "gradient LUT reallocated on reuse"),
            }
        }
    }
}

#[test]
fn apply_rect_clip_reuses_builder_path_and_mask_without_residue() {
    let mut scratch = Scratch::new();
    let mut mask_buf = Vec::new();
    let mut pb = PathBuilder::new();
    let mut dev_path = PathBuf::new();

    let mut pm = Pixmap::new(32, 32).expect("pixmap");
    let rotated = Transform::new(0.8, 0.6, -0.6, 0.8, 12.0, -4.0);
    let clips = [
        ([4.0, 4.0, 28.0, 28.0], Transform::IDENTITY),
        ([6.0, 6.0, 22.0, 20.0], rotated),
        ([10.0, 10.0, 18.0, 18.0], Transform::translation(1.0, -1.0)),
        ([200.0, 200.0, 220.0, 220.0], Transform::IDENTITY),
    ];

    // Two warmup calls let PathBuilder::finish_into settle both swapped backing buffers.
    pm.data_mut().fill(255);
    apply_rect_clip(&mut pm, clips[0].0, clips[0].1, &mut scratch, &mut mask_buf, &mut pb, &mut dev_path);
    let mask_snap = (mask_buf.as_ptr(), mask_buf.capacity());
    assert!(mask_snap.1 < 32 * 32);
    let mut seen_verb_ptrs = [dev_path.verbs.as_ptr(); 2];
    let mut seen_pt_ptrs = [dev_path.points.as_ptr(); 2];

    pm.data_mut().fill(255);
    apply_rect_clip(&mut pm, clips[1].0, clips[1].1, &mut scratch, &mut mask_buf, &mut pb, &mut dev_path);
    seen_verb_ptrs[1] = dev_path.verbs.as_ptr();
    seen_pt_ptrs[1] = dev_path.points.as_ptr();
    assert!(mask_buf.iter().all(|&b| b == 0));

    for (rect, tf) in clips {
        pm.data_mut().fill(255);
        apply_rect_clip(&mut pm, rect, tf, &mut scratch, &mut mask_buf, &mut pb, &mut dev_path);
        assert!(mask_buf.iter().all(|&b| b == 0));
        assert_eq!((mask_buf.as_ptr(), mask_buf.capacity()), mask_snap);
        assert!(seen_verb_ptrs.contains(&dev_path.verbs.as_ptr()));
        assert!(seen_pt_ptrs.contains(&dev_path.points.as_ptr()));
    }

    // Tight apply_rect_clip with dirty mask_buf on entry matches full-canvas alpha mask bit-for-bit.
    let frac_rect = [5.25f32, 6.5, 21.75, 19.25];
    let mut pm_act = Pixmap::new(32, 32).expect("pixmap");
    let mut pm_ref = Pixmap::new(32, 32).expect("pixmap");
    for (i, px) in pm_act.data_mut().chunks_exact_mut(4).enumerate() {
        px.copy_from_slice(&[((i * 13) & 0xFF) as u8, ((i * 29) & 0xFF) as u8, 180, 250]);
    }
    pm_ref.data_mut().copy_from_slice(pm_act.data());
    mask_buf.resize(mask_snap.1, 0xCC);
    apply_rect_clip(&mut pm_act, frac_rect, rotated, &mut scratch, &mut mask_buf, &mut pb, &mut dev_path);
    assert!(mask_buf.iter().all(|&b| b == 0));

    pb.clear();
    pb.move_to(frac_rect[0], frac_rect[1]);
    pb.line_to(frac_rect[2], frac_rect[1]);
    pb.line_to(frac_rect[2], frac_rect[3]);
    pb.line_to(frac_rect[0], frac_rect[3]);
    pb.close();
    assert!(pb.finish_into(&mut dev_path));
    assert!(dev_path.transform_in_place(rotated));
    let mut full = Vec::new();
    ensure_zeroed_mask(&mut full, 32 * 32);
    assert!(rasterize_path_mask_bounded(&dev_path, Rule::NonZero, 32, 32, false, &mut scratch, &mut full).is_some());
    pm_ref.apply_alpha_mask(&full);
    assert_eq!(pm_act.data(), pm_ref.data());
}

#[test]
fn multi_path_svg_and_wide_to_narrow_renders_stay_identical() {
    let scene = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32" viewBox="0 0 64 32">
        <defs>
            <linearGradient id="lg" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0%" stop-color="#f00"/>
                <stop offset="50%" stop-color="currentColor"/>
                <stop offset="100%" stop-color="#00f"/>
            </linearGradient>
            <radialGradient id="rg" cx="0.5" cy="0.5" r="0.5">
                <stop offset="0%" stop-color="#0f0"/>
                <stop offset="100%" stop-color="#00f"/>
            </radialGradient>
            <clipPath id="cp">
                <rect x="4" y="22" width="6" height="6"/>
                <rect x="0" y="0" width="6" height="6" transform="translate(16 22)"/>
            </clipPath>
        </defs>
        <path d="" fill="#fff"/>
        <path d="M10 10 L10 10" fill="#fff"/>
        <path d="M1 1 H50" fill="#fff"/>
        <rect x="4" y="6" width="12" height="12" fill="#00ff00"/>
        <rect x="0" y="0" width="8" height="8" transform="translate(20 6)" fill="#0000ff"/>
        <path d="M32 6 H44 V18 H32 Z M35 9 H41 V15 H35 Z" fill="#ff00ff" fill-rule="evenodd"/>
        <path d="M48 6 H60 V18 H48 Z M51 9 H57 V15 H51 Z" fill="#00ffff" fill-rule="nonzero"/>
        <g clip-path="url(#cp)">
            <rect x="0" y="20" width="30" height="10" fill="#ffff00"/>
        </g>
        <rect x="32" y="22" width="12" height="6" fill="url(#lg)"/>
        <rect x="48" y="22" width="12" height="6" fill="url(#rg)"/>
        <path d="M32 29 H60" fill="none" stroke="#ffffff" stroke-width="1" stroke-dasharray="4 2"/>
        <g transform="scale(2 2)">
            <path d="M16 1 H28" fill="none" stroke="#ff8800" stroke-width="1" stroke-dasharray="3 1 2" vector-effect="non-scaling-stroke"/>
        </g>
    </svg>"##;

    let opts = SvgOptions::default();
    let (w, h, _, rgba) = render_svg_rgba(scene, 64, &opts).expect("render scene");
    assert_eq!((w, h), (64, 32));
    assert_eq!(pixel(&rgba, w, 10, 12), [0, 255, 0, 255]);
    assert_eq!(pixel(&rgba, w, 24, 10), [0, 0, 255, 255]);
    assert_eq!(pixel(&rgba, w, 33, 7), [255, 0, 255, 255]);
    assert_eq!(pixel(&rgba, w, 38, 12), [0, 0, 0, 0]);
    assert_eq!(pixel(&rgba, w, 49, 7), [0, 255, 255, 255]);
    assert_eq!(pixel(&rgba, w, 54, 12), [0, 255, 255, 255]);
    assert_eq!(pixel(&rgba, w, 7, 25), [255, 255, 0, 255]);
    assert_eq!(pixel(&rgba, w, 19, 25), [255, 255, 0, 255]);
    assert_eq!(pixel(&rgba, w, 13, 25), [0, 0, 0, 0]);
    assert_eq!(pixel(&rgba, w, 0, 30), [0, 0, 0, 0]);

    let compiled = compile_svg(scene, &opts).expect("compile scene");
    for &(px, cc) in &[(640u32, [255u8, 255, 255, 255]), (32, [0, 255, 0, 255]), (64, [0, 0, 0, 255]), (512, [120, 40, 200, 255])] {
        let mut o = SvgOptions::default();
        o.current_color = cc;
        let (cw, ch, _, pm) = render_compiled_svg_pixmap(&compiled, px, &o).expect("render compiled");
        let (fw, fh, _, fresh) = render_svg_rgba(scene, px, &o).expect("render fresh");
        assert_eq!((cw, ch), (fw, fh));
        assert_eq!(pm.into_straight_rgba(), fresh, "px={px} cc={cc:?}");
    }

    // Wide shallow-slope SVG exercising the heap trapezoid-span fallback across multiple paths.
    let wide = br##"<svg xmlns="http://www.w3.org/2000/svg" width="640" height="8" viewBox="0 0 640 8">
        <path d="M0 0.25 L630 0.75 L0 1 Z" fill="#ff0000"/>
        <path d="M10 3 L620 4 L10 5 Z" fill="#00ff00"/>
        <path d="M2 6.25 L20 6.75 L2 7 Z" fill="#0000ff"/>
    </svg>"##;
    let (ww, wh, _, wrgba) = render_svg_rgba(wide, 640, &opts).expect("render wide");
    assert_eq!((ww, wh), (640, 8));
    assert!(pixel(&wrgba, ww, 100, 0)[0] > 0);
    assert!(pixel(&wrgba, ww, 300, 3)[1] > 0);
    assert!(pixel(&wrgba, ww, 5, 6)[2] > 0);
    assert_eq!(pixel(&wrgba, ww, 500, 6), [0, 0, 0, 0]);
}

#[test]
fn tight_mask_parity_and_dirty_mask_into_apply_clip_plan() {
    let make_rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y0);
        pb.line_to(x1, y1);
        pb.line_to(x0, y1);
        pb.close();
        pb.finish().expect("rect path")
    };

    let mut scratch = Scratch::new();
    let mut tight = Vec::new();

    // Small path on a 512x512 canvas never allocates a full-canvas mask.
    let tiny = make_rect(120.0, 200.0, 130.0, 210.0);
    assert_eq!(
        rasterize_path_mask_tight(&tiny, Rule::NonZero, 512, 512, false, &mut scratch, &mut tight),
        Some([120, 200, 130, 210])
    );
    assert!(tight.capacity() < 512 * 512);

    // Parity against `rasterize_path_mask_bounded` across AAA, crispEdges, and >8191 fallback
    // with dirty sentinel bytes pre-filled into the reused buffer.
    let mut tri_pb = PathBuilder::new();
    tri_pb.move_to(16.0, 12.0);
    tri_pb.line_to(40.0, 24.0);
    tri_pb.line_to(16.0, 36.0);
    tri_pb.close();
    let tri = tri_pb.finish().expect("tri");
    let wide = make_rect(12.0, 14.0, 9000.0, 26.0);
    let frac = make_rect(18.75, 12.25, 45.5, 44.75);
    let full_rect = make_rect(0.0, 0.0, 64.0, 64.0);
    let offscreen = make_rect(200.0, 200.0, 220.0, 220.0);

    for (path, crisp, rule) in [
        (&tri, false, Rule::NonZero),
        (&tri, true, Rule::NonZero),
        (&frac, false, Rule::EvenOdd),
        (&frac, true, Rule::EvenOdd),
        (&wide, false, Rule::NonZero),
        (&wide, true, Rule::NonZero),
        (&full_rect, false, Rule::NonZero),
        (&offscreen, false, Rule::NonZero),
    ] {
        tight.fill(0xEE);
        let mut full = vec![0u8; 64 * 64];
        let exp = rasterize_path_mask_bounded(path, rule, 64, 64, crisp, &mut scratch, &mut full);
        let act = rasterize_path_mask_tight(path, rule, 64, 64, crisp, &mut scratch, &mut tight);
        assert_eq!(act, exp);
        if let Some([x0, y0, x1, y1]) = exp {
            let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
            let cw = x1 - x0;
            let tight_len = cw * (y1 - y0);
            for y in y0..y1 {
                assert_eq!(&tight[(y - y0) * cw..(y - y0 + 1) * cw], &full[y * 64 + x0..y * 64 + x1]);
            }
            assert!(tight[tight_len..].iter().all(|&b| b == 0xEE));
        }
    }

    // Dirty `mask_buf` left by a tight full-canvas fill must never leak into `apply_clip_plan`.
    tight.fill(0xFF);
    let clip = ClipPlan {
        shapes: vec![
            ClipShape { path: make_rect(8.0, 10.0, 18.0, 22.0), ctm: Transform::IDENTITY, rule: Rule::NonZero, child_clip: None },
            ClipShape { path: make_rect(200.0, 200.0, 220.0, 220.0), ctm: Transform::IDENTITY, rule: Rule::NonZero, child_clip: None },
            ClipShape { path: make_rect(0.0, 0.0, 12.0, 14.0), ctm: Transform::translation(40.0, 36.0), rule: Rule::NonZero, child_clip: None },
        ],
        units: Units::UserSpaceOnUse,
        clip_tf: Transform::IDENTITY,
        owner_ctm: Transform::IDENTITY,
        owner_bbox: None,
        parent_clip: None,
    };
    let mut dirty_pm = Pixmap::new(64, 64).expect("pixmap");
    let mut clean_pm = Pixmap::new(64, 64).expect("pixmap");
    for px in dirty_pm.data_mut().chunks_exact_mut(4) {
        px.copy_from_slice(&[200, 100, 50, 255]);
    }
    clean_pm.data_mut().copy_from_slice(dirty_pm.data());
    let (mut dev_a, mut dev_b, mut clean_buf) = (PathBuf::new(), PathBuf::new(), Vec::new());
    let (mut budget_a, mut budget_b) = (CompileBudget::root(), CompileBudget::root());
    apply_clip_plan(&mut dirty_pm, &clip, Transform::IDENTITY, &mut scratch, &mut dev_a, &mut tight, &mut budget_a)
        .expect("dirty clip");
    apply_clip_plan(&mut clean_pm, &clip, Transform::IDENTITY, &mut scratch, &mut dev_b, &mut clean_buf, &mut budget_b)
        .expect("clean clip");
    assert_eq!(dirty_pm.data(), clean_pm.data());
    assert_eq!(pixel(dirty_pm.data(), 64, 12, 16), [200, 100, 50, 255]);
    assert_eq!(pixel(dirty_pm.data(), 64, 46, 42), [200, 100, 50, 255]);
    assert_eq!(pixel(dirty_pm.data(), 64, 30, 30), [0, 0, 0, 0]);

    // End-to-end: opaque solid overwrite over non-zero background, translucent overlay, and
    // full-canvas fill immediately followed by `<clipPath>` plus nested rotated viewport clip.
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs>
            <clipPath id="cp">
                <rect x="40" y="40" width="12" height="12"/>
            </clipPath>
        </defs>
        <rect x="0" y="0" width="64" height="64" fill="#112233"/>
        <rect x="4" y="4" width="20" height="20" fill="#ff0000"/>
        <rect x="10" y="10" width="8" height="8" fill="#00ff00" fill-opacity="0.5"/>
        <g clip-path="url(#cp)">
            <rect x="0" y="0" width="64" height="64" fill="#ffaa00"/>
        </g>
        <g transform="rotate(15 16 48)">
            <svg x="10" y="42" width="12" height="12" viewBox="0 0 12 12">
                <rect x="0" y="0" width="12" height="12" fill="#00aaff"/>
            </svg>
        </g>
    </svg>"##;
    let opts = SvgOptions::default();
    let compiled = compile_svg(svg, &opts).expect("compile");
    let (_, _, _, pm) = render_compiled_svg_pixmap(&compiled, 64, &opts).expect("render");
    assert_eq!(pixel(pm.data(), 64, 1, 1), [0x11, 0x22, 0x33, 255]);
    assert_eq!(pixel(pm.data(), 64, 6, 6), [255, 0, 0, 255]);
    let mut expected_blend = [255, 0, 0, 255];
    src_over_pixel(&mut expected_blend, premul_rgba(0, 255, 0, 128));
    assert_eq!(pixel(pm.data(), 64, 14, 14), expected_blend);
    assert_eq!(pixel(pm.data(), 64, 46, 46), [0xff, 0xaa, 0x00, 255]);
    assert_eq!(pixel(pm.data(), 64, 34, 46), [0x11, 0x22, 0x33, 255]);
    assert_eq!(pixel(pm.data(), 64, 16, 48), [0x00, 0xaa, 0xff, 255]);
}
