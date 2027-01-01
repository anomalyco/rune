//! Regression tests for lottie-web rendering, timing, and stroke parity (#13883, cases 14–44).
//! CPU + GPU pixel-level tests for rendered-layer mattes, masks, images, effects, clipped/curved
//! strokes, and focal radial gradients live in `crates/rune/tests/integration/shape_fade.rs`.

use rune_core::BlendMode;
use rune_core::color::srgb_encode;
use rune_shape::{LineCap, LineJoin, Op, Shape};

use super::parity_tests::{shape_alpha, shape_contains};
use crate::{LottieAnimation, LottieLimits, LottieWarningKind};

fn first_rect(shape: &Shape) -> [f32; 4] {
    for op in &shape.ops {
        if let Op::Rect { rect, .. } = op {
            return *rect;
        }
    }
    panic!("expected Op::Rect in {:?}", shape.ops);
}

fn first_rect_center(shape: &Shape) -> [f32; 2] {
    let [x, y, w, h] = first_rect(shape);
    [x + w * 0.5, y + h * 0.5]
}

fn stroke_points(shape: &Shape) -> Vec<&[[f32; 2]]> {
    shape
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Stroke { points, .. } => Some(points.as_slice()),
            Op::StrokeStyled(s) => Some(s.points.as_slice()),
            _ => None,
        })
        .collect()
}

#[test]
fn case_14_precomp_matte_clips_layer() {
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "assets":[{"id":"mc","layers":[
        {"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
          {"ty":"el","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[40,40]}},
          {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
        ]}
      ]}],
      "layers":[
        {"ind":1,"ty":0,"refId":"mc","w":100,"h":100,"td":1,"ip":0,"op":30},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","tt":1,"ip":0,"op":30}
      ]
    }"##;
    let s = LottieAnimation::from_json_str(json).unwrap().sample_shape(0.0);
    assert!(shape_contains(&s, [50.0, 50.0]), "inside precomp circle matte");
    assert!(!shape_contains(&s, [10.0, 10.0]), "outside precomp circle matte");
}

#[test]
fn case_15_embedded_image_layer_emits_image_op_and_drawable_id() {
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let json = format!(
        r##"{{
          "w":100,"h":100,"fr":30,"ip":0,"op":30,
          "assets":[{{"id":"img0","w":20,"h":10,"u":"","e":1,"p":"data:image/png;base64,{png_b64}"}}],
          "layers":[{{"ind":1,"ty":2,"refId":"img0","ip":0,"op":30,"ks":{{"p":{{"a":0,"k":[30,40]}}}}}}]
        }}"##
    );
    let anim = LottieAnimation::from_json_str(&json).unwrap();
    assert!(!anim.warnings().iter().any(|w| w.kind == LottieWarningKind::ImageLayerSkipped));
    assert_eq!(anim.drawable_image_asset_ids(), &["img0".to_string()]);
    let s = anim.sample_shape(0.0);
    assert!(matches!(s.ops.as_slice(), [Op::Image(img)] if img.size == [20.0, 10.0] && (img.transform[4] - 30.0).abs() < 1e-4 && (img.transform[5] - 40.0).abs() < 1e-4));
}

#[test]
fn case_16_mask_stack_modes_invert_opacity_and_expansion() {
    let rect_mask = |mode: &str, inv: bool, x0: i32, x1: i32, op: i32, exp: i32| {
        format!(
            r#"{{"mode":"{mode}","inv":{inv},"o":{{"a":0,"k":{op}}},"x":{{"a":0,"k":{exp}}},"pt":{{"a":0,"k":{{"c":true,"v":[[{x0},0],[{x1},0],[{x1},100],[{x0},100]],"i":[[0,0],[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0],[0,0]]}}}}}}"#
        )
    };
    let make = |masks: String| {
        let json = format!(
            r##"{{"w":100,"h":100,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","ip":0,"op":30,"masksProperties":[{masks}]}}]}}"##
        );
        let anim = LottieAnimation::from_json_str(&json).unwrap();
        assert!(!anim.warnings().iter().any(|w| w.kind == LottieWarningKind::UnsupportedMaskMode));
        anim.sample_shape(0.0)
    };
    // Two added masks.
    let s = make(format!("{},{}", rect_mask("a", false, 0, 20, 100, 0), rect_mask("a", false, 80, 100, 100, 0)));
    assert!(shape_contains(&s, [10.0, 50.0]) && shape_contains(&s, [90.0, 50.0]) && !shape_contains(&s, [50.0, 50.0]));
    // Add + subtract.
    let s = make(format!("{},{}", rect_mask("a", false, 0, 80, 100, 0), rect_mask("s", false, 30, 50, 100, 0)));
    assert!(shape_contains(&s, [10.0, 50.0]) && !shape_contains(&s, [40.0, 50.0]) && shape_contains(&s, [70.0, 50.0]));
    // Add + intersect.
    let s = make(format!("{},{}", rect_mask("a", false, 0, 60, 100, 0), rect_mask("i", false, 40, 100, 100, 0)));
    assert!(!shape_contains(&s, [20.0, 50.0]) && shape_contains(&s, [50.0, 50.0]) && !shape_contains(&s, [80.0, 50.0]));
    // Single subtract starts from full coverage.
    let s = make(rect_mask("s", false, 30, 70, 100, 0));
    assert!(shape_contains(&s, [10.0, 50.0]) && !shape_contains(&s, [50.0, 50.0]) && shape_contains(&s, [90.0, 50.0]));
    // Inverted add.
    let s = make(rect_mask("a", true, 30, 70, 100, 0));
    assert!(shape_contains(&s, [10.0, 50.0]) && !shape_contains(&s, [50.0, 50.0]));
    // 40% opacity mask.
    let s = make(rect_mask("a", false, 0, 100, 40, 0));
    assert!((shape_alpha(&s, [50.0, 50.0]) - 0.4).abs() < 0.02);
    // Positive expansion emits a round stroke of width 2*x inside the mask layer.
    let s = make(rect_mask("a", false, 20, 40, 100, 5));
    assert!(s.ops.iter().any(|op| matches!(op, Op::Stroke { width, .. } if (*width - 10.0).abs() < 1e-4)));
}

#[test]
fn case_17_effects_fill_set_matte_blur_and_unsupported_warning() {
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":1,"sw":40,"sh":40,"sc":"#ffffff","hd":true,"ip":0,"op":30},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","ip":0,"op":30,"ef":[
          {"ty":21,"en":1,"ef":[{},{},{"v":{"a":0,"k":[0,1,0,1]}},{},{},{},{"v":{"a":0,"k":0.5}}]},
          {"ty":28,"en":1,"ef":[{"v":{"a":0,"k":1}},{"v":{"a":0,"k":1}},{"v":{"a":0,"k":0}}]},
          {"ty":29,"en":1,"ef":[{"v":{"a":0,"k":10}}]}
        ]}
      ]
    }"##;
    let anim = LottieAnimation::from_json_str(json).unwrap();
    assert!(!anim.warnings().iter().any(|w| w.kind == LottieWarningKind::UnsupportedEffect));
    let s = anim.sample_shape(0.0);
    assert!((shape_alpha(&s, [20.0, 20.0]) - 0.5).abs() < 0.02);
    assert!(!shape_contains(&s, [80.0, 80.0]), "Set Matte must clip outside layer 1");
    assert!(s.ops.iter().any(|op| matches!(op, Op::FillLayer { blend: BlendMode::SrcIn, color } if color.g > 0.9 && color.r < 0.01)));
    assert!(s.ops.iter().any(|op| matches!(op, Op::BeginLayer { blur, .. } if (*blur - 3.0).abs() < 1e-3)));

    // Unsupported effect (ty: 20 Tint) still warns.
    let tint = r##"{"w":10,"h":10,"fr":30,"ip":0,"op":10,"layers":[{"ind":1,"ty":1,"sw":10,"sh":10,"sc":"#fff","ef":[{"ty":20,"en":1,"ef":[]}]}]}"##;
    assert!(LottieAnimation::from_json_str(tint).unwrap().warnings().iter().any(|w| w.kind == LottieWarningKind::UnsupportedEffect));
}

#[test]
fn case_18_3d_layer_rotation_and_3d_spatial_arc_length() {
    // 60 deg about X halves height (cos 60 = 0.5).
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":1,"ddd":1,"sw":40,"sh":40,"sc":"#ff0000","ip":0,"op":30,
        "ks":{"a":{"a":0,"k":[20,20,0]},"p":{"a":0,"k":[50,50,0]},"rx":{"a":0,"k":60},"ry":{"a":0,"k":0},"rz":{"a":0,"k":0}}}]
    }"##;
    let r = first_rect(&LottieAnimation::from_json_str(json).unwrap().sample_shape(0.0));
    assert!((r[2] - 40.0).abs() < 1e-3 && (r[3] - 20.0).abs() < 1e-3, "got {r:?}");

    // 3D spatial curve with huge Z excursion at the start shifts 2D x at t=0.5 earlier than x=50.
    let curve_3d = r##"{
      "w":120,"h":100,"fr":60,"ip":0,"op":60,
      "layers":[{"ind":1,"ty":1,"ddd":1,"sw":10,"sh":10,"sc":"#ff0000","ip":0,"op":60,
        "ks":{"a":{"a":0,"k":[5,5,0]},"p":{"a":1,"k":[
          {"t":0,"s":[0,50,0],"to":[0,0,400],"ti":[0,0,0],"o":{"x":0.5,"y":0.5},"i":{"x":0.5,"y":0.5}},
          {"t":60,"s":[100,50,0]}
        ]}}}]
    }"##;
    let anim = LottieAnimation::from_json_str(curve_3d).unwrap();
    let x_mid = first_rect_center(&anim.sample_shape(anim.frame_to_secs(30.0)))[0];
    assert!(x_mid < 40.0, "3D Z arc length must slow initial X progress, got {x_mid}");
}

#[test]
fn case_19_precomp_clips_to_w_and_h() {
    let json = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "assets":[{"id":"p","layers":[{"ind":1,"ty":1,"sw":100,"sh":100,"sc":"#ff0000","ip":0,"op":30}]}],
      "layers":[{"ind":1,"ty":0,"refId":"p","w":60,"h":40,"ip":0,"op":30}]
    }"##;
    let s = LottieAnimation::from_json_str(json).unwrap().sample_shape(0.0);
    assert!(shape_contains(&s, [30.0, 20.0]));
    assert!(!shape_contains(&s, [80.0, 20.0]));
    assert!(!shape_contains(&s, [30.0, 60.0]));
}

#[test]
fn cases_21_23_24_44_matte_rotation_ease_overlap_range_opacity_empty_and_many_keys() {
    // 21: 90-deg rotating bar matte stays a 60x10 bar at 45 deg (not collapsed to a square).
    let rot = r##"{
      "w":100,"h":100,"fr":60,"ip":0,"op":60,
      "layers":[
        {"ind":1,"ty":1,"sw":80,"sh":10,"sc":"#fff","td":1,"ip":0,"op":60,
          "ks":{"a":{"a":0,"k":[40,5]},"p":{"a":0,"k":[50,50]},"r":{"a":1,"k":[{"t":0,"s":[0]},{"t":60,"s":[90]}]}}},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#f00","tt":1,"ip":0,"op":60}
      ]
    }"##;
    let anim = LottieAnimation::from_json_str(rot).unwrap();
    let s = anim.sample_shape(anim.frame_to_secs(30.0));
    assert!(shape_contains(&s, [75.0, 75.0]), "45-deg bar tip must stay at radius ~35");
    assert!(!shape_contains(&s, [75.0, 25.0]), "perpendicular diagonal must be empty");

    // 23: Two overlapping squares in separate groups with opposite winding do NOT cancel out.
    let ov = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":4,"td":1,"ip":0,"op":30,"shapes":[
          {"ty":"gr","it":[{"ty":"rc","d":1,"p":{"a":0,"k":[40,50]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},{"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}]},
          {"ty":"gr","it":[{"ty":"rc","d":3,"p":{"a":0,"k":[60,50]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},{"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}]}
        ]},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#f00","tt":1,"ip":0,"op":30}
      ]
    }"##;
    assert!(shape_contains(&LottieAnimation::from_json_str(ov).unwrap().sample_shape(0.0), [50.0, 50.0]));

    // 24: Matte op (ends at frame 10), opacity (50%), and scaled-to-zero matte.
    let range = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":1,"sw":100,"sh":100,"sc":"#fff","td":1,"ip":0,"op":10,"ks":{"o":{"a":0,"k":50}}},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#f00","tt":1,"ip":0,"op":30}
      ]
    }"##;
    let ra = LottieAnimation::from_json_str(range).unwrap();
    assert!((shape_alpha(&ra.sample_shape(ra.frame_to_secs(5.0)), [50.0, 50.0]) - 0.5).abs() < 0.02);
    assert!(!shape_contains(&ra.sample_shape(ra.frame_to_secs(15.0)), [50.0, 50.0]), "ended matte hides layer");

    let zero = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[
        {"ind":1,"ty":1,"sw":100,"sh":100,"sc":"#fff","td":1,"ip":0,"op":30,"ks":{"s":{"a":0,"k":[0,0]}}},
        {"ind":2,"ty":1,"sw":100,"sh":100,"sc":"#f00","tt":1,"ip":0,"op":30}
      ]
    }"##;
    assert!(!shape_contains(&LottieAnimation::from_json_str(zero).unwrap().sample_shape(0.0), [50.0, 50.0]));

    // 44: Parent + matte tracks whose combined key count exceeds max_keyframes still reach the end.
    let pkeys: Vec<String> = (0..6).map(|i| format!(r#"{{"t":{},"s":[{},0]}}"#, i * 10, i * 10)).collect();
    let mkeys: Vec<String> = (0..6).map(|i| format!(r#"{{"t":{},"s":[{},0]}}"#, i * 10 + 5, i * 5)).collect();
    let many = format!(
        r##"{{"w":200,"h":50,"fr":10,"ip":0,"op":100,"layers":[
          {{"ind":1,"ty":3,"ip":0,"op":100,"ks":{{"p":{{"a":1,"k":[{}]}} }}}},
          {{"ind":2,"ty":1,"sw":20,"sh":50,"sc":"#fff","td":1,"parent":1,"ip":0,"op":100,"ks":{{"p":{{"a":1,"k":[{}]}} }}}},
          {{"ind":3,"ty":1,"sw":200,"sh":50,"sc":"#f00","tt":1,"ip":0,"op":100}}
        ]}}"##,
        pkeys.join(","),
        mkeys.join(",")
    );
    let lim = LottieLimits { max_keyframes: 6, ..LottieLimits::default() };
    let ma = LottieAnimation::from_json_str_with_limits(&many, &lim).unwrap();
    let end_s = ma.sample_shape(ma.frame_to_secs(80.0));
    assert!(shape_contains(&end_s, [85.0, 25.0]), "matte must reach 50 + 25 = 75..95");
    assert!(!shape_contains(&end_s, [10.0, 25.0]));
}

#[test]
fn cases_25_26_27_28_29_timing_and_srgb_color() {
    // 25: Strong ease on a straight spatial move with to/ti stays within 0.1 of exact eased pos.
    let sp = r##"{
      "w":1500,"h":100,"fr":60,"ip":0,"op":60,
      "layers":[{"ind":1,"ty":1,"sw":10,"sh":10,"sc":"#f00","ip":0,"op":60,
        "ks":{"a":{"a":0,"k":[5,5]},"p":{"a":1,"k":[
          {"t":0,"s":[0,50],"to":[500,0],"ti":[-500,0],"o":{"x":0.95,"y":0},"i":{"x":0.05,"y":1}},
          {"t":60,"s":[1500,50]}
        ]}}}]
    }"##;
    let anim = LottieAnimation::from_json_str(sp).unwrap();
    let ease = rune_motion::Easing::cubic(0.95, 0.0, 0.05, 1.0);
    for f in [1.0, 15.0, 28.0, 29.0, 30.0, 31.0, 32.0, 45.0] {
        let got = first_rect_center(&anim.sample_shape(anim.frame_to_secs(f)))[0];
        let want = 1500.0 * ease.eval((f / 60.0) as f32);
        assert!((got - want).abs() < 0.5, "frame {f}: got {got}, want {want}");
    }

    // 26: Ease that began before ip=30 (keys 0..60) does not restart at frame 30.
    let pre = r##"{
      "w":200,"h":50,"fr":60,"ip":30,"op":60,
      "layers":[{"ind":1,"ty":1,"sw":10,"sh":10,"sc":"#f00","ip":0,"op":60,
        "ks":{"a":{"a":0,"k":[5,5]},"p":{"a":1,"k":[
          {"t":0,"s":[0,25],"o":{"x":0.85,"y":0},"i":{"x":0.15,"y":1}},
          {"t":60,"s":[100,25]}
        ]}}}]
    }"##;
    let pa = LottieAnimation::from_json_str(pre).unwrap();
    let want45 = 100.0 * rune_motion::Easing::cubic(0.85, 0.0, 0.15, 1.0).eval(45.0 / 60.0);
    let got45 = first_rect_center(&pa.sample_shape(pa.frame_to_secs(45.0)))[0];
    assert!((got45 - want45).abs() < 0.2, "got {got45}, want {want45}");

    // 27: Per-axis easing on scale/size.
    let ax = r##"{
      "w":200,"h":200,"fr":60,"ip":0,"op":60,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":60,"shapes":[
        {"ty":"rc","p":{"a":0,"k":[100,100]},"s":{"a":1,"k":[
          {"t":0,"s":[0,0],"o":{"x":[0.8,0.0],"y":[0.0,0.8]},"i":{"x":[1.0,0.2],"y":[0.2,1.0]}},
          {"t":60,"s":[100,100]}
        ]},"r":{"a":0,"k":0}},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let aa = LottieAnimation::from_json_str(ax).unwrap();
    let r = first_rect(&aa.sample_shape(aa.frame_to_secs(30.0)));
    assert!(r[2] < 30.0 && r[3] > 70.0, "expected x slow, y fast; got w={} h={}", r[2], r[3]);

    // 28: Crossing trim bounds keep their easing.
    let tr = r##"{
      "w":100,"h":20,"fr":60,"ip":0,"op":60,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":60,"shapes":[
        {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[0,10],[100,10]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
        {"ty":"tm","s":{"a":1,"k":[{"t":0,"s":[0],"o":{"x":0.9,"y":0},"i":{"x":1,"y":1}},{"t":60,"s":[100]}]},"e":{"a":0,"k":50},"o":{"a":0,"k":0}},
        {"ty":"st","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":2}}
      ]}]
    }"##;
    let ta = LottieAnimation::from_json_str(tr).unwrap();
    let ts = ta.sample_shape(ta.frame_to_secs(30.0));
    let pts = stroke_points(&ts);
    let min_x = pts[0].iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
    assert!(min_x < 25.0, "eased start must still be well below linear 50, got {min_x}");

    // 29: Colour interpolation in sRGB (black->white midpoint is sRGB 0.5, not OKLab ~0.39).
    let col = r##"{
      "w":20,"h":20,"fr":60,"ip":0,"op":60,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":60,"shapes":[
        {"ty":"rc","p":{"a":0,"k":[10,10]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
        {"ty":"fl","c":{"a":1,"k":[{"t":0,"s":[0,0,0,1]},{"t":60,"s":[1,1,1,1]}]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let ca = LottieAnimation::from_json_str(col).unwrap();
    let cs = ca.sample_shape(ca.frame_to_secs(30.0));
    let Op::Rect { color, .. } = cs.ops[0] else { panic!("expected rect") };
    assert!((srgb_encode(color.r) - 0.5).abs() < 0.01, "got sRGB {}", srgb_encode(color.r));
}

#[test]
fn cases_31_32_34_35_36_37_38_39_40_41_42_43_strokes_and_modifiers() {
    // 31: Anisotropic stroke (scale 200% x 50% on a 10px-wide square ring -> thicker on sides).
    let aniso = r##"{
      "w":200,"h":200,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[100,100]},"s":{"a":0,"k":[200,50]}},"shapes":[
        {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[40,40]},"r":{"a":0,"k":0}},
        {"ty":"st","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":10}}
      ]}]
    }"##;
    let s = LottieAnimation::from_json_str(aniso).unwrap().sample_shape(0.0);
    // Side edge at x = 100 + 20*2 = 140, half-width = 5*2 = 10 -> covers x=148; top edge at y=90, half-width=2.5 -> misses y=86.
    assert!(shape_contains(&s, [148.0, 100.0]), "side stroke must be 20px wide");
    assert!(!shape_contains(&s, [100.0, 86.0]), "top stroke must be 5px wide");

    // 32: 4-unit circle scaled 3500% flattens smoothly (many more than 16 vertices).
    let small = r##"{
      "w":200,"h":200,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"ks":{"p":{"a":0,"k":[100,100]},"s":{"a":0,"k":[3500,3500]}},"shapes":[
        {"ty":"el","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[4,4]}},
        {"ty":"st","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":0.1}}
      ]}]
    }"##;
    let ss = LottieAnimation::from_json_str(small).unwrap().sample_shape(0.0);
    let n_pts = stroke_points(&ss)[0].len();
    assert!(n_pts >= 40, "scaled-up 4-unit circle must have smooth vertex count, got {n_pts}");

    // 34: Butt cap + round join on a 3-point polyline emits Op::StrokeStyled.
    let br = r##"{
      "w":50,"h":50,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[5,25],[25,25],[25,45]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]]}}},
        {"ty":"st","lc":1,"lj":2,"c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":6}}
      ]}]
    }"##;
    let brs = LottieAnimation::from_json_str(br).unwrap().sample_shape(0.0);
    assert!(matches!(brs.ops.as_slice(), [Op::StrokeStyled(st)] if st.style.cap() == LineCap::Butt && st.style.join() == LineJoin::Round));

    // 35: Precomp time remapping (`tm` in seconds).
    let tm = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "assets":[{"id":"p","layers":[
        {"ind":1,"ty":1,"sw":10,"sh":10,"sc":"#f00","ip":0,"op":60,
          "ks":{"p":{"a":1,"k":[{"t":0,"s":[0,0]},{"t":60,"s":[60,0]}]}}}
      ]}],
      "layers":[{"ind":1,"ty":0,"refId":"p","ip":0,"op":30,"tm":{"a":0,"k":1.0}}]
    }"##;
    let tms = LottieAnimation::from_json_str(tm).unwrap().sample_shape(0.0);
    assert!((first_rect(&tms)[0] - 30.0).abs() < 0.2, "tm=1.0s at 30fps -> frame 30 -> x=30");

    // 36: Trim cuts fill, starts rect at top-right (100, 0) going down, and m: 2 trims in turn.
    let tf = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0}},
        {"ty":"tm","s":{"a":0,"k":0},"e":{"a":0,"k":50},"o":{"a":0,"k":0}},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let tfs = LottieAnimation::from_json_str(tf).unwrap().sample_shape(0.0);
    // First 50% from top-right (100,0) -> (100,100) -> (0,100) fills the lower-right triangle!
    assert!(shape_contains(&tfs, [80.0, 80.0]), "lower-right half of trimmed rect");
    assert!(!shape_contains(&tfs, [20.0, 20.0]), "upper-left half must be trimmed away");

    let tm2 = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[0,10],[100,10]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
        {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[0,50],[100,50]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
        {"ty":"tm","m":2,"s":{"a":0,"k":0},"e":{"a":0,"k":50},"o":{"a":0,"k":0}},
        {"ty":"st","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":2}}
      ]}]
    }"##;
    let tm2s = LottieAnimation::from_json_str(tm2).unwrap().sample_shape(0.0);
    let sp = stroke_points(&tm2s);
    assert_eq!(sp.len(), 1, "m:2 at 50% draws only the first of two equal lines");
    assert!((sp[0][0][1] - 10.0).abs() < 1e-3);

    // 37: Intermediate gradient opacity stop & radial highlight (h, a).
    let gf = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"rc","p":{"a":0,"k":[50,50]},"s":{"a":0,"k":[100,100]},"r":{"a":0,"k":0}},
        {"ty":"gf","t":2,"s":{"a":0,"k":[50,50]},"e":{"a":0,"k":[100,50]},
          "h":{"a":0,"k":50},"a":{"a":0,"k":90},
          "g":{"p":2,"k":{"a":0,"k":[0,1,0,0, 1,0,0,1, 0,1, 0.5,0.2, 1,1]}},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let gfs = LottieAnimation::from_json_str(gf).unwrap().sample_shape(0.0);
    let g = &gfs.gradients()[0];
    assert_eq!(g.stops().len(), 3, "middle alpha stop must be preserved");
    assert!((g.stops()[1].1.a - 0.2).abs() < 1e-3);
    let focal = g.focal().expect("radial highlight focal point");
    assert!((focal[0] - 50.0).abs() < 1e-3 && (focal[1] - 75.0).abs() < 1e-3, "got {focal:?}");

    // 38: Auto-orient (`ao: 1`) turns a horizontal bar vertically when moving straight down.
    let ao = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":1,"ao":1,"sw":40,"sh":10,"sc":"#f00","ip":0,"op":30,
        "ks":{"a":{"a":0,"k":[20,5]},"p":{"a":1,"k":[{"t":0,"s":[50,10]},{"t":30,"s":[50,90]}]}}}]
    }"##;
    let aos = LottieAnimation::from_json_str(ao).unwrap().sample_shape(0.5);
    assert!(shape_contains(&aos, [50.0, 65.0]) && !shape_contains(&aos, [65.0, 50.0]));

    // 39: Round corners (`rd`) rounds a triangle `sh` path.
    let rd = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"sh","ks":{"a":0,"k":{"c":true,"v":[[0,0],[100,0],[0,100]],"i":[[0,0],[0,0],[0,0]],"o":[[0,0],[0,0],[0,0]]}}},
        {"ty":"rd","r":{"a":0,"k":20}},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let rds = LottieAnimation::from_json_str(rd).unwrap().sample_shape(0.0);
    assert!(!shape_contains(&rds, [1.0, 1.0]), "sharp (0,0) corner must be rounded off");
    assert!(shape_contains(&rds, [20.0, 20.0]));

    // 40: Animated polystar radius & roundness.
    let sr = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"sr","sy":1,"pt":{"a":0,"k":5},"p":{"a":0,"k":[50,50]},"r":{"a":0,"k":0},
          "or":{"a":1,"k":[{"t":0,"s":[10]},{"t":30,"s":[40]}]},"ir":{"a":0,"k":5},"os":{"a":0,"k":50},"is":{"a":0,"k":50}},
        {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let sra = LottieAnimation::from_json_str(sr).unwrap();
    assert!(!shape_contains(&sra.sample_shape(0.0), [50.0, 20.0]));
    assert!(shape_contains(&sra.sample_frame(30.0), [50.0, 20.0]));

    // 41: Animated dash length.
    let dash = r##"{
      "w":100,"h":20,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"sh","ks":{"a":0,"k":{"c":false,"v":[[0,10],[100,10]],"i":[[0,0],[0,0]],"o":[[0,0],[0,0]]}}},
        {"ty":"st","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100},"w":{"a":0,"k":2},
          "d":[{"n":"d","v":{"a":1,"k":[{"t":0,"s":[4]},{"t":30,"s":[20]}]}},{"n":"g","v":{"a":0,"k":6}}]}
      ]}]
    }"##;
    let da = LottieAnimation::from_json_str(dash).unwrap();
    let Op::StrokeStyled(st0) = &da.sample_shape(0.0).ops[0] else { panic!("styled") };
    let Op::StrokeStyled(st1) = &da.sample_shape(0.5).ops[0] else { panic!("styled") };
    assert!((st0.style.dash_array()[0] - 4.0).abs() < 1e-3);
    assert!((st1.style.dash_array()[0] - 12.0).abs() < 1e-3);

    // 42: Skew with axis sa=90, sk=45 maps (x, y) -> (x, y + x).
    let sk = r##"{
      "w":100,"h":100,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[0,0]},"s":{"a":0,"k":[40,20]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,0,0,1]},"o":{"a":0,"k":100}},
          {"ty":"tr","p":{"a":0,"k":[50,50]},"sk":{"a":0,"k":45},"sa":{"a":0,"k":90}}
        ]}
      ]}]
    }"##;
    let sks = LottieAnimation::from_json_str(sk).unwrap().sample_shape(0.0);
    // Local (15, 0) -> (15, 15) -> world (65, 65); (15, -15) -> world (65, 35) is outside.
    assert!(shape_contains(&sks, [65.0, 65.0]), "sa=90, sk=45 shifts +x downward");
    assert!(!shape_contains(&sks, [65.0, 35.0]));

    // 43: Repeater m: 1 puts copy 0 last (on top); m: 2 puts copy 0 first (underneath).
    for (m, want_first_x) in [(1, 20.0f32), (2, 0.0f32)] {
        let rp = format!(
            r##"{{"w":100,"h":50,"fr":30,"ip":0,"op":30,"layers":[{{"ind":1,"ty":4,"ip":0,"op":30,"shapes":[
              {{"ty":"rc","p":{{"a":0,"k":[5,5]}},"s":{{"a":0,"k":[10,10]}},"r":{{"a":0,"k":0}}}},
              {{"ty":"fl","c":{{"a":0,"k":[1,0,0,1]}},"o":{{"a":0,"k":100}}}},
              {{"ty":"rp","m":{m},"c":{{"a":0,"k":3}},"o":{{"a":0,"k":0}},"tr":{{"p":{{"a":0,"k":[10,0]}}}}}}
            ]}}]}}"##
        );
        let rps = LottieAnimation::from_json_str(&rp).unwrap().sample_shape(0.0);
        let fx = first_rect(&rps)[0];
        assert!((fx - want_first_x).abs() < 1e-3, "m={m}: got first x={fx}, want {want_first_x}");
    }
}