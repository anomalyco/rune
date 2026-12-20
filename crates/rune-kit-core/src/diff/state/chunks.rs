//! Highlighted diff chunks (12-byte packed runs + line starts), built-in chunk lexing, and the
//! bounded chunk cache (oldest dropped first).

use std::collections::{HashMap, VecDeque};
use std::hash::BuildHasherDefault;
use std::rc::Rc;

use rune::Color;

use crate::diff::Side;
use crate::syntax::{Highlight, Highlighter, Paint, Syntax};

/// File, side and chunk index.
pub(super) type ChunkKey = (u32, Side, u32);

static DIFF_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.diff");

const MAX_ENTRIES: usize = 512;
/// `1.5 MiB` of packed 12-byte runs (plus 516 B line starts), holding ~25% more tokens than the
/// previous `4 MiB` cap of 40-byte `Highlight` entries.
pub(super) const MAX_BYTES: usize = 3 << 19;

/// Bit flag in [`PackedChunkRun::tag`] marking an index into `Chunk::custom_colors` instead of a
/// built-in [`Syntax`] kind.
const CUSTOM_COLOR_BIT: u32 = 1 << 31;

/// All [`Syntax`] variants in discriminant order for branchless decoding from
/// [`PackedChunkRun::tag`].
const ALL_SYNTAX: [Syntax; Syntax::COUNT] = [
    Syntax::Keyword,
    Syntax::String,
    Syntax::Number,
    Syntax::Comment,
    Syntax::Type,
    Syntax::Function,
    Syntax::Property,
    Syntax::Punctuation,
    Syntax::Inserted,
    Syntax::Deleted,
    Syntax::Parameter,
    Syntax::Heading,
    Syntax::Link,
    Syntax::Operator,
    Syntax::Regex,
    Syntax::Attribute,
    Syntax::Variable,
];

#[inline]
const fn syntax_to_u32(kind: Syntax) -> u32 {
    match kind {
        Syntax::Keyword => 0,
        Syntax::String => 1,
        Syntax::Number => 2,
        Syntax::Comment => 3,
        Syntax::Type => 4,
        Syntax::Function => 5,
        Syntax::Property => 6,
        Syntax::Punctuation => 7,
        Syntax::Inserted => 8,
        Syntax::Deleted => 9,
        Syntax::Parameter => 10,
        Syntax::Heading => 11,
        Syntax::Link => 12,
        Syntax::Operator => 13,
        Syntax::Regex => 14,
        Syntax::Attribute => 15,
        Syntax::Variable => 16,
    }
}

const _: () = {
    let mut i = 0;
    while i < Syntax::COUNT {
        assert!(syntax_to_u32(ALL_SYNTAX[i]) as usize == i);
        i += 1;
    }
};

/// Compact 12-byte syntax highlight run inside a cached diff [`Chunk`].
///
/// Built-in [`Paint::Kind`] runs store the [`Syntax`] index directly in `tag` (high bit `0`, zero
/// side-table allocations). Custom [`Paint::Color`] runs set [`CUSTOM_COLOR_BIT`] and store their
/// index into `Chunk::custom_colors` in the low 31 bits.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PackedChunkRun {
    start: u32,
    end: u32,
    tag: u32,
}

const _: () = assert!(std::mem::size_of::<PackedChunkRun>() == 12);

impl PackedChunkRun {
    #[inline]
    const fn kind(start: u32, end: u32, kind: Syntax) -> Self {
        Self { start, end, tag: syntax_to_u32(kind) }
    }

    #[inline]
    const fn custom(start: u32, end: u32, color_idx: u32) -> Self {
        Self { start, end, tag: CUSTOM_COLOR_BIT | color_idx }
    }

    #[inline]
    fn paint(self, custom_colors: &[Color]) -> Paint {
        if self.tag & CUSTOM_COLOR_BIT != 0 {
            Paint::Color(custom_colors[(self.tag & !CUSTOM_COLOR_BIT) as usize])
        } else {
            Paint::Kind(ALL_SYNTAX[self.tag as usize])
        }
    }
}

#[inline]
fn color_bits(c: Color) -> [u32; 4] {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

/// Threshold at which custom-colour deduplication switches from linear scan over `custom_colors`
/// to a local Fx hash map so highlighters with >32 distinct colours stay `O(1)` per lookup and
/// 100% deduplicated.
const CUSTOM_COLOR_LINEAR_LIMIT: usize = 32;

/// Packs tidy `(Range<usize>, Paint)` highlights into 12-byte [`PackedChunkRun`]s plus an optional
/// deduplicated custom [`Color`] side table (empty when all runs are [`Paint::Kind`]).
fn pack_highlights(hl: &[Highlight]) -> (Box<[PackedChunkRun]>, Box<[Color]>) {
    if hl.is_empty() {
        return (Box::default(), Box::default());
    }
    let mut runs: Vec<PackedChunkRun> = Vec::with_capacity(hl.len());
    let mut custom_colors: Vec<Color> = Vec::new();
    let mut custom_index: Option<HashMap<[u32; 4], u32, BuildHasherDefault<rune_motion::Fx>>> = None;
    for (r, paint) in hl {
        let (Ok(start), Ok(end)) = (u32::try_from(r.start), u32::try_from(r.end)) else {
            continue;
        };
        if start >= end {
            continue;
        }
        match *paint {
            Paint::Kind(kind) => runs.push(PackedChunkRun::kind(start, end, kind)),
            Paint::Color(color) => {
                let bits = color_bits(color);
                let idx = if let Some(map) = &mut custom_index {
                    if let Some(&existing) = map.get(&bits) {
                        existing
                    } else {
                        let Ok(next) = u32::try_from(custom_colors.len()) else { continue };
                        if next >= CUSTOM_COLOR_BIT {
                            continue;
                        }
                        custom_colors.push(color);
                        map.insert(bits, next);
                        next
                    }
                } else if let Some(pos) = custom_colors.iter().position(|&prev| color_bits(prev) == bits) {
                    pos as u32
                } else {
                    let Ok(next) = u32::try_from(custom_colors.len()) else { continue };
                    if next >= CUSTOM_COLOR_BIT {
                        continue;
                    }
                    custom_colors.push(color);
                    if custom_colors.len() > CUSTOM_COLOR_LINEAR_LIMIT {
                        let mut map: HashMap<[u32; 4], u32, BuildHasherDefault<rune_motion::Fx>> =
                            HashMap::with_capacity_and_hasher(
                                custom_colors.len().saturating_mul(2),
                                BuildHasherDefault::default(),
                            );
                        for (i, &c) in custom_colors.iter().enumerate() {
                            map.insert(color_bits(c), i as u32);
                        }
                        custom_index = Some(map);
                    }
                    next
                };
                runs.push(PackedChunkRun::custom(start, end, idx));
            }
        }
    }
    (runs.into_boxed_slice(), custom_colors.into_boxed_slice())
}

#[cfg(feature = "syntax")]
fn lex_builtin_packed(lang: Option<&str>, text: &str) -> Box<[PackedChunkRun]> {
    let tokens = crate::syntax::lex_builtin_uncached(lang, text);
    if tokens.is_empty() {
        return Box::default();
    }
    let mut runs: Vec<PackedChunkRun> = Vec::with_capacity(tokens.len().min(crate::syntax::MAX_TOKENS));
    for (r, token) in tokens {
        let Some(kind) = crate::syntax::kind(token) else { continue };
        let (Ok(start), Ok(end)) = (u32::try_from(r.start), u32::try_from(r.end)) else {
            continue;
        };
        if start >= end {
            continue;
        }
        let tag = syntax_to_u32(kind);
        if let Some(last) = runs.last_mut()
            && last.end == start
            && last.tag == tag
        {
            last.end = end;
            continue;
        }
        if runs.len() == crate::syntax::MAX_TOKENS {
            break;
        }
        runs.push(PackedChunkRun { start, end, tag });
    }
    runs.into_boxed_slice()
}

#[cfg(not(feature = "syntax"))]
fn lex_builtin_packed(_lang: Option<&str>, _text: &str) -> Box<[PackedChunkRun]> {
    Box::default()
}

/// Highlights of 128 lines of one side, by line number.
pub(super) struct Chunk {
    /// Byte offset of each line in the chunk's text, and one past the last.
    starts: Box<[u32]>,
    runs: Box<[PackedChunkRun]>,
    custom_colors: Box<[Color]>,
}

impl Chunk {
    /// Highlights a 128-line chunk concatenation into compact 12-byte runs.
    ///
    /// Built-in highlighting bypasses `syntax::CACHE` by borrowing the existing thread-local
    /// one-shot lexer in `crate::syntax`; custom highlighters pack their returned [`Highlight`]s
    /// losslessly with an optional custom colour side table.
    pub(super) fn build(starts: Box<[u32]>, lang: Option<&str>, text: &str, highlighter: &Highlighter) -> Chunk {
        let (runs, custom_colors) = if highlighter.is_builtin() {
            (lex_builtin_packed(lang, text), Box::default())
        } else {
            let hl = highlighter.highlight(lang, text);
            pack_highlights(&hl)
        };
        Chunk { starts, runs, custom_colors }
    }

    /// Slices the chunk's packed runs for line `line_in_chunk` (`0..128`) into `out`, clearing it
    /// first and writing line-relative byte ranges while reusing its backing capacity.
    pub(crate) fn line_highlights_into(&self, line_in_chunk: usize, out: &mut Vec<Highlight>) {
        out.clear();
        let a = self.starts[line_in_chunk];
        let b = self.starts[line_in_chunk + 1].saturating_sub(1);
        if a >= b || self.runs.is_empty() {
            return;
        }
        let first = self.runs.partition_point(|r| r.end <= a);
        for r in &self.runs[first..] {
            if r.start >= b {
                break;
            }
            let s = r.start.max(a).saturating_sub(a);
            let e = r.end.min(b).saturating_sub(a);
            if s < e {
                out.push((s as usize..e as usize, r.paint(&self.custom_colors)));
            }
        }
    }

    /// The bytes this chunk holds: its struct size, line offsets, packed highlight runs, and
    /// optional custom colour side table.
    pub(super) fn bytes(&self) -> usize {
        size_of::<Chunk>()
            + self.starts.len() * size_of::<u32>()
            + self.runs.len() * size_of::<PackedChunkRun>()
            + self.custom_colors.len() * size_of::<Color>()
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> (usize, usize, usize) {
        (self.starts.len(), self.runs.len(), self.custom_colors.len())
    }
}

pub(super) struct ChunkCache {
    map: HashMap<ChunkKey, Rc<Chunk>, BuildHasherDefault<rune_motion::Fx>>,
    /// Keys in insertion order; the front is dropped first.
    order: VecDeque<ChunkKey>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    gauge: procwatch::Lease,
}

impl Default for ChunkCache {
    fn default() -> ChunkCache {
        ChunkCache::with_limits(MAX_ENTRIES, MAX_BYTES)
    }
}

impl ChunkCache {
    pub(super) fn with_limits(max_entries: usize, max_bytes: usize) -> ChunkCache {
        ChunkCache {
            map: HashMap::default(),
            order: VecDeque::new(),
            bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes,
            gauge: procwatch::Lease::empty(&DIFF_GAUGE),
        }
    }

    pub(super) fn get(&self, key: &ChunkKey) -> Option<Rc<Chunk>> {
        self.map.get(key).cloned()
    }

    /// Keep `chunk`, dropping the oldest chunks until both bounds hold again. The newest
    /// chunk always stays, even when it alone is over the byte bound.
    pub(super) fn insert(&mut self, key: ChunkKey, chunk: Rc<Chunk>) {
        if let Some(old) = self.map.remove(&key) {
            self.bytes -= old.bytes();
            self.order.retain(|k| *k != key);
        }
        self.bytes += chunk.bytes();
        self.map.insert(key, chunk);
        self.order.push_back(key);
        while self.order.len() > 1 && (self.order.len() > self.max_entries || self.bytes > self.max_bytes) {
            let Some(k) = self.order.pop_front() else { break };
            if let Some(old) = self.map.remove(&k) {
                self.bytes -= old.bytes();
            }
        }
        self.gauge.set(self.bytes);
    }

    pub(super) fn remove_file_side(&mut self, file: u32, side: Side) {
        self.map.retain(|k, chunk| {
            let keep = !(k.0 == file && k.1 == side);
            if !keep {
                self.bytes -= chunk.bytes();
            }
            keep
        });
        self.order.retain(|k| !(k.0 == file && k.1 == side));
        self.gauge.set(self.bytes);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Retains only cached chunks matching `keep`, updating byte accounting and shrinking sparse
    /// backing storage on both `map` and `order`.
    #[inline]
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&ChunkKey) -> bool) {
        self.retain_dyn(&mut keep);
    }

    #[inline(never)]
    fn retain_dyn(&mut self, keep: &mut dyn FnMut(&ChunkKey) -> bool) {
        if self.map.is_empty() {
            if self.map.capacity() > 0 {
                self.map.shrink_to_fit();
            }
            if self.order.capacity() > 0 {
                self.order.shrink_to_fit();
            }
            return;
        }
        let bytes = &mut self.bytes;
        self.map.retain(|k, chunk| {
            if keep(k) {
                true
            } else {
                *bytes -= chunk.bytes();
                false
            }
        });
        let map = &self.map;
        self.order.retain(|k| map.contains_key(k));
        if self.map.is_empty() {
            self.map.shrink_to_fit();
            self.order.shrink_to_fit();
        } else {
            let map_cap = self.map.len().saturating_mul(2).max(8);
            if self.map.capacity() > crate::budget::hash_usable_cap(map_cap) {
                self.map.shrink_to(map_cap);
            }
            let order_cap = self.order.len().saturating_mul(2).max(8);
            if self.order.capacity() > order_cap {
                self.order.shrink_to(order_cap);
            }
        }
        self.gauge.set(self.bytes);
    }

    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.map.shrink_to_fit();
        self.order.clear();
        self.order.shrink_to_fit();
        self.bytes = 0;
        self.gauge.set(0);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map.len()
    }

    #[cfg(test)]
    pub(super) fn capacities(&self) -> (usize, usize) {
        (self.map.capacity(), self.order.capacity())
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn contains(&self, key: &ChunkKey) -> bool {
        self.map.contains_key(key)
    }
}
