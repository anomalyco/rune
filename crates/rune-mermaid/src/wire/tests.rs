//! Unit tests for the `MD01` binary wire format: round-trip parity across real Mermaid scenes,
//! analytic fills, hover spots, streaming `SteadyMemory`, every `MermaidError` variant, SVG
//! responses, and fail-closed rejection of malformed/truncated/oversized/NaN/corrupt payloads.

use crate::compat::shape::{DiagramPathSpec, PathBudget, PathCommand};
use crate::compat::tok::{Family, OpticalSize};
use crate::compat::{Align, Color, LineCap, Shape, TextStyle};

use super::{
    KIND_SCENE_RES, KIND_STYLE_REQ, KIND_SVG_RES, MAX_WIRE_BYTES, WIRE_MAGIC, WireError,
    decode_scene_result, decode_style_request, decode_svg_result, encode_scene_result,
    encode_style_request, encode_svg_result,
};
use crate::{DiagramStyle, FlowchartGeometry};
use crate::canvas::model::{Code, Hover, Kind, Label, Op, Piece, Scene, Spot};
use crate::error::MermaidError;
use crate::steady_mem::{SteadyMemo, SteadyMemory};

fn sample_scene() -> Scene {
    let base = TextStyle::new(13.0, 400.0).lh(18.0);
    let piece_shape = Shape::new()
        .fill(
            vec![[0.0, 0.0], [40.0, 0.0], [40.0, 24.0], [0.0, 24.0]],
            Color::WHITE,
        )
        .stroke_with(
            vec![[0.0, 0.0], [40.0, 24.0]],
            false,
            1.5,
            LineCap::Butt,
            Color::BLACK,
        )
        .view_box(40.0, 24.0);
    let custom_budget = PathBudget::DEFAULT.with_max_curves_per_band(16);
    let analytic_shape = Shape::new().fill_diagram_path_at(
        DiagramPathSpec::new(vec![
            PathCommand::MoveTo([0.0, 0.0]),
            PathCommand::LineTo([20.0, 0.0]),
            PathCommand::QuadTo([25.0, 10.0], [20.0, 20.0]),
            PathCommand::CubicTo([15.0, 25.0], [5.0, 25.0], [0.0, 20.0]),
            PathCommand::Close,
        ]),
        [2.0, 3.0],
        Color {
            r: 0.2,
            g: 0.4,
            b: 0.8,
            a: 1.0,
        },
        custom_budget,
    );
    let hover_lit = Shape::new().stroke_with(
        vec![[0.0, 12.0], [80.0, 12.0]],
        false,
        2.0,
        LineCap::Square,
        Color {
            r: 0.9,
            g: 0.3,
            b: 0.1,
            a: 1.0,
        },
    );
    Scene {
        turned: false,
        title: Some("Flow Title".to_owned()),
        title_size: Some([84.5, 20.0]),
        size: [120.0, 64.0],
        full: [160.0, 85.0],
        scale: 0.75,
        pieces: vec![
            Piece {
                route: None,
                far: None,
                key: "n:A".to_owned(),
                kind: Some(Kind::Node),
                at: [4.0, 8.0],
                size: [40.0, 24.0],
                shape: piece_shape,
                analytic: false,
            },
            Piece {
                route: None,
                far: None,
                key: "n:B".to_owned(),
                kind: Some(Kind::Frame),
                at: [60.0, 8.0],
                size: [24.0, 24.0],
                shape: analytic_shape,
                analytic: true,
            },
        ],
        labels: vec![Label {
            text: "call init()".to_owned(),
            code: Code {
                ranges: vec![5..11],
                whole: false,
            },
            at: [10.0, 12.0],
            size: [60.0, 18.0],
            font: TextStyle {
                size: 12.0,
                weight: 600.0,
                line_height: 16.0,
                italic: true,
                ..base
            },
            color: Color::WHITE,
            wrap: true,
            align: Align::Center,
        }],
        label_keys: vec![("n:A.t0".to_owned(), Some(Kind::Node))],
        hovers: vec![Spot {
            key: "hover:n:A".to_owned(),
            rect: [4.0, 8.0, 40.0, 24.0],
            lit: hover_lit,
            labels: vec![0],
        }],
        lit: Color {
            r: 0.9,
            g: 0.3,
            b: 0.1,
            a: 1.0,
        },
        pill: Color {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.09,
        },
        ops: vec![
            Op::Fill(vec![[0.0, 0.0], [10.0, 0.0], [5.0, 10.0]], Color::WHITE),
            Op::Stroke {
                points: vec![[0.0, 0.0], [10.0, 10.0]],
                closed: true,
                width: 1.25,
                cap: LineCap::Round,
                color: Color::BLACK,
                dash: None,
            },
        ],
        ops_offset: [1.5, 2.5],
    }
}

fn sample_steady() -> SteadyMemory {
    SteadyMemory {
        layouts: vec![SteadyMemo {
            rank: vec![0, 1, 2],
            along: vec![Some(10.0), None, Some(42.5)],
            depth: vec![0.0, 64.0, 128.0],
            ids: vec!["A".to_owned(), "B".to_owned(), "C".to_owned()],
        }],
        turned: true,
        origin: Some([-4.0, -8.0]),
        size: [200.0, 150.0],
    }
}

#[test]
fn style_request_round_trips_all_fields_and_steady_memory() {
    let geom = FlowchartGeometry::default()
        .rect_min_size([120.0, 28.0])
        .rect_padding([12.0, 4.0])
        .rect_radius(6.0)
        .node_spacing(16.0)
        .rank_spacing(24.0);
    let mut style = DiagramStyle::neutral(true)
        .min_scale(0.5)
        .max_items(900)
        .analytic_fills(true)
        .path_budget(PathBudget::DEFAULT.with_max_total_curves(128))
        .flowchart_geometry(geom);
    style.font = TextStyle::new(14.0, 500.0)
        .lh(20.0)
        .family(Family::Named("Inter, 'IBM Plex Sans'"))
        .tracking(0.25)
        .optical_size(16.0)
        .italic();
    style.max_width = 720.0;
    let hover = Some((
        Hover::Neighbours,
        Color {
            r: 0.4,
            g: 0.7,
            b: 1.0,
            a: 0.9,
        },
    ));
    let steady = sample_steady();

    // Default FlowchartGeometry stays on exact MD01 wire bytes for legacy guest compatibility.
    let mut v1_buf = Vec::new();
    let v1_style = style.flowchart_geometry(FlowchartGeometry::default());
    encode_style_request(&v1_style, hover, Some(&steady), &mut v1_buf).expect("encode MD01");
    assert_eq!(&v1_buf[..4], b"MD01");
    assert_eq!(decode_style_request(&v1_buf).expect("decode MD01").style.flowchart, FlowchartGeometry::default());

    // Custom FlowchartGeometry uses versioned MD02 framing with 28 trailing bytes.
    let mut buf = Vec::new();
    encode_style_request(&style, hover, Some(&steady), &mut buf).expect("encode MD02");
    assert_eq!(&buf[..4], b"MD02");
    assert_eq!(buf.len(), v1_buf.len() + 28);
    assert_eq!(decode_style_request(&buf[..buf.len() - 4]), Err(WireError::Truncated));
    let mut bad_v2 = buf.clone();
    let tail = bad_v2.len() - 4;
    bad_v2[tail..].copy_from_slice(&(-1.0f32).to_le_bytes());
    assert_eq!(decode_style_request(&bad_v2), Err(WireError::NegativeDimension));
    bad_v2[tail..].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(decode_style_request(&bad_v2), Err(WireError::NonFiniteFloat));
    let decoded = decode_style_request(&buf).expect("decode MD02");

    assert_eq!(
        decoded.family_name.as_deref(),
        Some("Inter, 'IBM Plex Sans'")
    );
    assert_eq!(decoded.hover, hover);
    assert_eq!(decoded.prev_steady.as_ref(), Some(&steady));
    assert_eq!(decoded.style.max_width, 720.0);
    assert_eq!(decoded.style.min_scale, 0.5);
    assert_eq!(decoded.style.max_items, 900);
    assert!(decoded.style.analytic_fills);
    assert_eq!(decoded.style.path_budget.max_total_curves, 128);
    assert_eq!(decoded.style.flowchart, geom);
    assert_eq!(decoded.style.font.optical_size, OpticalSize::Fixed(16.0));
    assert_eq!(decoded.style.font.tracking, 0.25);
    assert!(decoded.style.font.italic);
}

#[test]
fn scene_round_trip_preserves_geometry_labels_hovers_analytic_and_steady() {
    let base_font = TextStyle::new(13.0, 400.0)
        .lh(18.0)
        .family(Family::Named("Inter"))
        .variations("'opsz' 13")
        .features("'tnum' 1")
        .optical_size(13.0);
    let mut scene = sample_scene();
    for l in &mut scene.labels {
        l.font = TextStyle {
            size: l.font.size,
            weight: l.font.weight,
            line_height: l.font.line_height,
            italic: l.font.italic,
            ..base_font
        };
    }
    let steady = sample_steady();

    // Full round-trip including raw ops.
    let mut buf = Vec::new();
    encode_scene_result(&Ok(scene.clone()), Some(&steady), true, &mut buf).expect("encode");
    let resp = decode_scene_result(&buf, base_font).expect("decode");
    assert_eq!(resp.steady.as_ref(), Some(&steady));
    assert_eq!(resp.result.expect("ok scene"), scene);

    // Compact web mode omitting raw ops.
    encode_scene_result(&Ok(scene.clone()), None, false, &mut buf).expect("encode compact");
    let compact = decode_scene_result(&buf, base_font).expect("decode compact");
    assert!(compact.steady.is_none());
    let decoded_scene = compact.result.expect("ok compact");
    assert!(decoded_scene.ops.is_empty());
    assert_eq!(decoded_scene.pieces, scene.pieces);
    assert_eq!(decoded_scene.labels, scene.labels);
    assert_eq!(decoded_scene.hovers, scene.hovers);
}

#[test]
fn every_mermaid_error_variant_round_trips_in_scene_and_svg_results() {
    let base_font = TextStyle::new(13.0, 400.0).lh(18.0);
    let errors = [
        MermaidError::Empty,
        MermaidError::UnsupportedDiagram {
            header: "kanban".into(),
        },
        MermaidError::ItemLimitExceeded {
            diagram: "flowchart".into(),
            limit: 400,
            kind: "items",
        },
        MermaidError::ItemLimitExceeded {
            diagram: "sequenceDiagram".into(),
            limit: 40,
            kind: "participants",
        },
        MermaidError::ItemLimitExceeded {
            diagram: "classDiagram".into(),
            limit: 32,
            kind: "members",
        },
        MermaidError::ItemLimitExceeded {
            diagram: "erDiagram".into(),
            limit: 32,
            kind: "attributes",
        },
        MermaidError::DepthLimitExceeded {
            diagram: "graph".into(),
            limit: 8,
        },
        MermaidError::LayoutLimitExceeded {
            diagram: "flowchart".into(),
        },
        MermaidError::NoItems {
            diagram: "flowchart".into(),
            line: None,
            statement: None,
        },
        MermaidError::NoItems {
            diagram: "flowchart".into(),
            line: Some(3),
            statement: Some("bad stmt".into()),
        },
        MermaidError::InternalError,
        MermaidError::ModuleUnavailable,
    ];
    let mut buf = Vec::new();
    for err in &errors {
        encode_scene_result(&Err(err.clone()), None, false, &mut buf).expect("encode scene err");
        let dec = decode_scene_result(&buf, base_font).expect("decode scene err");
        assert_eq!(dec.result.unwrap_err(), *err);

        encode_svg_result(&Err(err.clone()), &mut buf).expect("encode svg err");
        let svg_dec = decode_svg_result(&buf).expect("decode svg err");
        assert_eq!(svg_dec.unwrap_err(), *err);
    }

    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_owned();
    encode_svg_result(&Ok(svg.clone()), &mut buf).expect("encode svg ok");
    assert_eq!(
        decode_svg_result(&buf).expect("decode svg ok").unwrap(),
        svg
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn real_rendered_diagrams_round_trip_losslessly_through_md01() {
    let style = DiagramStyle::neutral(true).analytic_fills(true);
    let hover = Some((Hover::Neighbours, style.text));
    for src in [
        "---\ntitle: Release Flow\n---\nflowchart LR\n  A[Build `cargo`] --> B{Pass?}\n  B -->|yes| C[(Deploy)]\n  B -->|no| D[Fix]",
        "sequenceDiagram\n  participant A as Client\n  participant B as Server\n  A->>B: GET /data\n  B-->>A: 200 OK",
        "pie showData\n  title Budget\n  \"Eng\" : 60\n  \"Ops\" : 40",
    ] {
        let orig = crate::try_scene(src, &style, hover).expect("native scene");
        let mut buf = Vec::new();
        encode_scene_result(&Ok(orig.clone()), None, true, &mut buf).expect("encode real scene");
        let resp = decode_scene_result(&buf, style.font).expect("decode real scene");
        assert_eq!(resp.result.expect("decoded real scene"), orig);
    }
}

#[test]
fn decoder_rejects_malformed_truncated_oversized_nan_and_corrupt_payloads() {
    let base_font = TextStyle::new(13.0, 400.0).lh(18.0);

    // Wrong magic, wrong kind, empty/truncated header.
    assert_eq!(
        decode_scene_result(b"", base_font),
        Err(WireError::Truncated)
    );
    assert_eq!(
        decode_scene_result(b"MD0", base_font),
        Err(WireError::Truncated)
    );
    assert_eq!(
        decode_scene_result(b"BAD1\x02", base_font),
        Err(WireError::BadMagic)
    );
    assert_eq!(
        decode_scene_result(&[b'M', b'D', b'0', b'1', KIND_STYLE_REQ], base_font),
        Err(WireError::BadKind)
    );
    assert_eq!(
        decode_svg_result(&[b'M', b'D', b'0', b'1', KIND_SCENE_RES]),
        Err(WireError::BadKind)
    );
    assert_eq!(
        decode_style_request(&[b'M', b'D', b'0', b'1', KIND_SVG_RES]),
        Err(WireError::BadKind)
    );

    // Encode a valid scene and systematically mutate/truncate/corrupt it.
    let mut valid = Vec::new();
    encode_scene_result(&Ok(sample_scene()), None, true, &mut valid).expect("encode");

    // Truncated at every prefix boundary must fail cleanly (never panic).
    for cut in [5usize, 10, valid.len() / 2, valid.len() - 1] {
        assert_eq!(
            decode_scene_result(&valid[..cut], base_font),
            Err(WireError::Truncated)
        );
    }

    // Trailing garbage byte must be rejected.
    let mut trailing = valid.clone();
    trailing.push(0);
    assert_eq!(
        decode_scene_result(&trailing, base_font),
        Err(WireError::TrailingBytes)
    );

    // Inject NaN into scale (right after magic(4)+kind(1)+steady(1)+status(1)+title(1+4+10)+title_size(1+8)+size(8)+full(8) = byte 47).
    let scale_off = 4 + 1 + 1 + 1 + (1 + 4 + "Flow Title".len()) + (1 + 8) + 8 + 8;
    let mut nan_scale = valid.clone();
    nan_scale[scale_off..scale_off + 4].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(
        decode_scene_result(&nan_scale, base_font),
        Err(WireError::NonFiniteFloat)
    );

    let mut inf_scale = valid.clone();
    inf_scale[scale_off..scale_off + 4].copy_from_slice(&f32::INFINITY.to_le_bytes());
    assert_eq!(
        decode_scene_result(&inf_scale, base_font),
        Err(WireError::NonFiniteFloat)
    );

    let mut zero_scale = valid.clone();
    zero_scale[scale_off..scale_off + 4].copy_from_slice(&0.0f32.to_le_bytes());
    assert_eq!(
        decode_scene_result(&zero_scale, base_font),
        Err(WireError::NonPositiveScale)
    );

    // Negative scene width rejected.
    let size_off = 4 + 1 + 1 + 1 + (1 + 4 + "Flow Title".len()) + (1 + 8);
    let mut neg_w = valid.clone();
    neg_w[size_off..size_off + 4].copy_from_slice(&(-1.0f32).to_le_bytes());
    assert_eq!(
        decode_scene_result(&neg_w, base_font),
        Err(WireError::NegativeDimension)
    );

    // Invalid UTF-8 in SVG payload rejected.
    let mut bad_utf8_svg = Vec::new();
    bad_utf8_svg.extend_from_slice(&WIRE_MAGIC);
    bad_utf8_svg.push(KIND_SVG_RES);
    bad_utf8_svg.push(1);
    bad_utf8_svg.extend_from_slice(&2u32.to_le_bytes());
    bad_utf8_svg.extend_from_slice(&[0xff, 0xfe]);
    assert_eq!(
        decode_svg_result(&bad_utf8_svg),
        Err(WireError::InvalidUtf8)
    );

    // Oversized count rejected without allocating.
    let mut huge_pieces = Vec::new();
    huge_pieces.extend_from_slice(&WIRE_MAGIC);
    huge_pieces.push(KIND_SCENE_RES);
    huge_pieces.push(0); // no steady
    huge_pieces.push(1); // Ok
    huge_pieces.push(0); // no title
    huge_pieces.push(0); // no title_size
    for v in [
        10.0f32, 10.0, 10.0, 10.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ] {
        huge_pieces.extend_from_slice(&v.to_le_bytes());
    }
    huge_pieces.extend_from_slice(&u32::MAX.to_le_bytes()); // pieces_len
    assert_eq!(
        decode_scene_result(&huge_pieces, base_font),
        Err(WireError::LimitExceeded)
    );

    // Out-of-bounds hover label index rejected.
    let mut bad_hover_idx = Vec::new();
    bad_hover_idx.extend_from_slice(&WIRE_MAGIC);
    bad_hover_idx.push(KIND_SCENE_RES);
    bad_hover_idx.push(0);
    bad_hover_idx.push(1);
    bad_hover_idx.push(0);
    bad_hover_idx.push(0);
    for v in [
        10.0f32, 10.0, 10.0, 10.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ] {
        bad_hover_idx.extend_from_slice(&v.to_le_bytes());
    }
    bad_hover_idx.extend_from_slice(&0u32.to_le_bytes()); // 0 pieces
    bad_hover_idx.extend_from_slice(&0u32.to_le_bytes()); // 0 labels
    bad_hover_idx.extend_from_slice(&1u32.to_le_bytes()); // 1 hover
    bad_hover_idx.extend_from_slice(&1u32.to_le_bytes()); // key len = 1
    bad_hover_idx.push(b'h');
    for v in [0.0f32, 0.0, 10.0, 10.0] {
        bad_hover_idx.extend_from_slice(&v.to_le_bytes());
    }
    bad_hover_idx.push(0); // no view_box
    bad_hover_idx.extend_from_slice(&0u32.to_le_bytes()); // 0 shape ops
    bad_hover_idx.extend_from_slice(&1u32.to_le_bytes()); // 1 hover label ref
    bad_hover_idx.extend_from_slice(&0u32.to_le_bytes()); // index 0 >= labels.len() (0)
    assert_eq!(
        decode_scene_result(&bad_hover_idx, base_font),
        Err(WireError::InvalidLabelIndex)
    );

    // Non-char-boundary code range rejected on decode.
    let mut bad_code_range = Vec::new();
    bad_code_range.extend_from_slice(&WIRE_MAGIC);
    bad_code_range.push(KIND_SCENE_RES);
    bad_code_range.push(0);
    bad_code_range.push(1);
    bad_code_range.push(0);
    bad_code_range.push(0);
    for v in [
        10.0f32, 10.0, 10.0, 10.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ] {
        bad_code_range.extend_from_slice(&v.to_le_bytes());
    }
    bad_code_range.extend_from_slice(&0u32.to_le_bytes()); // 0 pieces
    bad_code_range.extend_from_slice(&1u32.to_le_bytes()); // 1 label
    bad_code_range.extend_from_slice(&1u32.to_le_bytes()); // key len
    bad_code_range.push(b'k');
    bad_code_range.push(0); // kind None
    let utf8_text = "é"; // 2 bytes
    bad_code_range.extend_from_slice(&(utf8_text.len() as u32).to_le_bytes());
    bad_code_range.extend_from_slice(utf8_text.as_bytes());
    bad_code_range.push(0); // whole = false
    bad_code_range.extend_from_slice(&1u32.to_le_bytes()); // 1 code range
    bad_code_range.extend_from_slice(&0u32.to_le_bytes()); // start = 0
    bad_code_range.extend_from_slice(&1u32.to_le_bytes()); // end = 1 (mid-char!)
    assert_eq!(
        decode_scene_result(&bad_code_range, base_font),
        Err(WireError::InvalidCodeRange)
    );

    // Oversized buffer > MAX_WIRE_BYTES rejected immediately.
    let mut oversized = vec![0u8; MAX_WIRE_BYTES + 1];
    oversized[..4].copy_from_slice(&WIRE_MAGIC);
    oversized[4] = KIND_SVG_RES;
    assert_eq!(decode_svg_result(&oversized), Err(WireError::LimitExceeded));
}

#[test]
fn derived_negative_line_height_and_zero_width_ops_round_trip_cleanly() {
    let base_font = TextStyle::new(13.0, 400.0); // default line_height == 0.0
    let mut style = DiagramStyle::neutral(true);
    style.font = TextStyle {
        line_height: -2.0,
        ..base_font
    };
    let mut buf = Vec::new();
    encode_style_request(&style, None, None, &mut buf).expect("encode negative line_height style");
    let dec_style = decode_style_request(&buf).expect("decode normalized line_height style");
    assert_eq!(dec_style.style.font.line_height, 0.0);

    // Label with derived negative line_height (-4.0 from class_fonts) and Op::Stroke with 0px width.
    let mut scene = sample_scene();
    scene.labels[0].font = TextStyle {
        size: 11.0,
        weight: 400.0,
        line_height: -4.0,
        italic: true,
        ..base_font
    };
    scene.ops.push(Op::Stroke { points: vec![[0.0, 0.0], [20.0, 0.0]], closed: false, width: 1.0, cap: LineCap::Butt, color: Color::BLACK, dash: Some([4.0, 3.0]) });
    scene.ops.push(Op::Stroke {
        points: vec![[0.0, 0.0], [20.0, 0.0]],
        closed: false,
        width: 0.0,
        cap: LineCap::Round,
        color: Color::BLACK,
        dash: None,
    });
    encode_scene_result(&Ok(scene.clone()), None, true, &mut buf)
        .expect("encode negative line_height label & 0px stroke op");
    let dec = decode_scene_result(&buf, base_font)
        .expect("decode normalized label & 0px stroke op")
        .result
        .expect("ok scene");
    assert_eq!(dec.labels[0].font.line_height, 0.0);
    assert!(matches!(dec.ops.get(dec.ops.len() - 2), Some(Op::Stroke { dash: Some([4.0, 3.0]), .. })));
    assert!(matches!(
        dec.ops.last(),
        Some(Op::Stroke { width, .. }) if *width == 0.0
    ));

    // Negative Op::Stroke width is still rejected on encode and decode.
    let mut bad_stroke = scene.clone();
    bad_stroke.ops.push(Op::Stroke {
        points: vec![[0.0, 0.0], [20.0, 0.0]],
        closed: false,
        width: -0.5,
        cap: LineCap::Round,
        color: Color::BLACK,
        dash: None,
    });
    assert_eq!(
        encode_scene_result(&Ok(bad_stroke), None, true, &mut buf),
        Err(WireError::NegativeDimension)
    );

    // Non-positive font size or negative weight are rejected symmetrically on encode.
    let mut bad_font = style;
    bad_font.font.size = 0.0;
    assert_eq!(
        encode_style_request(&bad_font, None, None, &mut buf),
        Err(WireError::NegativeDimension)
    );
    let mut neg_weight = style;
    neg_weight.font.weight = -1.0;
    assert_eq!(
        encode_style_request(&neg_weight, None, None, &mut buf),
        Err(WireError::NegativeDimension)
    );
    let mut nan_lh = style;
    nan_lh.font.line_height = f32::NAN;
    assert_eq!(
        encode_style_request(&nan_lh, None, None, &mut buf),
        Err(WireError::NonFiniteFloat)
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn real_diagrams_with_default_zero_line_height_and_zero_stroke_width_round_trip() {
    let mut style = DiagramStyle::neutral(true);
    style.font = TextStyle::new(13.0, 400.0); // line_height == 0.0 -> derived small/class fonts go negative
    let mut buf = Vec::new();
    for src in [
        "classDiagram\n  class Service {\n    <<interface>>\n    +run()\n  }",
        "sequenceDiagram\n  A->>B: ping\n  B-->>A: pong",
        "flowchart LR\n  A[Borderless] --> B[Normal]\n  style A stroke-width:0px",
    ] {
        let orig = crate::try_scene(src, &style, None).expect("native scene");
        encode_scene_result(&Ok(orig), None, true, &mut buf).expect("encode real scene");
        let dec = decode_scene_result(&buf, style.font)
            .expect("decode real scene")
            .result
            .expect("ok real scene");
        assert!(dec.labels.iter().all(|l| l.font.line_height >= 0.0));
    }
}

#[test]
fn max_width_validation_and_steady_rank_cap_fail_closed() {
    let mut style = DiagramStyle::neutral(true);
    let mut buf = Vec::new();

    // Positive infinity is permitted (unbounded layout width).
    style.max_width = f32::INFINITY;
    encode_style_request(&style, None, None, &mut buf).expect("encode +inf max_width");
    let dec_inf = decode_style_request(&buf).expect("decode +inf max_width");
    assert_eq!(dec_inf.style.max_width, f32::INFINITY);

    // NaN and -Inf max_width are rejected on both encode and decode.
    for bad in [f32::NAN, f32::NEG_INFINITY] {
        style.max_width = bad;
        assert_eq!(
            encode_style_request(&style, None, None, &mut buf),
            Err(WireError::NonFiniteFloat)
        );
    }
    style.max_width = -1.0;
    assert_eq!(
        encode_style_request(&style, None, None, &mut buf),
        Err(WireError::NegativeDimension)
    );

    // Mutate valid style request's max_width bytes to NaN and -Inf to verify decode rejection.
    style.max_width = 680.0;
    encode_style_request(&style, None, None, &mut buf).expect("encode valid style");
    // Offsets: magic(4) + kind(1) + 10*color(160) + font(4+4+4+4+1+1+1=19) = 184
    let mw_off = 4 + 1 + 160 + 19;
    assert_eq!(
        f32::from_le_bytes(buf[mw_off..mw_off + 4].try_into().unwrap()),
        680.0
    );
    for (bad, want) in [
        (f32::NAN, WireError::NonFiniteFloat),
        (f32::NEG_INFINITY, WireError::NonFiniteFloat),
        (-10.0, WireError::NegativeDimension),
    ] {
        let mut mutated = buf.clone();
        mutated[mw_off..mw_off + 4].copy_from_slice(&bad.to_le_bytes());
        assert_eq!(decode_style_request(&mutated), Err(want));
    }

    // Out-of-bounds SteadyMemory rank values are rejected on both encode and decode.
    let mut huge_rank = sample_steady();
    huge_rank.layouts[0].rank.push(super::MAX_STEADY_RANK + 1);
    assert_eq!(
        encode_style_request(&style, None, Some(&huge_rank), &mut buf),
        Err(WireError::LimitExceeded)
    );

    let valid_steady = sample_steady();
    encode_style_request(&style, None, Some(&valid_steady), &mut buf).expect("encode valid steady");
    // Patch the first rank entry (sample_steady has rank = [0, 1, 2]) to u32::MAX.
    let mut mutated_rank = buf.clone();
    // After style request without hover: magic(4)+kind(1)+10*color(160)+font(19)+max_width(4)+min_scale(4)+max_items(4)+analytic(1)+budget(20)+hover_tag(1)+steady_tag(1)+layouts_len(4)+rank_len(4) = 227
    let first_rank_off = mw_off + 4 + 4 + 4 + 1 + 20 + 1 + 1 + 4 + 4;
    assert_eq!(
        u32::from_le_bytes(
            mutated_rank[first_rank_off..first_rank_off + 4]
                .try_into()
                .unwrap()
        ),
        0
    );
    mutated_rank[first_rank_off..first_rank_off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        decode_style_request(&mutated_rank),
        Err(WireError::LimitExceeded)
    );
}

#[test]
fn rw01_frame_codec_enforces_header_invariants_and_size_bounds() {
    use super::worker::{
        MAX_WORKER_INPUT_BYTES, MAX_WORKER_OUTPUT_BYTES, RW01_HEADER_BYTES, RW01_KIND_REPLY_ERR,
        RW01_KIND_REPLY_OK, RW01_KIND_REQUEST, RW01_MAGIC, RW01_VERSION, decode_rw01_reply,
        encode_rw01_request,
    };

    assert_eq!(MAX_WORKER_INPUT_BYTES, 256 * 1024);
    assert_eq!(MAX_WORKER_OUTPUT_BYTES, 2 * 1024 * 1024);

    // Request id 0 and oversized payloads > 256 KiB are rejected.
    assert!(encode_rw01_request(0, b"hi").is_none());
    let oversized = vec![0u8; MAX_WORKER_INPUT_BYTES + 1];
    assert!(encode_rw01_request(1, &oversized).is_none());

    let frame = encode_rw01_request(42, b"hello").expect("valid RW01 request");
    assert_eq!(frame.len(), RW01_HEADER_BYTES + 5);
    assert_eq!(&frame[..4], &RW01_MAGIC);
    assert_eq!(frame[4], RW01_VERSION);
    assert_eq!(frame[5], RW01_KIND_REQUEST);
    assert_eq!(u16::from_le_bytes([frame[6], frame[7]]), 0);
    assert_eq!(u32::from_le_bytes(frame[8..12].try_into().unwrap()), 42);
    assert_eq!(u32::from_le_bytes(frame[12..16].try_into().unwrap()), 5);
    assert_eq!(&frame[16..], b"hello");

    // Reply framing round-trip + malformed header rejections.
    let mut reply = frame.clone();
    reply[5] = RW01_KIND_REPLY_OK;
    assert_eq!(
        decode_rw01_reply(&reply, MAX_WORKER_OUTPUT_BYTES),
        Some((RW01_KIND_REPLY_OK, 42, b"hello".as_slice()))
    );

    let mut err_reply = reply.clone();
    err_reply[5] = RW01_KIND_REPLY_ERR;
    assert_eq!(
        decode_rw01_reply(&err_reply, MAX_WORKER_OUTPUT_BYTES),
        Some((RW01_KIND_REPLY_ERR, 42, b"hello".as_slice()))
    );

    // Reject request kind, bad magic, bad version, non-zero reserved, zero id, length mismatch, over cap.
    assert!(decode_rw01_reply(&frame, MAX_WORKER_OUTPUT_BYTES).is_none());
    let mut bad = reply.clone();
    bad[0] = b'X';
    assert!(decode_rw01_reply(&bad, MAX_WORKER_OUTPUT_BYTES).is_none());
    let mut bad = reply.clone();
    bad[4] = 2;
    assert!(decode_rw01_reply(&bad, MAX_WORKER_OUTPUT_BYTES).is_none());
    let mut bad = reply.clone();
    bad[6] = 1;
    assert!(decode_rw01_reply(&bad, MAX_WORKER_OUTPUT_BYTES).is_none());
    let mut bad = reply.clone();
    bad[8..12].copy_from_slice(&0u32.to_le_bytes());
    assert!(decode_rw01_reply(&bad, MAX_WORKER_OUTPUT_BYTES).is_none());
    assert!(decode_rw01_reply(&reply, 4).is_none());
    let mut truncated = reply.clone();
    truncated.pop();
    assert!(decode_rw01_reply(&truncated, MAX_WORKER_OUTPUT_BYTES).is_none());
}

#[test]
fn worker_rpc_requests_replies_and_compact_need_measures_round_trip() {
    use super::worker::{
        FenceKey, FontBits, MEASURE_ROLE_BALANCED, MEASURE_ROLE_LINES, MEASURE_ROLE_PLAIN,
        MEASURE_ROLE_WRAP, MeasureAnswer, MeasureQuery, SpanKey, SuppliedMeasure, WorkerReply,
        WorkerRequest, decode_worker_reply, decode_worker_request, encode_worker_reply,
        encode_worker_request,
    };
    use super::{FLAG_GROWING, FLAG_USE_FENCE_SLOT};

    let style = DiagramStyle::neutral(true);
    let mut style_bytes = Vec::new();
    encode_style_request(&style, None, None, &mut style_bytes).expect("encode style");

    let font_bits = FontBits {
        size: 13.0f32.to_bits(),
        weight: 400.0f32.to_bits(),
        line_height: 18.0f32.to_bits(),
        italic: false,
        font_fp: 0x0123_4567_89ab_cdef,
    };

    let q_plain = MeasureQuery {
        role: MEASURE_ROLE_PLAIN,
        text: "Start".into(),
        font: font_bits,
        max_w_bits: None,
        spans: Vec::new(),
    };
    let q_wrap = MeasureQuery {
        role: MEASURE_ROLE_WRAP,
        text: "call fetch() now".into(),
        font: font_bits,
        max_w_bits: Some(200.0f32.to_bits()),
        spans: vec![SpanKey {
            start: 5,
            end: 12,
            size: 12.0f32.to_bits(),
        }],
    };
    let q_bal = MeasureQuery {
        role: MEASURE_ROLE_BALANCED,
        text: "Balanced multi word label".into(),
        font: font_bits,
        max_w_bits: Some(200.0f32.to_bits()),
        spans: Vec::new(),
    };
    let q_lines = MeasureQuery {
        role: MEASURE_ROLE_LINES,
        text: "Line one\nLine two".into(),
        font: font_bits,
        max_w_bits: Some(180.0f32.to_bits()),
        spans: Vec::new(),
    };

    let fence = FenceKey {
        document: 99,
        index: 2,
        offset: 1024,
    };
    let requests = vec![
        WorkerRequest::RenderScene {
            flags: FLAG_GROWING | FLAG_USE_FENCE_SLOT,
            font_epoch: 3,
            base_font_fp: 0xdead_beef_cafe_babe,
            fence: Some(fence),
            src: "flowchart TD\n  A --> B".into(),
            style_bytes: style_bytes.clone(),
            supplied: Vec::new(),
        },
        WorkerRequest::RenderScene {
            flags: FLAG_GROWING | FLAG_USE_FENCE_SLOT,
            font_epoch: 3,
            base_font_fp: 0xdead_beef_cafe_babe,
            fence: Some(fence),
            src: "flowchart TD\n  A --> B".into(),
            style_bytes: style_bytes.clone(),
            supplied: vec![
                SuppliedMeasure {
                    query: q_plain.clone(),
                    answer: MeasureAnswer::Size {
                        w: 36.5,
                        h: 18.0,
                        wrap: false,
                    },
                },
                SuppliedMeasure {
                    query: q_wrap.clone(),
                    answer: MeasureAnswer::Size {
                        w: 112.0,
                        h: 18.0,
                        wrap: false,
                    },
                },
                SuppliedMeasure {
                    query: q_bal.clone(),
                    answer: MeasureAnswer::Size {
                        w: 140.0,
                        h: 36.0,
                        wrap: true,
                    },
                },
                SuppliedMeasure {
                    query: q_lines.clone(),
                    answer: MeasureAnswer::Lines(vec![(0..8, 13.0), (9..17, 31.0)]),
                },
            ],
        },
        WorkerRequest::RenderSvg {
            flags: super::FLAG_SVG_FRAMED,
            font_epoch: 3,
            base_font_fp: 0xdead_beef_cafe_babe,
            src: "flowchart TD\n  A --> B".into(),
            style_bytes,
            supplied: Vec::new(),
        },
        WorkerRequest::IsSupported {
            max_items: 400,
            src: "flowchart TD\n  A --> B".into(),
        },
        WorkerRequest::ForgetFence(fence),
        WorkerRequest::ClearCache,
        WorkerRequest::SupplyMeasures {
            font_epoch: 4,
            supplied: vec![SuppliedMeasure {
                query: q_plain,
                answer: MeasureAnswer::Size {
                    w: 36.5,
                    h: 18.0,
                    wrap: false,
                },
            }],
        },
    ];

    let mut buf = Vec::new();
    for req in &requests {
        encode_worker_request(req, &mut buf).expect("encode worker request");
        assert_eq!(
            decode_worker_request(&buf).expect("decode worker request"),
            *req
        );
        // Trailing byte must fail closed.
        buf.push(0);
        assert_eq!(decode_worker_request(&buf), Err(WireError::TrailingBytes));
    }

    // Compact REPLY_NEED_MEASURES for 20 typical flowchart labels stays well under 2 KiB.
    let twenty: Vec<MeasureQuery> = (0..20)
        .map(|i| MeasureQuery {
            role: MEASURE_ROLE_BALANCED,
            text: format!("Service Node {i:02}"),
            font: font_bits,
            max_w_bits: Some(200.0f32.to_bits()),
            spans: Vec::new(),
        })
        .collect();
    let need_reply = WorkerReply::NeedMeasures(twenty);
    encode_worker_reply(&need_reply, &mut buf).expect("encode need_measures");
    assert!(
        buf.len() < 2048,
        "20-label REPLY_NEED_MEASURES must stay < 2 KiB (was {} bytes)",
        buf.len()
    );
    assert_eq!(
        decode_worker_reply(&buf).expect("decode need_measures"),
        need_reply
    );

    for reply in [
        WorkerReply::Scene(b"MD01\x02sample".to_vec()),
        WorkerReply::Svg(b"MD01\x03<svg/>".to_vec()),
        WorkerReply::Supported(true),
        WorkerReply::Ack,
    ] {
        encode_worker_reply(&reply, &mut buf).expect("encode worker reply");
        assert_eq!(
            decode_worker_reply(&buf).expect("decode worker reply"),
            reply
        );
    }

    // Invalid font size (NaN), non-UTF-8 char-boundary span, and role/answer mismatch fail closed.
    let bad_query = MeasureQuery {
        role: MEASURE_ROLE_PLAIN,
        text: "héllo".into(),
        font: font_bits,
        max_w_bits: None,
        spans: vec![SpanKey {
            start: 1,
            end: 2, // inside 2-byte 'é'
            size: 12.0f32.to_bits(),
        }],
    };
    assert_eq!(
        encode_worker_reply(&WorkerReply::NeedMeasures(vec![bad_query]), &mut buf),
        Err(WireError::InvalidCodeRange)
    );
    let bad_nan = MeasureQuery {
        role: MEASURE_ROLE_PLAIN,
        text: "ok".into(),
        font: FontBits {
            size: f32::NAN.to_bits(),
            ..font_bits
        },
        max_w_bits: None,
        spans: Vec::new(),
    };
    assert_eq!(
        encode_worker_reply(&WorkerReply::NeedMeasures(vec![bad_nan]), &mut buf),
        Err(WireError::NonFiniteFloat)
    );
    let bad_role_answer = WorkerRequest::SupplyMeasures {
        font_epoch: 1,
        supplied: vec![SuppliedMeasure {
            query: q_lines,
            answer: MeasureAnswer::Size {
                w: 10.0,
                h: 10.0,
                wrap: false,
            },
        }],
    };
    assert_eq!(
        encode_worker_request(&bad_role_answer, &mut buf),
        Err(WireError::InvalidTag)
    );
}
