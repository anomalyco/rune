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

/// Packs tidy `(Range<usize>, Paint)` highlights into 12-byte [`PackedChunkRun`]s plus an optional
/// deduplicated custom [`Color`] side table (empty when all runs are [`Paint::Kind`]).
fn pack_highlights(hl: &[Highlight]) -> (Box<[PackedChunkRun]>, Box<[Color]>) {
    if hl.is_empty() {
        return (Box::default(), Box::default());
    }
    let mut runs = Vec::with_capacity(hl.len());
    let mut custom_colors: Vec<Color> = Vec::new();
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
                let idx =
                    custom_colors.iter().take(32).position(|&prev| color_bits(prev) == bits).unwrap_or_else(|| {
                        let idx = custom_colors.len();
                        custom_colors.push(color);
                        idx
                    });
                let Ok(idx) = u32::try_from(idx) else { continue };
                if idx >= CUSTOM_COLOR_BIT {
                    continue;
                }
                runs.push(PackedChunkRun::custom(start, end, idx));
            }
        }
    }
    (runs.into_boxed_slice(), custom_colors.into_boxed_slice())
}

#[cfg(feature = "syntax")]
mod builtin_lex {
    use std::cell::RefCell;

    use rune_highlights::{Highlighter, Lang};

    use super::{DIFF_GAUGE, PackedChunkRun, syntax_to_u32};

    /// Bytes coloured per chunk; matches `crate::syntax::MAX_SOURCE`.
    const MAX_SOURCE: usize = 128 * 1024;
    /// Coloured runs per chunk; matches `crate::syntax::MAX_TOKENS`.
    const MAX_TOKENS: usize = 32 * 1024;

    /// How much of `src` gets colour: all of it, or up to the last line end within `MAX_SOURCE`.
    fn coloured_len(src: &str) -> usize {
        if src.len() <= MAX_SOURCE {
            return src.len();
        }
        src.as_bytes()[..MAX_SOURCE].iter().rposition(|&b| b == b'\n').unwrap_or(0)
    }

    struct DiffLexer {
        hl: Highlighter,
        gauge: procwatch::Lease,
    }

    impl DiffLexer {
        fn new() -> Self {
            Self { hl: Highlighter::new(), gauge: procwatch::Lease::empty(&DIFF_GAUGE) }
        }

        fn sync_gauge(&mut self) {
            if procwatch::gauges_enabled() {
                self.gauge.set(self.hl.heap_bytes());
            }
        }

        fn shrink_idle(&mut self) {
            self.hl.shrink_idle();
            self.sync_gauge();
        }
    }

    fn shrink_diff_lexer() {
        DIFF_LEXER
            .try_with(|l| {
                if let Ok(mut l) = l.try_borrow_mut() {
                    l.shrink_idle();
                }
            })
            .ok();
    }

    thread_local! {
        // Dedicated thread-local one-shot lexer for 128-line diff chunks so scrolling diffs
        // bypasses `syntax::CACHE` (preventing eviction of settled Markdown/code blocks) and
        // encodes directly into 12-byte `PackedChunkRun`s without intermediate 40-byte
        // `Rc<[Highlight]>` allocations.
        static DIFF_LEXER: RefCell<DiffLexer> = {
            rune::register_thread_rest_hook(shrink_diff_lexer);
            rune::register_thread_trim_hook(shrink_diff_lexer);
            RefCell::new(DiffLexer::new())
        };
    }

    pub(super) fn lex_packed(lang: Option<&str>, text: &str) -> Box<[PackedChunkRun]> {
        let Some(lang) = lang.and_then(Lang::from_name).filter(|&l| l != Lang::PLAIN) else {
            return Box::default();
        };
        let code = &text[..coloured_len(text)];
        if code.is_empty() {
            return Box::default();
        }
        DIFF_LEXER.with_borrow_mut(|l| {
            let tokens = l.hl.highlight(lang, code);
            l.sync_gauge();
            let mut runs: Vec<PackedChunkRun> = Vec::with_capacity(tokens.len().min(MAX_TOKENS));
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
                if runs.len() == MAX_TOKENS {
                    break;
                }
                runs.push(PackedChunkRun { start, end, tag });
            }
            runs.into_boxed_slice()
        })
    }
}

#[cfg(feature = "syntax")]
fn lex_builtin_packed(lang: Option<&str>, text: &str) -> Box<[PackedChunkRun]> {
    builtin_lex::lex_packed(lang, text)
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
    /// Built-in highlighting bypasses `syntax::CACHE` via a dedicated thread-local lexer; custom
    /// highlighters pack their returned [`Highlight`]s losslessly with an optional custom colour
    /// side table.
    pub(super) fn build(starts: Box<[u32]>, lang: Option<&str>, text: &str, highlighter: &Highlighter) -> Chunk {
        let (runs, custom_colors) = if highlighter.is_builtin() {
            (lex_builtin_packed(lang, text), Box::default())
        } else {
            let hl = highlighter.highlight(lang, text);
            pack_highlights(&hl)
        };
        Chunk { starts, runs, custom_colors }
    }

    /// Slices the chunk's packed runs for line `line_in_chunk` (`0..128`), returning line-relative
    /// byte ranges.
    pub(super) fn line_highlights(&self, line_in_chunk: usize) -> Vec<Highlight> {
        let a = self.starts[line_in_chunk];
        let b = self.starts[line_in_chunk + 1].saturating_sub(1);
        if a >= b || self.runs.is_empty() {
            return Vec::new();
        }
        let first = self.runs.partition_point(|r| r.end <= a);
        self.runs[first..]
            .iter()
            .take_while(|r| r.start < b)
            .filter_map(|r| {
                let s = r.start.max(a) - a;
                let e = r.end.min(b) - a;
                (s < e).then(|| (s as usize..e as usize, r.paint(&self.custom_colors)))
            })
            .collect()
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
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&ChunkKey) -> bool) {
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
            if self.map.capacity() > map_cap {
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
