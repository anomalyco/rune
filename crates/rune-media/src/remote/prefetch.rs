//! Seek coalescing and bounded sequential lookahead planning for HTTP `Range` media streams.

use super::cache::invalid_config;
use super::{ByteRange, RemoteError};

/// Hard ceiling on lookahead or coalesced chunks per range request.
const MAX_COALESCE_CHUNKS_CAP: usize = 16;

/// Configuration for [`SeekCoalescer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrefetchConfig {
    /// Number of sequential chunks to read ahead on forward playback (default `2`).
    pub lookahead_chunks: usize,
    /// Maximum contiguous chunks merged into a single HTTP `Range` request (default `4`).
    pub max_coalesce_chunks: usize,
    /// Maximum unrequested byte gap bridged when coalescing adjacent spans (default `64 KiB`).
    pub max_coalesce_gap_bytes: u64,
}

impl Default for PrefetchConfig {
    fn default() -> Self {
        Self {
            lookahead_chunks: 2,
            max_coalesce_chunks: 4,
            max_coalesce_gap_bytes: 64 * 1024,
        }
    }
}

impl PrefetchConfig {
    /// Validates prefetch and coalescing bounds.
    pub fn validate(&self) -> Result<(), RemoteError> {
        if self.lookahead_chunks > MAX_COALESCE_CHUNKS_CAP {
            return Err(invalid_config(format_args!(
                "lookahead_chunks {} exceeds ceiling {MAX_COALESCE_CHUNKS_CAP}",
                self.lookahead_chunks
            )));
        }
        if !(1..=MAX_COALESCE_CHUNKS_CAP).contains(&self.max_coalesce_chunks) {
            return Err(invalid_config(format_args!(
                "max_coalesce_chunks {} must be within [1, {MAX_COALESCE_CHUNKS_CAP}]",
                self.max_coalesce_chunks
            )));
        }
        Ok(())
    }
}

/// An unaligned byte span `[offset, offset + len)` requested by a caller or demuxer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RangeSpan {
    /// Starting byte offset.
    pub offset: u64,
    /// Byte length of the span.
    pub len: u64,
}

impl RangeSpan {
    /// Creates a new byte span.
    #[must_use]
    pub const fn new(offset: u64, len: u64) -> Self {
        Self { offset, len }
    }
}

/// Coalesced HTTP `Range` fetch plan produced by [`SeekCoalescer::plan_read`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefetchPlan {
    /// Seek generation active when this plan was built. Stale in-flight plans whose generation
    /// differs from [`SeekCoalescer::generation`] should be discarded.
    pub generation: u64,
    /// `true` when this read represents a non-sequential seek jump.
    pub is_seek: bool,
    /// Coalesced missing byte ranges required to satisfy the current read (and, on sequential
    /// reads, optionally folded together with bounded lookahead chunks up to
    /// `max_coalesce_chunks`).
    pub fetch_ranges: Vec<ByteRange>,
}

/// Tracks read locality, detects random seeks vs sequential playback, cancels stale prefetch
/// generations, and coalesces missing chunks into bounded HTTP `Range` requests.
#[derive(Clone, Debug)]
pub struct SeekCoalescer {
    config: PrefetchConfig,
    generation: u64,
    last_end: Option<u64>,
    sequential_reads: u32,
}

impl SeekCoalescer {
    /// Creates a new seek coalescer with `config`.
    #[must_use]
    pub fn new(config: PrefetchConfig) -> Self {
        Self {
            config,
            generation: 1,
            last_end: None,
            sequential_reads: 0,
        }
    }

    /// Current seek generation counter.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Active prefetch configuration.
    #[must_use]
    pub const fn config(&self) -> PrefetchConfig {
        self.config
    }

    /// Records an explicit seek to `target_offset`, advancing [`Self::generation`] so stale
    /// lookahead work can be cancelled.
    pub fn notify_seek(&mut self, target_offset: u64) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.last_end = Some(target_offset);
        self.sequential_reads = 0;
        self.generation
    }

    /// Updates sequential locality tracking for a read satisfied entirely from cache.
    pub fn record_cache_hit(&mut self, offset: u64, len: usize, chunk_size: usize) {
        if len == 0 || chunk_size == 0 {
            return;
        }
        let chunk_u64 = chunk_size as u64;
        let read_end = offset.saturating_add(len as u64);
        let is_sequential = self.last_end.is_some_and(|prev_end| {
            offset >= prev_end && offset.saturating_sub(prev_end) <= chunk_u64
        });
        if is_sequential {
            self.sequential_reads = self.sequential_reads.saturating_add(1);
        } else if self.last_end.is_some() {
            self.generation = self.generation.wrapping_add(1);
            self.sequential_reads = 0;
        }
        self.last_end = Some(read_end);
    }

    /// Plans the coalesced HTTP `Range` requests needed to satisfy a read of `len` bytes starting
    /// at `offset` within a stream of `total_len` bytes using fixed `chunk_size` alignment.
    ///
    /// `is_cached(chunk_index)` reports whether a chunk is already resident.
    pub fn plan_read(
        &mut self,
        offset: u64,
        len: usize,
        total_len: u64,
        chunk_size: usize,
        max_single_fetch_bytes: usize,
        is_cached: impl Fn(u64) -> bool,
    ) -> PrefetchPlan {
        if len == 0 || offset >= total_len || chunk_size == 0 {
            return PrefetchPlan {
                generation: self.generation,
                is_seek: false,
                fetch_ranges: Vec::new(),
            };
        }

        let chunk_u64 = chunk_size as u64;
        let read_end = offset.saturating_add(len as u64).min(total_len);
        let is_sequential = self.last_end.is_some_and(|prev_end| {
            offset >= prev_end && offset.saturating_sub(prev_end) <= chunk_u64
        });
        let is_seek = self.last_end.is_some() && !is_sequential;

        if is_seek {
            self.generation = self.generation.wrapping_add(1);
            self.sequential_reads = 0;
        } else if is_sequential {
            self.sequential_reads = self.sequential_reads.saturating_add(1);
        }
        self.last_end = Some(read_end);

        let first_chunk = offset / chunk_u64;
        let last_required_chunk = (read_end - 1) / chunk_u64;
        let max_chunk_index = (total_len - 1) / chunk_u64;

        let extra_lookahead = if !is_seek && self.sequential_reads > 0 {
            self.config.lookahead_chunks as u64
        } else {
            0
        };
        let last_plan_chunk = last_required_chunk
            .saturating_add(extra_lookahead)
            .min(max_chunk_index);

        let max_chunks_by_bytes = (max_single_fetch_bytes / chunk_size).max(1) as u64;
        let max_run_chunks = (self.config.max_coalesce_chunks as u64)
            .min(max_chunks_by_bytes)
            .max(1);

        let mut fetch_ranges = Vec::new();
        let mut cursor = first_chunk;
        while cursor <= last_plan_chunk {
            if is_cached(cursor) {
                cursor += 1;
                continue;
            }
            let run_start = cursor;
            let mut run_end = cursor;
            while run_end < last_plan_chunk
                && (run_end - run_start + 1) < max_run_chunks
                && !is_cached(run_end + 1)
            {
                run_end += 1;
            }

            let byte_start = run_start.saturating_mul(chunk_u64);
            let byte_end = (run_end + 1)
                .saturating_mul(chunk_u64)
                .min(total_len)
                .saturating_sub(1);
            if let Ok(range) = ByteRange::new(byte_start, byte_end) {
                fetch_ranges.push(range);
            }
            cursor = run_end + 1;
        }

        PrefetchPlan {
            generation: self.generation,
            is_seek,
            fetch_ranges,
        }
    }
}

/// Coalesces overlapping or nearby [`RangeSpan`]s into sorted, bounded [`ByteRange`] requests
/// clamped to `total_len`.
///
/// Spans separated by at most `max_gap_bytes` are merged when the combined byte length stays
/// within `max_span_bytes`.
#[must_use]
pub fn coalesce_spans(
    spans: &[RangeSpan],
    max_gap_bytes: u64,
    max_span_bytes: u64,
    total_len: u64,
) -> Vec<ByteRange> {
    if spans.is_empty() || total_len == 0 || max_span_bytes == 0 {
        return Vec::new();
    }

    let mut normalized: Vec<(u64, u64)> = spans
        .iter()
        .filter_map(|span| {
            if span.len == 0 || span.offset >= total_len {
                return None;
            }
            let end_excl = span.offset.saturating_add(span.len).min(total_len);
            if end_excl <= span.offset {
                return None;
            }
            Some((span.offset, end_excl - 1))
        })
        .collect();

    if normalized.is_empty() {
        return Vec::new();
    }

    rune_core::sort::small_sort_unstable_by(&mut normalized, |a, b| a < b);

    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(normalized.len());
    for (start, end) in normalized {
        if let Some(last) = merged.last_mut() {
            let gap = start.saturating_sub(last.1.saturating_add(1));
            let combined_end = last.1.max(end);
            let combined_len = combined_end.saturating_sub(last.0).saturating_add(1);
            if gap <= max_gap_bytes && combined_len <= max_span_bytes {
                last.1 = combined_end;
                continue;
            }
        }
        merged.push((start, end));
    }

    let mut out = Vec::with_capacity(merged.len());
    for (mut cur, end) in merged {
        while cur <= end {
            let seg_end = cur.saturating_add(max_span_bytes - 1).min(end);
            if let Ok(range) = ByteRange::new(cur, seg_end) {
                out.push(range);
            }
            if seg_end == u64::MAX {
                break;
            }
            cur = seg_end + 1;
        }
    }
    out
}
