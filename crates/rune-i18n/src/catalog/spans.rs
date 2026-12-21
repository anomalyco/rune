//! Contiguous message text blobs and self-identifying span tables.
//!
//! Each locale's present messages are concatenated into a single UTF-8 `text` blob, paired with a
//! byte-oriented `spans` table in one of three little-endian encodings:
//!
//! - **Checkpointed `u16` lengths** (`PACKED_U16_MAGIC = 0xFFFF_FFFD`, used for `N >= 1` when
//!   every message fits in `0..=0xFFFE` bytes, `text.len() < 0xFFFF_FFFD`, and the packed table is
//!   strictly smaller than `8 * N` bytes, i.e. `N >= 3`):
//!   `[magic: u32, count: u32, checkpoints: [u32; ceil(N / 32)], lens: [u16; N]]`, where
//!   `0xFFFF` marks an absent key.
//! - **Monotonic `u32` offsets** (`PACKED_U32_MAGIC = 0xFFFF_FFFE`, used for `N >= 1` when any
//!   message is `>= 0xFFFF` bytes, `text.len() <= 0x7FFF_FFFF`, and the packed table is strictly
//!   smaller than `8 * N` bytes, i.e. `N >= 4`):
//!   `[magic: u32, count: u32, offsets: [u32; N + 1]]`, where bit 31 set on entry `i < N` marks an
//!   absent key (`start == end`), the lower 31 bits hold the byte offset in `text`, and entry `N`
//!   holds the terminal end offset with bit 31 clear.
//! - **Legacy `(start, len)` pairs** (empty `N == 0`, tiny tables where `packed >= 8 * N`, or
//!   hand-written/pre-existing `8 * N` tables): `N` pairs of `(start: u32, len: u32)` with
//!   `start = u32::MAX` marking an absent key.

#![forbid(unsafe_code)]

#[cfg(feature = "runtime")]
use std::sync::OnceLock;

/// Leading little-endian `u32` identifying a checkpointed `u16`-length span table.
const PACKED_U16_MAGIC: u32 = 0xFFFF_FFFD;
/// Leading little-endian `u32` identifying a monotonic 31-bit-offset `u32` span table.
const PACKED_U32_MAGIC: u32 = 0xFFFF_FFFE;
/// Sentinel `start` offset in the legacy `8 * N` format indicating an absent key.
const MISSING_U32: u32 = 0xFFFF_FFFF;
/// Sentinel `u16` length in the packed `u16` format indicating an absent key.
const MISSING_U16: u16 = 0xFFFF;
/// High bit on packed `u32` entries (`0..count`) indicating an absent key.
const U32_MISSING_BIT: u32 = 0x8000_0000;
/// Lower 31-bit byte-offset mask for packed `u32` entries.
const U32_OFFSET_MASK: u32 = 0x7FFF_FFFF;
/// Number of consecutive keys sharing one `u32` byte-offset checkpoint in the packed `u16` format.
const SPAN_BLOCK_KEYS: usize = 32;
/// Base-2 logarithm of [`SPAN_BLOCK_KEYS`] for block-index shifts.
#[cfg(feature = "runtime")]
const SPAN_BLOCK_SHIFT: u32 = 5;
/// Byte length of the `(magic: u32, count: u32)` header shared by both packed formats.
const PACKED_HEADER_BYTES: usize = 8;
/// Internal sentinel in [`BlobBuilder::lens`] (no valid `&str` can have length `usize::MAX`).
const MISSING_LEN: usize = usize::MAX;

#[cfg(feature = "runtime")]
const _: () = assert!(1usize << SPAN_BLOCK_SHIFT == SPAN_BLOCK_KEYS);

/// Returns `(lens_offset, total_bytes)` for a packed `u16` table holding `count` keys.
fn packed_u16_len(count: usize) -> Option<(usize, usize)> {
    let blocks = count.div_ceil(SPAN_BLOCK_KEYS);
    let checkpoints_bytes = blocks.checked_mul(4)?;
    let lens_offset = PACKED_HEADER_BYTES.checked_add(checkpoints_bytes)?;
    let lens_bytes = count.checked_mul(2)?;
    let total = lens_offset.checked_add(lens_bytes)?;
    Some((lens_offset, total))
}

/// Returns `total_bytes` for a packed `u32` offset table holding `count` keys.
fn packed_u32_len(count: usize) -> Option<usize> {
    let entries = count.checked_add(1)?;
    let body = entries.checked_mul(4)?;
    PACKED_HEADER_BYTES.checked_add(body)
}

#[cfg(feature = "runtime")]
#[derive(Clone, Copy)]
enum SpanFormat {
    PackedU16 { count: usize, lens_offset: usize },
    PackedU32 { count: usize },
    Legacy,
}

#[cfg(feature = "runtime")]
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(feature = "runtime")]
fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

/// Inspects the leading word of `spans` and verifies the exact byte length for packed encodings.
///
/// Returns `None` when a packed magic word is present with a truncated header, zero key count,
/// overflowing layout arithmetic, or a byte length that does not match the header's key count.
#[cfg(feature = "runtime")]
fn parse_header(spans: &[u8]) -> Option<SpanFormat> {
    if spans.len() < 4 {
        return Some(SpanFormat::Legacy);
    }
    match read_u32_le(spans, 0)? {
        PACKED_U16_MAGIC => {
            let count = usize::try_from(read_u32_le(spans, 4)?).ok()?;
            if count == 0 {
                return None;
            }
            let (lens_offset, total) = packed_u16_len(count)?;
            if spans.len() != total {
                return None;
            }
            Some(SpanFormat::PackedU16 { count, lens_offset })
        }
        PACKED_U32_MAGIC => {
            let count = usize::try_from(read_u32_le(spans, 4)?).ok()?;
            if count == 0 {
                return None;
            }
            let total = packed_u32_len(count)?;
            if spans.len() != total {
                return None;
            }
            Some(SpanFormat::PackedU32 { count })
        }
        _ => Some(SpanFormat::Legacy),
    }
}

#[cfg(feature = "runtime")]
fn span_count(spans: &[u8]) -> usize {
    match parse_header(spans) {
        Some(SpanFormat::PackedU16 { count, .. } | SpanFormat::PackedU32 { count }) => count,
        Some(SpanFormat::Legacy) => spans.len() / 8,
        None => 0,
    }
}

/// One locale's messages: every present message concatenated into `text`, paired with a `spans`
/// table (either packed checkpointed `u16` lengths, packed monotonic `u32` offsets, or legacy
/// little-endian `(start, len)` `u32` pairs with `start = u32::MAX` for absent keys).
///
/// A locale's messages are in the program ([`Messages::new`]) or come at run time
/// ([`Messages::later`], [`super::Catalog::load_json`]): a web build keeps only the source
/// locale's in its module and fetches the one a page shows.
#[cfg(feature = "runtime")]
#[derive(Debug)]
pub struct Messages {
    embedded: Option<(&'static str, &'static [u8])>,
    web_assets: Option<(&'static str, &'static str)>,
    loaded: OnceLock<(&'static str, &'static [u8])>,
    pub(super) isolated: OnceLock<(&'static str, &'static [u8])>,
}

#[cfg(feature = "runtime")]
impl Messages {
    pub const fn new(text: &'static str, spans: &'static [u8]) -> Self {
        Self {
            embedded: Some((text, spans)),
            web_assets: None,
            loaded: OnceLock::new(),
            isolated: OnceLock::new(),
        }
    }

    /// A locale whose messages come at run time: until then it has none, so every lookup falls
    /// back to the source locale.
    pub const fn later() -> Self {
        Self {
            embedded: None,
            web_assets: None,
            loaded: OnceLock::new(),
            isolated: OnceLock::new(),
        }
    }

    /// A locale whose messages come at run time from hashed web asset paths (`i18n/<id>.<hash>.txt`
    /// and `i18n/<id>.<hash>.spans`), emitted by `codegen` for browser builds.
    pub const fn later_web(text_path: &'static str, spans_path: &'static str) -> Self {
        Self {
            embedded: None,
            web_assets: Some((text_path, spans_path)),
            loaded: OnceLock::new(),
            isolated: OnceLock::new(),
        }
    }

    /// The relative `(text_path, spans_path)` web assets registered for this locale, if any.
    pub const fn web_assets(&self) -> Option<(&'static str, &'static str)> {
        self.web_assets
    }

    /// Whether the messages are here: in the program, or loaded.
    pub fn present(&self) -> bool {
        self.embedded.is_some() || self.loaded.get().is_some()
    }

    pub(super) fn slice_in((text, spans): (&'static str, &'static [u8]), key: usize) -> Option<&'static str> {
        match parse_header(spans)? {
            SpanFormat::PackedU16 { count, lens_offset } => {
                if key >= count {
                    return None;
                }
                let key_off = lens_offset.checked_add(key.checked_mul(2)?)?;
                let len = read_u16_le(spans, key_off)?;
                if len == MISSING_U16 {
                    return None;
                }
                let block = key >> SPAN_BLOCK_SHIFT;
                let block_start = key & !(SPAN_BLOCK_KEYS - 1);
                let cp_off = PACKED_HEADER_BYTES.checked_add(block.checked_mul(4)?)?;
                let mut start = usize::try_from(read_u32_le(spans, cp_off)?).ok()?;
                let scan_start = lens_offset.checked_add(block_start.checked_mul(2)?)?;
                for chunk in spans.get(scan_start..key_off)?.chunks_exact(2) {
                    let prev = u16::from_le_bytes([chunk[0], chunk[1]]);
                    if prev != MISSING_U16 {
                        start = start.checked_add(usize::from(prev))?;
                    }
                }
                let end = start.checked_add(usize::from(len))?;
                text.get(start..end)
            }
            SpanFormat::PackedU32 { count } => {
                if key >= count {
                    return None;
                }
                let at = PACKED_HEADER_BYTES.checked_add(key.checked_mul(4)?)?;
                let lo = read_u32_le(spans, at)?;
                if lo & U32_MISSING_BIT != 0 {
                    return None;
                }
                let hi = read_u32_le(spans, at.checked_add(4)?)?;
                let start = usize::try_from(lo).ok()?;
                let end = usize::try_from(hi & U32_OFFSET_MASK).ok()?;
                text.get(start..end)
            }
            SpanFormat::Legacy => {
                let at = key.checked_mul(8)?;
                let start = read_u32_le(spans, at)?;
                if start == MISSING_U32 {
                    return None;
                }
                let len = read_u32_le(spans, at.checked_add(4)?)?;
                let text_end = start.checked_add(len)?;
                text.get(usize::try_from(start).ok()?..usize::try_from(text_end).ok()?)
            }
        }
    }

    /// The message for key index `key`, or `None` when this locale lacks it.
    pub fn get(&self, key: usize) -> Option<&'static str> {
        let raw = self.embedded.or_else(|| self.loaded.get().copied())?;
        Self::slice_in(raw, key)
    }

    /// The message for key index `key`, wrapped in LRI/PDI (`\u{2066}...\u{2069}`) so an LTR
    /// fallback renders in order inside an RTL locale, or `None` when this locale lacks it.
    ///
    /// Verifies `key` is present before initializing the isolated table so missing keys on
    /// intermediate LTR locales never allocate unnecessarily.
    pub(crate) fn get_isolated(&self, key: usize) -> Option<&'static str> {
        let raw = self.embedded.or_else(|| self.loaded.get().copied())?;
        self.get_isolated_in(raw, key)
    }

    pub(super) fn get_isolated_in(
        &self,
        raw: (&'static str, &'static [u8]),
        key: usize,
    ) -> Option<&'static str> {
        Self::slice_in(raw, key)?;
        let iso = self.isolated.get_or_init(|| {
            let count = span_count(raw.1);
            let mut builder = BlobBuilder::with_capacity(count);
            builder
                .text
                .reserve(raw.0.len().saturating_add(count.saturating_mul(6)));
            for idx in 0..count {
                if let Some(msg) = Self::slice_in(raw, idx) {
                    builder.push_isolated(msg);
                } else {
                    builder.push_missing();
                }
            }
            let (text, spans) = builder.finish();
            let text: &'static str = Box::leak(text.into_boxed_str());
            let spans: &'static [u8] = Box::leak(spans.into_boxed_slice());
            (text, spans)
        });
        Self::slice_in(*iso, key)
    }

    /// Publishes an owned `(text, spans)` table at most once, giving the buffers `'static`
    /// lifetime only for the single winning initializer and dropping them otherwise.
    pub(super) fn publish_owned(&self, text: Box<str>, spans: Box<[u8]>) -> bool {
        self.publish_with(move || {
            let text: &'static str = Box::leak(text);
            let spans: &'static [u8] = Box::leak(spans);
            (text, spans)
        })
    }

    /// Initializes `self.loaded` at most once. Only the single winning caller invokes `init`; any
    /// concurrent loser or already-embedded locale drops `init` without running it.
    pub(super) fn publish_with(&self, init: impl FnOnce() -> (&'static str, &'static [u8])) -> bool {
        if self.embedded.is_some() {
            return false;
        }
        let mut published = false;
        self.loaded.get_or_init(|| {
            published = true;
            init()
        });
        published
    }
}

/// The error for a run-time span table whose length doesn't match the catalog's key count.
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn span_table_mismatch(bytes: usize, keys: usize) -> String {
    format!("the span table has {bytes} bytes, the catalog has {keys} keys")
}

/// The error for a run-time span entry that points outside the text blob or off a UTF-8 boundary.
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn invalid_span(key: usize, start: u32, len: u32, text_len: usize) -> String {
    format!("invalid span for key {key}: start={start}, len={len}, text_len={text_len}")
}

/// The error for a packed `u16` block checkpoint that disagrees with the running byte offset.
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn invalid_checkpoint(block: usize, got: u32, expected: usize) -> String {
    format!("invalid span checkpoint for block {block}: got {got}, expected {expected}")
}

/// The error for a text blob whose byte length reaches the reserved packed-span magic range.
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
fn text_blob_too_large(text_len: usize) -> String {
    format!(
        "text blob has {text_len} bytes, maximum is {}",
        PACKED_U16_MAGIC - 1
    )
}

/// Validates every span entry against `text` and `key_count` before publishing or leaking heap
/// buffers.
#[cfg(feature = "runtime")]
pub(super) fn validate_spans(text: &str, spans: &[u8], key_count: usize) -> Result<(), String> {
    let Ok(text_len_u32) = u32::try_from(text.len()) else {
        return Err(text_blob_too_large(text.len()));
    };
    if text_len_u32 >= PACKED_U16_MAGIC {
        return Err(text_blob_too_large(text.len()));
    }
    let Some(format) = parse_header(spans) else {
        return Err(span_table_mismatch(spans.len(), key_count));
    };
    match format {
        SpanFormat::PackedU16 { count, lens_offset } => {
            if count != key_count {
                return Err(span_table_mismatch(spans.len(), key_count));
            }
            validate_packed_u16(text, spans, count, lens_offset)
        }
        SpanFormat::PackedU32 { count } => {
            if count != key_count {
                return Err(span_table_mismatch(spans.len(), key_count));
            }
            validate_packed_u32(text, spans, count)
        }
        SpanFormat::Legacy => validate_legacy(text, spans, key_count),
    }
}

#[cfg(feature = "runtime")]
fn validate_packed_u16(
    text: &str,
    spans: &[u8],
    count: usize,
    lens_offset: usize,
) -> Result<(), String> {
    let mut cursor: usize = 0;
    let checkpoints = &spans[PACKED_HEADER_BYTES..lens_offset];
    let lens = &spans[lens_offset..];
    for (block, cp_bytes) in checkpoints.chunks_exact(4).enumerate() {
        let cp = u32::from_le_bytes([cp_bytes[0], cp_bytes[1], cp_bytes[2], cp_bytes[3]]);
        if usize::try_from(cp).ok() != Some(cursor) {
            return Err(invalid_checkpoint(block, cp, cursor));
        }
        let first_key = block * SPAN_BLOCK_KEYS;
        let end_key = count.min(first_key.saturating_add(SPAN_BLOCK_KEYS));
        for (offset, len_bytes) in lens[first_key * 2..end_key * 2].chunks_exact(2).enumerate() {
            let key = first_key + offset;
            let raw_len = u16::from_le_bytes([len_bytes[0], len_bytes[1]]);
            if raw_len == MISSING_U16 {
                continue;
            }
            let Some(end) = cursor.checked_add(usize::from(raw_len)) else {
                return Err(invalid_span(key, cursor as u32, u32::from(raw_len), text.len()));
            };
            if end > text.len()
                || !text.is_char_boundary(cursor)
                || !text.is_char_boundary(end)
            {
                return Err(invalid_span(key, cursor as u32, u32::from(raw_len), text.len()));
            }
            cursor = end;
        }
    }
    Ok(())
}

#[cfg(feature = "runtime")]
fn validate_packed_u32(text: &str, spans: &[u8], count: usize) -> Result<(), String> {
    let mut entries = spans[PACKED_HEADER_BYTES..]
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let Some(mut cur_raw) = entries.next() else {
        return Err(span_table_mismatch(spans.len(), count));
    };
    for key in 0..count {
        let Some(next_raw) = entries.next() else {
            return Err(span_table_mismatch(spans.len(), count));
        };
        let missing = cur_raw & U32_MISSING_BIT != 0;
        let start_u32 = cur_raw & U32_OFFSET_MASK;
        let end_u32 = next_raw & U32_OFFSET_MASK;
        let (Ok(start), Ok(end)) = (usize::try_from(start_u32), usize::try_from(end_u32)) else {
            return Err(invalid_span(
                key,
                start_u32,
                end_u32.saturating_sub(start_u32),
                text.len(),
            ));
        };
        if end < start
            || (missing && start != end)
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            return Err(invalid_span(
                key,
                start_u32,
                end_u32.saturating_sub(start_u32),
                text.len(),
            ));
        }
        cur_raw = next_raw;
    }
    if cur_raw & U32_MISSING_BIT != 0 {
        return Err(invalid_span(count, cur_raw, 0, text.len()));
    }
    let Ok(tail) = usize::try_from(cur_raw) else {
        return Err(invalid_span(count, cur_raw, 0, text.len()));
    };
    if tail > text.len() || !text.is_char_boundary(tail) {
        return Err(invalid_span(count, cur_raw, 0, text.len()));
    }
    Ok(())
}

#[cfg(feature = "runtime")]
fn validate_legacy(text: &str, spans: &[u8], key_count: usize) -> Result<(), String> {
    let Some(expected) = key_count.checked_mul(8) else {
        return Err(span_table_mismatch(spans.len(), key_count));
    };
    if spans.len() != expected {
        return Err(span_table_mismatch(spans.len(), key_count));
    }
    for (idx, span) in spans.chunks_exact(8).enumerate() {
        let start = u32::from_le_bytes([span[0], span[1], span[2], span[3]]);
        if start == MISSING_U32 {
            continue;
        }
        let len = u32::from_le_bytes([span[4], span[5], span[6], span[7]]);
        let Some(end) = start.checked_add(len) else {
            return Err(invalid_span(idx, start, len, text.len()));
        };
        let (Ok(start_usize), Ok(end_usize)) = (usize::try_from(start), usize::try_from(end))
        else {
            return Err(invalid_span(idx, start, len, text.len()));
        };
        if end_usize > text.len()
            || !text.is_char_boundary(start_usize)
            || !text.is_char_boundary(end_usize)
        {
            return Err(invalid_span(idx, start, len, text.len()));
        }
    }
    Ok(())
}

/// Accumulates a contiguous `(text, spans)` blob and emits the smallest valid span encoding on
/// [`Self::finish`].
pub(crate) struct BlobBuilder {
    text: String,
    lens: Vec<usize>,
    max_len: usize,
}

impl BlobBuilder {
    pub(crate) fn with_capacity(keys: usize) -> Self {
        Self {
            text: String::new(),
            lens: Vec::with_capacity(keys),
            max_len: 0,
        }
    }

    pub(crate) fn push(&mut self, msg: &str) {
        self.text.push_str(msg);
        self.record(msg.len());
    }

    fn push_isolated(&mut self, msg: &str) {
        let start = self.text.len();
        self.text.push('\u{2066}');
        self.text.push_str(msg);
        self.text.push('\u{2069}');
        let len = self.text.len() - start;
        self.record(len);
    }

    pub(crate) fn push_missing(&mut self) {
        self.lens.push(MISSING_LEN);
    }

    fn record(&mut self, len: usize) {
        if len > self.max_len {
            self.max_len = len;
        }
        self.lens.push(len);
    }

    pub(crate) fn finish(self) -> (String, Vec<u8>) {
        let count = self.lens.len();
        if count == 0 {
            return (self.text, Vec::new());
        }
        let legacy_bytes = count.checked_mul(8);
        if u32::try_from(count).is_ok() {
            if let Ok(text_len_u32) = u32::try_from(self.text.len()) {
                if self.max_len < usize::from(MISSING_U16) && text_len_u32 < PACKED_U16_MAGIC {
                    if let (Some((_, total)), Some(legacy)) = (packed_u16_len(count), legacy_bytes)
                    {
                        if total < legacy {
                            return (self.text, encode_packed_u16(&self.lens, total));
                        }
                    }
                }
                if text_len_u32 <= U32_OFFSET_MASK {
                    if let (Some(total), Some(legacy)) = (packed_u32_len(count), legacy_bytes) {
                        if total < legacy {
                            return (self.text, encode_packed_u32(&self.lens, total));
                        }
                    }
                }
            }
        }
        (self.text, encode_legacy(&self.lens))
    }
}

fn encode_packed_u16(lens: &[usize], total: usize) -> Vec<u8> {
    let mut spans = Vec::with_capacity(total);
    spans.extend_from_slice(&PACKED_U16_MAGIC.to_le_bytes());
    spans.extend_from_slice(&(lens.len() as u32).to_le_bytes());
    let mut cursor: u32 = 0;
    for chunk in lens.chunks(SPAN_BLOCK_KEYS) {
        spans.extend_from_slice(&cursor.to_le_bytes());
        for &len in chunk {
            if len != MISSING_LEN {
                cursor += len as u32;
            }
        }
    }
    for &len in lens {
        let encoded = if len == MISSING_LEN {
            MISSING_U16
        } else {
            len as u16
        };
        spans.extend_from_slice(&encoded.to_le_bytes());
    }
    debug_assert_eq!(spans.len(), total);
    spans
}

fn encode_packed_u32(lens: &[usize], total: usize) -> Vec<u8> {
    let mut spans = Vec::with_capacity(total);
    spans.extend_from_slice(&PACKED_U32_MAGIC.to_le_bytes());
    spans.extend_from_slice(&(lens.len() as u32).to_le_bytes());
    let mut cursor: u32 = 0;
    for &len in lens {
        if len == MISSING_LEN {
            spans.extend_from_slice(&(cursor | U32_MISSING_BIT).to_le_bytes());
        } else {
            spans.extend_from_slice(&cursor.to_le_bytes());
            cursor += len as u32;
        }
    }
    spans.extend_from_slice(&cursor.to_le_bytes());
    debug_assert_eq!(spans.len(), total);
    spans
}

fn encode_legacy(lens: &[usize]) -> Vec<u8> {
    let mut spans = Vec::with_capacity(lens.len().saturating_mul(8));
    let mut cursor: usize = 0;
    for &len in lens {
        if len == MISSING_LEN {
            spans.extend_from_slice(&MISSING_U32.to_le_bytes());
            spans.extend_from_slice(&0u32.to_le_bytes());
        } else {
            spans.extend_from_slice(&(cursor as u32).to_le_bytes());
            spans.extend_from_slice(&(len as u32).to_le_bytes());
            cursor += len;
        }
    }
    spans
}

/// The messages for `keys` concatenated, and a self-identifying span table (checkpointed `u16`
/// lengths, monotonic `u32` offsets, or legacy `(start, len)` `u32` pairs for tiny/empty tables):
/// a locale's blob, made the same way at build time (`codegen`) and at run time
/// (`Catalog::load_json`). When `message` lacks a key and `isolate` returns an LTR fallback
/// message for an RTL locale, the fallback is stored between LRI and PDI (`\u{2066}...\u{2069}`)
/// so LTR text renders in order inside an RTL row.
pub(crate) fn blob<'m, 's>(
    keys: &[&str],
    message: impl Fn(&str) -> Option<&'m str>,
    isolate: impl Fn(&str) -> Option<&'s str>,
) -> (String, Vec<u8>) {
    let mut builder = BlobBuilder::with_capacity(keys.len());
    for key in keys {
        if let Some(msg) = message(key) {
            builder.push(msg);
        } else if let Some(fallback) = isolate(key) {
            builder.push_isolated(fallback);
        } else {
            builder.push_missing();
        }
    }
    builder.finish()
}

#[cfg(test)]
#[cfg(feature = "runtime")]
mod tests {
    use super::{
        BlobBuilder, MISSING_U16, MISSING_U32, Messages, PACKED_U16_MAGIC, PACKED_U32_MAGIC,
        SPAN_BLOCK_KEYS, U32_MISSING_BIT, blob, validate_spans,
    };

    fn magic_of(spans: &[u8]) -> Option<u32> {
        let head = spans.get(0..4)?;
        Some(u32::from_le_bytes([head[0], head[1], head[2], head[3]]))
    }

    fn write_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u16(buf: &mut [u8], offset: usize, value: u16) {
        buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn legacy_entry(start: u32, len: u32) -> [u8; 8] {
        let s = start.to_le_bytes();
        let l = len.to_le_bytes();
        [s[0], s[1], s[2], s[3], l[0], l[1], l[2], l[3]]
    }

    fn leak_messages(text: String, spans: Vec<u8>) -> Messages {
        Messages::new(
            Box::leak(text.into_boxed_str()),
            Box::leak(spans.into_boxed_slice()),
        )
    }

    fn build_from(items: &[Option<&str>]) -> (String, Vec<u8>) {
        let mut builder = BlobBuilder::with_capacity(items.len());
        for &item in items {
            match item {
                Some(msg) => builder.push(msg),
                None => builder.push_missing(),
            }
        }
        builder.finish()
    }

    #[test]
    fn round_trip_block_boundaries_and_tiny_legacy_fallback() {
        let samples = [
            "hi",
            "",
            "caf\u{00e9}",
            "\u{65e5}\u{672c}\u{8a9e}",
            "\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}",
            "\u{1f680}\u{1f30d}",
            "\u{2066}LTR\u{2069}",
        ];
        for count in [0usize, 1, 2, 3, 31, 32, 33, 64, 65, 100] {
            let mut items: Vec<Option<&str>> = Vec::with_capacity(count);
            for i in 0..count {
                if i % 5 == 2 {
                    items.push(None);
                } else {
                    items.push(Some(samples[i % samples.len()]));
                }
            }
            let (text, spans) = build_from(&items);
            assert_eq!(validate_spans(&text, &spans, count), Ok(()));
            if count == 0 {
                assert!(spans.is_empty());
            } else if count <= 2 {
                assert_eq!(spans.len(), count * 8);
                assert_ne!(magic_of(&spans), Some(PACKED_U16_MAGIC));
            } else {
                let blocks = count.div_ceil(SPAN_BLOCK_KEYS);
                assert_eq!(magic_of(&spans), Some(PACKED_U16_MAGIC));
                assert_eq!(spans.len(), 8 + blocks * 4 + count * 2);
                assert!(spans.len() < count * 8);
            }
            let messages = leak_messages(text, spans);
            for (i, &expected) in items.iter().enumerate() {
                assert_eq!(messages.get(i), expected, "count={count}, key={i}");
                let expected_iso = expected.map(|s| format!("\u{2066}{s}\u{2069}"));
                assert_eq!(
                    messages.get_isolated(i),
                    expected_iso.as_deref(),
                    "isolated count={count}, key={i}"
                );
            }
            assert_eq!(messages.get(count), None);
            assert_eq!(messages.get(usize::MAX), None);
        }
    }

    #[test]
    fn blob_isolates_missing_keys_and_handles_all_missing_and_empty_blocks() {
        let mut builder = BlobBuilder::with_capacity(65);
        for i in 0..65usize {
            if i == 0 {
                builder.push("");
            } else if i == 64 {
                builder.push("tail");
            } else {
                builder.push_missing();
            }
        }
        let (text, spans) = builder.finish();
        assert_eq!(text, "tail");
        assert_eq!(magic_of(&spans), Some(PACKED_U16_MAGIC));
        assert_eq!(validate_spans(&text, &spans, 65), Ok(()));
        let messages = leak_messages(text, spans);
        assert_eq!(messages.get(0), Some(""));
        for i in 1..64usize {
            assert_eq!(messages.get(i), None);
        }
        assert_eq!(messages.get(64), Some("tail"));

        let keys = ["a", "b", "c", "d"];
        let (iso_text, iso_spans) = blob(&keys, |k| if k == "a" { Some("ok") } else { None }, |k| {
            if k == "b" { Some("Save.") } else { None }
        });
        assert_eq!(magic_of(&iso_spans), Some(PACKED_U16_MAGIC));
        assert_eq!(validate_spans(&iso_text, &iso_spans, 4), Ok(()));
        let iso_msgs = leak_messages(iso_text, iso_spans);
        assert_eq!(iso_msgs.get(0), Some("ok"));
        assert_eq!(iso_msgs.get(1), Some("\u{2066}Save.\u{2069}"));
        assert_eq!(iso_msgs.get(2), None);
        assert_eq!(iso_msgs.get(3), None);

        let (all_none_text, all_none_spans) = build_from(&[None, None, None]);
        assert!(all_none_text.is_empty());
        assert_eq!(magic_of(&all_none_spans), Some(PACKED_U16_MAGIC));
        assert_eq!(validate_spans(&all_none_text, &all_none_spans, 3), Ok(()));
        let all_none = leak_messages(all_none_text, all_none_spans);
        assert_eq!(all_none.get(0), None);
        assert_eq!(all_none.get(2), None);
    }

    #[test]
    fn u16_to_u32_threshold_at_65534_and_65535() {
        let max_u16 = "a".repeat(usize::from(MISSING_U16) - 1);
        assert_eq!(max_u16.len(), 65_534);
        let (t16, s16) = build_from(&[Some(&max_u16), None, Some(""), Some("end")]);
        assert_eq!(magic_of(&s16), Some(PACKED_U16_MAGIC));
        assert_eq!(validate_spans(&t16, &s16, 4), Ok(()));
        let m16 = leak_messages(t16, s16);
        assert_eq!(m16.get(0).map(str::len), Some(65_534));
        assert_eq!(m16.get(1), None);
        assert_eq!(m16.get(2), Some(""));
        assert_eq!(m16.get(3), Some("end"));

        let min_u32 = "b".repeat(usize::from(MISSING_U16));
        assert_eq!(min_u32.len(), 65_535);
        // For N = 3, packed u32 is 8 + 16 = 24 B == legacy 24 B, so legacy is emitted.
        let (t_small, s_small) = build_from(&[Some(&min_u32), None, Some("z")]);
        assert_eq!(s_small.len(), 24);
        assert_ne!(magic_of(&s_small), Some(PACKED_U32_MAGIC));
        assert_eq!(validate_spans(&t_small, &s_small, 3), Ok(()));

        // For N = 4, packed u32 is 8 + 20 = 28 B < legacy 32 B.
        let (t32, s32) = build_from(&[Some(&min_u32), None, Some(""), Some("end")]);
        assert_eq!(magic_of(&s32), Some(PACKED_U32_MAGIC));
        assert_eq!(s32.len(), 28);
        assert_eq!(validate_spans(&t32, &s32, 4), Ok(()));
        let m32 = leak_messages(t32, s32);
        assert_eq!(m32.get(0).map(str::len), Some(65_535));
        assert_eq!(m32.get(1), None);
        assert_eq!(m32.get(2), Some(""));
        assert_eq!(m32.get(3), Some("end"));
        assert_eq!(m32.get(4), None);
        assert_eq!(m32.get_isolated(3), Some("\u{2066}end\u{2069}"));
        assert_eq!(m32.get_isolated(1), None);
    }

    #[test]
    fn legacy_format_remains_compatible_including_missing_first_key() {
        let legacy = [
            legacy_entry(MISSING_U32, 0),
            legacy_entry(0, 5),
            legacy_entry(5, 0),
            legacy_entry(5, 6),
        ]
        .concat();
        let text = "hello\u{65e5}\u{672c}";
        assert_eq!(magic_of(&legacy), Some(MISSING_U32));
        assert_eq!(validate_spans(text, &legacy, 4), Ok(()));
        let messages = leak_messages(text.to_owned(), legacy);
        assert_eq!(messages.get(0), None);
        assert_eq!(messages.get(1), Some("hello"));
        assert_eq!(messages.get(2), Some(""));
        assert_eq!(messages.get(3), Some("\u{65e5}\u{672c}"));
        assert_eq!(messages.get(4), None);
    }

    #[test]
    fn validate_spans_rejects_malformed_packed_and_legacy_inputs() {
        let (t16, s16) = build_from(&[Some("ab"), Some("cd"), Some("ef")]);
        assert_eq!(validate_spans(&t16, &s16, 3), Ok(()));
        assert!(validate_spans(&t16, &s16, 2).is_err());
        assert!(validate_spans(&t16, &s16, 4).is_err());
        for cut in [4usize, 7, 8, s16.len() - 1] {
            assert!(validate_spans(&t16, &s16[..cut], 3).is_err(), "cut={cut}");
        }
        let mut oversized = s16.clone();
        oversized.push(0);
        assert!(validate_spans(&t16, &oversized, 3).is_err());

        // Zero-key and overflowing header counts are rejected.
        let zero_u16 = [PACKED_U16_MAGIC.to_le_bytes(), 0u32.to_le_bytes()].concat();
        assert!(validate_spans("", &zero_u16, 0).is_err());
        let zero_u32 = [
            PACKED_U32_MAGIC.to_le_bytes(),
            0u32.to_le_bytes(),
            0u32.to_le_bytes(),
        ]
        .concat();
        assert!(validate_spans("", &zero_u32, 0).is_err());
        let max_u16_hdr = [PACKED_U16_MAGIC.to_le_bytes(), u32::MAX.to_le_bytes()].concat();
        assert!(validate_spans("", &max_u16_hdr, 1).is_err());
        let max_u32_hdr = [PACKED_U32_MAGIC.to_le_bytes(), u32::MAX.to_le_bytes()].concat();
        assert!(validate_spans("", &max_u32_hdr, 1).is_err());

        // Bad block checkpoints (block 0 and block 1).
        let mut bad_cp0 = s16.clone();
        write_u32(&mut bad_cp0, 8, 2);
        assert!(validate_spans(&t16, &bad_cp0, 3).is_err());
        let many: Vec<Option<&str>> = vec![Some("x"); 33];
        let (tm, sm) = build_from(&many);
        let mut bad_cp1 = sm;
        write_u32(&mut bad_cp1, 12, 31);
        assert!(validate_spans(&tm, &bad_cp1, 33).is_err());

        // Span past text.len() and non-UTF-8 char boundary in packed u16.
        let mut past_end = s16.clone();
        write_u16(&mut past_end, 16, 3);
        assert!(validate_spans(&t16, &past_end, 3).is_err());
        let mut bad_utf8 = s16;
        write_u16(&mut bad_utf8, 12, 1);
        write_u16(&mut bad_utf8, 14, 1);
        write_u16(&mut bad_utf8, 16, 0);
        assert!(validate_spans("\u{00e9}", &bad_utf8, 3).is_err());

        // Direct lookup on truncated magic header never panics.
        static TRUNC: [u8; 4] = PACKED_U16_MAGIC.to_le_bytes();
        assert_eq!(Messages::new("hi", &TRUNC).get(0), None);
        // Legacy magic-prefix collision without matching packed layout and short tables fail.
        assert!(validate_spans("", &legacy_entry(PACKED_U16_MAGIC, 0), 1).is_err());
        assert!(validate_spans("hi", &[0; 3], 1).is_err());

        let make_u32 = |entries: &[u32]| {
            let count = (entries.len() - 1) as u32;
            let mut out = Vec::new();
            out.extend_from_slice(&PACKED_U32_MAGIC.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            for &entry in entries {
                out.extend_from_slice(&entry.to_le_bytes());
            }
            out
        };
        let valid_u32 = make_u32(&[0, 2, 2 | U32_MISSING_BIT, 2, 4]);
        assert_eq!(validate_spans("abcd", &valid_u32, 4), Ok(()));
        assert!(validate_spans("abcd", &valid_u32, 3).is_err());
        assert!(validate_spans("abcd", &valid_u32[..valid_u32.len() - 1], 4).is_err());
        let decreasing = make_u32(&[0, 3, 2, 2, 4]);
        assert!(validate_spans("abcd", &decreasing, 4).is_err());
        assert_eq!(leak_messages("abcd".to_owned(), decreasing).get(1), None);
        assert!(validate_spans("abcd", &make_u32(&[0, 1 | U32_MISSING_BIT, 2, 2, 4]), 4).is_err());
        assert!(validate_spans("abcd", &make_u32(&[0, 1, 2, 3, 4 | U32_MISSING_BIT]), 4).is_err());
        assert!(validate_spans("abcd", &make_u32(&[0, 1, 2, 3, 5]), 4).is_err());
        assert!(validate_spans("\u{00e9}\u{00e9}", &make_u32(&[0, 1, 2, 2, 4]), 4).is_err());
    }

    #[test]
    fn exact_size_for_4294_keys() {
        let items: Vec<Option<&str>> = (0..4_294usize)
            .map(|i| if i % 10 == 0 { None } else { Some("ok") })
            .collect();
        let (text, spans) = build_from(&items);
        assert_eq!(magic_of(&spans), Some(PACKED_U16_MAGIC));
        assert_eq!(spans.len(), 9_136);
        assert_eq!(4_294 * 8 - spans.len(), 25_216);
        assert_eq!(validate_spans(&text, &spans, 4_294), Ok(()));
        let msgs = leak_messages(text, spans);
        assert_eq!(msgs.get(0), None);
        assert_eq!(msgs.get(1), Some("ok"));
        assert_eq!(msgs.get(4_293), Some("ok"));
        assert_eq!(msgs.get(4_294), None);
    }
}