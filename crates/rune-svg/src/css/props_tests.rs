//! Unit tests for `PropId`, `ResolvedProps`, CSS cascade parity, zero-alloc inline style
//! budget validation, and `SmallMatchStack` overflow in selector matching.

use std::fmt::Write;

use crate::blit::pixmap::BlendMode;
use crate::compile::defs::ancestor_chain;
use crate::compile::style::InheritedStyle;
use crate::css::color::PaintValue;
use crate::css::parse::{SheetBudget, parse_inline_style, validate_inline_style_budget};
use crate::css::{PropId, ResolvedProps, Stylesheet};
use crate::limits::{
    CompileBudget, MAX_INLINE_STYLE_BYTES, MAX_INLINE_STYLE_DECLARATIONS, MAX_INLINE_STYLE_TERMS,
};
use crate::xml::{NodeId, NsKind, XmlDoc};

fn find_by_id(doc: &XmlDoc, want: &str) -> NodeId {
    (0..doc.nodes.len() as NodeId)
        .find(|&id| {
            matches!(doc.element_tag(id), Some((NsKind::Svg, _)))
                && doc.attr(id, "id") == Some(want)
        })
        .expect("element with requested id")
}

#[test]
fn prop_id_round_trip_count_and_ordering() {
    assert_eq!(PropId::COUNT, if cfg!(feature = "animated") { 55 } else { 43 });
    assert!(PropId::COUNT <= 64);

    let mut seen_bits = 0u64;
    for i in 0..PropId::COUNT {
        let id = PropId::from_index(i as u8);
        assert_eq!(id as usize, i);
        let name = id.name();
        assert_eq!(PropId::from_name(name), Some(id));
        assert_eq!(PropId::from_name_ascii_case_insensitive(name), Some(id));
        assert_eq!(
            PropId::from_name_ascii_case_insensitive(&name.to_ascii_uppercase()),
            Some(id)
        );
        assert_eq!(PropId::from_name(&name.to_ascii_uppercase()), None);
        let bit = id.bit();
        assert_eq!(seen_bits & bit, 0, "duplicate bit for {name}");
        seen_bits |= bit;
    }

    assert!((PropId::FontSize as u8) < (PropId::StrokeWidth as u8));
    assert!((PropId::FontSize as u8) < (PropId::StrokeDashoffset as u8));
    assert!((PropId::FontSize as u8) < (PropId::LetterSpacing as u8));
    assert!((PropId::Color as u8) < (PropId::Fill as u8));
    assert!((PropId::Color as u8) < (PropId::Stroke as u8));
    assert!((PropId::Marker as u8) < (PropId::MarkerStart as u8));
    assert!((PropId::Marker as u8) < (PropId::MarkerMid as u8));
    assert!((PropId::Marker as u8) < (PropId::MarkerEnd as u8));

    for other in [
        "",
        "id",
        "class",
        "style",
        "d",
        #[cfg(not(feature = "animated"))]
        "transform",
        "width",
        "height",
        "unknown-prop",
        "color-interpolation-filters-extra",
        "fill-日本語",
    ] {
        assert_eq!(PropId::from_name(other), None, "unexpected match for {other}");
        assert_eq!(
            PropId::from_name_ascii_case_insensitive(other),
            None,
            "unexpected case-insensitive match for {other}"
        );
    }
}

#[test]
fn resolved_props_clear_and_inline_comment_reuse() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg">
        <rect id="a" fill="#111" style="/* lead */ FILL: /* mid */ #222; font-family: '/* keep */ 日本語';"/>
        <rect id="b" stroke="#333"/>
    </svg>"##;
    let mut budget = CompileBudget::root();
    let doc = XmlDoc::parse(svg, &mut budget).unwrap();
    let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
    let mut props = ResolvedProps::new();

    let a_anc = ancestor_chain(&doc, find_by_id(&doc, "a"));
    sheet
        .resolve_props_into(&doc, &a_anc, &mut budget, &mut props)
        .unwrap();
    assert_eq!(props.get(PropId::Fill), Some("#222"));
    assert_eq!(props.get(PropId::FontFamily), Some("'/* keep */ 日本語'"));
    assert_eq!(props.get(PropId::Stroke), None);

    let b_anc = ancestor_chain(&doc, find_by_id(&doc, "b"));
    sheet
        .resolve_props_into(&doc, &b_anc, &mut budget, &mut props)
        .unwrap();
    assert_eq!(props.get(PropId::Fill), None);
    assert_eq!(props.get(PropId::FontFamily), None);
    assert_eq!(props.get(PropId::Stroke), Some("#333"));

    props.clear();
    assert_eq!(props.mask(), 0);
    assert_eq!(props.get(PropId::Stroke), None);
}

#[test]
fn cascade_precedence_and_apply_props_order_dependencies() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg">
        <style>
            rect { fill: #111; stroke: #222 !important; color: #333; }
            #t { fill: #444; opacity: 0.5 !important; }
        </style>
        <rect id="t" fill="#000" stroke="#000" opacity="0.2"
              style="fill: #555; stroke: #666; opacity: 0.9 !important; opacity: 0.1; stroke-width: 2em; font-size: 10px; marker-end: url(#end); marker: url(#all); color: #ff0000; *visibility: hidden;"/>
        <rect id="cur" style="fill: currentColor; color: #00aa55;"/>
    </svg>"##;
    let mut budget = CompileBudget::root();
    let doc = XmlDoc::parse(svg, &mut budget).unwrap();
    let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();

    let t_anc = ancestor_chain(&doc, find_by_id(&doc, "t"));
    let t_props = sheet.resolve_props(&doc, &t_anc, &mut budget).unwrap();
    assert_eq!(t_props.get(PropId::Fill), Some("#555"));
    assert_eq!(t_props.get(PropId::Stroke), Some("#222"));
    assert_eq!(t_props.get(PropId::Opacity), Some("0.9"));

    let mut style = InheritedStyle::root([0, 0, 0, 255]);
    let local = style.apply_props(&t_props, None, [100.0, 100.0]);
    assert_eq!(local.opacity, 0.9);
    assert_eq!(style.font_size, 10.0);
    assert_eq!(style.stroke_width, 20.0);
    assert_eq!(style.marker_start.as_deref(), Some("all"));
    assert_eq!(style.marker_mid.as_deref(), Some("all"));
    assert_eq!(style.marker_end.as_deref(), Some("end"));
    assert!(!style.visible);

    let cur_anc = ancestor_chain(&doc, find_by_id(&doc, "cur"));
    let cur_props = sheet.resolve_props(&doc, &cur_anc, &mut budget).unwrap();
    let mut cur_style = InheritedStyle::root([1, 2, 3, 255]);
    cur_style.apply_props(&cur_props, None, [100.0, 100.0]);
    assert_eq!(cur_style.fill, PaintValue::Color([0x00, 0xaa, 0x55, 0xff]));
    assert!(!cur_style.color_is_root_default);

    let empty = ResolvedProps::new();
    let mut empty_style = InheritedStyle::root([0, 0, 0, 255]);
    let empty_local = empty_style.apply_props(&empty, None, [100.0, 100.0]);
    assert_eq!(empty_local.opacity, 1.0);
    assert_eq!(empty_local.blend_mode, BlendMode::Normal);
    assert!(!empty_local.display_none);
}

#[test]
fn validate_inline_style_budget_matches_parse_inline_style() {
    let over_bytes = "a".repeat(MAX_INLINE_STYLE_BYTES + 1);
    let over_decls = "x:1;".repeat(MAX_INLINE_STYLE_DECLARATIONS + 1);
    let over_empty_imp = "x:!important;".repeat(MAX_INLINE_STYLE_DECLARATIONS + 1);
    let exact_decls = "x:1;".repeat(MAX_INLINE_STYLE_DECLARATIONS);
    let mut over_terms = String::from("x:");
    for _ in 0..=MAX_INLINE_STYLE_TERMS {
        over_terms.push_str("1 ");
    }

    let cases = [
        "",
        "   ; ;  ",
        "fill: red; unknown: 1 2 3; *stroke: blue !important;",
        "empty: !important; fill: green;",
        "/* c;d:e */ fill: /* f */ #0f0; font-family: \"/* q */\";",
        exact_decls.as_str(),
        over_bytes.as_str(),
        over_decls.as_str(),
        over_empty_imp.as_str(),
        over_terms.as_str(),
    ];

    let mut sb = SheetBudget::default();
    let mut buf = String::new();
    for raw in cases {
        let got = validate_inline_style_budget(raw, &mut sb, &mut buf);
        let want = parse_inline_style(raw).map(|decls| decls.len());
        assert_eq!(got, want, "mismatch for input len={}", raw.len());
    }

    // Per-attribute declaration cap must not leak across separate elements.
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="{exact_decls}"/><rect style="{exact_decls}"/></svg>"#
    );
    let mut budget = CompileBudget::root();
    let doc = XmlDoc::parse(&svg, &mut budget).unwrap();
    let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
    assert_eq!(sheet.total_inline_decls, MAX_INLINE_STYLE_DECLARATIONS * 2);
}

#[test]
fn selector_match_stack_and_rule_buffer_overflow() {
    // 20 `.x` siblings before `#target` force `SmallMatchStack` (> 16) to spill and unwind back
    // to the very first pushed frame (`sib[19]`, preceded by `#first`). Distinct properties on the
    // 1st (`i == 0`), 16th (`i == 15`), and 17th (`i == 16`) `.r` rules ensure the inline-to-`Vec`
    // rule spill preserves both ends of the inline buffer and the first overflowing rule.
    let mut svg = String::from(r##"<svg xmlns="http://www.w3.org/2000/svg"><style>"##);
    for i in 0..20 {
        match i {
            0 => svg.push_str(".r { fill: #000000; stroke-width: 3; } "),
            15 => svg.push_str(".r { fill: #0f0000; stroke-linejoin: bevel; } "),
            16 => svg.push_str(".r { fill: #100000; stroke-linecap: round; } "),
            _ => write!(svg, ".r {{ fill: #{i:02x}0000; }} ").unwrap(),
        }
    }
    svg.push_str("#first + .x ~ #target { stroke: #00ff00; }");
    svg.push_str("#target { opacity: 0.75; }");
    svg.push_str("</style>");
    for i in 0..20 {
        if i == 18 {
            svg.push_str(r#"<rect id="first" class="x"/>"#);
        } else {
            svg.push_str(r#"<rect class="x"/>"#);
        }
    }
    svg.push_str(r#"<rect id="target" class="r"/></svg>"#);

    let mut budget = CompileBudget::root();
    let doc = XmlDoc::parse(&svg, &mut budget).unwrap();
    let sheet = Stylesheet::from_doc(&doc, &mut budget).unwrap();
    let anc = ancestor_chain(&doc, find_by_id(&doc, "target"));
    let props = sheet.resolve_props(&doc, &anc, &mut budget).unwrap();
    assert_eq!(props.get(PropId::StrokeWidth), Some("3"));
    assert_eq!(props.get(PropId::StrokeLinejoin), Some("bevel"));
    assert_eq!(props.get(PropId::StrokeLinecap), Some("round"));
    assert_eq!(props.get(PropId::Fill), Some("#130000"));
    assert_eq!(props.get(PropId::Stroke), Some("#00ff00"));
    assert_eq!(props.get(PropId::Opacity), Some("0.75"));
}
