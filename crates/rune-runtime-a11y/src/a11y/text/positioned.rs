//! AccessKit `Role::TextRun` projection and bounded word-start cache for
//! [`rune_text::PositionedText`].
//!
//! `PositionedText` is immutable once built, so each page's per-chunk Unicode word starts are
//! computed once and retained in a thread-local cache bounded by both entry count and memory
//! footprint. Scaling (`El::live_scale`, `PositionedText::view_box`) and scrolling transform
//! source coordinates linearly without re-segmenting the page.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::Arc;

use rune_text::{PositionedA11yChunk, PositionedText};

use super::runs::Line;
use super::{LINK_BASE, RUN_MAX_BYTES};
use crate::runtime::HashMap;
use crate::runtime::selection::positioned::PositionedTransform;

/// Maximum cached pages in the thread-local word-start cache.
const MAX_CACHE_ENTRIES: usize = 64;
/// Maximum resident bytes in the thread-local word-start cache.
const MAX_CACHE_BYTES: usize = 512 * 1024;

/// Flat, immutable per-chunk word-start indices for one [`PositionedText`].
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WordStarts {
    offsets: Box<[u32]>,
    #[doc(hidden)] pub data: Box<[u8]>,
}

impl WordStarts {
    fn byte_size(&self) -> usize {
        size_of::<Self>()
            + self.offsets.len() * size_of::<u32>()
            + self.data.len() * size_of::<u8>()
    }

    #[doc(hidden)] pub fn chunk(&self, idx: usize) -> &[u8] {
        let a = self.offsets[idx] as usize;
        let b = self.offsets[idx + 1] as usize;
        &self.data[a..b]
    }
}

/// FIFO-evicting cache bounded in both entry count and resident bytes.
#[doc(hidden)] pub struct WordStartCache {
    entries: HashMap<u64, Arc<WordStarts>>,
    order: VecDeque<u64>,
    #[doc(hidden)] pub bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub builds: usize,
}

impl Default for WordStartCache {
    fn default() -> Self {
        Self::new(MAX_CACHE_ENTRIES, MAX_CACHE_BYTES)
    }
}

impl WordStartCache {
    #[doc(hidden)] pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::default(),
            order: VecDeque::new(),
            bytes: 0,
            max_entries,
            max_bytes,
            #[cfg(any(test, feature = "test-helpers"))]
            builds: 0,
        }
    }

    #[doc(hidden)] pub fn get(&self, id: u64) -> Option<Arc<WordStarts>> {
        self.entries.get(&id).cloned()
    }

    #[doc(hidden)] pub fn insert(&mut self, id: u64, starts: Arc<WordStarts>) {
        let size = starts.byte_size();
        if self.max_entries == 0 || size > self.max_bytes {
            return;
        }
        self.bytes += size;
        match self.entries.insert(id, starts) {
            Some(old) => self.bytes = self.bytes.saturating_sub(old.byte_size()),
            None => self.order.push_back(id),
        }
        while self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(old) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old.byte_size());
            }
        }
    }

    #[doc(hidden)] pub fn get_or_build(
        &mut self,
        id: u64,
        text: &str,
        chunks: &[PositionedA11yChunk],
    ) -> Arc<WordStarts> {
        if let Some(hit) = self.get(id)
            && hit.offsets.len() == chunks.len() + 1
        {
            return hit;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.builds += 1;
        }
        let built = Arc::new(build_word_starts(text, chunks));
        self.insert(id, Arc::clone(&built));
        built
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn len(&self) -> usize { self.entries.len() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn bytes(&self) -> usize { self.bytes }
}

rune_core::tls::thread_local! {
    static WORD_STARTS: RefCell<WordStartCache> = RefCell::new(WordStartCache::default());
    static REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_word_starts_cache() {
    WORD_STARTS
        .try_with(|cell| {
            let evicted = match cell.try_borrow_mut() {
                Ok(mut cache) => {
                    let entries = std::mem::take(&mut cache.entries);
                    let order = std::mem::take(&mut cache.order);
                    cache.bytes = 0;
                    (entries, order)
                }
                Err(_) => return,
            };
            drop(evicted);
        })
        .ok();
}

fn register_rest_hook_once() {
    let register = REST_REGISTERED.try_with(|f| !f.replace(true)).unwrap_or(false);
    if register {
        rune_core::rest_hooks::register_thread_rest_hook(clear_word_starts_cache);
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_cache_for_test() {
    WORD_STARTS.with_borrow_mut(|c| *c = WordStartCache::default());
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn cache_builds_for_test() -> usize {
    WORD_STARTS.with_borrow(|c| c.builds)
}

/// Strips a trailing `"\r\n"` or `"\n"` line break from a chunk so word segmentation matches
/// Parley's line runs (never marking the trailing newline as a word start).
fn strip_trailing_break<'a>(text: &'a str, lengths: &'a [u8]) -> (&'a str, &'a [u8]) {
    if let Some(prefix) = text.strip_suffix("\r\n")
        && lengths.last() == Some(&2)
    {
        return (prefix, &lengths[..lengths.len() - 1]);
    }
    if let Some(prefix) = text.strip_suffix('\n')
        && lengths.last() == Some(&1)
    {
        return (prefix, &lengths[..lengths.len() - 1]);
    }
    (text, lengths)
}

/// Whether the split point `byte` inside a `> 255`-character logical line falls on a Unicode
/// word boundary (checked over a small window around `byte` to handle UAX #29 mid-word rules).
fn is_continuation_word_start(text: &str, line_start: usize, split_byte: usize, line_vis_end: usize) -> bool {
    if split_byte <= line_start || split_byte >= line_vis_end {
        return false;
    }
    let before = &text[line_start..split_byte];
    let after = &text[split_byte..line_vis_end];
    let left_start = before
        .char_indices()
        .rev()
        .nth(1)
        .map_or(line_start, |(i, _)| line_start + i);
    let right_end = after
        .char_indices()
        .nth(2)
        .map_or(line_vis_end, |(i, _)| split_byte + i);
    let window = &text[left_start..right_end];
    // `left_start` backs up at most 2 chars and `right_end` advances at most 2 chars, so
    // `window` holds at most 4 Unicode scalar values (each 1..=4 UTF-8 bytes).
    let (mut lengths, mut n) = ([0u8; 8], 0usize);
    let mut split_char = 0usize;
    for (off, ch) in window.char_indices() {
        if left_start + off < split_byte {
            split_char += 1;
        }
        debug_assert!(n < lengths.len());
        lengths[n] = ch.len_utf8() as u8;
        n += 1;
    }
    rune_text::segmenter::word_starts_for_lengths(window, &lengths[..n])
        .contains(&(split_char as u8))
}

fn build_word_starts(text: &str, chunks: &[PositionedA11yChunk]) -> WordStarts {
    let mut offsets = Vec::with_capacity(chunks.len() + 1);
    let mut data = Vec::new();
    offsets.push(0);

    let mut i = 0usize;
    while i < chunks.len() {
        let line_idx = chunks[i].line_idx;
        let mut end = i + 1;
        while end < chunks.len() && chunks[end].line_idx == line_idx {
            end += 1;
        }
        let line_start = chunks[i].range.start;
        let last_chunk = &chunks[end - 1];
        let last_text = text.get(last_chunk.range.clone()).unwrap_or_default();
        let (last_vis, _) = strip_trailing_break(last_text, &last_chunk.lengths);
        let line_vis_end = last_chunk.range.start + last_vis.len();

        for (k, chunk) in chunks[i..end].iter().enumerate() {
            let chunk_idx = i + k;
            let chunk_text = text.get(chunk.range.clone()).unwrap_or_default();
            let (vis_text, vis_lengths) = strip_trailing_break(chunk_text, &chunk.lengths);
            let ws = rune_text::segmenter::word_starts_for_lengths(vis_text, vis_lengths);
            let start_word = if chunk_idx == 0 {
                false
            } else if !chunk.continues_line {
                super::runs::first_segment_is_word(vis_text)
            } else {
                is_continuation_word_start(text, line_start, chunk.range.start, line_vis_end)
            };
            // Streams the leading word start and the in-range starts straight into `data`: no
            // `insert(0, ..)` shift of `ws` and no separate `retain` pass before the copy.
            let len = chunk.lengths.len();
            if start_word && ws.first() != Some(&0) && len > 0 {
                data.push(0);
            }
            data.extend(ws.iter().copied().filter(|&w| (w as usize) < len));
            offsets.push(data.len() as u32);
        }
        i = end;
    }

    WordStarts {
        offsets: offsets.into_boxed_slice(),
        data: data.into_boxed_slice(),
    }
}

/// Builds AccessKit [`Line`] runs for `pt` transformed into window points (before scroll shift)
/// through `tf`, reusing cached Unicode word starts.
#[doc(hidden)] pub fn positioned_lines(pt: &PositionedText, tf: PositionedTransform) -> Option<Vec<Line>> {
    let text = pt.text();
    if text.is_empty() || text.len() > RUN_MAX_BYTES {
        return None;
    }
    let max_runs = LINK_BASE as usize - 2;
    let mut chunks = Vec::with_capacity(pt.line_count().min(max_runs));
    let mut covered = 0usize;
    for chunk in pt.a11y_lines() {
        if chunks.len() >= max_runs || chunk.range.start != covered || chunk.range.end > text.len() {
            return None;
        }
        covered = chunk.range.end;
        chunks.push(chunk);
    }
    if chunks.is_empty() || covered != text.len() {
        return None;
    }

    let (word_starts, inserted) = WORD_STARTS.with_borrow_mut(|c| {
        let was_empty = c.entries.is_empty();
        let built = c.get_or_build(pt.id(), text, &chunks);
        (built, was_empty && !c.entries.is_empty())
    });
    if inserted {
        register_rest_hook_once();
    }
    let sx = if tf.sx.is_finite() { tf.sx.max(0.0) } else { 0.0 };

    let mut out = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let positions = chunk.positions.into_iter().map(|p| p * sx).collect();
        let widths = chunk.widths.into_iter().map(|w| w * sx).collect();
        out.push(Line {
            range: chunk.range,
            text: None,
            raw_offsets: None,
            rect: tf.rect_xywh(chunk.rect),
            lengths: chunk.lengths,
            positions,
            widths,
            word_starts: word_starts.chunk(idx).to_vec(),
            rtl: chunk.rtl,
            continues_line: chunk.continues_line,
            spelling_error: false, lang: None,
        });
    }
    Some(out)
}

#[cfg(test)]
#[path = "positioned_tests.rs"]
mod tests;
