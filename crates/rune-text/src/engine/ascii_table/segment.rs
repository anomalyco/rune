//! Contextual/ligature dirty-span planner ([`SegmentPlan`]) for mixed plain-ASCII runs.

#![forbid(unsafe_code)]

use super::context::normalize_byte;
use super::{ASCII_END, ASCII_START, AsciiShapeTable, has_byte};

pub(crate) const INLINE_DIRTY_SPANS: usize = 8;
pub(crate) const MAX_DIRTY_SPANS: usize = 512;
const MAX_RAW_DIRTY_SPANS: usize = 8_192;
const BYTES_PER_DIRTY_SPAN_BUDGET: usize = 64;
/// Minimum clean bytes for a single-span plan (keeps shaping at one call on fewer bytes while
/// unlocking cross-line and incremental edit reuse).
pub(super) const MIN_SINGLE_SEGMENT_CLEAN_BYTES: usize = 8;
/// Minimum clean bytes for multi-span plans (avoids splitting one shaping call into many just to
/// skip a handful of bytes on variable runs).
pub(super) const MIN_SEGMENT_CLEAN_BYTES: usize = 16;

/// Non-overlapping padded dirty spans inside a plain-ASCII run requiring `harfrust` shaping.
pub struct SegmentPlan {
    inline: [(u32, u32); INLINE_DIRTY_SPANS],
    overflow: Vec<(u32, u32)>,
    len: usize,
    dirty_bytes: usize,
}

impl SegmentPlan {
    #[inline]
    pub fn dirty_spans(&self) -> &[(u32, u32)] {
        if self.overflow.is_empty() { &self.inline[..self.len] } else { &self.overflow }
    }

    #[inline]
    pub const fn dirty_bytes(&self) -> usize {
        self.dirty_bytes
    }
}

impl AsciiShapeTable {
    /// Plans padded dirty spans for a plain-ASCII run that missed whole-run [`Self::can_shape`]
    /// solely due to contextual/ligature triggers in `fallback_next_mask` or `context_rules`.
    pub fn plan_segments(
        &self,
        bytes: &[u8],
        used_mask: u128,
        text_is_plain_ascii: bool,
        whole_text: bool,
    ) -> Option<SegmentPlan> {
        let n = bytes.len();
        if self.segment_pad == 0
            || n < MIN_SINGLE_SEGMENT_CLEAN_BYTES + 2
            || u32::try_from(n).is_err()
        {
            return None;
        }
        let mut allowed = self.eligible_mask;
        if !text_is_plain_ascii { allowed &= !self.non_ascii_context_unsafe_mask; }
        if !whole_text { allowed &= !self.edge_context_unsafe_mask; }
        if (used_mask & !allowed) != 0 { return None; }
        if (used_mask & self.fallback_first_mask) == 0 || (used_mask & self.fallback_second_mask) == 0 {
            return None;
        }
        let check_pairs = (used_mask & self.pair_first_mask) != 0
            && (used_mask & self.pair_second_mask) != 0;
        let ctx_rules = self.context_rules.as_deref();
        let (active_ctx, active_in0) = ctx_rules.map_or((0, 0), |ctx| ctx.active_for(used_mask));
        if !check_pairs && active_ctx == 0 {
            return None;
        }

        let raw_max_spans = (n / BYTES_PER_DIRTY_SPAN_BUDGET).clamp(INLINE_DIRTY_SPANS, MAX_RAW_DIRTY_SPANS);
        let pad = usize::from(self.segment_pad);
        let mut inline = [(0_u32, 0_u32); INLINE_DIRTY_SPANS];
        let mut overflow = Vec::new();
        let (mut len, mut dirty_bytes, mut i) = (0_usize, 0_usize, 0_usize);

        while i < n {
            let b0 = bytes[i];
            let mut match_len = if check_pairs
                && i + 1 < n
                && b0 >= ASCII_START
                && b0 <= ASCII_END
                && bytes[i + 1] < 128
                && has_byte(self.fallback_next_mask[usize::from(b0 - ASCII_START)], bytes[i + 1])
            {
                2
            } else {
                0
            };
            if active_ctx != 0
                && let Some(ctx) = ctx_rules
            {
                let nb = normalize_byte(b0);
                if nb >= ASCII_START && nb <= ASCII_END && has_byte(active_in0, nb) {
                    match_len = match_len.max(ctx.max_match_input_len_at(bytes, i, active_ctx));
                }
            }
            if match_len > 0 {
                let start = i.saturating_sub(pad);
                let end = i.saturating_add(match_len).saturating_add(pad).min(n);
                let (s32, e32) = (start as u32, end as u32);
                if len > 0 {
                    let last = if overflow.is_empty() { &mut inline[len - 1] } else { &mut overflow[len - 1] };
                    if start <= last.1 as usize {
                        if end > last.1 as usize {
                            dirty_bytes += end - last.1 as usize;
                            last.1 = e32;
                            if len > INLINE_DIRTY_SPANS && dirty_bytes > n / 2 { return None; }
                        }
                        i += 1;
                        continue;
                    }
                }
                if len == raw_max_spans {
                    return None;
                }
                let next_dirty_bytes = dirty_bytes + (end - start);
                if len >= INLINE_DIRTY_SPANS && next_dirty_bytes > n / 2 {
                    return None;
                }
                if len < INLINE_DIRTY_SPANS {
                    inline[len] = (s32, e32);
                } else {
                    if overflow.is_empty() {
                        overflow.reserve(INLINE_DIRTY_SPANS * 2);
                        overflow.extend_from_slice(&inline);
                    }
                    overflow.push((s32, e32));
                }
                len += 1;
                dirty_bytes = next_dirty_bytes;
            }
            i += 1;
        }
        if len == 0 { return None; }
        if len > MAX_DIRTY_SPANS {
            dirty_bytes = coalesce_dirty_spans(&mut overflow, n)?;
            len = overflow.len();
        } else {
            let min_clean = if len == 1 {
                MIN_SINGLE_SEGMENT_CLEAN_BYTES
            } else {
                MIN_SEGMENT_CLEAN_BYTES
            };
            if n.saturating_sub(dirty_bytes) < min_clean
                || (len > INLINE_DIRTY_SPANS && dirty_bytes > n / 2)
            {
                return None;
            }
        }
        Some(SegmentPlan { inline, overflow, len, dirty_bytes })
    }
}

#[cold]
#[inline(never)]
fn coalesce_dirty_spans(spans: &mut Vec<(u32, u32)>, n: usize) -> Option<usize> {
    const KEEP_GAPS: usize = MAX_DIRTY_SPANS - 1;
    let len = spans.len();
    fn sift_down(heap: &mut [u64], mut pos: usize) {
        let hlen = heap.len();
        loop {
            let left = pos * 2 + 1;
            if left >= hlen { break; }
            let right = left + 1;
            let smallest = if right < hlen && heap[right] < heap[left] { right } else { left };
            if heap[pos] <= heap[smallest] { break; }
            heap.swap(pos, smallest);
            pos = smallest;
        }
    }
    let mut heap = [0_u64; KEEP_GAPS];
    for (i, slot) in heap.iter_mut().enumerate() {
        *slot = (u64::from(spans[i + 1].0 - spans[i].1) << 32) | (i as u64);
    }
    for i in (0..KEEP_GAPS / 2).rev() { sift_down(&mut heap, i); }
    for i in KEEP_GAPS..(len - 1) {
        let key = (u64::from(spans[i + 1].0 - spans[i].1) << 32) | (i as u64);
        if key > heap[0] { heap[0] = key; sift_down(&mut heap, 0); }
    }
    let kept_clean: usize = heap.iter().map(|&k| (k >> 32) as usize).sum();
    let merged_dirty = (spans[len - 1].1 - spans[0].0) as usize - kept_clean;
    if merged_dirty > n / 2 || n.saturating_sub(merged_dirty) < MIN_SEGMENT_CLEAN_BYTES {
        return None;
    }
    for k in &mut heap { *k &= u64::from(u32::MAX); }
    rune_core::sort::sort_u64(&mut heap);
    let (mut w, mut cur_start) = (0_usize, spans[0].0);
    for k in heap {
        let split_after = k as usize;
        spans[w] = (cur_start, spans[split_after].1);
        w += 1;
        cur_start = spans[split_after + 1].0;
    }
    spans[w] = (cur_start, spans[len - 1].1);
    spans.truncate(MAX_DIRTY_SPANS);
    Some(merged_dirty)
}