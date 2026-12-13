//! UTF-16 code-unit to UTF-8 byte-offset mapping for platform speech boundaries,
//! SAPI 5 XML `<pitch>` entity-aware offset mapping, and Web Speech `charLength == 0`
//! word-end fallback.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::ops::Range;

/// Maps UTF-16 code-unit indices in an utterance back to guaranteed-valid UTF-8
/// `char_indices()` byte offsets in the original `&str`.
#[derive(Clone, Debug)]
pub(crate) struct Utf16Map {
    /// Length is `utf16_len + 1`. Each slot `i < utf16_len` stores the UTF-8 start byte
    /// of the scalar value covering UTF-16 unit `i`; the trailing sentinel stores `text.len()`.
    units: Box<[u32]>,
}

impl Utf16Map {
    /// Builds a UTF-16 -> UTF-8 lookup table for `text`.
    pub(crate) fn new(text: &str) -> Self {
        let mut units = Vec::with_capacity(text.len().saturating_add(1));
        for (byte_idx, ch) in text.char_indices() {
            let b = byte_idx as u32;
            units.push(b);
            if ch.len_utf16() == 2 {
                units.push(b);
            }
        }
        units.push(text.len() as u32);
        Self { units: units.into_boxed_slice() }
    }

    /// Total UTF-16 code units in the mapped string.
    #[inline]
    pub(crate) fn utf16_len(&self) -> usize {
        self.units.len().saturating_sub(1)
    }

    /// Total UTF-8 bytes in the mapped string.
    #[inline]
    pub(crate) fn utf8_len(&self) -> usize {
        self.units.last().copied().unwrap_or(0) as usize
    }

    /// Converts a UTF-16 code-unit offset into a valid UTF-8 byte offset, clamping
    /// out-of-range offsets (including `NSNotFound` / `usize::MAX`) to `utf8_len` and
    /// snapping low-surrogate offsets down to the start of their scalar value.
    #[inline]
    pub(crate) fn byte_offset(&self, utf16_idx: usize) -> usize {
        let total = self.utf16_len();
        self.units[utf16_idx.min(total)] as usize
    }

    /// Converts a UTF-16 `(start, len)` span into a valid UTF-8 byte range.
    ///
    /// Out-of-range starts/lengths (including `NSNotFound` and `usize::MAX`) are clamped
    /// to the string end. If `start` lands on a low surrogate it snaps down to the scalar
    /// value's start; if `end` lands on a low surrogate it snaps up to the scalar value's end
    /// so astral characters and emoji never split UTF-8 boundaries or collapse to empty.
    pub(crate) fn range(&self, utf16_start: usize, utf16_len: usize) -> Range<usize> {
        let total = self.utf16_len();
        let start_u16 = utf16_start.min(total);
        let mut end_u16 = utf16_start.saturating_add(utf16_len).min(total);

        let start_byte = self.units[start_u16] as usize;
        if end_u16 > start_u16 && end_u16 < total && self.units[end_u16] == self.units[end_u16 - 1]
        {
            end_u16 += 1;
        }
        let end_byte = self.units[end_u16] as usize;
        start_byte..end_byte.max(start_byte)
    }

    /// Like [`Self::range`], but returns `None` when `utf16_start` is past the end of the
    /// string (for example Apple `NSNotFound` / `usize::MAX`).
    pub(crate) fn checked_range(
        &self,
        utf16_start: usize,
        utf16_len: usize,
    ) -> Option<Range<usize>> {
        if utf16_start >= self.utf16_len() {
            return None;
        }
        Some(self.range(utf16_start, utf16_len))
    }
}

/// Entity-aware SAPI 5 XML `<pitch absmiddle="N">...</pitch>` payload and offset mapper.
///
/// SAPI 5 reports `SPEI_WORD_BOUNDARY` / `SPEI_SENTENCE_BOUNDARY` offsets in UTF-16 code
/// units of the XML string passed to `ISpVoice::Speak`. This struct maps every XML UTF-16
/// code unit (including `<pitch>` tags and `&amp;`/`&lt;`/`&gt;`/`&quot;`/`&apos;` entities)
/// back to valid UTF-8 byte offsets in the caller's original text.
#[derive(Clone, Debug)]
pub(crate) struct SapiXml {
    pub(crate) xml: String,
    /// Maps each UTF-16 code unit of `xml` (plus trailing sentinel) to the original UTF-8 byte offset.
    xml_utf16_to_byte: Box<[u32]>,
}

impl SapiXml {
    /// Wraps `text` in `<pitch absmiddle="{absmiddle}">...</pitch>` with XML escaping and
    /// builds the exact UTF-16 -> original UTF-8 byte offset table.
    pub(crate) fn build(text: &str, absmiddle: i32) -> Self {
        let clamped = absmiddle.clamp(-10, 10);
        let prefix = format!("<pitch absmiddle=\"{clamped}\">");
        let suffix = "</pitch>";

        let mut xml = String::with_capacity(prefix.len() + text.len() + suffix.len() + 16);
        let mut table = Vec::with_capacity(prefix.len() + text.len() + suffix.len() + 17);

        xml.push_str(&prefix);
        table.resize(prefix.len(), 0u32);

        for (orig_byte, ch) in text.char_indices() {
            let b = orig_byte as u32;
            let escaped: Option<&str> = match ch {
                '&' => Some("&amp;"),
                '<' => Some("&lt;"),
                '>' => Some("&gt;"),
                '"' => Some("&quot;"),
                '\'' => Some("&apos;"),
                _ => None,
            };
            if let Some(ent) = escaped {
                xml.push_str(ent);
                // All XML entities above are pure ASCII (1 UTF-16 unit per byte).
                for _ in 0..ent.len() {
                    table.push(b);
                }
            } else {
                xml.push(ch);
                table.push(b);
                if ch.len_utf16() == 2 {
                    table.push(b);
                }
            }
        }

        let end_byte = text.len() as u32;
        xml.push_str(suffix);
        // Suffix UTF-16 units + final sentinel all map to `text.len()`.
        for _ in 0..=suffix.len() {
            table.push(end_byte);
        }

        Self { xml, xml_utf16_to_byte: table.into_boxed_slice() }
    }

    /// Maps an XML UTF-16 `(start, len)` span reported by SAPI 5 back into a valid UTF-8
    /// byte range in the original unescaped text.
    pub(crate) fn map_xml_utf16_range(&self, xml_start: usize, xml_len: usize) -> Range<usize> {
        let total = self.xml_utf16_to_byte.len().saturating_sub(1);
        let s = xml_start.min(total);
        let mut e = xml_start.saturating_add(xml_len).min(total);

        let start_byte = self.xml_utf16_to_byte[s] as usize;
        if e > s {
            while e < total && self.xml_utf16_to_byte[e] == self.xml_utf16_to_byte[e - 1] {
                e += 1;
            }
        }
        let end_byte = self.xml_utf16_to_byte[e] as usize;
        start_byte..end_byte.max(start_byte)
    }
}

/// Resolves a Web Speech `boundary` event `(char_index, char_length)` into a UTF-8 word range.
///
/// When `utf16_len > 0`, maps directly via [`Utf16Map::range`]. When browsers omit
/// `charLength` (reporting `0` or `undefined`), scans forward from the UTF-8 start byte to
/// the end of the current word token so highlights remain accurate.
pub(crate) fn word_range_from_utf16(
    text: &str,
    map: &Utf16Map,
    utf16_start: usize,
    utf16_len: usize,
) -> Range<usize> {
    if utf16_len > 0 {
        return map.range(utf16_start, utf16_len);
    }
    let start = map.byte_offset(utf16_start);
    let rest = &text[start..];
    let mut chars = rest.char_indices().peekable();
    let Some((_, first)) = chars.next() else {
        return start..start;
    };
    if first.is_whitespace() {
        return start..start;
    }
    if !is_word_core(first) {
        return start..(start + first.len_utf8());
    }
    let mut end = start + first.len_utf8();
    while let Some((rel, ch)) = chars.next() {
        if is_word_core(ch) {
            end = start + rel + ch.len_utf8();
        } else if is_word_joiner(ch) {
            if let Some(&(_, next_ch)) = chars.peek() {
                if is_word_core(next_ch) {
                    end = start + rel + ch.len_utf8();
                    continue;
                }
            }
            break;
        } else {
            break;
        }
    }
    start..end
}

#[inline]
fn is_word_core(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

#[inline]
fn is_word_joiner(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2019}' | '-')
}

/// Finds the next word byte range at or after `cursor` in `text`.
///
/// Used by deterministic word-stepping (`FakeSpeech::step_word`) and SSML mark injection.
pub(crate) fn next_word_range(text: &str, cursor: usize) -> Option<Range<usize>> {
    if cursor >= text.len() {
        return None;
    }
    let rest = &text[cursor..];
    let mut iter = rest.char_indices().peekable();
    // Skip leading whitespace.
    let (start_rel, first) = loop {
        let (rel, ch) = iter.next()?;
        if !ch.is_whitespace() {
            break (rel, ch);
        }
    };
    let start = cursor + start_rel;
    if !is_word_core(first) {
        return Some(start..(start + first.len_utf8()));
    }
    let mut end = start + first.len_utf8();
    while let Some((rel, ch)) = iter.next() {
        if is_word_core(ch) {
            end = cursor + rel + ch.len_utf8();
        } else if is_word_joiner(ch) {
            if let Some(&(_, next_ch)) = iter.peek() {
                if is_word_core(next_ch) {
                    end = cursor + rel + ch.len_utf8();
                    continue;
                }
            }
            break;
        } else {
            break;
        }
    }
    Some(start..end)
}