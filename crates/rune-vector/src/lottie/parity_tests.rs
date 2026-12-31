//! Regression tests for lottie-web rendering parity (issue #13735, cases 1–10).
//! Pixel-level coverage for cases 8 (isolated group opacity) and 11 (near-collinear AA sliver
//! edges) lives in `crates/rune/tests/integration/shape_fade.rs`.

use rune_shape::{Area, FillRule, Op, Path, Shape, Subpath};

use crate::{LottieAnimation, LottieLimits, LottieWarningKind};

/// Returns `true` when any filled op in `shape` covers `pt` under its fill rule.
fn shape_contains(shape: &Shape, pt: [f32; 2]) -> bool {
    for op in &shape.ops {
        let hit = match op {
            Op::Rect { rect: [x, y, w, h], .. } => {
                pt[0] >= *x && pt[0] <= x + w && pt[1] >= *y && pt[1] <= y + h
            }
            Op::RectCorners(rc) => {
                let [x, y, w, h] = rc.rect;
                pt[0] >= x && pt[0] <= x + w && pt[1] >= y && pt[1] <= y + h
            }
            Op::Fill { points, .. } | Op::FillGradient { points, .. } => {
                let p = Path { subpaths: vec![Subpath { points: points.clone(), closed: true }] };
                Area::new(&p, FillRule::NonZero).contains(pt)
            }
            Op::FillCompound { contours, rule, .. }
            | Op::FillCompoundGradient { contours, rule, .. } => {
                let p = Path {
                    subpaths: contours
                        .iter()
                        .map(|c| Subpath { points: c.clone(), closed: true })
                        .collect(),
                };
                Area::new(&p, *rule).contains(pt)
            }
            Op::FillArea { area, .. } | Op::FillAreaGradient { area, .. } => area.contains(pt),
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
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
              {{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":{l_verts},"i":{zeros},"o":{zeros}}}}}}}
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
            {"ty":"tr","p":{"a":0,"k":[0,0]}}
          ]},
          {"ty":"gr","it":[
            {"ty":"rc","p":{"a":0,"k":[80,50]},"s":{"a":0,"k":[20,80]},"r":{"a":0,"k":0}},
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
              ]}}}}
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
              {{"ty":"sh","ks":{{"a":0,"k":{{"c":true,"v":{l_verts},"i":{zeros},"o":{zeros}}}}}}}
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
        assert!((got_diff - want).abs() < 2.0, "frame {frame}: diff ease {got_diff} vs {want}");
    }

    // Tight max_keyframes caps subdivision and emits EasingSubdivisionCapped instead of silently
    // dropping easing.
    let tight = LottieLimits { max_keyframes: 6, ..LottieLimits::default() };
    let capped = LottieAnimation::from_json_str_with_limits(&diff_ease_json, &tight).unwrap();
    assert!(
        capped.warnings().iter().any(|w| w.kind == LottieWarningKind::EasingSubdivisionCapped),
        "expected EasingSubdivisionCapped warning, got {:?}",
        capped.warnings()
    );
}
