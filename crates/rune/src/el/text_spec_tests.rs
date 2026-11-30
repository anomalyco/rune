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
