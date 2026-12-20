//! Bounded 64-entry cross-run LRU cache for closed minimal-context ASCII dirty spans.
//!
//! Entries are keyed by `(table_id, font_size_bits, bytes[..len])` where `table_id` is a monotonic
//! non-recycling [`NonZeroU64`] identifying a single immutable [`AsciiShapeTable`] (and therefore
//! exact `(blob_id, face_index, normalized_coords, direction, script, language, features)`).
//! Stored positions exclude right-seam kerning so cached entries stay seam-independent and are
//! zeroized on eviction, clear, and drop.

#![forbid(unsafe_code)]

use std::num::NonZeroU64;

use rune_core::zeroize::Zeroize;
use rune_font::{GlyphBuffer, GlyphInfo, GlyphPosition, UnicodeBuffer};

use crate::engine::ascii_table::segment::MAX_CLOSED_SPAN_LEN;
use crate::engine::ascii_table::{ASCII_START, AsciiShapeTable};

const SPAN_CACHE_CAP: usize = 64;

/// Stack-owned copy of a cached closed-span shaping result (avoids borrowing [`DirtySpanCache`]
/// across retained-buffer splices; zeroized on drop).
pub(super) struct CachedSpanCopy {
    len: u8,
    glyphs: [GlyphInfo; MAX_CLOSED_SPAN_LEN],
    positions: [GlyphPosition; MAX_CLOSED_SPAN_LEN],
}

impl Zeroize for CachedSpanCopy {
    fn zeroize(&mut self) {
        self.len.zeroize();
        zeroize_glyphs(&mut self.glyphs);
        zeroize_positions(&mut self.positions);
    }
}

impl Drop for CachedSpanCopy {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// Shaped output for a single dirty span, either copied from [`DirtySpanCache`] or freshly shaped.
pub(super) enum ShapedSpan {
    Cached(CachedSpanCopy),
    Fresh(GlyphBuffer),
}

impl ShapedSpan {
    #[inline]
    pub(super) fn slices(&self) -> (&[GlyphInfo], &[GlyphPosition]) {
        match self {
            Self::Cached(c) => {
                let n = usize::from(c.len);
                (&c.glyphs[..n], &c.positions[..n])
            }
            Self::Fresh(g) => (g.glyph_infos(), g.glyph_positions()),
        }
    }

    #[inline]
    pub(super) fn finish(self, dst: &mut Option<UnicodeBuffer>) {
        if let Self::Fresh(g) = self {
            *dst = Some(g.clear());
        }
    }
}

#[derive(Clone, Copy)]
struct CachedEntry {
    table_id: u64,
    font_size_bits: u32,
    len: u8,
    glyph_len: u8,
    stamp: u64,
    bytes: [u8; MAX_CLOSED_SPAN_LEN],
    glyphs: [GlyphInfo; MAX_CLOSED_SPAN_LEN],
    positions: [GlyphPosition; MAX_CLOSED_SPAN_LEN],
}

impl CachedEntry {
    #[inline]
    fn matches(&self, table_id: u64, font_size_bits: u32, span_bytes: &[u8]) -> bool {
        self.table_id == table_id
            && self.font_size_bits == font_size_bits
            && usize::from(self.len) == span_bytes.len()
            && &self.bytes[..span_bytes.len()] == span_bytes
    }
}

impl Zeroize for CachedEntry {
    fn zeroize(&mut self) {
        self.table_id.zeroize();
        self.font_size_bits.zeroize();
        self.len.zeroize();
        self.glyph_len.zeroize();
        self.stamp.zeroize();
        self.bytes.zeroize();
        zeroize_glyphs(&mut self.glyphs);
        zeroize_positions(&mut self.positions);
    }
}

fn zeroize_glyphs(glyphs: &mut [GlyphInfo]) {
    for g in glyphs {
        g.glyph_id.zeroize();
        g.cluster.zeroize();
    }
}

fn zeroize_positions(positions: &mut [GlyphPosition]) {
    for p in positions {
        p.x_advance.zeroize();
        p.y_advance.zeroize();
        p.x_offset.zeroize();
        p.y_offset.zeroize();
    }
}

/// Lazily allocated 64-entry LRU cache of closed minimal-context ASCII dirty spans.
pub(super) struct DirtySpanCache {
    entries: Vec<CachedEntry>,
    tick: u64,
}

impl Drop for DirtySpanCache {
    fn drop(&mut self) {
        self.clear_zeroize();
    }
}

impl DirtySpanCache {
    pub(super) const fn new() -> Self {
        Self { entries: Vec::new(), tick: 0 }
    }

    #[inline]
    pub(super) fn retained_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<CachedEntry>()
    }

    pub(super) fn clear_zeroize(&mut self) {
        self.entries.zeroize();
        self.tick.zeroize();
    }

    pub(super) fn clear_and_shrink(&mut self) {
        self.clear_zeroize();
        self.entries.shrink_to(0);
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        if self.tick == 0 {
            for e in &mut self.entries {
                e.stamp = 0;
            }
            self.tick = 1;
        }
        self.tick
    }

    pub(super) fn get(
        &mut self,
        table_id: NonZeroU64,
        font_size_bits: u32,
        span_bytes: &[u8],
    ) -> Option<CachedSpanCopy> {
        let len = span_bytes.len();
        if len == 0 || len > MAX_CLOSED_SPAN_LEN {
            return None;
        }
        let tid = table_id.get();
        let idx = self.entries.iter().position(|e| e.matches(tid, font_size_bits, span_bytes))?;
        let stamp = self.next_tick();
        let e = &mut self.entries[idx];
        e.stamp = stamp;
        Some(CachedSpanCopy { len: e.glyph_len, glyphs: e.glyphs, positions: e.positions })
    }

    pub(super) fn insert(
        &mut self,
        table_id: NonZeroU64,
        font_size_bits: u32,
        span_bytes: &[u8],
        infos: &[GlyphInfo],
        positions: &[GlyphPosition],
    ) {
        let (len, glen) = (span_bytes.len(), infos.len());
        if len == 0
            || len > MAX_CLOSED_SPAN_LEN
            || glen == 0
            || glen > MAX_CLOSED_SPAN_LEN
            || glen != positions.len()
        {
            return;
        }
        let tid = table_id.get();
        let stamp = self.next_tick();
        let mut entry = CachedEntry {
            table_id: tid,
            font_size_bits,
            len: len as u8,
            glyph_len: glen as u8,
            stamp,
            bytes: [0_u8; MAX_CLOSED_SPAN_LEN],
            glyphs: [GlyphInfo::default(); MAX_CLOSED_SPAN_LEN],
            positions: [GlyphPosition::default(); MAX_CLOSED_SPAN_LEN],
        };
        entry.bytes[..len].copy_from_slice(span_bytes);
        entry.glyphs[..glen].copy_from_slice(infos);
        entry.positions[..glen].copy_from_slice(positions);
        if let Some(slot) =
            self.entries.iter_mut().find(|e| e.matches(tid, font_size_bits, span_bytes))
        {
            slot.zeroize();
            *slot = entry;
            return;
        }
        if self.entries.len() < SPAN_CACHE_CAP {
            if self.entries.len() == self.entries.capacity() {
                let want = (self.entries.capacity() * 2).clamp(8, SPAN_CACHE_CAP);
                self.entries.reserve_exact(want - self.entries.len());
            }
            self.entries.push(entry);
        } else if let Some((victim, _)) =
            self.entries.iter().enumerate().min_by_key(|(_, e)| e.stamp)
        {
            self.entries[victim].zeroize();
            self.entries[victim] = entry;
        }
    }
}

/// Verifies both 1-byte guard endpoints of a closed minimal-context span.
///
/// Both endpoints are verified unconditionally (even when the span starts at index 0 or ends at
/// `run_bytes.len()`) so any cached entry is safe to reuse at arbitrary interior offsets. The left
/// endpoint permits an updated `x_advance` reflecting pair kerning with the interior substituted
/// glyph, while the right endpoint must preserve its unkerned `base_x_advance` before right-seam
/// kerning is applied.
pub(super) fn verify_closed_span_guards(
    infos: &[GlyphInfo],
    positions: &[GlyphPosition],
    span_bytes: &[u8],
    table: &AsciiShapeTable,
) -> bool {
    let (d_len, g_len) = (span_bytes.len(), infos.len());
    if d_len < 3 || g_len < 2 || g_len != positions.len() {
        return false;
    }
    let (b_l, b_r) = (span_bytes[0], span_bytes[d_len - 1]);
    if b_l < ASCII_START || b_r < ASCII_START {
        return false;
    }
    let (il, pl) = (&infos[0], &positions[0]);
    let (ir, pr) = (&infos[g_len - 1], &positions[g_len - 1]);
    il.cluster == 0
        && il.glyph_id == u32::from(table.glyph_id(b_l))
        && pl.x_offset == 0
        && pl.y_offset == 0
        && pl.y_advance == 0
        && ir.cluster == (d_len - 1) as u32
        && ir.glyph_id == u32::from(table.glyph_id(b_r))
        && pr.x_offset == 0
        && pr.y_offset == 0
        && pr.y_advance == 0
        && pr.x_advance == table.base_x_advance(b_r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_glyph(id: u32, cl: u32, adv: i32) -> (GlyphInfo, GlyphPosition) {
        (
            GlyphInfo { glyph_id: id, cluster: cl },
            GlyphPosition { x_advance: adv, y_advance: 0, x_offset: 0, y_offset: 0 },
        )
    }

    #[test]
    fn dirty_span_cache_lru_eviction_isolation_and_zeroize() {
        let mut cache = DirtySpanCache::new();
        assert_eq!(cache.retained_bytes(), 0);
        let t1 = NonZeroU64::new(1).unwrap();
        let t2 = NonZeroU64::new(2).unwrap();
        let fs14 = 14.0_f32.to_bits();
        let fs16 = 16.0_f32.to_bits();

        for i in 0..SPAN_CACHE_CAP {
            let key = [b'a' + (i / 26) as u8, b'a' + (i % 26) as u8, b':', b'S'];
            let (gi, gp) = mk_glyph(100 + i as u32, 0, 500 + i as i32);
            cache.insert(t1, fs14, &key, &[gi], &[gp]);
        }
        let max_bytes = cache.retained_bytes();
        assert!(max_bytes > 0 && max_bytes <= SPAN_CACHE_CAP * std::mem::size_of::<CachedEntry>());
        assert_eq!(cache.entries.len(), SPAN_CACHE_CAP);

        // Distinct table_id and font_size_bits must never collide.
        assert!(cache.get(t2, fs14, b"aa:S").is_none());
        assert!(cache.get(t1, fs16, b"aa:S").is_none());
        assert!(cache.get(t1, fs14, b"aa:T").is_none());

        // Touch `aa:S` (index 0) so `ab:S` (index 1) becomes LRU and is evicted by the 65th insert.
        let hit0 = cache.get(t1, fs14, b"aa:S").expect("hit aa:S");
        assert_eq!(ShapedSpan::Cached(hit0).slices().0[0].glyph_id, 100);
        let (gi, gp) = mk_glyph(999, 0, 777);
        cache.insert(t1, fs14, b"zz:S", &[gi], &[gp]);
        assert_eq!(cache.entries.len(), SPAN_CACHE_CAP);
        assert_eq!(cache.retained_bytes(), max_bytes);
        assert!(cache.get(t1, fs14, b"aa:S").is_some());
        assert!(cache.get(t1, fs14, b"ab:S").is_none(), "LRU entry must be evicted");
        assert_eq!(ShapedSpan::Cached(cache.get(t1, fs14, b"zz:S").expect("hit zz:S")).slices().1[0].x_advance, 777);

        // Over-length and empty slices are ignored cleanly.
        cache.insert(t1, fs14, &[b'x'; MAX_CLOSED_SPAN_LEN + 1], &[gi], &[gp]);
        assert!(cache.get(t1, fs14, &[b'x'; MAX_CLOSED_SPAN_LEN + 1]).is_none());
        cache.insert(t1, fs14, b"", &[], &[]);
        assert!(cache.get(t1, fs14, b"").is_none());

        // `clear_zeroize` empties entries while `clear_and_shrink` releases heap capacity to 0.
        cache.clear_zeroize();
        assert_eq!(cache.entries.len(), 0);
        assert!(cache.get(t1, fs14, b"aa:S").is_none());
        cache.clear_and_shrink();
        assert_eq!(cache.retained_bytes(), 0);
    }
}
