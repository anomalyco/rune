use std::borrow::Cow;

use super::*;
use crate::{InlineImage, Pixels, PillStyle, TextCase, text};

fn spec_of(el: crate::El) -> TextSpec { el.text.as_deref().expect("a text").clone() }

/// Markdown's inline-code padding: narrow spaces and a bidi isolate either side, none copied.
const CODE: &str = "run \u{202f}\u{202f}\u{2066}ls\u{2069}\u{202f}\u{202f} now";

fn code() -> TextSpec {
    let open = "run ".len();
    let close = CODE.len() - " now".len();
    let pad = "\u{202f}\u{202f}\u{2066}".len();
    spec_of(text(CODE).uncopied(open..open + pad).uncopied(close - pad..close))
}

fn formula() -> TextSpec {
    spec_of(text("so $e^x$ grows").inline_image(3..8, InlineImage::new(Pixels::new(), 14.0, 9.0, 0.5).label("e to the x")))
}

/// dev's `copy_slice`, transcribed.
fn dev_copy_slice(spec: &TextSpec, start: u32, end: u32) -> Option<String> {
    if spec.redacted { return None; }
    let mut out = String::new();
    let mut at = start;
    for &(a, b) in spec.cold.uncopied.iter().filter(|r| r.1 > start && r.0 < end) {
        if a > at { out.push_str(spec.source_slice(at, a)?); }
        at = at.max(b);
    }
    if at < end { out.push_str(spec.source_slice(at, end)?); }
    Some(out)
}

#[test]
fn copying_takes_what_it_took_on_dev_over_every_range() {
    let mut cased = spec_of(text("straße und mehr").text_case(TextCase::Uppercase).uncopied(2..4));
    cased.apply_case();
    for spec in [code(), formula(), cased, spec_of(text("plain"))] {
        let len = spec.content.len() as u32;
        let at = |i: u32| spec.content.is_char_boundary(i as usize);
        for start in (0..=len).filter(|&i| at(i)) {
            for end in (start..=len).filter(|&i| at(i)) {
                assert_eq!(spec.copy_slice(start, end), dev_copy_slice(&spec, start, end), "{:?} {start}..{end}", spec.content);
            }
        }
    }
}

#[test]
fn a_reader_and_a_page_skip_uncopied_bytes_and_say_image_labels() {
    let code = code();
    let len = code.content.len() as u32;
    assert_eq!(code.extract_slice(0, len, Extract::SPOKEN).as_deref(), Some("run ls now"));
    assert_eq!(code.extract_slice(0, len, Extract::EXPORT).as_deref(), Some("run ls now"));
    let formula = formula();
    let len = formula.content.len() as u32;
    assert_eq!(formula.extract_slice(0, len, Extract::SPOKEN).as_deref(), Some("so e to the x grows"));
    assert_eq!(formula.extract_slice(0, len, Extract::EXPORT).as_deref(), Some("so e to the x grows"));
    assert_eq!(formula.extract_slice(0, len, Extract::COPY).as_deref(), Some("so $e^x$ grows"));
    // Nothing left out or replaced: a borrow.
    let plain = spec_of(text("plain words"));
    assert!(matches!(plain.extract_slice(0, 5, Extract::SPOKEN), Some(Cow::Borrowed("plain"))));
    assert!(matches!(formula.extract_slice(9, 14, Extract::SPOKEN), Some(Cow::Borrowed("grows"))));
}

#[test]
fn a_link_goes_where_its_href_says_when_that_is_safe() {
    let spec = spec_of(text("a link"));
    let at = |link: Link, ids| spec.resolved_link_href(&link, ids);
    for ids in [LinkIds::Relative, LinkIds::Absolute] {
        assert_eq!(at(Link::new(0..1, "doc-7").href("https://example.com/7"), ids).as_deref(), Some("https://example.com/7"));
        assert_eq!(at(Link::new(0..1, "https://example.com/ok").href("javascript:alert(1)"), ids), None, "a refused href doesn't fall back");
        assert_eq!(at(Link::new(0..1, "HTTPS://example.com/a"), ids).as_deref(), Some("https://example.com/a"));
        assert_eq!(at(Link::new(0..1, "file:///etc/passwd"), ids), None);
        assert_eq!(at(Link::new(0..1, "javascript://%0aalert(1)"), ids), None);
        assert_eq!(at(Link::new(0..1, "doc-7").href("/notes/7"), ids).as_deref(), Some("/notes/7"));
    }
    assert_eq!(at(Link::new(0..1, "notes/42"), LinkIds::Relative).as_deref(), Some("notes/42"));
    assert_eq!(at(Link::new(0..1, "notes/42"), LinkIds::Absolute), None, "an opaque id isn't an address outside the app");
    let mut secret = spec.clone();
    secret.redacted = true;
    assert_eq!(secret.resolved_link_href(&Link::new(0..1, "https://example.com"), LinkIds::Relative), None);
}

#[test]
fn a_cased_pill_stays_on_the_characters_it_marks() {
    // Lower-casing dotted capital I (2 bytes) grows it to i plus a combining dot (3 bytes).
    let mut spec = spec_of(text("İx").pill(2..3, PillStyle::default()).text_case(TextCase::Lowercase));
    spec.apply_case();
    assert_eq!(spec.content, "i\u{307}x");
    let pill = &spec.cold.pills[0];
    assert_eq!((pill.start, pill.end), (3, 4), "the pill must follow the cased bytes, not stay at 2..3");
}

#[test]
fn conceal_and_set_content_clear_all_content_ranges_including_highlights_isolates_and_widgets() {
    let mut el = crate::rich("secret token", vec![Span::new(0, 6).bold()])
        .link(Link::new(0..6, "https://example.com"))
        .uncopied(0..2)
        .span_ring(0, 6, Color::WHITE, 1.0)
        .strike(0, 6, Some(Color::WHITE))
        .double_strike(0, 6, Some(Color::WHITE))
        .double_underline(0, 6, Some(Color::WHITE))
        .overline(0, 6, Some(Color::WHITE))
        .span_box(0..6, crate::SpanBox::new().bg(Color::WHITE))
        .no_wrap_range(0..6)
        .text_case_range(0..6, TextCase::Uppercase)
        .conceal(std::iter::once(6..7))
        .replace_range(7..12, "alias")
        .a11y_replace(0..6, "hidden")
        .span_family(0..6, "monospace")
        .text_highlight(crate::TextHighlight::new(0..6, Color::WHITE))
        .text_help(0..6, "secret range tip")
        .line_fill(LineFill::new(0, 6).bg(Color::WHITE))
        .isolate(0..6, crate::Direction::Ltr)
        .inline(6, crate::InlineBox::new(10.0, 10.0), crate::el())
        .pill(7..12, PillStyle::default())
        .secure()
        .revealed(true);
    {
        let cold = &mut el.text.as_mut().unwrap().cold;
        cold.line_widgets.push(crate::text::LineWidgetRun { at: 0, height: 24.0, child: 0 });
        cold.blocks.push(crate::edit::Block::Quote);
        cold.soft_breaks.push(1);
        cold.source_uncopied.push((0, 2));
        cold.source_a11y_replacements.push((0, 6, "hidden".to_owned()));
    }

    let mut concealed = spec_of(el.clone());
    concealed.conceal();
    assert_eq!(concealed.content, crate::edit::MULTILINE_SECURE_MASK);
    assert!(concealed.spans.is_empty());
    let c = concealed.cold.get().unwrap();
    assert!(!c.secure_revealed);
    assert!(c.links.is_empty());
    assert!(c.uncopied.is_empty());
    assert!(c.rings.is_empty());
    assert!(c.strikes.is_empty());
    assert!(c.double_strikes.is_empty());
    assert!(c.double_underlines.is_empty());
    assert!(c.overlines.is_empty());
    assert!(c.span_boxes.is_empty());
    assert!(c.no_wrap_ranges.is_empty());
    assert!(c.case_ranges.is_empty());
    assert!(c.concealed.is_empty());
    assert!(c.replacements.is_empty());
    assert!(c.source_uncopied.is_empty());
    assert!(c.a11y_replacements.is_empty());
    assert!(c.source_a11y_replacements.is_empty());
    assert!(c.span_styles.is_empty());
    assert!(c.highlights.is_empty(), "conceal must clear plaintext highlights");
    assert!(c.helps.is_empty(), "conceal must clear plaintext text_help ranges");
    assert!(c.line_fills.is_empty());
    assert!(c.isolates.is_empty(), "conceal must clear plaintext isolates");
    assert!(c.inline_boxes.is_empty());
    assert!(c.inline_anchors.is_empty());
    assert!(c.line_widgets.is_empty());
    assert!(c.pills.is_empty());
    assert!(c.blocks.is_empty());
    assert!(c.soft_breaks.is_empty());

    el.set_content("replacement");
    let c2 = el.text.as_ref().unwrap().cold.get().unwrap();
    assert!(c2.highlights.is_empty());
    assert!(c2.helps.is_empty());
    assert!(c2.isolates.is_empty());
    assert!(c2.double_strikes.is_empty(), "set_content must clear double_strikes");
    assert!(c2.double_underlines.is_empty(), "set_content must clear double_underlines");
    assert!(c2.line_widgets.is_empty(), "set_content must clear line_widgets");
    assert!(c2.case_ranges.is_empty(), "set_content must clear case_ranges");
    assert!(c2.concealed.is_empty(), "set_content must clear concealed");
    assert!(c2.replacements.is_empty(), "set_content must clear replacements");
    assert!(c2.source_uncopied.is_empty(), "set_content must clear source_uncopied");
    assert!(c2.a11y_replacements.is_empty(), "set_content must clear a11y_replacements");
    assert!(c2.source_a11y_replacements.is_empty(), "set_content must clear source_a11y_replacements");
}

#[test]
fn double_decorations_remap_across_text_case_and_bidi_isolates() {
    // Uppercasing "ß" (2 bytes) expands to "SS" (2 bytes); lowercasing "İ" (2 bytes) expands to "i\u{307}" (3 bytes).
    let mut cased = spec_of(
        text("İ total")
            .double_underline(3, 8, Some(Color::WHITE))
            .double_strike(0, 2, None)
            .text_case(TextCase::Lowercase),
    );
    cased.apply_case();
    assert_eq!(cased.content, "i\u{307} total");
    assert_eq!(cased.cold.double_strikes, vec![(0, 3, None)]);
    assert_eq!(cased.cold.double_underlines, vec![(4, 9, Some(Color::WHITE))]);

    // Bidi isolate around "npm" (4..7) inserts LRI (3 bytes) and PDI (3 bytes).
    let mut iso = spec_of(
        text("run npm now")
            .isolate(4..7, crate::Direction::Ltr)
            .double_underline(4, 7, Some(Color::WHITE)) // strictly inside isolate
            .double_strike(8, 11, None), // after isolate
    );
    iso.apply_isolates();
    assert_eq!(iso.cold.double_underlines, vec![(7, 10, Some(Color::WHITE))]);
    assert_eq!(iso.cold.double_strikes, vec![(14, 17, None)]);
}

#[test]
fn remap_byte_ranges_moves_line_widgets_under_case_and_isolates_while_keeping_inline_anchors() {
    let mut cased = spec_of(
        text("İx")
            .inline(2, crate::InlineBox::new(8.0, 8.0), crate::el())
            .text_help(2..3, "after i-dot")
            .text_case(TextCase::Lowercase),
    );
    cased.cold.line_widgets.push(crate::text::LineWidgetRun { at: 2, height: 20.0, child: 0 });
    cased.apply_case();
    assert_eq!(cased.content, "i\u{307}x");
    assert_eq!(cased.cold.inline_boxes[0].at, 3);
    assert_eq!(cased.cold.inline_anchors[0].at, 2, "inline_anchors stay in authored bytes");
    assert_eq!(cased.cold.line_widgets[0].at, 3, "line_widgets follow cased byte offsets");
    assert_eq!(cased.cold.helps[0].range(), 3..4, "text_help follows cased byte offsets");

    let mut isolated = spec_of(text("run npm now").isolate(4..7, crate::Direction::Ltr).text_help(8..11, "after iso"));
    isolated.cold.line_widgets.push(crate::text::LineWidgetRun { at: 8, height: 20.0, child: 0 });
    isolated.apply_isolates();
    // LRI (3 bytes) + PDI (3 bytes) inserted around 4..7 shift byte 8 -> 14.
    assert_eq!(isolated.cold.line_widgets[0].at, 14, "line_widgets shift across bidi isolate marks");
    assert_eq!(isolated.cold.helps[0].range(), 14..17, "text_help shifts across bidi isolate marks");
}
