use super::*;

#[test]
fn svg_validator_and_html_sanitizer_block_cdata_quote_swallowing() {
    let double_quote_poc = br#"<svg xmlns="http://www.w3.org/2000/svg"><text><![CDATA[a="]]></text><script>console.log("bypass")</script></svg>"#;
    let single_quote_poc = br#"<svg xmlns="http://www.w3.org/2000/svg"><text><![CDATA[a=']]></text><script>console.log('bypass')</script></svg>"#;
    let mixed_case_cdata = br#"<svg xmlns="http://www.w3.org/2000/svg"><text><![cdata[a="]]></text><foreignObject onload="x"/></svg>"#;
    let plain_cdata =
        br#"<svg xmlns="http://www.w3.org/2000/svg"><text><![CDATA[plain]]></text></svg>"#;
    let unclosed_cdata =
        br#"<svg xmlns="http://www.w3.org/2000/svg"><text><![CDATA[unclosed</svg>"#;
    let bogus_decl = br#"<svg><!a="><script>alert(1)</script>"></svg>"#;
    let element_decl = br#"<svg><!ELEMENT foo ANY></svg>"#;

    for payload in [
        double_quote_poc.as_slice(),
        single_quote_poc.as_slice(),
        mixed_case_cdata.as_slice(),
        plain_cdata.as_slice(),
        unclosed_cdata.as_slice(),
        bogus_decl.as_slice(),
        element_decl.as_slice(),
    ] {
        assert!(
            validate_svg_still(payload).is_err(),
            "expected validate_svg_still to reject {:?}",
            String::from_utf8_lossy(payload)
        );
    }

    // Defaults that must not move: clean static SVGs with XML prolog and comments stay valid.
    assert!(
        validate_svg_still(
            b"<?xml version=\"1.0\"?><!-- safe --><svg viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"/></svg>"
        )
        .is_ok()
    );

    // Every bundle SVG admission path rejects CDATA-smuggled SVGs: head_still, extra_assets, and
    // interactive support_files.
    let svg_asset = || NamedBytes {
        name: "xss.svg".to_owned(),
        media_type: "image/svg+xml".to_owned(),
        bytes: double_quote_poc.to_vec(),
    };
    let mut still_input = sample_input(false, None);
    still_input.viewports[0].head_still = Some(svg_asset());
    assert!(build_bundle(still_input).is_err());

    let mut extra_input = sample_input(false, None);
    extra_input
        .extra_assets
        .push((AssetRole::StillImage, svg_asset()));
    assert!(build_bundle(extra_input).is_err());

    let mut inter = sample_interactive(false, 64);
    inter.support_files.push(svg_asset());
    let inter_input = sample_input(false, Some(inter));
    assert!(build_bundle(inter_input).is_err());

    // HTML fragment sanitizer strips CDATA (closed, unclosed, and nested-reconstructed) without
    // quote swallowing, and still strips following active elements.
    let cleaned = sanitize_html_fragment(std::str::from_utf8(double_quote_poc).unwrap());
    assert!(
        !cleaned.to_ascii_lowercase().contains("<script"),
        "got: {cleaned}"
    );
    assert!(
        !cleaned.to_ascii_lowercase().contains("cdata"),
        "got: {cleaned}"
    );
    assert_eq!(
        sanitize_html_fragment("<div><![CDATA[a=\"]]><b>ok</b></div>"),
        "<div><b>ok</b></div>"
    );
    assert_eq!(
        sanitize_html_fragment("<div><![CDATA[unclosed<script>x()</script>"),
        "<div>"
    );
    assert_eq!(
        sanitize_html_fragment("<div><![CD<script></script>ATA[x]]>ok</div>"),
        "<div>ok</div>"
    );

    // Diff helpers skip CDATA strictly to `]]>` without letting `="` swallow later tags/text.
    assert_eq!(count_html_elements("<![CDATA[a=\"]]><p>hi</p>"), 1);
    assert_eq!(
        extract_visible_text_tokens("<![CDATA[a=\"]]><p>hi</p>"),
        vec!["hi".to_owned()]
    );
}
