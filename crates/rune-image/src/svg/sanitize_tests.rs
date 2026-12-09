#![forbid(unsafe_code)]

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
