use super::*;
use crate::Mark;

const ALL_KNOWN_TAGS: [&str; 46] = [
    "p", "div", "span", "br", "img", "hr", "ul", "ol", "li", "blockquote", "pre",
    "table", "tr", "th", "td",
    "h1", "h2", "h3", "h4", "h5", "h6",
    "b", "strong", "i", "em", "u", "ins", "s", "del", "strike", "a", "code", "font",
    "script", "style", "head",
    "area", "base", "col", "embed", "input", "link", "meta", "source", "track", "wbr",
];

fn marked<'a>(edit: &'a TextEdit, mark: &Mark) -> Vec<&'a str> {
    edit.marks()
        .iter()
        .filter(|m| m.mark == *mark)
        .map(|m| &edit.text[m.start..m.end])
        .collect()
}

fn ref_find_tag_end(rest: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut expect_val = false;
    let mut fallback_gt: Option<usize> = None;
    for (idx, &b) in rest.as_bytes().iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
                expect_val = false;
                fallback_gt = None;
            } else if b == b'>' && fallback_gt.is_none() {
                fallback_gt = Some(idx);
            }
        } else if b == b'>' {
            return Some(idx);
        } else if b == b'=' {
            expect_val = true;
        } else if expect_val && (b == b'"' || b == b'\'') {
            quote = Some(b);
            expect_val = false;
        } else if !b.is_ascii_whitespace() {
            expect_val = false;
        }
    }
    fallback_gt
}

fn ref_append_flow_text(decoded: &str, text: &mut String) -> bool {
    let mut prev_space = text.is_empty() || text.ends_with('\n') || text.ends_with(' ');
    let mut wrote = false;
    for ch in decoded.chars() {
        if ch == '\u{00a0}' {
            text.push('\u{00a0}');
            prev_space = false;
            wrote = true;
        } else if ch.is_whitespace() {
            if !prev_space {
                text.push(' ');
                prev_space = true;
                wrote = true;
            }
        } else if !ch.is_control() {
            text.push(ch);
            prev_space = false;
            wrote = true;
        }
    }
    wrote
}

fn check_flow_parity(prefix: &str, decoded: &str) {
    let mut fast = prefix.to_owned();
    let ws_end = decoded.as_bytes().iter().take_while(|&&b| is_ascii_flow_ws(b)).count();
    let fast_all_ws = decoded
        .as_bytes()
        .get(ws_end)
        .is_none_or(|&b| b >= 0x80 && decoded[ws_end..].chars().all(char::is_whitespace));
    assert_eq!(fast_all_ws, decoded.chars().all(char::is_whitespace), "all_ws mismatch for {decoded:?}");
    let fast_wrote = append_flow_text(decoded, ws_end, &mut fast);
    let mut slow = prefix.to_owned();
    let slow_wrote = ref_append_flow_text(decoded, &mut slow);
    assert_eq!((fast_wrote, fast.as_str()), (slow_wrote, slow.as_str()), "prefix={prefix:?} decoded={decoded:?}");
}

#[test]
fn swar_non_print_is_carry_free_across_all_byte_pairs() {
    for lo in 0u8..=255 {
        assert_eq!(is_ascii_flow_ws(lo), lo < 0x80 && (lo as char).is_whitespace());
        for hi in 0u8..=255 {
            let word = u64::from(lo) | (u64::from(hi) << 8) | 0x4141_4141_4141_0000;
            let got = swar_non_print(word);
            let exp_lo = if lo.is_ascii_graphic() { 0u64 } else { 0x80 };
            let exp_hi = if hi.is_ascii_graphic() { 0u64 } else { 0x8000 };
            assert_eq!(got, exp_lo | exp_hi, "pair ({lo:#x}, {hi:#x})");
        }
    }
    for lane in 0usize..8 {
        for byte in [0x00u8, 0x09, 0x20, 0x21, 0x41, 0x7e, 0x7f, 0x80, 0xff] {
            let mut buf = [b'a'; 8];
            buf[lane] = byte;
            let got = swar_non_print(u64::from_le_bytes(buf));
            let exp = if byte.is_ascii_graphic() { 0u64 } else { 0x80u64 << (lane * 8) };
            assert_eq!(got, exp, "lane={lane} byte={byte:#x}");
        }
    }
}

#[test]
fn swar_eq_is_carry_free_and_matches_all_lanes() {
    let neighbors = [0x00u8, 0x01, 0x3d, 0x3e, 0x22, 0x27, 0x7e, 0x7f, 0x80, 0xfe, 0xff];
    for needle in [b'"', b'\'', b'>', 0x00, 0x7f, 0x80, 0xff] {
        for lane in 0usize..8 {
            for fill in neighbors {
                let mut buf = [fill; 8];
                buf[lane] = needle;
                let w = u64::from_le_bytes(buf);
                let got = swar_eq(w, needle);
                let exp = if fill == needle { SWAR_HI } else { 0x80u64 << (lane * 8) };
                assert_eq!(got, exp, "needle={needle:#x} lane={lane} fill={fill:#x}");
            }
        }
    }
}

#[test]
fn known_tag_classifies_all_variants_and_rejects_near_misses() {
    assert_eq!(KNOWN_TAG_COUNT, ALL_KNOWN_TAGS.len());
    assert_eq!(KnownTag::H1 as u8 + 5, KnownTag::H6 as u8);
    let mut seen = [false; KNOWN_TAG_COUNT];
    let mut void_count = 0usize;
    let mut block_child_count = 0usize;
    let mut rawtext_count = 0usize;
    for name in ALL_KNOWN_TAGS {
        let lower = KnownTag::from_ascii_ci(name);
        let upper = KnownTag::from_ascii_ci(&name.to_ascii_uppercase());
        let mixed_str: String = name
            .bytes()
            .enumerate()
            .map(|(i, b)| if i % 2 == 0 { b.to_ascii_uppercase() as char } else { b as char })
            .collect();
        let mixed = KnownTag::from_ascii_ci(&mixed_str);
        assert!(lower.is_some(), "missing {name}");
        assert_eq!(lower, upper, "upper {name}");
        assert_eq!(lower, mixed, "mixed {name}");
        if let Some(tag) = lower {
            let idx = tag as usize;
            assert!(idx < KNOWN_TAG_COUNT && !seen[idx], "duplicate or OOB {name}");
            seen[idx] = true;
            if tag.is_void() {
                void_count += 1;
            }
            if tag.is_block_child() {
                block_child_count += 1;
            }
            if tag.rawtext_end().is_some() {
                rawtext_count += 1;
            }
        }
    }
    assert!(seen.iter().all(|&s| s));
    assert_eq!((void_count, block_child_count, rawtext_count), (12, 18, 3));

    for bad in [
        "", "p1", "pp", "h0", "h7", "scripture", "stylex", "header",
        "blockquote2", "section", "x-custom-element-over-16", "CAFé", "cafÉ",
    ] {
        assert_eq!(KnownTag::from_ascii_ci(bad), None, "unexpected hit {bad:?}");
        let tn = TagName::new_lower(bad);
        let mut buf = [0u8; 32];
        let mut owned = String::new();
        assert_eq!(tn.as_str(), lower_ascii(bad, &mut buf, &mut owned));
    }
}

#[test]
fn find_tag_end_matches_reference_across_alignments_and_unclosed_quotes() {
    let fixed = [
        "",
        ">",
        "p>",
        "p",
        "div data\"a>b\"",
        "a href = \"x>y\" >",
        "a title=\"it's>fine\">",
        "a title='unclosed>first>second",
        "a title=\"unclosed_no_gt",
        "a title=\"a>b>c\" id='d>e' >tail",
        "a title=\"a>b>c\" id='d>e>f",
        "a href=   'x'>y",
    ];
    for s in fixed {
        assert_eq!(find_tag_end(s), ref_find_tag_end(s), "fixed {s:?}");
    }
    for pad_len in 0usize..=24 {
        let pad = "x".repeat(pad_len);
        for q in ['"', '\''] {
            let cases = [
                format!("a k={q}{pad}{q}>"),
                format!("a k={q}{pad}>mid{q}>"),
                format!("a k={q}{pad}>one>two{pad}{q}>"),
                format!("a k={q}{pad}>one>two{pad}"),
                format!("a k={q}{pad}"),
            ];
            for c in &cases {
                assert_eq!(find_tag_end(c), ref_find_tag_end(c), "pad={pad_len} q={q} {c:?}");
            }
        }
    }
}

#[test]
fn flow_text_matches_reference_across_alignments_whitespace_and_controls() {
    let samples = [
        "",
        "   ",
        "\t\n\x0b\x0c\r ",
        "\x00\x07\x08\x0e\x1f\x7f",
        "  \x00  ",
        "\u{00a0}",
        " \u{00a0}\u{00a0} ",
        "a\u{00a0}\u{00a0}b",
        "a\u{0085}\u{2003}\u{3000}b",
        "a\u{0080}b",
        "a \x00 b",
        "  café 🦀 日本語  ",
        "!\x7e!\x7f!",
    ];
    for prefix in ["", "x", "x ", "x\n", "x\u{00a0}"] {
        for s in samples {
            check_flow_parity(prefix, s);
        }
        for len in 0usize..=24 {
            let run = "a".repeat(len);
            check_flow_parity(prefix, &run);
            check_flow_parity(prefix, &format!("  {run}\t\n{run} "));
            check_flow_parity(prefix, &format!("{run}\u{00a0}{run}\x00é{run}"));
        }
    }
}

#[test]
fn parse_nested_docs_word_and_browser_pastes() {
    let docs = concat!(
        "<META charset=\"utf-8\"><B style=\"font-weight:normal\" id=\"docs-internal-guid-x\">",
        "<P><SPAN style=\"font-weight:700\">Bold</SPAN><SPAN style=\"font-style:italic\"> it</SPAN></P>",
        "<OL><LI><P>one</P></LI><LI><UL><LI><P>sub</P></LI></UL></LI></OL></B>",
    );
    let e = TextEdit::from_html(docs);
    assert_eq!(e.text, "Bold it\none\nsub");
    assert_eq!(e.blocks(), &[Block::Paragraph, Block::Numbered(0), Block::Bullet(1)]);
    assert_eq!(marked(&e, &Mark::Bold), ["Bold"]);
    assert_eq!(marked(&e, &Mark::Italic), [" it"]);

    let word = concat!(
        "<HEAD><TITLE>ignored</TITLE><STYLE>p{color:red}</STYLE></HEAD>",
        "<SCRIPT>const s = \"</scripture>\";</SCRIPT>",
        "<SCRIPT/><STYLE/><HEAD/>",
        "<P><o:p><STRONG>B</STRONG> <EM>I</EM> <U>U</U> <INS>N</INS> ",
        "<S>S</S> <DEL>D</DEL> <STRIKE>K</STRIKE> <CODE>C</CODE> ",
        "<FONT COLOR=\"#ff0000\">R</FONT> ",
        "<A HREF=\"https://example.com/a>b\">go</A> ",
        "<SPAN DATA-PILL=\"u:1\">@me</SPAN></o:p></P>",
        "<AREA><BASE><COL><EMBED><INPUT><LINK><META><SOURCE><TRACK><WBR>",
        "<H1>1</H1><H2>2</H2><H3>3</H3><H4>4</H4><H5>5</H5><H6>6</H6><HR><BLOCKQUOTE>q</BLOCKQUOTE>",
    );
    let w = TextEdit::from_html_with_color(word);
    assert_eq!(w.text, "B I U N S D K C R go @me\n1\n2\n3\n4\n5\n6\n\nq");
    assert_eq!(
        w.blocks(),
        &[
            Block::Paragraph,
            Block::Heading(1),
            Block::Heading(2),
            Block::Heading(3),
            Block::Heading(4),
            Block::Heading(5),
            Block::Heading(6),
            Block::Rule,
            Block::Quote,
        ]
    );
    assert_eq!(marked(&w, &Mark::Bold), ["B"]);
    assert_eq!(marked(&w, &Mark::Italic), ["I"]);
    assert_eq!(marked(&w, &Mark::Underline), ["U", "N"]);
    assert_eq!(marked(&w, &Mark::Strike), ["S", "D", "K"]);
    assert_eq!(marked(&w, &Mark::Code), ["C"]);
    assert_eq!(marked(&w, &Mark::Color("#ff0000".into())), vec!["R"]);
    assert_eq!(marked(&w, &Mark::Link("https://example.com/a>b".into())), vec!["go"]);
    assert_eq!(marked(&w, &Mark::Pill("u:1".into())), vec!["@me"]);

    let no_pills = parse_html_with("<SPAN DATA-PILL=\"u:1\">@me</SPAN>", false, None);
    assert!(no_pills.marks().is_empty());
}

#[test]
fn parse_mismatched_stray_closing_tags_known_and_custom() {
    let stray = TextEdit::from_html("</p></b></no-such></very-long-custom-tag-name-over-16>ok");
    assert_eq!(stray.text, "ok");

    let unwind = TextEdit::from_html("<p><b><i>hi</b>lo</p>");
    assert_eq!(unwind.text, "hilo");
    assert_eq!(marked(&unwind, &Mark::Bold), ["hi"]);
    assert_eq!(marked(&unwind, &Mark::Italic), ["hi"]);

    let custom = TextEdit::from_html(concat!(
        "<My-Tag><b>a</MY-TAG>b",
        "<CUSTOM-WIDGET-CONTAINER-01 style=\"font-weight:bold\">c</custom-widget-container-01>d",
        "<extremely-long-custom-component-wrapper-name><i>e</EXTREMELY-LONG-CUSTOM-COMPONENT-WRAPPER-NAME>f",
        "<b><x-foo>g</x-foo></x-foo>h</b>",
    ));
    assert_eq!(custom.text, "abcdefgh");
    assert_eq!(marked(&custom, &Mark::Bold), ["a", "c", "gh"]);
    assert_eq!(marked(&custom, &Mark::Italic), ["e"]);
}

#[test]
fn parse_max_depth_boundary() {
    let at_limit = format!("{}<b>deep</b>{}", "<span>".repeat(MAX_DEPTH), "</span>".repeat(MAX_DEPTH));
    let e_drop = TextEdit::from_html(&at_limit);
    assert_eq!(e_drop.text, "deep");
    assert!(e_drop.marks().is_empty(), "tag at MAX_DEPTH must drop");

    let under = format!("{}<b>ok</b>{}", "<span>".repeat(MAX_DEPTH - 1), "</span>".repeat(MAX_DEPTH - 1));
    let e_keep = TextEdit::from_html(&under);
    assert_eq!(e_keep.text, "ok");
    assert_eq!(marked(&e_keep, &Mark::Bold), ["ok"]);

    let deep_divs = format!("{}x{}", "<div>".repeat(MAX_DEPTH + 16), "</div>".repeat(MAX_DEPTH + 16));
    assert_eq!(TextEdit::from_html(&deep_divs).text, "x");
}

#[test]
fn parse_pre_newlines_interblock_ws_nbsp_and_deferred_br() {
    let pre = TextEdit::from_html("<PRE>\nline1\r\nline2\rline3\n</PRE>");
    assert_eq!(pre.text, "line1\nline2\nline3");
    assert_eq!(pre.blocks(), &[Block::Code, Block::Code, Block::Code]);

    let pre2 = TextEdit::from_html("<pre>\n\nkeep</pre>");
    assert_eq!(pre2.text, "\nkeep");
    assert_eq!(pre2.blocks(), &[Block::Code, Block::Code]);

    assert_eq!(TextEdit::from_html("<p>A</p>   \n\t  <p>B</p>").text, "A\nB");
    let bq = TextEdit::from_html("<blockquote>   <P>q</P></blockquote>");
    assert_eq!((bq.text.as_str(), bq.blocks()), ("q", &[Block::Quote][..]));
    let bq2 = TextEdit::from_html("<div>  <BLOCKQUOTE>q</BLOCKQUOTE></div>");
    assert_eq!((bq2.text.as_str(), bq2.blocks()), ("q", &[Block::Quote][..]));
    let non_bq = TextEdit::from_html("<div>  <blockquotex>q</blockquotex></div>");
    assert_eq!((non_bq.text.as_str(), non_bq.blocks()), ("q", &[Block::Paragraph][..]));
    for ws in ["\x0b", "\x0c", "\u{0085}", "\u{00a0}", "\u{2003}"] {
        let html = format!("<div>&nbsp;<p{ws}>X</p></div>");
        let parsed = TextEdit::from_html(&html);
        assert_eq!((parsed.text.as_str(), parsed.blocks()), ("X", &[Block::Paragraph][..]), "ws={ws:?}");
    }
    let bq_vt = TextEdit::from_html("<div>&nbsp;<blockquote\x0b>X</blockquote></div>");
    assert_eq!((bq_vt.text.as_str(), bq_vt.blocks()), ("X", &[Block::Quote][..]));
    let non_ws = TextEdit::from_html("<div>&nbsp;<p\x07>X</p></div>");
    assert_eq!((non_ws.text.as_str(), non_ws.blocks()), ("\u{00a0}X", &[Block::Paragraph][..]));

    assert_eq!(TextEdit::from_html("<p>&nbsp;</p>").text, "\u{00a0}");
    assert_eq!(TextEdit::from_html("<p>A</p>&nbsp;<p>B</p>").text, "A\nB");

    let br_ws = TextEdit::from_html("<p>A<br>   </p>");
    assert_eq!((br_ws.text.as_str(), br_ws.soft_breaks()), ("A", &[][..]));
    let br_txt = TextEdit::from_html("<p>A<br>B</p>");
    assert_eq!((br_txt.text.as_str(), br_txt.soft_breaks()), ("A\nB", &[1][..]));
    let br_ctrl = TextEdit::from_html("<p>A<br>\x00</p>");
    assert_eq!((br_ctrl.text.as_str(), br_ctrl.soft_breaks()), ("A\n", &[1][..]));
    assert_eq!(TextEdit::from_html("<p>A</p>B").text, "A\nB");

    let with_img = TextEdit::from_html_with_images(
        "<p>hi <IMG SRC=\"https://a.test/i.png\" ALT=\"pic\"> bye</p>",
        |src, alt| (src == "https://a.test/i.png").then(|| HtmlPill::from_alt("img:1", alt)),
    );
    assert_eq!(with_img.text, "hi pic bye");
    assert_eq!(marked(&with_img, &Mark::Pill("img:1".into())), vec!["pic"]);

    let tbl = TextEdit::from_html(
        "<table><tr><th>Item</th><th>Price</th></tr><tr><td>Chair</td><td>40</td></tr></table>",
    );
    assert_eq!(tbl.text, "Item\tPrice\nChair\t40");
    assert_eq!(tbl.blocks(), &[Block::Paragraph, Block::Paragraph]);

    let pretty = TextEdit::from_html(
        "<p>Before</p>\n<table>\n  <tr>\n    <th>Item</th>\n    <th>Price</th>\n  </tr>\n  <tr>\n    <td>  Chair</td>\n    <td>40</td>\n  </tr>\n</table>\n<p>After</p>",
    );
    assert_eq!(pretty.text, "Before\nItem\tPrice\nChair\t40\nAfter");
}

#[test]
fn formatted_paste_and_html_preserve_double_spaces_and_tabs() {
    // CSS `white-space` / `white-space-collapse` modes preserve spaces, tabs, and inline marks
    // without turning the paragraph into `Block::Code`.
    for style in [
        "white-space: pre",
        "white-space: pre-wrap",
        "white-space: break-spaces",
        "white-space: pre-wrap!important",
        "white-space: preserve nowrap",
        "white-space: nowrap preserve",
        "white-space-collapse: preserve",
        "white-space-collapse: break-spaces",
    ] {
        let html = format!("<p style=\"{style}\">  a  <b>b</b>\tc  </p>");
        let e = TextEdit::from_html(&html);
        assert_eq!(e.text, "  a  b\tc  ", "style={style}");
        assert_eq!(e.blocks(), &[Block::Paragraph], "style={style}");
        assert_eq!(marked(&e, &Mark::Bold), ["b"], "style={style}");
    }

    // `preserve-spaces` keeps spaces/tabs and converts line breaks to spaces; `pre-wrap` keeps
    // line breaks as soft breaks while keeping active marks across lines.
    let ps = TextEdit::from_html(r#"<p style="white-space-collapse: preserve-spaces">a  <b>b</b>&#10;&#9;c</p>"#);
    assert_eq!(ps.text, "a  b \tc");
    let pw_nl = TextEdit::from_html("<p style=\"white-space:pre-wrap\"><b>a  b\r\n\tc</b></p>");
    assert_eq!((pw_nl.text.as_str(), pw_nl.soft_breaks()), ("a  b\n\tc", &[1][..]));
    assert_eq!(marked(&pw_nl, &Mark::Bold), ["a  b", "\tc"]);

    // Nested `white-space: normal` resets collapsing and restores the outer mode on close.
    let nested = TextEdit::from_html(
        r#"<p style="white-space:pre-wrap">a  <span style="white-space:normal">b   c</span>  d</p>"#,
    );
    assert_eq!(nested.text, "a  b c  d");

    // Leading preserved whitespace at fragment start, after `<br>`, and after a closed block;
    // pretty-printed inter-block whitespace stays skipped.
    let lead = TextEdit::from_html(r#"<span style="white-space:pre">  </span><b>b</b>"#);
    assert_eq!((lead.text.as_str(), marked(&lead, &Mark::Bold)), ("  b", vec!["b"]));
    let after_br = TextEdit::from_html(r#"<p style="white-space:pre-wrap">a<br>  <b>b</b></p>"#);
    assert_eq!((after_br.text.as_str(), after_br.soft_breaks()), ("a\n  b", &[1][..]));
    assert_eq!(marked(&after_br, &Mark::Bold), ["b"]);
    let after_p = TextEdit::from_html(r#"<p>A</p><span style="white-space:pre">  </span><b>B</b>"#);
    assert_eq!((after_p.text.as_str(), marked(&after_p, &Mark::Bold)), ("A\n  B", vec!["B"]));
    let pretty_pw = TextEdit::from_html("<div style=\"white-space:pre-wrap\">\n  <p>a  b</p>\n  <p>c\td</p>\n  </div>");
    assert_eq!(pretty_pw.text, "a  b\nc\td");

    // AppKit/WebKit `Apple-tab-span` keeps tabs even when its CSS rule lived in stripped `<style>`.
    let apple = TextEdit::from_html(
        "<style>span.Apple-tab-span {white-space:pre}</style><p><b>a</b><span class=\"Apple-tab-span\">\t</span>b</p>",
    );
    assert_eq!((apple.text.as_str(), marked(&apple, &Mark::Bold)), ("a\tb", vec!["a"]));

    // Export adds `style="white-space:pre-wrap"` only when a block has collapsible whitespace,
    // so `to_html()` / `selected_html()` round-trip even without a plain-text fallback.
    let mut src = TextEdit::from_parts(
        "  a  b\tc  \n  d\nplain single",
        vec![MarkRange::new(5..6, Mark::Bold), MarkRange::new(13..14, Mark::Italic)],
        vec![Block::Paragraph, Block::Paragraph, Block::Paragraph],
    )
    .with_soft_breaks(vec![1]);
    let exported = src.to_html();
    assert!(exported.starts_with(r#"<p style="white-space:pre-wrap">"#), "{exported}");
    assert!(exported.ends_with("<p>plain single</p>"), "{exported}");
    let round = TextEdit::from_html(&exported);
    assert_eq!((&round.text, round.marks(), round.soft_breaks()), (&src.text, src.marks(), src.soft_breaks()));
    src.set_selection(0, src.text.len());
    let mut pasted_html_only = TextEdit::new("").rich();
    pasted_html_only.paste_html(&src.selected_html(), "");
    assert_eq!((&pasted_html_only.text, pasted_html_only.marks()), (&src.text, src.marks()));

    // `paste_html` restores double spaces, tabs, leading/trailing spaces, and NBSP runs from the
    // paired plain-text clipboard string when the HTML omits `white-space: pre*`.
    let mut e = TextEdit::new("").rich();
    e.paste_html(
        "<p>  <b>a</b>  <i>b  c</i>\td  </p><p>\t<b>e</b></p>",
        "  a  b  c\td  \r\n\te\r\n",
    );
    assert_eq!(e.text, "  a  b  c\td  \n\te");
    assert_eq!(marked(&e, &Mark::Bold), ["a", "e"]);
    assert_eq!(marked(&e, &Mark::Italic), ["b  c"]);

    // Browser/editor `&nbsp;` runs normalize to the plain-text ASCII spaces with marks intact.
    let mut nbsp = TextEdit::new("").rich();
    nbsp.paste_html("<p>a&nbsp; <b>b</b></p>", "a  b");
    assert_eq!((nbsp.text.as_str(), marked(&nbsp, &Mark::Bold)), ("a  b", vec!["b"]));

    // HTML-only without `white-space: pre*` still collapses normal flow whitespace, and mismatched
    // plain text leaves the parsed HTML untouched.
    let mut html_only = TextEdit::new("").rich();
    html_only.paste_html("<p>a  <b>b</b>\tc</p>", "");
    assert_eq!((html_only.text.as_str(), marked(&html_only, &Mark::Bold)), ("a b c", vec!["b"]));
    let mut mismatch = TextEdit::new("").rich();
    mismatch.paste_html("<p>a  <b>b</b></p>", "other   text");
    assert_eq!((mismatch.text.as_str(), marked(&mismatch, &Mark::Bold)), ("a b", vec!["b"]));

    // Table cell tabs and `white-space: pre-wrap` runs are not downgraded by a collapsed `plain`.
    let mut tbl_paste = TextEdit::new("").rich();
    tbl_paste.paste_html("<table><tr><td><b>Item</b></td><td>Price</td></tr></table>", "Item Price");
    assert_eq!(tbl_paste.text, "Item\tPrice");
    let mut pw_paste = TextEdit::new("").rich();
    pw_paste.paste_html(r#"<p style="white-space:pre-wrap">a  <b>b</b></p>"#, "a b");
    assert_eq!(pw_paste.text, "a  b");

    // Single-line rich paste keeps double spaces and tabs while flattening line breaks.
    let mut single = TextEdit::new("").rich();
    single.set_single_line(true);
    single.paste_html("<p>a  <b>b</b>\tc</p><p>d</p>", "a  b\tc\nd");
    assert_eq!((single.text.as_str(), marked(&single, &Mark::Bold)), ("a  b\tc d", vec!["b"]));
}
