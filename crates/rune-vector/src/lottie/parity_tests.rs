//! Regression tests for lottie-web rendering parity (issue #13735, cases 1–10).
//! Pixel-level coverage for cases 8 (isolated group opacity) and 11 (near-collinear AA sliver
//! edges) lives in `crates/rune/tests/integration/shape_fade.rs`.

use rune_shape::{Area, FillRule, GradientKind, Op, Path, Shape, Subpath};

use crate::{LottieAnimation, LottieLimits, LottieWarningKind};

/// Evaluates the composited alpha (`0.0..=1.0`) of `shape` at `pt`, honoring `BeginGroup`,
/// `BeginLayer` (`Normal`, `DstIn`, `DstOut`, `SrcIn`, `SrcAtop`), `FillLayer`, and `EndGroup`.
pub(super) fn shape_alpha(shape: &Shape, pt: [f32; 2]) -> f32 {
    use rune_core::BlendMode;
    fn op_hit_alpha(shape: &Shape, op: &Op, pt: [f32; 2]) -> Option<f32> {
        let (hit, a) = match op {
            Op::Rect { rect: [x, y, w, h], color, .. } => {
                (pt[0] >= *x && pt[0] <= x + w && pt[1] >= *y && pt[1] <= y + h, color.a)
            }
            Op::RectGradient { rect: [x, y, w, h], gradient, .. } => (
                pt[0] >= *x && pt[0] <= x + w && pt[1] >= *y && pt[1] <= y + h,
                shape.gradient(*gradient).stops().iter().map(|s| s.1.a).fold(0.0f32, f32::max),
            ),
            Op::RectCorners(rc) => {
                let [x, y, w, h] = rc.rect;
                (pt[0] >= x && pt[0] <= x + w && pt[1] >= y && pt[1] <= y + h, rc.color.a)
            }
            Op::Fill { points, color, .. } => {
                let p = Path { subpaths: vec![Subpath { points: points.clone(), closed: true }] };
                (Area::new(&p, FillRule::NonZero).contains(pt), color.a)
            }
            Op::FillGradient { points, gradient } => {
                let p = Path { subpaths: vec![Subpath { points: points.clone(), closed: true }] };
                let a = shape.gradient(*gradient).stops().iter().map(|s| s.1.a).fold(0.0f32, f32::max);
                (Area::new(&p, FillRule::NonZero).contains(pt), a)
            }
            Op::FillCompound { contours, rule, color, .. } => {
                let p = Path {
                    subpaths: contours.iter().map(|c| Subpath { points: c.clone(), closed: true }).collect(),
                };
                (Area::new(&p, *rule).contains(pt), color.a)
            }
            Op::FillCompoundGradient { contours, rule, gradient } => {
                let p = Path {
                    subpaths: contours.iter().map(|c| Subpath { points: c.clone(), closed: true }).collect(),
                };
                let a = shape.gradient(*gradient).stops().iter().map(|s| s.1.a).fold(0.0f32, f32::max);
                (Area::new(&p, *rule).contains(pt), a)
            }
            Op::FillArea { area, color, .. } => (area.contains(pt), color.a),
            Op::FillAreaGradient { area, gradient } => {
                let a = shape.gradient(*gradient).stops().iter().map(|s| s.1.a).fold(0.0f32, f32::max);
                (area.contains(pt), a)
            }
            _ => return None,
        };
        hit.then_some(a.clamp(0.0, 1.0))
    }
    fn blend_a(dst: f32, src: f32, mode: BlendMode) -> f32 {
        match mode {
            BlendMode::DstIn | BlendMode::SrcIn => dst * src,
            BlendMode::DstOut => dst * (1.0 - src),
            BlendMode::SrcAtop => dst,
            _ => src + dst * (1.0 - src),
        }
    }
    let mut stack: Vec<(f32, f32, BlendMode)> = vec![(0.0, 1.0, BlendMode::Normal)];
    let mut clips: Vec<[f32; 4]> = Vec::new();
    for op in &shape.ops {
        match op {
            Op::PushClipRect(r) => clips.push(*r),
            Op::PopClipRect => { clips.pop(); }
            Op::BeginGroup { opacity } => stack.push((0.0, opacity.clamp(0.0, 1.0), BlendMode::Normal)),
            Op::BeginLayer { opacity, blend, .. } => stack.push((0.0, opacity.clamp(0.0, 1.0), *blend)),
            Op::FillLayer { color, blend } => {
                if let Some(top) = stack.last_mut() {
                    top.0 = blend_a(top.0, color.a.clamp(0.0, 1.0), *blend);
                }
            }
            Op::EndGroup => {
                if stack.len() > 1
                    && let Some((a, op, mode)) = stack.pop()
                    && let Some(parent) = stack.last_mut()
                {
                    parent.0 = blend_a(parent.0, a * op, mode);
                }
            }
            _ => {
                let in_clip = clips.iter().all(|&[x0, y0, x1, y1]| pt[0] >= x0 && pt[0] <= x1 && pt[1] >= y0 && pt[1] <= y1);
                if in_clip && let Some(sa) = op_hit_alpha(shape, op, pt)
                    && let Some(top) = stack.last_mut()
                {
                    top.0 = sa + top.0 * (1.0 - sa);
                }
            }
        }
    }
    stack[0].0
}

/// Returns `true` when `shape` has non-zero composited fill coverage at `pt`.
pub(super) fn shape_contains(shape: &Shape, pt: [f32; 2]) -> bool {
    shape_alpha(shape, pt) > 0.01
}

fn first_rect_center(shape: &Shape) -> [f32; 2] {
    for op in &shape.ops {
        if let Op::Rect { rect: [x, y, w, h], .. } = op {
            return [x + w * 0.5, y + h * 0.5];
        }
    }
    panic!("expected Op::Rect in {:?}", shape.ops);
}

#[test]
fn case_1_concave_matte_and_mask_clip_to_l_shape() {
    let l_verts = "[[0,0],[80,0],[80,30],[30,30],[30,80],[0,80]]";
    let zeros = "[[0,0],[0,0],[0,0],[0,0],[0,0],[0,0]]";
    let matte_json = format!(
        r##"{{
          "w":100,"h":100,"fr":30,"ip":0,"op":30,
          "layers":[
            {{"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[
              {{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":{l_verts},"i":{zeros},"o":{zeros}}}}}}},
              {{"ty":"fl","c":{{"a":0,"k":[1,1,1,1]}},"o":{{"a":0,"k":100}}}}
            ]}},
            {{"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","tt":1,"ip":0,"op":30}}
          ]
        }}"##
    );
    let anim = LottieAnimation::from_json_str(&matte_json).expect("concave matte parses");
    let s = anim.sample_shape(0.0);
    assert!(shape_contains(&s, [60.0, 15.0]), "top arm of L matte must stay visible");
    assert!(shape_contains(&s, [15.0, 60.0]), "left arm of L matte must stay visible");
    assert!(!shape_contains(&s, [60.0, 60.0]), "concave notch of L matte must be clipped away");

    let mask_json = format!(
        r##"{{
          "w":100,"h":100,"fr":30,"ip":0,"op":30,
          "layers":[
            {{"ind":1,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","ip":0,"op":30,
              "masksProperties":[{{"mode":"a","inv":false,"pt":{{"a":0,"k":{{"c":true,"v":{l_verts},"i":{zeros},"o":{zeros}}}}}}}]
            }}
          ]
        }}"##
    );
    let mask_anim = LottieAnimation::from_json_str(&mask_json).expect("concave mask parses");
    let ms = mask_anim.sample_shape(0.0);
    assert!(shape_contains(&ms, [60.0, 15.0]));
    assert!(shape_contains(&ms, [15.0, 60.0]));
    assert!(!shape_contains(&ms, [60.0, 60.0]), "concave notch of layer mask must be clipped away");
}

#[test]
fn case_2_multi_outline_matte_keeps_all_bars() {
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[
          {"ty":"gr","it":[
            {"ty":"rc","p":{"a":0,"k":[20,50]},"s":{"a":0,"k":[20,80]},"r":{"a":0,"k":0}},
            {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}},
            {"ty":"tr","p":{"a":0,"k":[0,0]}}
          ]},
          {"ty":"gr","it":[
            {"ty":"rc","p":{"a":0,"k":[80,50]},"s":{"a":0,"k":[20,80]},"r":{"a":0,"k":0}},
            {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}},
            {"ty":"tr","p":{"a":0,"k":[0,0]}}
          ]}
        ]},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","tt":1,"ip":0,"op":30}
      ]
    }"##;
    let anim = LottieAnimation::from_json_str(json).expect("two-bar matte parses");
    let s = anim.sample_shape(0.0);
    assert!(shape_contains(&s, [15.0, 30.0]), "first bar (upper) must reveal content");
    assert!(shape_contains(&s, [25.0, 70.0]), "first bar (lower) must reveal content");
    assert!(shape_contains(&s, [75.0, 30.0]), "second bar (upper) must reveal content");
    assert!(shape_contains(&s, [85.0, 70.0]), "second bar (lower) must reveal content");
    assert!(!shape_contains(&s, [50.0, 50.0]), "gap between bars must be clipped");
}

#[test]
fn case_3_matte_layer_inherits_own_parent_chain_in_comp_space() {
    // Matte is a 20x20 solid at (0,0) parented to null at (50,50); matted layer is unparented.
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":10,"ty":3,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[50,50]}}},
        {"ind":1,"ty":1,"sw":20,"sh":20,"sc":"#ffffff","td":1,"parent":10,"ip":0,"op":30},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","tt":1,"ip":0,"op":30}
      ]
    }"##;
    let s = LottieAnimation::from_json_str(json).expect("parented matte parses").sample_shape(0.0);
    assert!(shape_contains(&s, [60.0, 60.0]), "matte must follow its parent to (50..70, 50..70)");
    assert!(!shape_contains(&s, [10.0, 10.0]), "matte must not stay at unparented origin");

    // When both matte and matted layer share the same parent, the parent must NOT apply twice.
    let shared = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":10,"ty":3,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[40,0]}}},
        {"ind":1,"ty":1,"sw":20,"sh":20,"sc":"#ffffff","td":1,"parent":10,"ip":0,"op":30},
        {"ind":2,"ty":1,"sw":60,"sh":20,"sc":"#ff0000","tt":1,"parent":10,"ip":0,"op":30}
      ]
    }"##;
    let ss = LottieAnimation::from_json_str(shared).expect("shared parent parses").sample_shape(0.0);
    assert!(shape_contains(&ss, [50.0, 10.0]), "shared parent places matte at x=40..60");
    assert!(!shape_contains(&ss, [90.0, 10.0]), "shared parent must not double-shift matte to x=80..100");
}

#[test]
fn case_4_held_matte_outline_holds_until_next_key() {
    let zeros = "[[0,0],[0,0],[0,0],[0,0]]";
    let json = format!(
        r##"{{
          "w":100,"h":100,"fr":30,"ip":0,"op":60,
          "layers":[
            {{"ind":1,"ty":4,"td":1,"ip":0,"op":60,"ks":{{"p":{{"a":0,"k":[5,0]}}}},"shapes":[
              {{"ty":"sh","ks":{{"a":1,"k":[
                {{"t":0,"h":1,"s":[{{"c":true,"v":[[0,0],[20,0],[20,100],[0,100]],"i":{zeros},"o":{zeros}}}]}},
                {{"t":30,"s":[{{"c":true,"v":[[70,0],[90,0],[90,100],[70,100]],"i":{zeros},"o":{zeros}}}]}}
              ]}}}},
              {{"ty":"fl","c":{{"a":0,"k":[1,1,1,1]}},"o":{{"a":0,"k":100}}}}
            ]}},
            {{"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","tt":1,"ip":0,"op":60}}
          ]
        }}"##
    );
    let anim = LottieAnimation::from_json_str(&json).expect("held matte parses");
    for frame in [0.0, 15.0, 29.0] {
        let s = anim.sample_shape(anim.frame_to_secs(frame));
        assert!(shape_contains(&s, [15.0, 50.0]), "frame {frame}: left matte must hold");
        assert!(!shape_contains(&s, [50.0, 50.0]), "frame {frame}: matte must not slide across");
        assert!(!shape_contains(&s, [85.0, 50.0]), "frame {frame}: right matte must not appear yet");
    }
    let s30 = anim.sample_shape(anim.frame_to_secs(30.0));
    assert!(!shape_contains(&s30, [15.0, 50.0]), "frame 30: left matte must have stepped away");
    assert!(shape_contains(&s30, [85.0, 50.0]), "frame 30: right matte must be active");
}

#[test]
fn case_5_inverted_alpha_matte_cuts_out_without_warning() {
    let convex_json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":1,"sw":40,"sh":40,"sc":"#ffffff","td":1,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[30,30]}}},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","tt":2,"ip":0,"op":30}
      ]
    }"##;
    let anim = LottieAnimation::from_json_str(convex_json).expect("inverted matte parses");
    assert!(
        !anim.warnings().iter().any(|w| w.kind == LottieWarningKind::UnsupportedMatteMode),
        "tt: 2 (AlphaInverted) should no longer emit UnsupportedMatteMode"
    );
    let s = anim.sample_shape(0.0);
    assert!(shape_contains(&s, [10.0, 10.0]), "outside inverted matte stays visible");
    assert!(shape_contains(&s, [90.0, 90.0]), "outside inverted matte stays visible");
    assert!(!shape_contains(&s, [50.0, 50.0]), "inside inverted matte must be cut out");

    // Concave inverted matte also cuts out only the L-shape and keeps the notch.
    let l_verts = "[[0,0],[80,0],[80,30],[30,30],[30,80],[0,80]]";
    let zeros = "[[0,0],[0,0],[0,0],[0,0],[0,0],[0,0]]";
    let concave_json = format!(
        r##"{{
          "w":100,"h":100,"fr":30,"ip":0,"op":30,
          "layers":[
            {{"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[
              {{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":{l_verts},"i":{zeros},"o":{zeros}}}}}}},
              {{"ty":"fl","c":{{"a":0,"k":[1,1,1,1]}},"o":{{"a":0,"k":100}}}}
            ]}},
            {{"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","tt":2,"ip":0,"op":30}}
          ]
        }}"##
    );
    let cs = LottieAnimation::from_json_str(&concave_json).expect("concave inv matte").sample_shape(0.0);
    assert!(!shape_contains(&cs, [60.0, 15.0]), "L arm must be cut out");
    assert!(shape_contains(&cs, [60.0, 60.0]), "notch outside L must stay visible");

    // Luma matte (tt: 3) still records UnsupportedMatteMode.
    let luma_json = convex_json.replace("\"tt\":2", "\"tt\":3");
    let luma = LottieAnimation::from_json_str(&luma_json).expect("luma matte parses");
    assert!(luma.warnings().iter().any(|w| w.kind == LottieWarningKind::UnsupportedMatteMode));
}

#[test]
fn case_6_opposite_winding_and_evenodd_outlines_preserve_hole() {
    let zeros = "[[0,0],[0,0],[0,0],[0,0]]";
    let json = format!(
        r##"{{
          "w":100,"h":100,"fr":30,"ip":0,"op":30,
          "layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{{"ty":"gr","it":[
            {{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":[[0,0],[100,0],[100,100],[0,100]],"i":{zeros},"o":{zeros}}}}}}},
            {{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":[[25,25],[25,75],[75,75],[75,25]],"i":{zeros},"o":{zeros}}}}}}},
            {{"ty":"fl","r":1,"c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}
          ]}}]}}]
        }}"##
    );
    let s = LottieAnimation::from_json_str(&json).expect("hole group parses").sample_shape(0.0);
    assert_eq!(s.ops.len(), 1, "shared fill must emit one compound op");
    assert!(shape_contains(&s, [10.0, 10.0]), "outer frame must be filled");
    assert!(!shape_contains(&s, [50.0, 50.0]), "opposite-winding inner hole must stay empty");

    // Two `rc` shapes with `d: 1` and `d: 3` under NonZero, and same `d: 1` under EvenOdd.
    for (inner_d, rule) in [(3, 1), (1, 2)] {
        let rc_json = format!(
            r##"{{
              "w":100,"h":100,"fr":30,"ip":0,"op":30,
              "layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{{"ty":"gr","it":[
                {{"ty":"rc","d":1,"p":{{"a":0,"k":[50,50]}},"s":{{"a":0,"k":[80,80]}},"r":{{"a":0,"k":0}}}},
                {{"ty":"rc","d":{inner_d},"p":{{"a":0,"k":[50,50]}},"s":{{"a":0,"k":[40,40]}},"r":{{"a":0,"k":0}}}},
                {{"ty":"fl","r":{rule},"c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}
              ]}}]}}]
            }}"##
        );
        let rs = LottieAnimation::from_json_str(&rc_json).expect("rc hole parses").sample_shape(0.0);
        assert!(shape_contains(&rs, [15.0, 50.0]), "d={inner_d} r={rule}: frame filled");
        assert!(!shape_contains(&rs, [50.0, 50.0]), "d={inner_d} r={rule}: hole empty");
    }
}

#[test]
fn case_7_changing_outline_preserves_corners_and_curved_anchors() {
    let zeros = "[[0,0],[0,0],[0,0],[0,0],[0,0],[0,0]]";
    let json = format!(
        r##"{{
          "w":100,"h":100,"fr":30,"ip":0,"op":30,
          "layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
            {{"ty":"sh","ks":{{"a":1,"k":[
              {{"t":0,"s":[{{"c":true,"v":[[0,0],[60,0],[60,10],[10,10],[10,80],[0,80]],"i":{zeros},"o":{zeros}}}]}},
              {{"t":30,"s":[{{"c":true,"v":[[15,0],[75,0],[75,10],[25,10],[25,80],[15,80]],"i":{zeros},"o":{zeros}}}]}}
            ]}}}},
            {{"ty":"fl","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}
          ]}}]
        }}"##
    );
    let anim = LottieAnimation::from_json_str(&json).expect("morphing L parses");
    let mid = anim.sample_shape(anim.frame_to_secs(15.0));
    let [Op::FillCompound { contours, .. }] = mid.ops.as_slice() else {
        panic!("expected single FillCompound, got {:?}", mid.ops);
    };
    let pts = &contours[0];
    let want = [[7.5, 0.0], [67.5, 0.0], [67.5, 10.0], [17.5, 10.0], [17.5, 80.0], [7.5, 80.0]];
    for &corner in &want {
        assert!(
            pts.iter().any(|p| (p[0] - corner[0]).hypot(p[1] - corner[1]) < 1e-3),
            "missing exact L corner {corner:?} in {pts:?}"
        );
    }

    // Straight-to-curved 4-anchor morph preserves exact corner anchors without resampling drift.
    let curved = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"sh","ks":{"a":1,"k":[
          {"t":0,"s":[{"c":true,"v":[[0,50],[100,50],[100,90],[0,90]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}]},
          {"t":30,"s":[{"c":true,"v":[[0,50],[100,50],[100,90],[0,90]],"i":[[0,0],[-30,-40],[0,0],[0,0]],"o":[[30,-40],[0,0],[0,0],[0,0]]}]}
        ]}},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let ca = LottieAnimation::from_json_str(curved).expect("curved morph parses");
    let cm = ca.sample_shape(ca.frame_to_secs(15.0));
    let [Op::FillCompound { contours: cc, .. }] = cm.ops.as_slice() else {
        panic!("expected FillCompound, got {:?}", cm.ops);
    };
    for corner in [[0.0, 50.0], [100.0, 50.0], [100.0, 90.0], [0.0, 90.0]] {
        assert!(cc[0].iter().any(|p| (p[0] - corner[0]).hypot(p[1] - corner[1]) < 1e-3));
    }
    // Midpoint of top edge at t=0.5 has c1.y = c2.y = 30 -> B(0.5).y = 0.25*50 + 0.75*30 = 35.
    let min_y = cc[0].iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
    assert!((min_y - 35.0).abs() < 0.5, "expected curved midpoint y≈35, got {min_y}");
}

#[test]
fn case_8_translucent_layer_isolates_overlapping_shapes() {
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"ks":{"o":{"a":0,"k":40}},"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[30,50]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
        ]},
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
        ]}
      ]}]
    }"##;
    let s = LottieAnimation::from_json_str(json).expect("translucent layer parses").sample_shape(0.0);
    match s.ops.as_slice() {
        [
            Op::BeginGroup { opacity },
            Op::Rect { color: c0, .. },
            Op::Rect { color: c1, .. },
            Op::EndGroup,
        ] => {
            assert!((*opacity - 0.4).abs() < 1e-4, "group opacity={opacity}");
            assert!((c0.a - 1.0).abs() < 1e-4 && (c1.a - 1.0).abs() < 1e-4);
        }
        other => panic!("expected isolated BeginGroup/2 Rects/EndGroup, got {other:?}"),
    }

    // A single-op translucent layer folds straight into the op without BeginGroup/EndGroup.
    let single = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":1,"sw":40,"sh":40,"sc":"#ff0000","ip":0,"op":30,"ks":{"o":{"a":0,"k":40}}}]
    }"##;
    let ss = LottieAnimation::from_json_str(single).expect("single solid").sample_shape(0.0);
    assert!(matches!(ss.ops.as_slice(), [Op::Rect { color, .. }] if (color.a - 0.4).abs() < 1e-4));
}

#[test]
fn case_9_spatial_bezier_moves_at_constant_arc_length_speed() {
    // p0=(0,50), c1=(0,50), c2=(0,50), p1=(100,50): B(u).x = 100 * u^3.
    // Raw parameter u=0.5 would give x=12.5; arc-length parameterization gives x=50.0.
    let json = r##"{
      "w":120,"h":100,"fr":60,"ip":0,"op":60,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":60,
        "ks":{"p":{"a":1,"k":[
          {"t":0,"s":[0,50],"to":[0,0],"ti":[-100,0],"o":{"x":0.5,"y":0.5},"i":{"x":0.5,"y":0.5}},
          {"t":60,"s":[100,50]}
        ]}},
        "shapes":[
          {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
        ]
      }]
    }"##;
    let anim = LottieAnimation::from_json_str(json).expect("spatial bezier parses");
    for (frame, want_x) in [(15.0, 25.0), (30.0, 50.0), (45.0, 75.0)] {
        let [x, _] = first_rect_center(&anim.sample_shape(anim.frame_to_secs(frame)));
        assert!((x - want_x).abs() < 1.0, "frame {frame}: expected x≈{want_x}, got {x}");
    }
}

#[test]
fn case_10_merged_move_and_scale_preserves_shared_easing_and_warns_on_cap() {
    let make = |scale_prop: &str| {
        format!(
            r##"{{
              "w":500,"h":100,"fr":60,"ip":0,"op":60,
              "layers":[{{"ind":1,"ty":4,"ip":0,"op":60,
                "ks":{{
                  "p":{{"a":1,"k":[
                    {{"t":0,"s":[0,50],"o":{{"x":0.85,"y":0.0}},"i":{{"x":0.15,"y":1.0}}}},
                    {{"t":60,"s":[400,50]}}
                  ]}},
                  "s":{scale_prop}
                }},
                "shapes":[
                  {{"ty":"rc","p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[10,10]}},"r":{{"a":0,"k":0}}}},
                  {{"ty":"fl","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}
                ]
              }}]
            }}"##
        )
    };
    let pos_only = LottieAnimation::from_json_str(&make(r#"{"a":0,"k":[100,100]}"#)).unwrap();
    let same_ease = LottieAnimation::from_json_str(&make(
        r#"{"a":1,"k":[{"t":0,"s":[100,100],"o":{"x":[0.85,0.85],"y":[0,0]},"i":{"x":[0.15,0.15],"y":[1,1]}},{"t":60,"s":[200,200]}]}"#,
    ))
    .unwrap();
    let diff_ease_json = make(
        r#"{"a":1,"k":[{"t":0,"s":[100,100],"o":{"x":[0.2,0.2],"y":[0,0]},"i":{"x":[0.8,0.8],"y":[1,1]}},{"t":60,"s":[200,200]}]}"#,
    );
    let diff_ease = LottieAnimation::from_json_str(&diff_ease_json).unwrap();

    for frame in 0..60 {
        let t = pos_only.frame_to_secs(frame as f64);
        let want = first_rect_center(&pos_only.sample_shape(t))[0];
        let got_same = first_rect_center(&same_ease.sample_shape(t))[0];
        let got_diff = first_rect_center(&diff_ease.sample_shape(t))[0];
        assert!((got_same - want).abs() < 1e-2, "frame {frame}: same ease {got_same} vs {want}");
        assert!((got_diff - want).abs() < 1e-2, "frame {frame}: diff ease {got_diff} vs {want}");
    }

    // Multi-channel transforms evaluate each channel exactly at sample time with no subdivision,
    // while merged eased gradients still warn with EasingSubdivisionCapped under tight budgets.
    let tight = LottieLimits { max_keyframes: 6, ..LottieLimits::default() };
    let exact_tight = LottieAnimation::from_json_str_with_limits(&diff_ease_json, &tight).unwrap();
    let t_mid = pos_only.frame_to_secs(23.0);
    assert!((first_rect_center(&exact_tight.sample_shape(t_mid))[0] - first_rect_center(&pos_only.sample_shape(t_mid))[0]).abs() < 1e-2);
    let grad_json = r##"{"w":100,"h":100,"fr":60,"ip":0,"op":60,"layers":[{"ind":1,"ty":4,"ip":0,"op":60,"shapes":[{"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[80,80]},"r":{"a":0,"k":0}},{"ty":"gf","t":1,"s":{"a":1,"k":[{"t":0,"s":[0,0],"o":{"x":0.85,"y":0},"i":{"x":0.15,"y":1}},{"t":60,"s":[50,0]}]},"e":{"a":0,"k":[100,0]},"g":{"p":2,"k":{"a":0,"k":[0,1,0,0,1,0,0,1]}},"o":{"a":0,"k":100}}]}]}"##;
    let capped = LottieAnimation::from_json_str_with_limits(grad_json, &tight).unwrap();
    assert!(
        capped.warnings().iter().any(|w| w.kind == LottieWarningKind::EasingSubdivisionCapped),
        "expected EasingSubdivisionCapped warning, got {:?}",
        capped.warnings()
    );
}

#[test]
fn nested_group_outer_fill_and_stroke_apply_with_transform() {
    // Direct small square at (15, 15) size 10, nested group with 20x20 square scaled 2x and
    // translated to (70, 70) -> covers (50..90, 50..90), doubly-nested 10x10 square translated
    // to (20, 80), hidden nested group at (80, 20), and a trailing group after `fl` at (50, 10).
    let fill_json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[{"ty":"gr","it":[
        {"ty":"rc","p":{"a":0,"k":[15,15]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
          {"ty":"tr","p":{"a":0,"k":[70,70]},"s":{"a":0,"k":[200,200]}}
        ]},
        {"ty":"gr","it":[
          {"ty":"gr","it":[
            {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
            {"ty":"tr","p":{"a":0,"k":[10,30]}}
          ]},
          {"ty":"tr","p":{"a":0,"k":[10,50]}}
        ]},
        {"ty":"gr","hd":true,"it":[
          {"ty":"rc","p":{"a":0,"k":[80,20]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
          {"ty":"tr","p":{"a":0,"k":[0,0]}}
        ]},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}},
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[50,10]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
          {"ty":"tr","p":{"a":0,"k":[0,0]}}
        ]}
      ]}]}]
    }"##;
    let s = LottieAnimation::from_json_str(fill_json).expect("nested fill parses").sample_shape(0.0);
    assert!(shape_contains(&s, [15.0, 15.0]), "direct square must be filled");
    assert!(shape_contains(&s, [55.0, 55.0]), "scaled nested square must be filled");
    assert!(shape_contains(&s, [85.0, 85.0]), "scaled nested square far corner must be filled");
    assert!(shape_contains(&s, [20.0, 80.0]), "doubly-nested square must be filled");
    assert!(!shape_contains(&s, [2.0, 2.0]), "nested square must not remain at origin");
    assert!(!shape_contains(&s, [80.0, 20.0]), "hidden nested group must not be filled");
    assert!(!shape_contains(&s, [50.0, 10.0]), "group after fill must not be filled");

    // Outer stroke (`st`) and gradient stroke (`gs`) apply to nested group shapes in outer-group
    // space (stroke width 4 is NOT doubled by the inner group's 200% scale).
    for paint in [
        r#"{"ty":"st","c":{"a":0,"k":[0,0,0,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":4}}"#,
        r#"{"ty":"gs","t":1,"s":{"a":0,"k":[0,0]},"e":{"a":0,"k":[100,0]},"g":{"p":2,"k":{"a":0,"k":[0,1,0,0,1,0,0,1]}},"o":{"a":0,"k":100},"w":{"a":0,"k":4}}"#,
    ] {
        let stroke_json = format!(
            r##"{{
              "w":100,"h":100,"fr":30,"ip":0,"op":30,
              "layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
                {{"ty":"rc","p":{{"a":0,"k":[15,15]}},"s":{{"a":0,"k":[10,10]}},"r":{{"a":0,"k":0}}}},
                {{"ty":"gr","it":[
                  {{"ty":"rc","p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[20,20]}},"r":{{"a":0,"k":0}}}},
                  {{"ty":"tr","p":{{"a":0,"k":[70,70]}},"s":{{"a":0,"k":[200,200]}}}}
                ]}},
                {paint}
              ]}}]
            }}"##
        );
        let ss = LottieAnimation::from_json_str(&stroke_json).expect("nested stroke").sample_shape(0.0);
        if paint.contains("\"gs\"") {
            let grads: Vec<_> = ss.ops.iter().filter(|op| matches!(op, Op::FillCompoundGradient { .. } | Op::FillGradient { .. })).collect();
            assert_eq!(grads.len(), 2, "expected direct and nested gradient strokes, got {:?}", ss.ops);
            assert!(shape_contains(&ss, [90.0, 70.0]), "nested gradient stroke reaches x=90");
            assert!(!shape_contains(&ss, [93.0, 70.0]), "outer gradient stroke half-width stays 2.0");
            assert!(!shape_contains(&ss, [70.0, 70.0]), "interior of stroked rect stays hollow");
        } else {
            let strokes: Vec<(&[[f32; 2]], f32)> = ss
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::Stroke { points, width, .. } => Some((points.as_slice(), *width)),
                    Op::StrokeStyled(st) => Some((st.points.as_slice(), st.width)),
                    _ => None,
                })
                .collect();
            assert_eq!(strokes.len(), 2, "expected direct and nested strokes, got {:?}", ss.ops);
            for &(_, w) in &strokes {
                assert!((w - 4.0).abs() < 1e-4, "outer stroke width must stay 4.0, got {w}");
            }
            assert!(
                strokes.iter().any(|(pts, _)| pts.iter().any(|p| p[0] > 85.0 && p[1] > 85.0)),
                "nested stroke must reach transformed corner (90, 90)"
            );
        }
    }

    // Outer gradient fill (`gf`) keeps its start/end coordinates in outer-group space.
    let grad_json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
          {"ty":"tr","p":{"a":0,"k":[60,60]}}
        ]},
        {"ty":"gf","t":1,"s":{"a":0,"k":[0,0]},"e":{"a":0,"k":[100,0]},
         "g":{"p":2,"k":{"a":0,"k":[0,1,0,0,1,0,0,1]}},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let gs = LottieAnimation::from_json_str(grad_json).expect("nested gf").sample_shape(0.0);
    assert!(shape_contains(&gs, [60.0, 60.0]), "nested rect must receive outer gradient fill");
    let gid = match gs.ops.as_slice() {
        [Op::RectGradient { gradient, .. }]
        | [Op::FillGradient { gradient, .. }]
        | [Op::FillAreaGradient { gradient, .. }]
        | [Op::FillCompoundGradient { gradient, .. }] => *gradient,
        other => panic!("expected single gradient fill op, got {other:?}"),
    };
    assert_eq!(
        gs.gradient(gid).kind(),
        GradientKind::Linear { start: [0.0, 0.0], end: [100.0, 0.0] },
        "outer gradient endpoints must stay in outer-group coordinates"
    );
}

#[test]
fn nested_group_inner_fill_draws_on_top_of_outer_fill() {
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[0,0,1,1]},"o":{"a":0,"k":100}},
          {"ty":"tr","p":{"a":0,"k":[50,50]},"o":{"a":0,"k":50}}
        ]},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let s = LottieAnimation::from_json_str(json).expect("both fills parse").sample_shape(0.0);
    match s.ops.as_slice() {
        [Op::Rect { color: back, .. }, Op::Rect { color: front, .. }] => {
            assert!(back.r > 0.9 && back.b < 0.1 && (back.a - 1.0).abs() < 1e-4, "outer red fill behind at full alpha: {back:?}");
            assert!(front.b > 0.9 && front.r < 0.1 && (front.a - 0.5).abs() < 1e-4, "inner blue fill on top with group opacity: {front:?}");
        }
        other => panic!("expected [outer red, inner blue] Rect ops, got {other:?}"),
    }
}

#[test]
fn nested_groups_share_outer_compound_fill_for_holes() {
    for (inner_d, rule) in [(3, 1), (1, 2)] {
        let json = format!(
            r##"{{
              "w":100,"h":100,"fr":30,"ip":0,"op":30,
              "layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
                {{"ty":"gr","it":[
                  {{"ty":"rc","d":1,"p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[80,80]}},"r":{{"a":0,"k":0}}}},
                  {{"ty":"tr","p":{{"a":0,"k":[50,50]}}}}
                ]}},
                {{"ty":"gr","it":[
                  {{"ty":"rc","d":{inner_d},"p":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[40,40]}},"r":{{"a":0,"k":0}}}},
                  {{"ty":"tr","p":{{"a":0,"k":[50,50]}}}}
                ]}},
                {{"ty":"fl","r":{rule},"c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}}
              ]}}]
            }}"##
        );
        let s = LottieAnimation::from_json_str(&json).expect("compound nested").sample_shape(0.0);
        assert_eq!(s.ops.len(), 1, "d={inner_d} r={rule}: nested groups must share one compound fill");
        assert!(shape_contains(&s, [15.0, 50.0]), "d={inner_d} r={rule}: outer frame filled");
        assert!(!shape_contains(&s, [50.0, 50.0]), "d={inner_d} r={rule}: inner hole empty");
    }
}

#[test]
fn nested_group_animated_transform_and_rotation_under_outer_fill() {
    let move_json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
          {"ty":"tr","p":{"a":1,"k":[
            {"t":0,"s":[10,50],"o":{"x":0.5,"y":0.5},"i":{"x":0.5,"y":0.5}},
            {"t":30,"s":[90,50]}
          ]}}
        ]},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let mv = LottieAnimation::from_json_str(move_json).expect("moving nested group");
    for (frame, want_x, miss_x) in [(0.0, 10.0, 50.0), (15.0, 50.0, 10.0), (30.0, 90.0, 50.0)] {
        let s = mv.sample_shape(mv.frame_to_secs(frame));
        assert!(shape_contains(&s, [want_x, 50.0]), "frame {frame}: expected fill at x={want_x}");
        assert!(!shape_contains(&s, [miss_x, 50.0]), "frame {frame}: unexpected fill at x={miss_x}");
    }

    // 180-degree rotation of a 60x10 horizontal bar must be vertical at the midpoint (90 deg),
    // not collapsed to the origin by linear endpoint interpolation.
    let rot_json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[60,10]},"r":{"a":0,"k":0}},
          {"ty":"tr","p":{"a":0,"k":[50,50]},"r":{"a":1,"k":[
            {"t":0,"s":[0],"o":{"x":0.5,"y":0.5},"i":{"x":0.5,"y":0.5}},
            {"t":30,"s":[180]}
          ]}}
        ]},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let rot = LottieAnimation::from_json_str(rot_json).expect("rotating nested group");
    let mid = rot.sample_shape(rot.frame_to_secs(15.0));
    assert!(shape_contains(&mid, [50.0, 25.0]), "90-deg bar must cover top tip");
    assert!(shape_contains(&mid, [50.0, 75.0]), "90-deg bar must cover bottom tip");
    assert!(!shape_contains(&mid, [25.0, 50.0]), "90-deg bar must not cover horizontal side");
}

#[test]
fn nested_group_with_repeater_under_outer_fill() {
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[10,50]},"s":{"a":0,"k":[10,10]},"r":{"a":0,"k":0}},
          {"ty":"rp","c":{"a":0,"k":3},"o":{"a":0,"k":0},"tr":{"p":{"a":0,"k":[30,0]}}},
          {"ty":"tr","p":{"a":0,"k":[0,0]}}
        ]},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let s = LottieAnimation::from_json_str(json).expect("nested repeater").sample_shape(0.0);
    for x in [10.0, 40.0, 70.0] {
        assert!(shape_contains(&s, [x, 50.0]), "repeated copy at x={x} must be filled");
    }
    assert!(!shape_contains(&s, [25.0, 50.0]), "gap between repeated copies must stay empty");
}
