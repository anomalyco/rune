use std::borrow::Cow;

use super::{has_replaced_labels, spoken_slice, spoken_text};
use crate::el::TextSpec;
use crate::{InlineImage, Pixels, text};

fn spec_of(el: crate::El) -> TextSpec { el.text.as_deref().expect("a text").clone() }

/// dev's `spoken_slice`, transcribed: labels in, uncopied bytes kept.
fn dev_spoken_slice(spec: &TextSpec, start: u32, end: u32) -> String {
    let end = end.min(spec.content.len() as u32);
    let start = start.min(end);
    if !has_replaced_labels(spec) {
        return spec.source_slice(start, end).unwrap_or("").to_owned();
    }
    let mut out = String::new();
    let mut cur = start;
    for p in &spec.cold.pills {
        let Some(label) = p.bare.as_deref().filter(|b| b.replace.is_some()).and_then(|b| b.label.as_deref()) else { continue };
        if p.end <= cur || p.start >= end { continue; }
        let stop = p.start.max(cur).min(end);
        if cur < stop && let Some(chunk) = spec.source_slice(cur, stop) { out.push_str(chunk); }
        out.push_str(label);
        cur = p.end.min(end);
    }
    if cur < end && let Some(tail) = spec.source_slice(cur, end) { out.push_str(tail); }
    out
}

#[test]
fn a_reader_never_hears_uncopied_padding_or_bidi_isolates() {
    let s = "run \u{202f}\u{202f}\u{2066}ls\u{2069}\u{202f}\u{202f} now";
    let (open, close, pad) = ("run ".len(), s.len() - " now".len(), "\u{202f}\u{202f}\u{2066}".len());
    let spec = spec_of(text(s).uncopied(open..open + pad).uncopied(close - pad..close));
    assert_eq!(spoken_text(&spec), "run ls now");
    assert!(dev_spoken_slice(&spec, 0, s.len() as u32).contains('\u{2066}'), "dev said the isolates");
    assert_eq!(spoken_slice(&spec, 0, (open + pad + 2) as u32), "run ls");
}

#[test]
fn texts_without_uncopied_bytes_read_as_on_dev() {
    let plain = spec_of(text("plain words"));
    assert!(matches!(spoken_text(&plain), Cow::Borrowed(s) if std::ptr::eq(s, plain.source_text())));
    let formula = spec_of(text("so $e^x$ grows, $y$ too").inline_image(3..8, InlineImage::new(Pixels::new(), 14.0, 9.0, 0.5).label("e to the x"))
        .inline_image(16..19, InlineImage::new(Pixels::new(), 6.0, 9.0, 0.5).label("y")));
    assert_eq!(spoken_text(&formula), "so e to the x grows, y too");
    let len = formula.content.len() as u32;
    for start in 0..=len {
        for end in start..=len + 2 {
            assert_eq!(spoken_slice(&formula, start, end), dev_spoken_slice(&formula, start, end), "{start}..{end}");
        }
    }
}
