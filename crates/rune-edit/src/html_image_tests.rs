use std::collections::HashMap;

use super::*;

fn pills_of(e: &TextEdit) -> Vec<(Range<usize>, String)> {
    e.pills().map(|(r, id)| (r, id.to_owned())).collect()
}

#[test]
fn round_trip_images_and_default_apis_unchanged() {
    let html = r#"<p>Look <img src="https://cdn.example/a.png" alt="chart"> and <span data-pill="user:1">@ada</span>!</p>"#;

    // Default `from_html` still drops `<img>` while keeping `<span data-pill>` (and collapses
    // adjacent HTML whitespace around the dropped tag to a single space).
    let def = TextEdit::from_html(html);
    assert_eq!(def.text, "Look and @ada!");
    assert_eq!(pills_of(&def), [(9..13, "user:1".to_owned())]);
    assert_eq!(def.to_html(), r#"<p>Look and <span data-pill="user:1">@ada</span>!</p>"#);

    // Opt-in image import + export round-trips `<img>` while non-image pills stay `<span data-pill>`.
    let mut store: HashMap<String, String> = HashMap::new();
    let mut next_id = 0usize;
    let edit = TextEdit::from_html_with_images(html, |src, alt| {
        next_id += 1;
        let id = format!("img:{next_id}");
        store.insert(id.clone(), src.to_owned());
        Some(HtmlPill::from_alt(id, alt))
    });
    assert_eq!(edit.text, "Look chart and @ada!");
    assert_eq!(pills_of(&edit), [(5..10, "img:1".to_owned()), (15..19, "user:1".to_owned())]);
    // Default `to_html` still emits `<span data-pill>` for every pill.
    assert_eq!(
        edit.to_html(),
        r#"<p>Look <span data-pill="img:1">chart</span> and <span data-pill="user:1">@ada</span>!</p>"#
    );
    let exported = edit.to_html_with_images(|id, label| {
        store.get(id).map(|src| HtmlImage::new(src).pill_alt(label))
    });
    assert_eq!(exported, html);

    // `HtmlOptions` builder parity for import, export, and selected export.
    let mut sel = TextEdit::from_html_with(
        &exported,
        HtmlOptions::new().import_images(|src, alt| {
            (src == "https://cdn.example/a.png").then(|| HtmlPill::from_alt("img:1", alt))
        }),
    );
    assert_eq!((sel.text.as_str(), pills_of(&sel)), (edit.text.as_str(), pills_of(&edit)));
    assert_eq!(
        sel.to_html_with(HtmlOptions::new().export_images(|id, label| {
            store.get(id).map(|src| HtmlImage::new(src).pill_alt(label))
        })),
        html
    );
    sel.set_selection(5, 10);
    assert_eq!(sel.selected_html(), r#"<p><span data-pill="img:1">chart</span></p>"#);
    let expected_sel = r#"<p><img src="https://cdn.example/a.png" alt="chart"></p>"#;
    assert_eq!(
        sel.selected_html_with_images(|id, label| store.get(id).map(|src| HtmlImage::new(src).pill_alt(label))),
        expected_sel
    );
    assert_eq!(
        sel.selected_html_with(HtmlOptions::new().export_images(|id, label| {
            store.get(id).map(|src| HtmlImage::new(src).pill_alt(label))
        })),
        expected_sel
    );
}

#[test]
fn export_filters_unsafe_and_empty_image_sources() {
    let mut e = TextEdit::new("").rich();
    e.insert_pill("img:1", "pic");

    for bad in [
        "",
        "   \t\n ",
        "\0\x01",
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "  java\tscript:alert(1)",
        "java\nscript:alert(1)",
        "\x01java\rscript:alert(1)",
        "vbscript:msgbox(1)",
        "VB\tScript:x",
    ] {
        let out = e.to_html_with_images(|_, label| Some(HtmlImage::new(bad).pill_alt(label)));
        assert_eq!(out, r#"<p><span data-pill="img:1">pic</span></p>"#, "bad src {bad:?}");
    }

    for good in [
        "https://example.com/a.png",
        "http://example.com/a.png",
        "data:image/png;base64,AAAA",
        "blob:https://example.com/123",
        "cid:part-1",
        "/assets/logo.svg",
        "images/cat.webp",
        "javascriptx:custom-scheme",
    ] {
        let out = e.to_html_with_images(|_, label| Some(HtmlImage::new(good).pill_alt(label)));
        assert_eq!(out, format!(r#"<p><img src="{good}" alt="pic"></p>"#), "good src {good:?}");
    }
}

#[test]
fn options_allow_color_with_images_and_const_debug() {
    const CONST_OPTS: HtmlOptions = HtmlOptions::new().allow_color(true).keep_pills(false);
    let debug = format!("{CONST_OPTS:?}");
    assert!(debug.contains("allow_color: true") && debug.contains("keep_pills: Some(false)"));
    assert!(debug.contains("has_import_image: false"));
    assert_eq!(format!("{:?}", HtmlOptions::default()), format!("{:?}", HtmlOptions::new()));

    let html = r#"<p><span style="color:#d93025">red</span> <img src="a.png" alt="dot"></p>"#;
    let colored = TextEdit::from_html_with(
        html,
        HtmlOptions::new()
            .allow_color(true)
            .import_images(|_, alt| Some(HtmlPill::from_alt("img:dot", alt))),
    );
    assert_eq!(colored.text, "red dot");
    assert!(colored.marks().iter().any(|m| m.mark == Mark::Color("#d93025".into())));
    assert_eq!(pills_of(&colored), [(4..7, "img:dot".to_owned())]);

    let uncolored = TextEdit::from_html_with(
        html,
        HtmlOptions::new()
            .allow_color(false)
            .import_images(|_, alt| Some(HtmlPill::from_alt("img:dot", alt))),
    );
    assert_eq!(uncolored.text, "red dot");
    assert!(uncolored.marks().iter().all(|m| m.mark.color_hex().is_none()));
    assert_eq!(pills_of(&uncolored), [(4..7, "img:dot".to_owned())]);
}

#[test]
fn missing_empty_multiline_alt_and_fallback_label_handling() {
    // `HtmlPill::new` and `HtmlPill::from_alt` normalize labels on construction.
    assert_eq!(HtmlPill::new("img:e", "").label(), IMAGE_FALLBACK_LABEL);
    assert_eq!(HtmlPill::new("img:c", "a\nb\rc\td\u{2028}e\u{2029}f").label(), "a b c d e f");
    assert_eq!(HtmlPill::from_alt("img:m", Some("x\ny")).label(), "x y");

    let mut seen = Vec::new();
    let html = concat!(
        r#"<p><img src="  no-alt.png  ">"#,
        r#"<img src="empty-alt.png" alt="">"#,
        r#"<img src="empty-pill.png" alt="ignored">"#,
        r#"<img src="multi.png" alt="a&#10;b&#13;c&#9;d"#,
        "\u{2028}e\u{2029}f\">",
        r#"<img alt="no-src">"#,
        r#"<img src="   &#9;  " alt="blank-src"></p>"#,
    );

    let edit = TextEdit::from_html_with_images(html, |src, alt| {
        seen.push((src.to_owned(), alt.map(str::to_owned)));
        match src {
            "empty-pill.png" => Some(HtmlPill::new("img:empty", "")),
            _ => Some(HtmlPill::from_alt(format!("img:{src}"), alt)),
        }
    });

    // Missing and whitespace-only `src` never invoke the callback; valid `src` is ASCII-trimmed.
    assert_eq!(
        seen,
        [
            ("no-alt.png".to_owned(), None),
            ("empty-alt.png".to_owned(), Some(String::new())),
            ("empty-pill.png".to_owned(), Some("ignored".to_owned())),
            ("multi.png".to_owned(), Some("a\nb\rc\td\u{2028}e\u{2029}f".to_owned())),
        ]
    );
    assert!(!edit.text.contains('\n'));
    assert_eq!(
        edit.text,
        format!("{IMAGE_FALLBACK_LABEL}{IMAGE_FALLBACK_LABEL}{IMAGE_FALLBACK_LABEL}a b c d e f")
    );
    let pills = pills_of(&edit);
    assert_eq!(pills.len(), 4);
    assert_eq!(&edit.text[pills[0].0.clone()], IMAGE_FALLBACK_LABEL);
    assert_eq!(&edit.text[pills[1].0.clone()], IMAGE_FALLBACK_LABEL);
    assert_eq!(&edit.text[pills[2].0.clone()], IMAGE_FALLBACK_LABEL);
    assert_eq!(&edit.text[pills[3].0.clone()], "a b c d e f");

    // `pill_alt` omits `alt` for `IMAGE_FALLBACK_LABEL`, while `.alt("")` keeps explicit `alt=""`.
    let exported = edit.to_html_with_images(|id, label| match id {
        "img:no-alt.png" => Some(HtmlImage::new("no-alt.png").pill_alt(label)),
        "img:empty-alt.png" => Some(HtmlImage::new("empty-alt.png").alt("")),
        "img:empty" => Some(HtmlImage::new("empty-pill.png").pill_alt(label)),
        "img:multi.png" => Some(HtmlImage::new("multi.png").pill_alt(label)),
        _ => None,
    });
    assert_eq!(
        exported,
        concat!(
            r#"<p><img src="no-alt.png">"#,
            r#"<img src="empty-alt.png" alt="">"#,
            r#"<img src="empty-pill.png">"#,
            r#"<img src="multi.png" alt="a b c d e f"></p>"#,
        )
    );
}

#[test]
fn quote_aware_tag_scan_and_attribute_escaping_round_trip() {
    let html = concat!(
        r#"<p><img src="a.png" alt="x > y &amp; &quot;z&quot;">"#,
        r#" <img src = 'b.png' alt = '1 > 0' />"#,
        r#" <img style="color:#d93025" src="c.png" alt="c">plain</p>"#,
    );
    let mut srcs = Vec::new();
    let edit = TextEdit::from_html_with_images(html, |src, alt| {
        srcs.push((src.to_owned(), alt.map(str::to_owned)));
        Some(HtmlPill::from_alt(format!("img:{src}"), alt))
    });
    assert_eq!(
        srcs,
        [
            ("a.png".to_owned(), Some(r#"x > y & "z""#.to_owned())),
            ("b.png".to_owned(), Some("1 > 0".to_owned())),
            ("c.png".to_owned(), Some("c".to_owned())),
        ]
    );
    assert_eq!(edit.text, "x > y & \"z\" 1 > 0 cplain");
    // `style` on `<img>` must never leak onto subsequent text.
    assert!(edit.marks().iter().all(|m| m.mark.color_hex().is_none()));

    // Verify `escape_html_attr`: `&`, `<`, `>`, `"`, `'`, NUL stripped, `\t`/`\r`/`\n` encoded.
    let mut esc = TextEdit::new("").rich();
    esc.insert_pill("img:x", "label");
    let raw_src = "https://ex.test/p?a=1&b='2'\"<3>\0\t\r\n";
    let raw_alt = "A & <B> > \"C\" 'D'\0\t\r\n";
    let exported = esc.to_html_with_images(|_, _| Some(HtmlImage::new(raw_src).alt(raw_alt)));
    assert_eq!(
        exported,
        concat!(
            r#"<p><img src="https://ex.test/p?a=1&amp;b=&#39;2&#39;&quot;&lt;3&gt;&#9;&#13;&#10;""#,
            r#" alt="A &amp; &lt;B&gt; &gt; &quot;C&quot; &#39;D&#39;&#9;&#13;&#10;"></p>"#,
        )
    );
    assert!(!exported.contains('\0') && !exported.contains('\n'));

    let mut decoded_alt = None;
    let _ = TextEdit::from_html_with_images(&exported, |_src, alt| {
        decoded_alt = alt.map(str::to_owned);
        Some(HtmlPill::from_alt("img:x", alt))
    });
    assert_eq!(decoded_alt.as_deref(), Some("A & <B> > \"C\" 'D'\t\r\n"));

    // Unquoted `src` with `/` path segments must not truncate at `/`; per HTML5 §13.2.5.38, a
    // trailing `/` immediately before `>` stays part of the unquoted value, while whitespace
    // before `/>` terminates the attribute.
    let mut unquoted = Vec::new();
    let _ = TextEdit::from_html_with_images(
        "<p><img src=images/photo.png alt=photo> <img src=https://example.com/a.png/> <img src=https://example.com/a.png /> <img src=images/photo.png/ alt=dir></p>",
        |src, alt| {
            unquoted.push((src.to_owned(), alt.map(str::to_owned)));
            Some(HtmlPill::from_alt("img:u", alt))
        },
    );
    assert_eq!(
        unquoted,
        [
            ("images/photo.png".to_owned(), Some("photo".to_owned())),
            ("https://example.com/a.png/".to_owned(), None),
            ("https://example.com/a.png".to_owned(), None),
            ("images/photo.png/".to_owned(), Some("dir".to_owned())),
        ]
    );
}

#[test]
fn block_br_pre_link_and_nested_pill_interactions() {
    let after_p = TextEdit::from_html_with_images(
        r#"<p>A</p><img src="a.png" alt="pic">"#,
        |_, alt| Some(HtmlPill::from_alt("img:1", alt)),
    );
    assert_eq!(after_p.text, "A\npic");
    assert_eq!(after_p.blocks(), &[Block::Paragraph, Block::Paragraph]);
    assert_eq!(pills_of(&after_p), [(2..5, "img:1".to_owned())]);

    let after_hr = TextEdit::from_html_with_images(
        r#"<hr><img src="a.png" alt="pic">"#,
        |_, alt| Some(HtmlPill::from_alt("img:1", alt)),
    );
    assert_eq!(after_hr.text, "\npic");
    assert_eq!(after_hr.blocks(), &[Block::Rule, Block::Paragraph]);
    assert_eq!(pills_of(&after_hr), [(1..4, "img:1".to_owned())]);

    // Empty closed `<pre></pre>` before `<img>` opens a fresh paragraph so the pill is kept.
    let after_empty_pre = TextEdit::from_html_with_images(
        r#"<pre></pre><img src="a.png" alt="x">"#,
        |_, alt| Some(HtmlPill::from_alt("img:1", alt)),
    );
    assert_eq!(after_empty_pre.text, "\nx");
    assert_eq!(after_empty_pre.blocks(), &[Block::Code, Block::Paragraph]);
    assert_eq!(pills_of(&after_empty_pre), [(1..2, "img:1".to_owned())]);

    let with_br = TextEdit::from_html_with_images(
        r#"<p>A<br><img src="a.png" alt="pic"></p>"#,
        |_, alt| Some(HtmlPill::from_alt("img:1", alt)),
    );
    assert_eq!((with_br.text.as_str(), with_br.soft_breaks()), ("A\npic", &[1][..]));
    assert_eq!(pills_of(&with_br), [(2..5, "img:1".to_owned())]);
    assert_eq!(
        with_br.to_html_with_images(|_, label| Some(HtmlImage::new("a.png").pill_alt(label))),
        r#"<p>A<br><img src="a.png" alt="pic"></p>"#
    );

    let skipped_br = TextEdit::from_html_with_images(r#"<p>A<br><img src="skip.png"></p>"#, |_, _| None);
    assert_eq!((skipped_br.text.as_str(), skipped_br.soft_breaks()), ("A", &[][..]));

    // `<img>` inside `<pre>` or active `<span data-pill>` never invokes `import_image`.
    let mut calls = 0usize;
    let blocked = TextEdit::from_html_with_images(
        r#"<pre><img src="a.png" alt="x">code</pre><p><span data-pill="outer">hi <img src="b.png" alt="y"></span></p>"#,
        |_, alt| {
            calls += 1;
            Some(HtmlPill::from_alt("img:bad", alt))
        },
    );
    assert_eq!((calls, blocked.text.as_str()), (0, "code\nhi "));
    assert_eq!(pills_of(&blocked), [(5..8, "outer".to_owned())]);

    // Enclosing marks (`<a href>`, `<strong>`, `<em>`) wrap exported `<img>` in canonical order.
    let linked = TextEdit::from_html_with_images(
        r#"<p><a href="https://example.com"><em><strong><img src="a.png" alt="logo"></strong></em></a></p>"#,
        |_, alt| Some(HtmlPill::from_alt("img:logo", alt)),
    );
    assert_eq!(
        linked.to_html_with_images(|_, label| Some(HtmlImage::new("a.png").pill_alt(label))),
        r#"<p><a href="https://example.com"><strong><em><img src="a.png" alt="logo"></em></strong></a></p>"#
    );
}

#[test]
fn paste_html_with_images_keep_pills_and_undo() {
    let clip = r#"<p><span data-pill="forged">@spoof</span> <img src="https://cdn.example/x.png" alt="photo"></p>"#;

    let mut external = TextEdit::new("Hi ").rich();
    external.paste_html_with_images(clip, "@spoof photo", |_, alt| Some(HtmlPill::from_alt("img:1", alt)));
    assert_eq!(external.text, "Hi @spoof photo");
    assert_eq!(pills_of(&external), [(10..15, "img:1".to_owned())]);
    external.undo();
    assert_eq!(external.text, "Hi ");
    assert!(external.pills().next().is_none());

    let mut own = TextEdit::new("").rich();
    own.paste_html_with(
        clip,
        "@spoof photo",
        HtmlOptions::new()
            .keep_pills(true)
            .import_images(|_, alt| Some(HtmlPill::from_alt("img:1", alt))),
    );
    assert_eq!(own.text, "@spoof photo");
    assert_eq!(pills_of(&own), [(0..6, "forged".to_owned()), (7..12, "img:1".to_owned())]);

    let stripped = TextEdit::from_html_with(
        clip,
        HtmlOptions::new()
            .keep_pills(false)
            .import_images(|_, alt| Some(HtmlPill::from_alt("img:1", alt))),
    );
    assert_eq!(stripped.text, "@spoof photo");
    assert_eq!(pills_of(&stripped), [(7..12, "img:1".to_owned())]);

    let mut img_only = TextEdit::new("").rich();
    img_only.paste_html_with_images(r#"<img src="solo.png" alt="solo">"#, "solo", |_, alt| {
        Some(HtmlPill::from_alt("img:solo", alt))
    });
    assert_eq!(img_only.text, "solo");
    assert_eq!(pills_of(&img_only), [(0..4, "img:solo".to_owned())]);
}

#[test]
fn callbacks_skipped_for_secure_plain_budget_code_empty_and_partial_selection() {
    let img_html = r#"<p><img src="a.png" alt="pic"></p>"#;
    let mut import_calls = 0usize;

    let mut secure = TextEdit::new("").rich().secure();
    secure.paste_html_with_images(img_html, "plain", |_, alt| {
        import_calls += 1;
        Some(HtmlPill::from_alt("img:1", alt))
    });
    assert_eq!(secure.text, "plain");

    let mut plain_field = TextEdit::new("");
    plain_field.paste_html_with_images(img_html, "plain", |_, alt| {
        import_calls += 1;
        Some(HtmlPill::from_alt("img:1", alt))
    });
    assert_eq!(plain_field.text, "plain");

    let mut plain_no_fallback = TextEdit::new("");
    plain_no_fallback.paste_html_with_images(r#"<p><b>ok</b><img src="a.png" alt="pic"></p>"#, "", |_, alt| {
        import_calls += 1;
        Some(HtmlPill::from_alt("img:1", alt))
    });
    assert_eq!(plain_no_fallback.text, "ok");

    let mut budgeted = TextEdit::new("").rich().with_input_budget(InputBudget::chars(10));
    budgeted.paste_html_with_images(img_html, "plain", |_, alt| {
        import_calls += 1;
        Some(HtmlPill::from_alt("img:1", alt))
    });
    assert_eq!(budgeted.text, "plain");

    let mut code = TextEdit::from_parts("let x = 1;", vec![], vec![Block::Code]);
    code.set_caret(code.text.len());
    code.paste_html_with_images(img_html, " + 2", |_, alt| {
        import_calls += 1;
        Some(HtmlPill::from_alt("img:1", alt))
    });
    assert_eq!(code.text, "let x = 1; + 2");
    assert_eq!(import_calls, 0);

    let mut export_calls = 0usize;
    let mut edit = TextEdit::new("a ").rich();
    edit.insert_pill("img:1", "picture");
    edit.insert(" b");

    edit.set_caret(2);
    assert_eq!(
        edit.selected_html_with_images(|_, _| { export_calls += 1; Some(HtmlImage::new("a.png")) }),
        ""
    );

    // Direct partial range inside pill (`"ictur"`): pill is cut, callback must not run.
    edit.anchor = 3;
    edit.focus = 8;
    assert_eq!(
        edit.selected_html_with_images(|_, _| { export_calls += 1; Some(HtmlImage::new("a.png")) }),
        "<p>ictur</p>"
    );

    let mut secret = TextEdit::new("secret").secure();
    secret.set_selection(0, 6);
    assert_eq!(
        secret.selected_html_with_images(|_, _| { export_calls += 1; Some(HtmlImage::new("a.png")) }),
        ""
    );
    assert_eq!(
        secret.to_html_with_images(|_, _| { export_calls += 1; Some(HtmlImage::new("a.png")) }),
        "<p>secret</p>"
    );
    assert_eq!(export_calls, 0);
}

#[test]
fn quote_aware_tag_scan_is_linear_on_hostile_unclosed_quotes() {
    let n = 100_000;
    let cases = [
        r#"<img alt=""#.repeat(n),
        r#"<img alt=">"#.repeat(n),
        r#"<img alt=">" title=""#.repeat(n),
        r#"<img alt=">"#.to_owned() + &"<p>x</p>".repeat(n),
        r#"<img alt=">" title=""#.to_owned() + &"<p>x</p>".repeat(n),
        "<img src='a.png' alt='>".to_owned() + &"<p>x</p>".repeat(n),
    ];
    for html in &cases {
        let t = rune_core::time::now();
        let e = TextEdit::from_html_with_images(html, |src, alt| Some(HtmlPill::from_alt(src, alt)));
        let _ = e.to_html_with_images(|id, label| Some(HtmlImage::new(id).pill_alt(label)));
        assert!(t.elapsed().as_secs() < 10, "hostile input took {:?}", t.elapsed());
    }
}

#[test]
fn rawtext_tags_with_multibyte_utf8_and_prefix_lookalikes_never_panic_or_close_early() {
    let cases = [
        ("a<script>const s = 'é🚀漢';</script>b", "ab"),
        ("a<script>é</scripture>hidden</SCRIPT\t >b", "ab"),
        ("a<script>é</scripté>hidden</script>b", "ab"),
        ("a<script>é</script\u{00a0}>hidden</script>b", "ab"),
        ("a<style>/*é🚀*/</stylex>hidden</StYlE/>b", "ab"),
        ("a<head><title>café</title></header>hidden</HEAD foo>b", "ab"),
        ("a<script>é🚀", "a"),
        ("a<script>é</script", "a"),
        ("a<script>é</script   ", "a"),
        ("a<script>é</scripture>still", "a"),
        ("a<script/>b", "ab"),
        ("<script>é</script>", ""),
    ];
    for (html, expected) in cases {
        let edit = TextEdit::from_html(html);
        assert_eq!(edit.text, expected, "input: {html:?}");
    }
}

#[test]
fn pill_id_and_link_href_escape_control_chars_and_quotes_in_html_attributes() {
    let raw_href = "https://ex.test/p?a=1&b='2'\"<3>\0\t\r\n4";
    let raw_pill = "u:'1'\"<2>&\0\t\r\n";
    let edit = TextEdit::from_parts(
        "go @p",
        vec![
            MarkRange::new(0..2, Mark::Link(raw_href.to_owned())),
            MarkRange::new(3..5, Mark::Pill(raw_pill.to_owned())),
        ],
        vec![Block::Paragraph],
    );
    let exported = edit.to_html();
    assert_eq!(
        exported,
        concat!(
            r#"<p><a href="https://ex.test/p?a=1&amp;b=&#39;2&#39;&quot;&lt;3&gt;&#9;&#13;&#10;4">go</a> "#,
            r#"<span data-pill="u:&#39;1&#39;&quot;&lt;2&gt;&amp;&#9;&#13;&#10;">@p</span></p>"#,
        )
    );
    assert!(!exported.contains(['\0', '\t', '\r', '\n']));

    // `escape_html_attr` strips NUL and encodes `\t`/`\r`/`\n` plus HTML quotes and punctuation.
    let round = TextEdit::from_html(&exported);
    assert_eq!(round.text, "go @p");
    assert_eq!(
        round.marks(),
        &[
            MarkRange::new(0..2, Mark::Link("https://ex.test/p?a=1&b='2'\"<3>\t\r\n4".to_owned())),
            MarkRange::new(3..5, Mark::Pill("u:'1'\"<2>&\t\r\n".to_owned())),
        ]
    );
}

#[test]
fn self_closing_and_void_html_tags_do_not_leak_block_or_mark_state() {
    // Self-closing block tags leave subsequent text as plain paragraphs.
    for html in [
        "<pre/>plain",
        "<ul/>plain",
        "<ol/>plain",
        "<li/>plain",
        "<blockquote/>plain",
        "<h1/>plain",
        "<pre/><ul/><ol/><li/><blockquote/><h1/>plain",
    ] {
        let edit = TextEdit::from_html(html);
        assert_eq!(edit.blocks(), &[Block::Paragraph], "input: {html:?}");
        assert!(edit.marks().is_empty(), "input: {html:?}");
    }
    assert_eq!(TextEdit::from_html("<ul/><ul><li>item</li></ul>").blocks(), TextEdit::from_html("<ul><li>item</li></ul>").blocks());
    assert_eq!(TextEdit::from_html("<ol/><li>item</li>").blocks(), TextEdit::from_html("<li>item</li>").blocks());

    // Self-closing inline tags and styled void tags leak or suppress zero marks.
    for html in [
        "<b/>plain",
        r#"<a href="https://example.com"/>plain"#,
        r#"<span data-pill="x"/>plain"#,
        r#"<meta style="color:red">plain"#,
        r#"<input style="font-weight:bold"/>plain"#,
    ] {
        let edit = TextEdit::from_html(html);
        assert_eq!(edit.text, "plain", "input: {html:?}");
        assert!(edit.marks().is_empty(), "input: {html:?}");
    }

    // Styled `<hr>` emits a rule without leaking bold onto following text.
    let hr_styled = TextEdit::from_html(r#"<p>a</p><hr style="font-weight:bold"><p>b</p>"#);
    assert_eq!(hr_styled.blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);
    assert!(hr_styled.marks().is_empty());

    // Self-closing suppression inside `<b>` neither drops nor splits the enclosing `0..2` bold range.
    let unsplit = TextEdit::from_html(r#"<b>a<b style="font-weight:normal"/>b</b>"#);
    assert_eq!(unsplit.text, "ab");
    assert_eq!(unsplit.marks(), &[MarkRange::new(0..2, Mark::Bold)]);

    // Valid void tags (`<hr>`, `<hr/>`, `<br/>`, `<img/>`) keep existing behavior; `<hr/>` in `<pre>` is skipped.
    assert_eq!(TextEdit::from_html("<p>a</p><hr/><p>b</p>").blocks(), &[Block::Paragraph, Block::Rule, Block::Paragraph]);
    assert_eq!(TextEdit::from_html("<p>a<br/>b</p>").text, "a\nb");
    let pre_hr = TextEdit::from_html("<pre>a<hr/>b</pre>");
    assert_eq!(pre_hr.text, "ab");
    assert_eq!(pre_hr.blocks(), &[Block::Code]);
    let img = TextEdit::from_html_with_images(r#"<img src="https://example.com/a.png" alt="pic"/>"#, |_, alt| {
        Some(HtmlPill::from_alt("img:1", alt))
    });
    assert_eq!(pills_of(&img), [(0..3, "img:1".to_owned())]);

    // Flood of `<ul/>` stays bounded (no `list_stack` growth past `MAX_DEPTH`) and malformed `</StYlE/>` still closes.
    let flood = format!("{}ok", "<ul/>".repeat(10_000));
    let edit = TextEdit::from_html(&flood);
    assert_eq!(edit.text, "ok");
    assert_eq!(edit.blocks(), &[Block::Paragraph]);
    assert_eq!(TextEdit::from_html("a<style>hidden</StYlE/>b").text, "ab");

    // Unquoted attribute ending in `/` is part of the attribute value, not a self-closing slash.
    let link = TextEdit::from_html("<a href=https://example.com/>link</a>");
    assert_eq!(link.text, "link");
    assert_eq!(link.marks(), &[MarkRange::new(0..4, Mark::Link("https://example.com/".to_owned()))]);

    // Quoted attribute followed by `/` and unquoted attribute separated by whitespace before `/` are self-closing.
    for html in [
        r#"<a href="https://example.com/"/>after"#,
        "<a href=https://example.com/ />after",
    ] {
        let edit = TextEdit::from_html(html);
        assert_eq!(edit.text, "after", "input: {html:?}");
        assert!(edit.marks().is_empty(), "input: {html:?}");
    }
}

#[test]
fn void_tag_unquoted_attrs_preserve_trailing_slash() {
    let mut imgs = Vec::new();
    let html = concat!(
        "<img src=https://example.com/photo/>",
        "<img src=https://example.com/a.png alt=foo/>",
        r#"<img src="https://example.com/a.png"/>"#,
        r#"<img src="https://example.com/a.png" />"#,
        "<img src=https://example.com/a.png />",
        "<img src=https://example.com/a.png/ />",
        r#"<img src="https://example.com/a.png"//>"#,
        "after",
    );
    let edit = TextEdit::from_html_with_images(html, |src, alt| {
        imgs.push((src.to_owned(), alt.map(str::to_owned)));
        None
    });
    assert_eq!(edit.text, "after");
    assert!(edit.marks().is_empty());
    assert_eq!(
        imgs,
        [
            ("https://example.com/photo/".to_owned(), None),
            (
                "https://example.com/a.png".to_owned(),
                Some("foo/".to_owned())
            ),
            ("https://example.com/a.png".to_owned(), None),
            ("https://example.com/a.png".to_owned(), None),
            ("https://example.com/a.png".to_owned(), None),
            ("https://example.com/a.png/".to_owned(), None),
            ("https://example.com/a.png".to_owned(), None),
        ]
    );

    for br in ["<br>", "<br/>", "<br />", "<br//>"] {
        let e = TextEdit::from_html(&format!("<p>a{br}b</p>"));
        assert_eq!(e.text, "a\nb", "input: {br:?}");
    }
    assert_eq!(
        TextEdit::from_html("<p>a</p><hr/><p>b</p>").blocks(),
        &[Block::Paragraph, Block::Rule, Block::Paragraph]
    );
}
