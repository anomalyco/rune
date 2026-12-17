//! Words in Thai, Lao, Khmer, Burmese, Chinese and Japanese from the browser's `Intl.Segmenter`
//! (segmenter.js): the web build links none of ICU4X's dictionaries (about 3 MB), and Parley takes
//! these boundaries for those runs' words and, in Thai, Lao, Khmer and Burmese, their line breaks
//! (`engine::analyze`). A double-click takes its words from here too.

use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/src/segmenter/web.js")]
extern "C" {
    #[wasm_bindgen(js_name = hasSegmenter)]
    fn has_segmenter() -> bool;
    #[wasm_bindgen(js_name = wordBounds)]
    fn word_bounds(text: &str, language: &str) -> Vec<u32>;
}

/// Gives Parley the browser's word boundaries, once per page.
pub(crate) fn install() {
}

/// The boundaries strictly inside `text` (byte offsets, ascending) for one dictionary language.
/// Returns `false` when the host lacks `Intl.Segmenter`.
pub(super) fn dictionary_words(text: &str, language: &str, out: &mut Vec<usize>) -> bool {
    if text.is_empty() {
        return true;
    }
    if !has_segmenter() {
        return false;
    }
    out.extend(bytes(text, &word_bounds(text, language)));
    true
}

/// `text`'s word boundaries by the browser's rules and dictionaries, as byte offsets, ascending,
/// ending with `text.len()` (empty for `""`), falling back to `rune-unicode`'s UAX #29
/// rule-based segmentation when `Intl.Segmenter` is unavailable.
pub(crate) fn words(text: &str) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    if !has_segmenter() {
        return rune_unicode::word_break_boundaries(text).filter(|&b| b > 0).collect();
    }
    let mut out: Vec<usize> = bytes(text, &word_bounds(text, "und")).collect();
    if out.last() != Some(&text.len()) { out.push(text.len()); }
    out
}

/// UTF-16 offsets into `text` as byte offsets.
fn bytes<'a>(text: &'a str, utf16: &'a [u32]) -> impl Iterator<Item = usize> + 'a {
    let mut chars = text.char_indices().peekable();
    let mut unit = 0u32;
    utf16.iter().filter_map(move |&want| {
        while unit < want {
            let (_, c) = chars.next()?;
            unit += c.len_utf16() as u32;
        }
        (unit == want).then(|| chars.peek().map_or(text.len(), |&(at, _)| at))
    })
}
