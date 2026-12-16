use crate::{
    Atlas, Difference, PixelAttribution, PixelBlame, PixelContribution, Primitive, Scene,
    UnsupportedHit, UnsupportedReason,
};

#[test]
fn scene_round_trip_and_optional_fields() {
    let raw = include_str!("../regressions/glyph-texel-boundary.json");
    let scene: Scene = serde_json::from_str(raw).expect("parse regression fixture");
    let encoded = serde_json::to_string(&scene).expect("encode regression fixture");
    let decoded: Scene = serde_json::from_str(&encoded).expect("re-parse encoded fixture");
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
    let s = serde_json::to_string(&minimal).unwrap();
    assert!(!s.contains("fade_origin"));
    assert!(s.contains("\"turn\""));
    assert!(!s.contains("clip_radii"));
    assert!(s.contains("0.1,0.2,0.3,1.0"));
    let back: Primitive = serde_json::from_str(&s).unwrap();
    assert_eq!(back.turn, Some([0.5, 1.0, 2.0]));
    assert_eq!(back.fade_origin, None);

    // Explicit null on optional fields and unknown fields are accepted.
    let with_null = s.replacen('}', r#","fade_origin":null,"extra":123}"#, 1);
    let back2: Primitive = serde_json::from_str(&with_null).unwrap();
    assert_eq!(back2.fade_origin, None);

    // Empty atlas round-trip.
    let atlas = Atlas {
        width: 0,
        height: 0,
        data: Vec::new(),
    };
    assert_eq!(
        serde_json::to_string(&atlas).unwrap(),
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
        assert_eq!(serde_json::to_string(&variant).unwrap(), wire);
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
    let val: serde_json::Value = serde_json::to_value(&report).unwrap();
    assert_eq!(val["unsupported"][0]["reason"], "image");
    assert_eq!(val["last_contributor"]["opaque"], true);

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
    let diff_val: serde_json::Value = serde_json::to_value(&diff).unwrap();
    assert_eq!(diff_val["first"]["node"], serde_json::Value::Null);
    assert_eq!(diff_val["first"]["source"], "bg");
}

#[test]
fn positional_seq_decoding_for_atlas_primitive_and_scene() {
    let atlas: Atlas = serde_json::from_str("[1,1,[255]]").unwrap();
    assert_eq!((atlas.width, atlas.height, atlas.data), (1, 1, vec![255]));
    assert!(serde_json::from_str::<Atlas>("[1,1]").is_err());

    let prim_json = r#"[7,"box",[1,2,3,4],[0,0,0,0],[0.5,0.5,0.5,1],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0],[0,0,0,0]]"#;
    let prim: Primitive = serde_json::from_str(prim_json).unwrap();
    assert_eq!(prim.node, 7);
    assert_eq!(prim.fade_origin, None);
    assert_eq!(prim.turn, None);
    assert_eq!(prim.clip_radii, None);

    let scene: Scene = serde_json::from_str(&format!("[8,8,[0,0,0,1],[{prim_json}],[1,1,[255]]]")).unwrap();
    assert_eq!((scene.width, scene.height, scene.primitives.len()), (8, 8, 1));
}