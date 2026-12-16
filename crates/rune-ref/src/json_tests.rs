use rune_json::{Value, parse_owned};

use crate::json::{from_str, to_string};
use crate::{
    Atlas, Difference, PixelAttribution, PixelBlame, PixelContribution, Primitive, Scene,
    UnsupportedHit, UnsupportedReason,
};

#[test]
fn scene_round_trip_and_optional_fields() {
    let raw = include_str!("../regressions/glyph-texel-boundary.json");
    let scene: Scene = from_str(raw).expect("parse regression fixture");
    let encoded = to_string(&scene).expect("encode regression fixture");
    let decoded: Scene = from_str(&encoded).expect("re-parse encoded fixture");
    assert_eq!(scene.width, decoded.width);
    assert_eq!(scene.height, decoded.height);
    assert_eq!(scene.clear, decoded.clear);
    assert_eq!(scene.primitives.len(), decoded.primitives.len());
    assert_eq!(scene.atlas.width, decoded.atlas.width);
    assert_eq!(scene.atlas.data, decoded.atlas.data);

    let minimal = Primitive {
        node: 7,
        source: "box".into(),
        rect: [1.0, 2.0, 3.0, 4.0],
        radii: [0.0; 4],
        fill: [0.1, 0.2, 0.3, 1.0],
        border: [0.0; 4],
        params: [0.0; 4],
        uv: [0.0; 4],
        clip: [0.0; 4],
        fade: [0.0; 4],
        fade_origin: None,
        turn: Some([0.5, 1.0, 2.0]),
        clip_radii: None,
    };
    let s = to_string(&minimal).unwrap();
    assert!(!s.contains("fade_origin"));
    assert!(s.contains("\"turn\""));
    assert!(!s.contains("clip_radii"));
    assert!(s.contains("0.1,0.2,0.3,1.0"));
    let back: Primitive = from_str(&s).unwrap();
    assert_eq!(back.turn, Some([0.5, 1.0, 2.0]));
    assert_eq!(back.fade_origin, None);

    // Explicit null on optional fields and unknown fields are accepted.
    let with_null = s.replacen('}', r#","fade_origin":null,"extra":123}"#, 1);
    let back2: Primitive = from_str(&with_null).unwrap();
    assert_eq!(back2.fade_origin, None);

    // Empty atlas round-trip.
    let atlas = Atlas {
        width: 0,
        height: 0,
        data: Vec::new(),
    };
    assert_eq!(
        to_string(&atlas).unwrap(),
        r#"{"width":0,"height":0,"data":[]}"#
    );
}

#[test]
fn unsupported_reason_and_reports_serialize_snake_case() {
    let expected = [
        (UnsupportedReason::Image, "\"image\""),
        (UnsupportedReason::BackdropBlur, "\"backdrop_blur\""),
        (UnsupportedReason::LayerBlur, "\"layer_blur\""),
        (UnsupportedReason::CustomShader, "\"custom_shader\""),
        (UnsupportedReason::IsolatedLayer, "\"isolated_layer\""),
        (UnsupportedReason::TransformedLayer, "\"transformed_layer\""),
        (UnsupportedReason::ConicGradient, "\"conic_gradient\""),
        (UnsupportedReason::InvalidAtlas, "\"invalid_atlas\""),
        (UnsupportedReason::LayerDepthExceeded, "\"layer_depth_exceeded\""),
        (UnsupportedReason::UnbalancedLayer, "\"unbalanced_layer\""),
        (UnsupportedReason::NonFinitePrimitive, "\"non_finite_primitive\""),
        (UnsupportedReason::UnknownKind, "\"unknown_kind\""),
    ];
    for (variant, wire) in expected {
        assert_eq!(to_string(&variant).unwrap(), wire);
    }

    let report = PixelAttribution {
        x: 3,
        y: 4,
        in_bounds: true,
        complete: false,
        resolved_rgba: [10, 20, 30, 255],
        last_contributor: Some(PixelContribution {
            index: 0,
            node: 1,
            source: "r".into(),
            kind: 0,
            premul_rgba: [1.0, 0.0, 0.0, 1.0],
            alpha: 1.0,
            opaque: true,
        }),
        translucent_top: false,
        total_contributors: 1,
        contributors: Vec::new(),
        contributors_truncated: false,
        dropped_contributors: 0,
        unsupported: vec![UnsupportedHit {
            index: 1,
            node: 2,
            source: "img".into(),
            kind: 7,
            reason: UnsupportedReason::Image,
        }],
        total_unsupported: 1,
        unsupported_truncated: false,
    };
    let val = parse_owned(&to_string(&report).unwrap()).unwrap();
    assert_eq!(
        val.get("unsupported")
            .and_then(|v| v.index(0))
            .and_then(|v| v.get("reason"))
            .and_then(Value::as_str),
        Some("image")
    );
    assert_eq!(
        val.get("last_contributor")
            .and_then(|v| v.get("opaque"))
            .and_then(Value::as_bool),
        Some(true)
    );

    let diff = Difference {
        max_channel: 5,
        outlier_pixels: 1,
        first: Some(PixelBlame {
            x: 1,
            y: 2,
            expected: [0, 0, 0, 255],
            actual: [5, 0, 0, 255],
            node: None,
            source: Some("bg".into()),
        }),
    };
    let diff_val = parse_owned(&to_string(&diff).unwrap()).unwrap();
    assert_eq!(
        diff_val.get("first").and_then(|v| v.get("node")),
        Some(&Value::Null)
    );
    assert_eq!(
        diff_val
            .get("first")
            .and_then(|v| v.get("source"))
            .and_then(Value::as_str),
        Some("bg")
    );
}

#[test]
fn positional_seq_decoding_for_atlas_primitive_and_scene() {
    let atlas: Atlas = from_str("[1,1,[255]]").unwrap();
    assert_eq!((atlas.width, atlas.height, atlas.data), (1, 1, vec![255]));
    assert!(from_str::<Atlas>("[1,1]").is_err());
    assert!(from_str::<Atlas>("[1,1,[255],0]").is_err());

    let prim_json = r#"[7,"box",[1,2,3,4],[0,0,0,0],[0.5,0.5,0.5,1],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0]]"#;
    let prim: Primitive = from_str(prim_json).unwrap();
    assert_eq!(prim.node, 7);
    assert_eq!(prim.fade_origin, None);
    assert_eq!(prim.turn, None);
    assert_eq!(prim.clip_radii, None);

    let scene: Scene = from_str(&format!("[8,8,[0,0,0,1],[{prim_json}],[1,1,[255]]]")).unwrap();
    assert_eq!((scene.width, scene.height, scene.primitives.len()), (8, 8, 1));
}

#[test]
fn rejects_duplicate_keys_and_non_finite_f32() {
    assert!(from_str::<Atlas>(r#"{"width":1,"width":2,"height":1,"data":[]}"#).is_err());
    assert!(from_str::<Atlas>(r#"{"width":1,"\u0077idth":2,"height":1,"data":[]}"#).is_err());
    assert!(from_str::<Atlas>(r#"{"width":1,"height":1,"data":[],"x":1,"x":2}"#).is_err());

    let overflow = r#"[1,"o",[1e308,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0]]"#;
    assert!(from_str::<Primitive>(overflow).is_err());

    let non_finite = Primitive {
        node: 0,
        source: "nan".into(),
        rect: [f32::NAN, 0.0, 0.0, 0.0],
        radii: [0.0; 4],
        fill: [0.0; 4],
        border: [0.0; 4],
        params: [0.0; 4],
        uv: [0.0; 4],
        clip: [0.0; 4],
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    };
    assert!(to_string(&non_finite).is_err());

    // Extreme finite f32 values round-trip cleanly through shortest formatting.
    let extremes = Primitive {
        rect: [-0.0, f32::from_bits(1), f32::MIN_POSITIVE, f32::MAX],
        fill: [f32::MIN, 0.1, 0.2, 0.3],
        ..non_finite
    };
    let encoded = to_string(&extremes).unwrap();
    let decoded: Primitive = from_str(&encoded).unwrap();
    for (a, b) in extremes.rect.into_iter().zip(decoded.rect) {
        assert_eq!(a.to_bits(), b.to_bits(), "rect mismatch: {a} vs {b}");
    }
    for (a, b) in extremes.fill.into_iter().zip(decoded.fill) {
        assert_eq!(a.to_bits(), b.to_bits(), "fill mismatch: {a} vs {b}");
    }
}
#[test]
fn f32_fixed_notation_matches_serde_json_boundaries() {
    let prim = Primitive {
        node: 1,
        source: "exp".into(),
        rect: [1e-6, 1e-5, 1e-4, 1e12],
        radii: [1e-7, 1e13, -1e-5, -1e13],
        fill: [1.5e-5, 1.5e13, 0.0, -0.0],
        border: [0.0; 4],
        params: [0.0; 4],
        uv: [0.0; 4],
        clip: [0.0; 4],
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    };
    let encoded = to_string(&prim).unwrap();
    assert!(
        encoded.contains(r#""rect":[0.000001,0.00001,0.0001,1000000000000.0]"#),
        "unexpected rect: {encoded}"
    );
    assert!(
        encoded.contains(r#""radii":[1e-7,1e+13,-0.00001,-1e+13]"#),
        "unexpected radii: {encoded}"
    );
    assert!(
        encoded.contains(r#""fill":[0.000015,1.5e+13,0.0,-0.0]"#),
        "unexpected fill: {encoded}"
    );
    let decoded: Primitive = from_str(&encoded).unwrap();
    for (field, expected, actual) in [
        ("rect", prim.rect, decoded.rect),
        ("radii", prim.radii, decoded.radii),
        ("fill", prim.fill, decoded.fill),
    ] {
        for (a, b) in expected.into_iter().zip(actual) {
            assert_eq!(a.to_bits(), b.to_bits(), "{field} mismatch: {a} vs {b}");
        }
    }
}

#[test]
fn streaming_sink_matches_string_and_vec_pretty() {
    let atlas = Atlas {
        width: 2,
        height: 1,
        data: vec![0, 255],
    };
    let mut compact = String::new();
    crate::json::to_sink(&mut compact, &atlas).unwrap();
    assert_eq!(compact, to_string(&atlas).unwrap());

    let mut pretty = String::new();
    crate::json::to_sink_pretty(&mut pretty, &atlas).unwrap();
    assert_eq!(pretty, crate::json::to_string_pretty(&atlas).unwrap());
    assert_eq!(crate::json::to_vec_pretty(&atlas).unwrap(), pretty.as_bytes());
    assert_eq!(
        pretty,
        "{\n  \"width\": 2,\n  \"height\": 1,\n  \"data\": [\n    0,\n    255\n  ]\n}"
    );
}
