#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::scan::{Scanner, Token, emit_attrs, eq_byte};
use super::{SvgDiagnosticKind, SvgLimits, admit_icon_svg, sanitize_svg};

#[test]
fn admits_plain_monochrome_svg_and_is_idempotent() {
    let raw = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- comment -->
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" data-slot="icon" aria-hidden="true">
  <title>Check &amp; done</title>
  <desc>Plain check icon</desc>
  <path d="M5 13l4 4L19 7" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"#;
    let out = admit_icon_svg(raw).expect("valid monochrome icon");
    assert_eq!(out.view, 24.0);
    assert!(!out.animated);
    assert!(!out.is_color);
    assert!(out.body.contains(r#"<path d="M5 13l4 4L19 7""#));
    assert!(!out.body.contains("data-slot"));
    assert!(!out.body.contains("aria-hidden"));
    assert!(!out.body.contains("<title>"));

    let rewrapped = format!(
        r#"<svg viewBox="0 0 {} {}">{}</svg>"#,
        out.view, out.view, out.body
    );
    let again = admit_icon_svg(&rewrapped).expect("canonical output re-admits");
    assert_eq!(again.view, out.view);
    assert_eq!(again.body, out.body);
}

#[test]
fn normalizes_non_square_and_non_zero_origin_viewbox() {
    let raw = r#"<svg viewBox="-10 2 20 10"><rect x="-10" y="2" width="20" height="10"/></svg>"#;
    let out = admit_icon_svg(raw).expect("valid non-square viewBox");
    assert_eq!(out.view, 20.0);
    assert!(
        out.body.starts_with(r#"<g transform="translate(10 3)">"#),
        "got {}",
        out.body
    );
    assert!(out.body.ends_with("</g>"));
}

#[test]
fn accepts_width_height_fallback_and_percentage_root_dims() {
    let wh = admit_icon_svg(r#"<svg width="16px" height="16"><circle cx="8" cy="8" r="6"/></svg>"#)
        .expect("numeric width/height fallback");
    assert_eq!(wh.view, 16.0);

    let pct = admit_icon_svg(
        r#"<svg width="100%" height="100%" viewBox="0 0 20 20"><line x1="2" y1="2" x2="18" y2="18"/></svg>"#,
    )
    .expect("percentage width/height with viewBox");
    assert_eq!(pct.view, 20.0);

    let missing =
        admit_icon_svg(r#"<svg width="100%" height="100%"><circle cx="8" cy="8" r="4"/></svg>"#)
            .expect_err("percentage alone cannot define viewBox");
    assert_eq!(missing.kind, SvgDiagnosticKind::InvalidValue);
}

#[test]
fn detects_color_and_smil_and_safe_styles() {
    let color = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16" style="color: var(--icon-accent); overflow: visible">
  <circle cx="8" cy="8" r="6" fill="rgb(255, 0, 128)"/>
  <rect x="2" y="2" width="4" height="4" stroke="rgba(16, 32, 48, 0.5)"/>
</svg>"##,
    )
    .expect("valid color icon");
    assert!(color.is_color);
    assert!(!color.animated);
    assert!(color.body.contains("#ff0080"));
    assert!(color.body.contains("#10203080"));

    let anim = admit_icon_svg(
        r#"<svg viewBox="0 0 24 24">
  <g>
    <circle cx="12" cy="12" r="8" fill="none" stroke="currentColor" stroke-dasharray="4 4">
      <animate values="2 6;6 2" attributeName="stroke-dasharray" dur="1.2s" repeatCount="indefinite"/>
      <set attributeName="opacity" to="0.5" begin="100ms" dur="indefinite"/>
    </circle>
    <animateTransform attributeName="transform" type="rotate" from="0 12 12" to="360 12 12" dur="1s" repeatCount="indefinite"/>
  </g>
</svg>"#,
    )
    .expect("valid SMIL icon");
    assert!(anim.animated);
    assert!(!anim.is_color);
}

#[test]
fn accepts_single_leading_bom_and_rejects_control_chars() {
    let bom = "\u{feff}<svg viewBox=\"0 0 16 16\"><circle cx=\"8\" cy=\"8\" r=\"4\"/></svg>";
    assert!(admit_icon_svg(bom).is_ok());

    let err_empty = admit_icon_svg("").expect_err("empty rejected");
    assert_eq!(err_empty.kind, SvgDiagnosticKind::Empty);

    let err_nul =
        admit_icon_svg("<svg viewBox=\"0 0 16 16\">\0<circle cx=\"8\" cy=\"8\" r=\"4\"/></svg>")
            .expect_err("NUL rejected");
    assert_eq!(err_nul.kind, SvgDiagnosticKind::MalformedXml);

    let err_ctrl =
        admit_icon_svg("<svg viewBox=\"0 0 16 16\">\x07<circle cx=\"8\" cy=\"8\" r=\"4\"/></svg>")
            .expect_err("control byte rejected");
    assert_eq!(err_ctrl.kind, SvgDiagnosticKind::MalformedXml);
}

#[test]
fn rejects_dtd_entity_expansion_cdata_and_non_xml_processing_instructions() {
    let prolog_cases = [
        r#"<!DOCTYPE svg><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<!DOCTYPE svg [<!ENTITY lol "lol"><!ENTITY lol2 "&lol;&lol;">]><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<!ENTITY x "y"><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><![CDATA[<script>alert(1)</script>]]><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<?xml-stylesheet type="text/xsl" href="https://evil.example/a.xsl"?><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<?xml-model href="https://evil.example/schema.rng"?><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<?php echo 1; ?><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<?xml version="1.0"?><?xml version="1.0"?><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<!-- comment --><?xml version="1.0"?><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><?xml version="1.0"?><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<?xml version="1.0" href="https://evil.example"?><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
        r#"<?xml encoding="UTF-8"?><svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#,
    ];
    for case in prolog_cases {
        let Err(err) = admit_icon_svg(case) else {
            panic!("expected prolog rejection for {case}");
        };
        assert_eq!(
            err.kind,
            SvgDiagnosticKind::DisallowedProlog,
            "case: {case} -> {err:?}"
        );
    }

    let entity_cases = [
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="&lol9;"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="&#106;avascript:alert(1)"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="&#x6a;avascript:alert(1)"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><title>&lol9;</title><path d="M0 0"/></svg>"#,
    ];
    for case in entity_cases {
        let Err(err) = admit_icon_svg(case) else {
            panic!("expected entity rejection for {case}");
        };
        assert_eq!(
            err.kind,
            SvgDiagnosticKind::DisallowedEntity,
            "case: {case} -> {err:?}"
        );
    }
}

#[test]
fn rejects_disallowed_and_namespace_prefixed_elements() {
    let cases = [
        r#"<svg viewBox="0 0 16 16"><script>alert(1)</script><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><SCRIPT>alert(1)</SCRIPT><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><g><svg:script>alert(1)</svg:script></g><path d="M0 0"/></svg>"#,
        r#"<svg:svg viewBox="0 0 16 16"><svg:path d="M0 0"/></svg:svg>"#,
        r#"<svg viewBox="0 0 16 16"><foreignObject width="16" height="16"/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><iframe src="https://evil.example"/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><xhtml:iframe/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><object/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><embed/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><image href="https://evil.example/a.png"/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><use xlink:href="https://evil.example/s.svg#x"/><path d="M0 0"/></svg>"#,
        r##"<svg viewBox="0 0 16 16"><use href="#x"/><path d="M0 0"/></svg>"##,
        r#"<svg viewBox="0 0 16 16"><style>path{fill:red}</style><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><filter id="f"/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><mask id="m"/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><clipPath id="c"/><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><svg viewBox="0 0 8 8"><path d="M0 0"/></svg></svg>"#,
        r#"<svg viewBox="0 0 16 16"><title><path d="M0 0"/></title><path d="M0 0"/></svg>"#,
    ];
    for case in cases {
        let Err(err) = admit_icon_svg(case) else {
            panic!("expected element rejection for {case}");
        };
        assert_eq!(
            err.kind,
            SvgDiagnosticKind::DisallowedElement,
            "case: {case} -> {err:?}"
        );
    }
}

#[test]
fn rejects_event_handlers_external_refs_and_css_bypasses() {
    let attr_cases = [
        r#"<svg viewBox="0 0 16 16" onload="alert(1)"><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" ONCLICK="alert(1)"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" svg:onload="alert(1)"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" xlink:href="https://evil.example/x"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" href="https://evil.example/x"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" src="https://evil.example/x"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" data="https://evil.example/x"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" filter="none"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" clip-path="none"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" mask="none"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" marker-end="none"/></svg>"#,
    ];
    for case in attr_cases {
        let Err(err) = admit_icon_svg(case) else {
            panic!("expected attr rejection for {case}");
        };
        assert_eq!(
            err.kind,
            SvgDiagnosticKind::DisallowedAttribute,
            "case: {case} -> {err:?}"
        );
    }

    let ref_cases = [
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" fill="url(#grad)"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="u r l (https://evil.example)"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="javascript:alert(1)"/></svg>"#,
        "<?xml version=\"1.0\"?><svg viewBox=\"0 0 16 16\"><path d=\"M0 0\" aria-label=\"java\tscript:alert(1)\"/></svg>",
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="vbscript:msgbox(1)"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="data:image/svg+xml;base64,PHN2Zz4="/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="http://evil.example/x"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" aria-label="file:///etc/passwd"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" style="fill: expression(alert(1))"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" style="@import 'evil.css'"/></svg>"#,
    ];
    for case in ref_cases {
        let Err(err) = admit_icon_svg(case) else {
            panic!("expected ref rejection for {case}");
        };
        assert_eq!(
            err.kind,
            SvgDiagnosticKind::DisallowedReference,
            "case: {case} -> {err:?}"
        );
    }

    let css_escape = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" style="fill: \75rl(#x)"/></svg>"#,
    )
    .expect_err("CSS backslash escape rejected");
    assert_eq!(css_escape.kind, SvgDiagnosticKind::DisallowedCssProperty);

    let css_prop = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" style="position: fixed"/></svg>"#,
    )
    .expect_err("arbitrary CSS property rejected");
    assert_eq!(css_prop.kind, SvgDiagnosticKind::DisallowedCssProperty);
}

#[test]
fn rejects_malformed_xml_without_hanging() {
    let malformed = [
        r#"<path a">b">"#,
        r#"<svg viewBox="0 0 16 16"><path a">b"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d=M0 0/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path "x"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0<0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path / d="M0 0"/></svg>"#,
        r#"<>"#,
        r#"</>"#,
        r#"<!-- unterminated"#,
        r#"<!-- bad -- comment --><svg viewBox="0 0 16 16"><path d="M0 0"/></svg>"#,
        r#"<?xml version="1.0""#,
        r#"<svg viewBox="0 0 16 16"><g><path d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0"/></svg><path d="M0 0"/>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0" d="M1 1"/></svg>"#,
    ];
    for case in malformed {
        let Err(err) = admit_icon_svg(case) else {
            panic!("expected malformed rejection for {case}");
        };
        assert_eq!(
            err.kind,
            SvgDiagnosticKind::MalformedXml,
            "case: {case} -> {err:?}"
        );
    }

    let empty_geom =
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"/>"#).expect_err("zero shapes rejected");
    assert_eq!(empty_geom.kind, SvgDiagnosticKind::InvalidValue);
}

#[test]
fn enforces_hard_limits_and_custom_limits() {
    let limits = SvgLimits {
        max_svg_bytes: 200,
        max_depth: 3,
        max_elements: 4,
        max_shapes: 2,
        max_layers: 1,
        max_animations: 1,
        max_attrs_per_tag: 3,
        max_path_bytes: 16,
        max_path_commands: 3,
        max_transform_ops: 2,
        ..SvgLimits::DEFAULT_ICON
    };

    let big = format!(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0{}"/></svg>"#,
        " ".repeat(200)
    );
    let e = sanitize_svg(&big, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("byte limit"));

    let deep = r#"<svg viewBox="0 0 16 16"><g><g><g><path d="M0 0"/></g></g></g></svg>"#;
    let e = sanitize_svg(deep, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("depth limit"));

    let many_els = r#"<svg viewBox="0 0 16 16"><g/><g/><g/><path d="M0 0"/></svg>"#;
    let e = sanitize_svg(many_els, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("element limit"));

    let many_shapes =
        r#"<svg viewBox="0 0 16 16"><path d="M0 0"/><path d="M1 1"/><path d="M2 2"/></svg>"#;
    let e = sanitize_svg(many_shapes, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("shape limit"));

    let many_layers = r#"<svg viewBox="0 0 16 16"><g opacity="0.5"><g opacity="0.5"><path d="M0 0"/></g></g></svg>"#;
    let e = sanitize_svg(many_layers, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("opacity layer limit"));

    let many_attrs = r#"<svg viewBox="0 0 16 16"><rect x="1" y="1" width="2" height="2"/></svg>"#;
    let e = sanitize_svg(many_attrs, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("too many attributes"));

    let long_path = r#"<svg viewBox="0 0 16 16"><path d="M0 0 L10 10 L20 20"/></svg>"#;
    let e = sanitize_svg(long_path, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("path data exceeds"));

    let many_cmds = r#"<svg viewBox="0 0 16 16"><path d="M0 0L1 1L2 2Z"/></svg>"#;
    let e = sanitize_svg(many_cmds, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("command limit"));

    let many_ops = r#"<svg viewBox="0 0 16 16"><path d="M0 0" transform="translate(1) scale(2) rotate(3)"/></svg>"#;
    let e = sanitize_svg(many_ops, &limits).unwrap_err();
    assert_eq!(e.kind, SvgDiagnosticKind::LimitExceeded);
    assert!(e.message.contains("too many transform"));

    let default_big = format!(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0{}"/></svg>"#,
        " ".repeat(SvgLimits::MAX_SVG_BYTES),
    );
    assert_eq!(
        admit_icon_svg(&default_big).unwrap_err().kind,
        SvgDiagnosticKind::LimitExceeded
    );
}
#[test]
fn inline_style_overrides_presentation_attrs_without_duplicates_and_last_decl_wins() {
    // Shape: style before fill, fill before style, and duplicate declarations inside style.
    let style_first = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16"><path d="M0 0h9" style="fill:#f00" fill="#0f0"/></svg>"##,
    )
    .expect("style before presentation attr");
    assert_eq!(
        style_first.body.matches("fill=").count(),
        1,
        "body: {}",
        style_first.body
    );
    assert!(
        style_first.body.contains(r##"fill="#f00""##),
        "style must beat fill: {}",
        style_first.body
    );
    let rewrapped = format!(r#"<svg viewBox="0 0 16 16">{}</svg>"#, style_first.body);
    assert_eq!(
        admit_icon_svg(&rewrapped)
            .expect("re-sanitize idempotent")
            .body,
        style_first.body
    );

    let attr_first = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16"><path d="M0 0h9" fill="#0f0" style="fill:#f00"/></svg>"##,
    )
    .expect("presentation attr before style");
    assert_eq!(attr_first.body, style_first.body);

    let last_wins = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16"><path d="M0 0h9" style="fill:#f00;fill:#0f0"/></svg>"##,
    )
    .expect("duplicate style declaration");
    assert_eq!(last_wins.body.matches("fill=").count(), 1);
    assert!(
        last_wins.body.contains(r##"fill="#0f0""##),
        "last decl must win: {}",
        last_wins.body
    );

    // `display:inline` inside style cancels an earlier `display="none"` presentation attr.
    let disp = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0h9" display="none" style="display:inline"/></svg>"#,
    )
    .expect("style display:inline overrides display=none");
    assert!(!disp.body.contains("display="), "body: {}", disp.body);

    // Root <svg> and <g> obey the exact same precedence regardless of attr order.
    let root_a = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16" style="fill:#111" fill="#222"><path d="M0 0h4"/></svg>"##,
    )
    .expect("root style before fill");
    let root_b = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16" fill="#222" style="fill:#111"><path d="M0 0h4"/></svg>"##,
    )
    .expect("root fill before style");
    assert_eq!(root_a.body, root_b.body);
    assert_eq!(root_a.body.matches("fill=").count(), 1);
    assert!(root_a.body.contains(r##"fill="#111""##));
    let root_re = format!(r#"<svg viewBox="0 0 16 16">{}</svg>"#, root_a.body);
    assert_eq!(
        admit_icon_svg(&root_re).expect("root re-sanitize").body,
        root_a.body
    );

    let grp_a = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16"><g style="stroke:#abc;stroke:#def" stroke="#000"><path d="M0 0h4"/></g></svg>"##,
    )
    .expect("group style before stroke");
    let grp_b = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16"><g stroke="#000" style="stroke:#abc;stroke:#def"><path d="M0 0h4"/></g></svg>"##,
    )
    .expect("group stroke before style");
    assert_eq!(grp_a.body, grp_b.body);
    assert_eq!(grp_a.body.matches("stroke=").count(), 1);
    assert!(grp_a.body.contains(r##"stroke="#def""##));
}

#[test]
fn validates_path_coordinates_relative_accumulation_arc_flags_implicit_segments_and_points() {
    // Valid compact SVG path forms: adjacent arc flags, sign runs, adjacent decimals, implicit L.
    assert!(
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M0 0 a 5 5 0 015 5"/></svg>"#).is_ok()
    );
    assert!(admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M.5.5L1-2 3 4z"/></svg>"#).is_ok());

    // Extreme and non-finite path coordinates rejected.
    let huge = admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M0 0 L9e9 0"/></svg>"#)
        .expect_err("9e9 rejected");
    assert_eq!(huge.kind, SvgDiagnosticKind::LimitExceeded);

    let inf = admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M0 0 L1e9999999999 0"/></svg>"#)
        .expect_err("1e9999999999 rejected");
    assert_eq!(inf.kind, SvgDiagnosticKind::LimitExceeded);

    // Accumulated relative path positions exceeding ±max_coord rejected.
    let accum =
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M0 0 l 3000 0 l 3000 0"/></svg>"#)
            .expect_err("accumulated relative overflow rejected");
    assert_eq!(accum.kind, SvgDiagnosticKind::LimitExceeded);

    // Control points exceeding ±max_coord rejected.
    let ctrl =
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M2000 0 c 3000 0 0 0 1 0"/></svg>"#)
            .expect_err("cubic control point overflow rejected");
    assert_eq!(ctrl.kind, SvgDiagnosticKind::LimitExceeded);

    // Implicit repeated segments count toward max_path_commands.
    let tight = SvgLimits {
        max_path_commands: 3,
        ..SvgLimits::DEFAULT_ICON
    };
    let implicit_over = sanitize_svg(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0 1 1 2 2 3 3"/></svg>"#,
        &tight,
    )
    .expect_err("4 implicit segments exceed cap 3");
    assert_eq!(implicit_over.kind, SvgDiagnosticKind::LimitExceeded);

    // Malformed path syntax rejected.
    for bad in [
        r#"<svg viewBox="0 0 16 16"><path d="L1 1"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0 a 5 5 0 2 0 5 5"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0 Z 1 1"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0 L1e 2"/></svg>"#,
    ] {
        assert!(admit_icon_svg(bad).is_err(), "expected rejection for {bad}");
    }

    // Polyline/polygon points coordinate cap enforced.
    let pts = admit_icon_svg(r#"<svg viewBox="0 0 16 16"><polyline points="1e38 0 1 1"/></svg>"#)
        .expect_err("points 1e38 rejected");
    assert_eq!(pts.kind, SvgDiagnosticKind::LimitExceeded);
}

#[test]
fn validates_metadata_attrs_nesting_wrapper_limits_output_cap_and_strict_scanner() {
    // B3: <title> and <desc> fail closed on forbidden or disallowed attributes.
    let title_xss = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><title onclick="alert(1)" xlink:href="javascript:alert(1)">t</title><path d="M0 0"/></svg>"#,
    )
    .expect_err("title onclick rejected");
    assert_eq!(title_xss.kind, SvgDiagnosticKind::DisallowedAttribute);

    let desc_bad = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><desc unknown="x">d</desc><path d="M0 0"/></svg>"#,
    )
    .expect_err("desc unknown attr rejected");
    assert_eq!(desc_bad.kind, SvgDiagnosticKind::DisallowedAttribute);

    assert!(
        admit_icon_svg(
            r#"<svg viewBox="0 0 16 16"><title id="t" lang="en" data-k="v">ok</title><path d="M0 0"/></svg>"#,
        )
        .is_ok()
    );

    // #6: Tiny floats stay compact in scientific notation and max_output_bytes is enforced.
    let tiny =
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"><circle cx="1e-40" cy="0" r="1"/></svg>"#)
            .expect("tiny float admitted");
    assert!(
        tiny.body.len() < 80,
        "1e-40 must not expand to 40+ zeros: {}",
        tiny.body
    );

    let tiny_out = SvgLimits {
        max_output_bytes: 16,
        ..SvgLimits::DEFAULT_ICON
    };
    let over_out = sanitize_svg(
        r#"<svg viewBox="0 0 16 16"><rect x="1" y="1" width="10" height="10"/></svg>"#,
        &tiny_out,
    )
    .expect_err("output byte cap enforced");
    assert_eq!(over_out.kind, SvgDiagnosticKind::LimitExceeded);

    // #7: viewBox centering overflow rejected.
    let vb_over = admit_icon_svg(r#"<svg viewBox="-4000 0 100 4000"><path d="M0 0"/></svg>"#)
        .expect_err("centering tx = 4000 + 1950 > 4096 rejected");
    assert_eq!(vb_over.kind, SvgDiagnosticKind::LimitExceeded);

    // #7: Wrapper <g> counts toward max_depth and root opacity < 1 counts toward max_layers.
    let depth_lim = SvgLimits {
        max_depth: 2,
        ..SvgLimits::DEFAULT_ICON
    };
    assert_eq!(
        sanitize_svg(
            r#"<svg viewBox="0 0 16 16" fill="none"><g><path d="M0 0"/></g></svg>"#,
            &depth_lim,
        )
        .unwrap_err()
        .kind,
        SvgDiagnosticKind::LimitExceeded
    );
    let layer_lim = SvgLimits {
        max_layers: 1,
        ..SvgLimits::DEFAULT_ICON
    };
    assert_eq!(
        sanitize_svg(
            r#"<svg viewBox="0 0 16 16" opacity="0.5"><g opacity="0.5"><path d="M0 0"/></g></svg>"#,
            &layer_lim,
        )
        .unwrap_err()
        .kind,
        SvgDiagnosticKind::LimitExceeded
    );

    // #7: Invalid child elements inside shapes and animations rejected.
    assert_eq!(
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M0 0"><rect x="0" y="0" width="2" height="2"/></path></svg>"#)
            .unwrap_err()
            .kind,
        SvgDiagnosticKind::DisallowedElement
    );
    assert_eq!(
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M0 0"><animate attributeName="opacity" to="0" dur="1s"><rect x="0" y="0" width="1" height="1"/></animate></path></svg>"#)
            .unwrap_err()
            .kind,
        SvgDiagnosticKind::DisallowedElement
    );

    // #7: Comments cannot split tag names or sit inside tags/attrs; attrs need whitespace.
    for bad in [
        r#"<svg viewBox="0 0 16 16"><pa<!-- x -->th d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path <!-- x --> d="M0 0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0<!-- x -->0"/></svg>"#,
        r#"<svg viewBox="0 0 16 16"><path d="M0 0"fill="none"/></svg>"#,
    ] {
        let Err(err) = admit_icon_svg(bad) else {
            panic!("expected malformed rejection for {bad}");
        };
        assert_eq!(
            err.kind,
            SvgDiagnosticKind::MalformedXml,
            "case: {bad} -> {err:?}"
        );
    }
}
#[test]
fn rejects_chained_and_nested_transform_amplification_reflected_quad_and_bad_meta_xml_space() {
    // Chained scale ops in one transform attribute exceed combined scale bound (256x).
    let chained = admit_icon_svg(
        r##"<svg viewBox="0 0 16 16"><path d="M0 0 C4 0 4 4 8 4" stroke="#f00" stroke-dasharray="1 1" transform="scale(64) scale(64) scale(64) scale(64)"/></svg>"##,
    )
    .expect_err("chained scale(64)^4 rejected");
    assert_eq!(chained.kind, SvgDiagnosticKind::LimitExceeded);

    // Intermediate spike cannot hide behind a trailing downscale.
    let spike = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0h4" transform="scale(64) scale(64) scale(0.001)"/></svg>"#,
    )
    .expect_err("intermediate scale spike rejected");
    assert_eq!(spike.kind, SvgDiagnosticKind::LimitExceeded);

    // Nested group transforms accumulate scale.
    let nested = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><g transform="scale(32)"><g transform="scale(32)"><path d="M0 0h4"/></g></g></svg>"#,
    )
    .expect_err("nested scale(32)*scale(32) rejected");
    assert_eq!(nested.kind, SvgDiagnosticKind::LimitExceeded);

    // Sibling groups do not leak CTM to each other; valid scale stays accepted.
    assert!(
        admit_icon_svg(
            r#"<svg viewBox="0 0 16 16"><g transform="scale(32)"><path d="M0 0h1"/></g><g transform="scale(32)"><path d="M0 0h1"/></g></svg>"#,
        )
        .is_ok()
    );

    // Smooth quadratic T/t reflected control point amplification is bounded by ±max_coord.
    assert!(
        admit_icon_svg(r#"<svg viewBox="0 0 16 16"><path d="M0 8 Q4 2 8 8 T16 8"/></svg>"#).is_ok()
    );
    let quad_grow = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><path d="M0 0 Q1000 0 1500 0 T0 0 T1500 0 T0 0"/></svg>"#,
    )
    .expect_err("reflected T control point exceeds ±max_coord");
    assert_eq!(quad_grow.kind, SvgDiagnosticKind::LimitExceeded);

    // <title>/<desc> xml:space validates value strictly.
    assert!(
        admit_icon_svg(
            r#"<svg viewBox="0 0 16 16"><title xml:space="preserve">ok</title><path d="M0 0"/></svg>"#,
        )
        .is_ok()
    );
    let bad_space = admit_icon_svg(
        r#"<svg viewBox="0 0 16 16"><title xml:space="bogus">no</title><path d="M0 0"/></svg>"#,
    )
    .expect_err("invalid xml:space on <title> rejected");
    assert_eq!(bad_space.kind, SvgDiagnosticKind::InvalidValue);
}

#[test]
fn swar_eq_byte_is_strictly_carry_free_across_lanes() {
    let probes = [
        0x00u8, 0x01, 0x02, b'"', b'&', b'\'', b'<', b'>', 0x7e, 0x7f, 0x80, 0x81, 0xfe, 0xff,
    ];
    for target in probes {
        for fill in probes {
            if fill == target {
                continue;
            }
            for lane in 0..8usize {
                let mut buf = [fill; 8];
                buf[lane] = target;
                let mask = eq_byte(u64::from_le_bytes(buf), target);
                assert_eq!(
                    mask,
                    0x80u64 << (lane * 8),
                    "target={target:#x} fill={fill:#x} lane={lane}"
                );
            }
            assert_eq!(eq_byte(u64::from_le_bytes([fill; 8]), target), 0);
        }
        assert_eq!(
            eq_byte(u64::from_le_bytes([target; 8]), target),
            0x8080_8080_8080_8080
        );
    }
}

#[test]
fn swar_attr_scan_boundary_sweeps_quotes_entities_and_error_precedence() {
    for quote in ['"', '\''] {
        for len in 0..=24usize {
            let pad = "a".repeat(len);
            let plain_doc = format!("<path d={quote}{pad}{quote}/>");
            let mut attrs = Vec::new();
            let mut scanner = Scanner::new(&plain_doc, 4);
            match scanner.next_token(&mut attrs) {
                Ok(Some(Token::Open {
                    name: "path",
                    self_closing: true,
                })) => {}
                other => panic!(
                    "unexpected plain token for len={len}: is_err={}",
                    other.is_err()
                ),
            }
            assert_eq!(attrs.len(), 1);
            assert_eq!(attrs[0].0, "d");
            assert!(
                matches!(attrs[0].1, Cow::Borrowed(_)),
                "plain attr must borrow for len={len}"
            );
            assert_eq!(attrs[0].1.as_ref(), pad.as_str());

            for suffix_len in [0usize, 1, 7, 8, 9] {
                let suffix = "b".repeat(suffix_len);
                let ent_doc = format!("<path d={quote}{pad}&amp;{suffix}{quote}/>");
                let mut ent_attrs = Vec::new();
                let mut ent_scanner = Scanner::new(&ent_doc, 4);
                match ent_scanner.next_token(&mut ent_attrs) {
                    Ok(Some(Token::Open {
                        name: "path",
                        self_closing: true,
                    })) => {}
                    other => panic!(
                        "unexpected entity token for len={len}: is_err={}",
                        other.is_err()
                    ),
                }
                assert!(matches!(ent_attrs[0].1, Cow::Owned(_)));
                let expected = format!("{pad}&{suffix}");
                assert_eq!(ent_attrs[0].1.as_ref(), expected.as_str());
            }

            // Raw '<' beats '&amp;' and disallowed '&bogus;' regardless of order or termination.
            for body in [
                format!("{pad}<&amp;"),
                format!("{pad}&amp;<"),
                format!("{pad}&bogus;<"),
                format!("{pad}<{pad}&amp;{quote}"),
                format!("{pad}&amp;{pad}<{quote}"),
            ] {
                let raw_lt_doc = format!("<path d={quote}{body}");
                let mut lt_attrs = Vec::new();
                let mut lt_scanner = Scanner::new(&raw_lt_doc, 4);
                let err = match lt_scanner.next_token(&mut lt_attrs) {
                    Err(err) => err,
                    Ok(_) => panic!("expected RawLt for quote={quote} body={body:?}"),
                };
                assert_eq!(err.kind, SvgDiagnosticKind::MalformedXml);
                assert_eq!(err.element.as_deref(), Some("path"));
                assert_eq!(err.attribute.as_deref(), Some("d"));
                assert!(err.message.contains("unescaped '<'"), "got {}", err.message);
            }

            // Unterminated attribute with '&' reports unterminated before entity decode.
            for tail in ["&", "&amp;", "&foo;"] {
                let unterm_doc = format!("<path d={quote}{pad}{tail}");
                let mut u_attrs = Vec::new();
                let mut u_scanner = Scanner::new(&unterm_doc, 4);
                let err = match u_scanner.next_token(&mut u_attrs) {
                    Err(err) => err,
                    Ok(_) => panic!("expected unterminated for {unterm_doc:?}"),
                };
                assert_eq!(err.kind, SvgDiagnosticKind::MalformedXml);
                assert!(
                    err.message.contains("unterminated attribute"),
                    "got {}",
                    err.message
                );
            }

            // Disallowed entity fails once quote closes without '<'.
            let bad_ent_doc = format!("<path d={quote}{pad}&foo;{quote}/>");
            let mut e_attrs = Vec::new();
            let mut e_scanner = Scanner::new(&bad_ent_doc, 4);
            let err = match e_scanner.next_token(&mut e_attrs) {
                Err(err) => err,
                Ok(_) => panic!("expected disallowed entity for {bad_ent_doc:?}"),
            };
            assert_eq!(err.kind, SvgDiagnosticKind::DisallowedEntity);
        }
    }

    // Duplicate and attribute-limit diagnostics still fire before entity decoding.
    for (doc, max_attrs, kind, needle) in [
        (
            r#"<path d="x" d="&foo;"/>"#,
            4,
            SvgDiagnosticKind::MalformedXml,
            "duplicate attribute",
        ),
        (
            r#"<path d="&foo;"/>"#,
            0,
            SvgDiagnosticKind::LimitExceeded,
            "too many attributes",
        ),
    ] {
        let mut attrs = Vec::new();
        let mut scanner = Scanner::new(doc, max_attrs);
        let err = match scanner.next_token(&mut attrs) {
            Err(err) => err,
            Ok(_) => panic!("expected error for {doc}"),
        };
        assert_eq!(err.kind, kind);
        assert!(err.message.contains(needle), "got {}", err.message);
    }
}

#[test]
fn xml_byte_lut_preserves_name_stops_error_precedence_and_non_ascii_handling() {
    let mut attrs = Vec::new();
    for (doc, kind, needle) in [
        (
            r#"<path a">b">"#,
            SvgDiagnosticKind::MalformedXml,
            "expected '='",
        ),
        (
            r#"<path a@">b">"#,
            SvgDiagnosticKind::MalformedXml,
            r#"invalid attribute name "a@""#,
        ),
        (
            r#"<path a?b="1"/>"#,
            SvgDiagnosticKind::MalformedXml,
            r#"invalid attribute name "a?b""#,
        ),
        (
            r#"<path a/b="1"/>"#,
            SvgDiagnosticKind::MalformedXml,
            "expected '='",
        ),
        (
            r#"<path "x"/>"#,
            SvgDiagnosticKind::MalformedXml,
            r#"invalid attribute name """#,
        ),
        (
            "<café/>",
            SvgDiagnosticKind::MalformedXml,
            r#"invalid opening tag name "café""#,
        ),
        (
            r#"<path café="1"/>"#,
            SvgDiagnosticKind::MalformedXml,
            r#"invalid attribute name "café""#,
        ),
        (
            "</café>",
            SvgDiagnosticKind::MalformedXml,
            r#"invalid closing tag name "café""#,
        ),
        (
            r#"<?xml version="1.0" a?="1"?><svg/>"#,
            SvgDiagnosticKind::DisallowedProlog,
            "malformed XML declaration",
        ),
    ] {
        let mut scanner = Scanner::new(doc, 4);
        let err = match scanner.next_token(&mut attrs) {
            Err(err) => err,
            Ok(_) => panic!("expected error for {doc:?}"),
        };
        assert_eq!(err.kind, kind, "doc={doc:?} err={err:?}");
        assert!(
            err.message.contains(needle),
            "doc={doc:?} got {}",
            err.message
        );
    }

    // Form feed (0x0c) matches u8::is_ascii_whitespace in Scanner (rejected earlier by sanitize_svg).
    let mut ff_scanner = Scanner::new("<path a\x0c=\x0c\"café日本語\" b='café&amp;日本語'/>", 4);
    match ff_scanner.next_token(&mut attrs) {
        Ok(Some(Token::Open {
            name: "path",
            self_closing: true,
        })) => {}
        other => panic!("unexpected form-feed/utf8 token: is_err={}", other.is_err()),
    }
    assert!(matches!(attrs[0].1, Cow::Borrowed(_)));
    assert_eq!(attrs[0].1.as_ref(), "café日本語");
    assert!(matches!(attrs[1].1, Cow::Owned(_)));
    assert_eq!(attrs[1].1.as_ref(), "café&日本語");
}

#[test]
fn swar_escape_xml_attr_covers_all_five_special_bytes_at_every_lane() {
    let cases = [
        ('&', "&amp;"),
        ('<', "&lt;"),
        ('>', "&gt;"),
        ('"', "&quot;"),
        ('\'', "&apos;"),
    ];
    for (ch, esc) in cases {
        for base in [0usize, 8, 16] {
            for lane in 0..8usize {
                let prefix = "x".repeat(base + lane);
                let suffix = "y".repeat(7 - lane);
                let val = format!("{prefix}{ch}{suffix}");
                let mut out = String::new();
                emit_attrs(&mut out, &[("k", val)]);
                assert_eq!(out, format!(r#" k="{prefix}{esc}{suffix}""#));
            }
        }
    }
    let mut out = String::new();
    emit_attrs(
        &mut out,
        &[
            ("empty", String::new()),
            ("clean", "abcdefgh1234567890café".to_owned()),
            ("all", "&<>\"'\t\n\r\0".to_owned()),
        ],
    );
    assert_eq!(
        out,
        " empty=\"\" clean=\"abcdefgh1234567890café\" all=\"&amp;&lt;&gt;&quot;&apos;\t\n\r\0\""
    );
}
