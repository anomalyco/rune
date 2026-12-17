use super::MAX_DEPTH;
use crate::{Block, HtmlPill, Mark, MarkRange, TextEdit};

fn pills_of(e: &TextEdit) -> Vec<(std::ops::Range<usize>, String)> {
    e.pills().map(|(r, id)| (r, id.to_owned())).collect()
}

#[test]
fn self_closing_block_tags_do_not_leak_state() {
    let pre = TextEdit::from_html("<pre/>plain <b>bold</b>");
    assert_eq!(pre.text, "plain bold");
    assert_eq!(pre.blocks(), &[Block::Paragraph]);
    assert_eq!(pre.marks(), &[MarkRange::new(6..10, Mark::Bold)]);

    let quote = TextEdit::from_html("<blockquote/>plain");
    assert_eq!(quote.text, "plain");
    assert_eq!(quote.blocks(), &[Block::Paragraph]);

    let ul = TextEdit::from_html("<ul/><li>item</li>");
    assert_eq!(ul.text, "item");
    assert_eq!(ul.blocks(), &[Block::Paragraph]);

    let ol = TextEdit::from_html("<ol/><li>item</li>");
    assert_eq!(ol.text, "item");
    assert_eq!(ol.blocks(), &[Block::Paragraph]);

    let nested = TextEdit::from_html("<ul/><ul/><ul><li>one</li></ul>");
    assert_eq!(nested.text, "one");
    assert_eq!(nested.blocks(), &[Block::Bullet(0)]);

    let li = TextEdit::from_html("<ul><li/><li>item</li></ul><p>after</p>");
    assert_eq!(li.text, "item\nafter");
    assert_eq!(li.blocks(), &[Block::Bullet(0), Block::Paragraph]);

    let heading = TextEdit::from_html("<h1/>plain");
    assert_eq!(heading.text, "plain");
    assert_eq!(heading.blocks(), &[Block::Paragraph]);

    let stray_close = TextEdit::from_html("<p>a</p><pre/>b</pre><p>c</p>");
    assert_eq!(stray_close.text, "a\nb\nc");
    assert_eq!(stray_close.blocks(), &[Block::Paragraph; 3]);
}

#[test]
fn self_closing_block_tags_still_break_lines_without_leaking_block_kind() {
    for html in ["a<p/>b", "a<div/>b", "a<h1/>b", "a<h2/>b", "a<pre/>b", "a<blockquote/>b"] {
        let e = TextEdit::from_html(html);
        assert_eq!(e.text, "a\nb", "{html}");
        assert_eq!(e.blocks(), &[Block::Paragraph, Block::Paragraph], "{html}");
    }

    let list_break = TextEdit::from_html("<ul><li>x<li/>y</ul>");
    assert_eq!(list_break.text, "x\ny");
    assert_eq!(list_break.blocks(), &[Block::Bullet(0), Block::Bullet(0)]);

    let bare_li_break = TextEdit::from_html("<li>x<li/>y");
    assert_eq!(bare_li_break.text, "x\ny");
    assert_eq!(bare_li_break.blocks(), &[Block::Paragraph, Block::Paragraph]);

    let inline_no_break = TextEdit::from_html("a<b/>b");
    assert_eq!(inline_no_break.text, "ab");
    assert_eq!(inline_no_break.blocks(), &[Block::Paragraph]);
    assert!(inline_no_break.marks().is_empty());
}

#[test]
fn unquoted_attribute_trailing_slash_is_not_treated_as_self_closing() {
    let e = TextEdit::from_html("<a href=https://example.com/>link</a> tail");
    assert_eq!(e.text, "link tail");
    assert_eq!(
        e.marks(),
        &[MarkRange::new(0..4, Mark::Link("https://example.com/".into()))]
    );

    // Whitespace, a valueless attribute name, or a closing quote before `/` is still self-closing
    // and never leaks marks or list nesting.
    for sc in [
        r#"<a href="https://example.com/"/>tail"#,
        r#"<a href='https://example.com/'/>tail"#,
        "<a href=https://example.com/ />tail",
        "<b class/>tail",
        "<span data-x/>tail",
        "<a download/>tail",
    ] {
        let e = TextEdit::from_html(sc);
        assert_eq!(e.text, "tail", "{sc}");
        assert!(e.marks().is_empty(), "{sc} leaked marks: {:?}", e.marks());
        assert_eq!(e.blocks(), &[Block::Paragraph], "{sc}");
    }

    let ul_hidden = TextEdit::from_html("<ul hidden/><li>x</li>");
    assert_eq!(ul_hidden.text, "x");
    assert!(ul_hidden.marks().is_empty());
    assert_eq!(ul_hidden.blocks(), &[Block::Paragraph]);
}

#[test]
fn self_closing_inline_and_void_tags_do_not_leak_or_suppress_marks() {
    for html in [
        "<b/>plain",
        "<strong/>plain",
        "<i/>plain",
        "<em/>plain",
        "<u/>plain",
        "<s/>plain",
        "<code/>plain",
        r#"<a href="https://example.com"/>plain"#,
        r#"<font color="red"/>plain"#,
        r#"<span style="font-weight:700;font-style:italic;color:#ff0000"/>plain"#,
        r#"<meta style="font-weight:700;color:#ff0000">plain"#,
    ] {
        let e = TextEdit::from_html_with_color(html);
        assert_eq!(e.text, "plain", "{html}");
        assert!(e.marks().is_empty(), "{html} leaked marks: {:?}", e.marks());
        assert_eq!(e.blocks(), &[Block::Paragraph], "{html}");
    }

    for html in [
        r#"<b>before<span style="font-weight:normal"/>after</b>"#,
        r#"<b>before<b style="font-weight:normal"/>after</b>"#,
        r#"<b>before<wbr style="font-weight:normal">after</b>"#,
    ] {
        let e = TextEdit::from_html(html);
        assert_eq!(e.text, "beforeafter", "{html}");
        assert_eq!(e.marks(), &[MarkRange::new(0..11, Mark::Bold)], "{html}");
    }

    let styled_hr = TextEdit::from_html_with_color(r#"<hr style="font-weight:bold;color:#ff0000"><p>after</p>"#);
    assert_eq!(styled_hr.text, "\nafter");
    assert_eq!(styled_hr.blocks(), &[Block::Rule, Block::Paragraph]);
    assert!(styled_hr.marks().is_empty(), "styled <hr> leaked marks: {:?}", styled_hr.marks());
}

#[test]
fn self_closing_preserves_void_tags_data_pills_and_paste() {
    let pill = TextEdit::from_html(r#"<span data-pill="p:1"/>plain <span data-pill="p:2">@ok</span>"#);
    assert_eq!(pill.text, "plain @ok");
    assert_eq!(pills_of(&pill), [(6..9, "p:2".to_owned())]);

    let img_after_sc_pill = TextEdit::from_html_with_images(
        r#"<span data-pill="p:1"/><img src="a.png" alt="pic"/>"#,
        |_, alt| Some(HtmlPill::from_alt("img:1", alt)),
    );
    assert_eq!(img_after_sc_pill.text, "pic");
    assert_eq!(pills_of(&img_after_sc_pill), [(0..3, "img:1".to_owned())]);

    let voids = TextEdit::from_html("<p>A<br/>B</p><hr/><p>C</p>");
    assert_eq!(voids.text, "A\nB\n\nC");
    assert_eq!(
        voids.blocks(),
        &[Block::Paragraph, Block::Paragraph, Block::Rule, Block::Paragraph]
    );
    assert_eq!(voids.soft_breaks(), &[1]);

    let pre_voids = TextEdit::from_html("<pre>A<hr/>B<br/>C</pre>");
    assert_eq!(pre_voids.text, "AB\nC");
    assert_eq!(pre_voids.blocks(), &[Block::Code, Block::Code]);
    assert!(pre_voids.soft_breaks().is_empty());

    let rawtext = TextEdit::from_html("<script/>ok<style/>still<head/>here");
    assert_eq!(rawtext.text, "okstillhere");

    let mut pasted = TextEdit::new("").rich();
    pasted.paste_html("<pre/><b/>plain", "plain");
    assert_eq!(pasted.text, "plain");
    assert_eq!(pasted.blocks(), &[Block::Paragraph]);
    assert!(pasted.marks().is_empty());
}

#[test]
fn self_closing_ul_cannot_bypass_max_depth() {
    let many_sc = format!("{}<ul><li>item</li></ul>", "<ul/>".repeat(MAX_DEPTH * 4));
    let e = TextEdit::from_html(&many_sc);
    assert_eq!(e.text, "item");
    assert_eq!(e.blocks(), &[Block::Bullet(0)]);

    let mixed = format!(
        "{}{}{}<li>after</li>",
        "<ul>".repeat(MAX_DEPTH + 10),
        "<ul/>".repeat(MAX_DEPTH * 2),
        "</ul>".repeat(MAX_DEPTH),
    );
    let e = TextEdit::from_html(&mixed);
    assert_eq!(e.text, "after");
    assert_eq!(e.blocks(), &[Block::Paragraph]);
}
