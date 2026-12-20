//! Reusable [`UnicodeBuffer`] / [`GlyphBuffer`] pair with caller-assigned clusters, pre/post
//! shaping context, and `i32`-quantized glyph positions.

use alloc::vec::Vec;
#[cfg(test)]
use core::cell::Cell;
use core::cell::OnceCell;

use crate::be::{GlyphId, Tag, try_reserve};
use crate::cmap::{Cmap, VariationGlyph};
use crate::error::FontError;
use crate::ot::complex::merge_cluster_range;
use crate::ot::fallback::is_unicode_mark;
use crate::ot::lang::Language;
use crate::ot::layout::GlyphInfo as Slot;
use crate::ot::normalize::script_native_direction;
use crate::ot::shape::{Direction, ShapeBuffer};

/// Maximum number of pre- or post-context codepoints retained on a [`UnicodeBuffer`].
pub const MAX_CONTEXT_CODEPOINTS: usize = 5;

/// Policy governing how caller-assigned cluster values merge during shaping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BufferClusterLevel {
    /// Merge combining marks with their preceding base before shaping, and keep clusters monotone
    /// across ligatures, decompositions, and reorderings.
    #[default]
    MonotoneGraphemes,
    /// Keep each input character's cluster distinct initially, and merge only across ligatures,
    /// decompositions, and reorderings so logical-order clusters stay monotone.
    MonotoneCharacters,
    /// Leave clusters unmerged except when combining ligatures/decompositions directly.
    Characters,
}

impl BufferClusterLevel {
    /// Returns `true` when this cluster level enforces monotone logical-order clusters.
    #[inline]
    pub const fn is_monotone(self) -> bool {
        matches!(self, Self::MonotoneGraphemes | Self::MonotoneCharacters)
    }
}

/// Shaped glyph identifier and caller-assigned cluster emitted by [`GlyphBuffer::glyph_infos`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GlyphInfo {
    /// Font-local glyph identifier (`u32` for direct parity with `harfrust::GlyphInfo`).
    pub glyph_id: u32,
    /// Caller-assigned cluster value (merged according to [`BufferClusterLevel`]).
    pub cluster: u32,
}

/// Quantized glyph advance and offset in unscaled font design units (`i32`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GlyphPosition {
    pub x_advance: i32,
    pub y_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
}

/// User-space OpenType variation axis setting passed to [`super::ShaperInstance::from_variations`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Variation {
    pub tag: Tag,
    pub value: f32,
}

impl Default for Variation {
    #[inline]
    fn default() -> Self {
        Self {
            tag: Tag::new([0; 4]),
            value: 0.0,
        }
    }
}

/// Input buffer holding `(char, cluster)` entries, segment properties, and up to
/// [`MAX_CONTEXT_CODEPOINTS`] pre/post context codepoints.
///
/// Retains all internal scratch and output allocations across [`super::Shaper::shape`] and
/// [`GlyphBuffer::clear`] for zero-allocation warm shaping loops.
#[derive(Clone, Debug, Default)]
pub struct UnicodeBuffer {
    pub(crate) chars: Vec<(char, u32)>,
    pub(crate) pre_context: [u32; MAX_CONTEXT_CODEPOINTS],
    pub(crate) pre_len: u8,
    pub(crate) post_context: [u32; MAX_CONTEXT_CODEPOINTS],
    pub(crate) post_len: u8,
    pub(crate) direction: Direction,
    pub(crate) script: Option<Tag>,
    pub(crate) language: Option<Language>,
    pub(crate) cluster_level: BufferClusterLevel,
    pub(crate) scratch: ShapeBuffer,
    pub(crate) infos: Vec<GlyphInfo>,
    pub(crate) positions: Vec<GlyphPosition>,
}

impl UnicodeBuffer {
    /// Creates an empty buffer with zero initial heap allocations.
    #[inline]
    pub const fn new() -> Self {
        Self {
            chars: Vec::new(),
            pre_context: [0; MAX_CONTEXT_CODEPOINTS],
            pre_len: 0,
            post_context: [0; MAX_CONTEXT_CODEPOINTS],
            post_len: 0,
            direction: Direction::Ltr,
            script: None,
            language: None,
            cluster_level: BufferClusterLevel::MonotoneGraphemes,
            scratch: ShapeBuffer::new(),
            infos: Vec::new(),
            positions: Vec::new(),
        }
    }

    /// Clears queued input characters, context, and segment properties while keeping heap capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.chars.clear();
        self.pre_len = 0;
        self.post_len = 0;
        self.direction = Direction::Ltr;
        self.script = None;
        self.language = None;
        self.cluster_level = BufferClusterLevel::MonotoneGraphemes;
        self.scratch.clear();
        self.infos.clear();
        self.positions.clear();
    }

    /// Ensures internal input and output buffers can hold at least `capacity` elements without
    /// reallocating.
    #[inline]
    pub fn reserve(&mut self, capacity: usize) {
        if self.chars.capacity() < capacity {
            self.chars.reserve(capacity - self.chars.len());
        }
        if self.infos.capacity() < capacity {
            self.infos.reserve(capacity - self.infos.len());
        }
        if self.positions.capacity() < capacity {
            self.positions.reserve(capacity - self.positions.len());
        }
        self.scratch.reserve_internal(capacity);
    }

    /// Appends `ch` with caller-assigned `cluster`, clearing any previously set post-context
    /// (matching HarfBuzz `hb_buffer_add`).
    #[inline]
    pub fn add(&mut self, ch: char, cluster: u32) {
        self.chars.push((ch, cluster));
        self.post_len = 0;
    }

    /// Appends every Unicode scalar value in `text` using its UTF-8 byte offset as its cluster.
    #[inline]
    pub fn push_str(&mut self, text: &str) {
        for (byte_idx, ch) in text.char_indices() {
            self.chars.push((ch, byte_idx as u32));
        }
        self.post_len = 0;
    }

    /// Returns the number of queued input characters.
    #[inline]
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    /// Returns `true` when no input characters are queued.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// Returns the retained input character capacity.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.chars.capacity()
    }

    /// Returns the retained heap capacity in bytes across input characters, output slices, and
    /// internal shaping scratch (excluding inline `size_of::<Self>()` and private `GlyphScratch`
    /// sub-buffers inside [`ShapeBuffer`]).
    ///
    /// Returns `0` for a freshly constructed [`Self::new`] buffer and remains unchanged across
    /// [`Self::clear`].
    #[inline]
    pub fn allocated_bytes(&self) -> usize {
        vec_bytes(&self.chars)
            .saturating_add(vec_bytes(&self.infos))
            .saturating_add(vec_bytes(&self.positions))
            .saturating_add(self.scratch.allocated_bytes())
    }

    /// Sets the cluster-merging level used during shaping.
    #[inline]
    pub fn set_cluster_level(&mut self, level: BufferClusterLevel) {
        self.cluster_level = level;
    }

    /// Returns the active cluster-merging level.
    #[inline]
    pub const fn cluster_level(&self) -> BufferClusterLevel {
        self.cluster_level
    }

    /// Sets pre-context from the trailing up to [`MAX_CONTEXT_CODEPOINTS`] characters of `text`.
    ///
    /// Context glyphs are visible to `GSUB`/`GPOS` backtrack matching and Arabic joining without
    /// emitting output glyphs.
    pub fn set_pre_context(&mut self, text: &str) {
        let mut len = 0u8;
        for ch in text.chars().rev().take(MAX_CONTEXT_CODEPOINTS) {
            self.pre_context[len as usize] = u32::from(ch);
            len += 1;
        }
        self.pre_len = len;
    }

    /// Sets pre-context from raw Unicode scalar values ordered nearest-first (`codepoints[0]` is
    /// immediately before the first character in the buffer, matching HarfRust).
    pub fn set_pre_context_codepoints(&mut self, codepoints: &[u32]) {
        let len = codepoints.len().min(MAX_CONTEXT_CODEPOINTS);
        self.pre_context[..len].copy_from_slice(&codepoints[..len]);
        self.pre_len = len as u8;
    }

    /// Sets post-context from the leading up to [`MAX_CONTEXT_CODEPOINTS`] characters of `text`.
    ///
    /// Context glyphs are visible to `GSUB`/`GPOS` lookahead matching and Arabic joining without
    /// emitting output glyphs.
    pub fn set_post_context(&mut self, text: &str) {
        let mut len = 0u8;
        for ch in text.chars().take(MAX_CONTEXT_CODEPOINTS) {
            self.post_context[len as usize] = u32::from(ch);
            len += 1;
        }
        self.post_len = len;
    }

    /// Sets post-context from raw Unicode scalar values ordered nearest-first (`codepoints[0]` is
    /// immediately after the last character in the buffer, matching HarfRust).
    pub fn set_post_context_codepoints(&mut self, codepoints: &[u32]) {
        let len = codepoints.len().min(MAX_CONTEXT_CODEPOINTS);
        self.post_context[..len].copy_from_slice(&codepoints[..len]);
        self.post_len = len as u8;
    }

    /// Sets the run direction (`Direction::LeftToRight` or `Direction::RightToLeft`).
    #[inline]
    pub fn set_direction(&mut self, direction: Direction) {
        self.direction = direction;
    }

    /// Returns the configured run direction.
    #[inline]
    pub const fn direction(&self) -> Direction {
        self.direction
    }

    /// Sets the OpenType four-byte script tag (e.g. `Tag::new(*b"latn")`).
    #[inline]
    pub fn set_script(&mut self, script: Tag) {
        self.script = Some(script);
    }

    /// Returns the configured script tag, if any.
    #[inline]
    pub const fn script(&self) -> Option<Tag> {
        self.script
    }

    /// Sets the BCP-47 shaping language used for OpenType `LangSys` selection.
    #[inline]
    pub fn set_language(&mut self, language: Language) {
        self.language = Some(language);
    }

    /// Returns the configured shaping language, if any.
    #[inline]
    pub const fn language(&self) -> Option<&Language> {
        self.language.as_ref()
    }
}

/// Shaped output buffer holding parallel [`GlyphInfo`] and [`GlyphPosition`] slices.
#[derive(Clone, Debug, Default)]
pub struct GlyphBuffer {
    pub(crate) inner: UnicodeBuffer,
}

impl GlyphBuffer {
    /// Returns the shaped glyph identifiers and clusters in visual order.
    #[inline]
    pub fn glyph_infos(&self) -> &[GlyphInfo] {
        &self.inner.infos
    }

    /// Returns the shaped glyph advances and offsets in unscaled `i32` design units.
    #[inline]
    pub fn glyph_positions(&self) -> &[GlyphPosition] {
        &self.inner.positions
    }

    /// Returns the number of shaped output glyphs.
    #[inline]
    pub fn len(&self) -> usize {
        self.inner.infos.len()
    }

    /// Returns `true` when zero glyphs were emitted.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.infos.is_empty()
    }

    /// Returns the direction with which this buffer was shaped.
    #[inline]
    pub const fn direction(&self) -> Direction {
        self.inner.direction
    }

    /// Returns the retained capacity of [`Self::glyph_infos`].
    #[inline]
    pub fn info_capacity(&self) -> usize {
        self.inner.infos.capacity()
    }

    /// Returns the retained capacity of [`Self::glyph_positions`].
    #[inline]
    pub fn position_capacity(&self) -> usize {
        self.inner.positions.capacity()
    }

    /// Returns the total retained heap capacity in bytes of the backing [`UnicodeBuffer`] (input,
    /// output, and internal shaping scratch, matching [`UnicodeBuffer::allocated_bytes`]).
    #[inline]
    pub fn allocated_bytes(&self) -> usize {
        self.inner.allocated_bytes()
    }

    /// Clears output data while retaining all heap allocations and converts back into a reusable
    /// [`UnicodeBuffer`].
    #[inline]
    pub fn clear(mut self) -> UnicodeBuffer {
        self.inner.clear();
        self.inner
    }
}

#[inline]
pub(crate) fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(core::mem::size_of::<T>())
}

/// Returns the exclusive end index of the grapheme-continuation group starting at `start`,
/// matching HarfRust `set_unicode_props` (`shape.rs:446-523`) and `grapheme_group`: joins Unicode
/// marks (`Mn`/`Me`/`Mc`), emoji skin-tone modifiers (`U+1F3FB..=U+1F3FF`), a paired trailing
/// regional indicator, halfwidth katakana voiced marks (`U+FF9E..=U+FF9F`), tag characters
/// (`U+E0020..=U+E007F`), and `ZWJ` (`U+200D`, plus a following extended pictographic).
fn grapheme_group_end(glyphs: &[Slot], start: usize) -> usize {
    let n = glyphs.len();
    let mut prev_ri_start = rune_unicode::is_regional_indicator(glyphs[start].codepoint);
    let mut after_zwj = glyphs[start].codepoint == '\u{200D}';
    let mut end = start + 1;
    while end < n {
        let ch = glyphs[end].codepoint;
        let cp = ch as u32;
        let is_cont = is_unicode_mark(ch)
            || matches!(cp, 0x1F3FB..=0x1F3FF | 0xFF9E..=0xFF9F | 0xE0020..=0xE007F | 0x200D)
            || (prev_ri_start && rune_unicode::is_regional_indicator(ch))
            || (after_zwj && rune_unicode::is_extended_pictographic(ch));
        if !is_cont {
            break;
        }
        prev_ri_start = false;
        after_zwj = cp == 0x200D;
        end += 1;
    }
    end
}

/// Merges grapheme-continuation groups (via [`grapheme_group_end`]) into a single cluster for
/// [`BufferClusterLevel::MonotoneGraphemes`] in strict `O(n)` time (even for decreasing
/// caller-assigned clusters), reusing `runs` as a `(start, cluster, _)` run stack.
pub(crate) fn merge_grapheme_clusters(
    glyphs: &mut [Slot],
    runs: &mut Vec<(u32, u32, i32)>,
) -> Result<(), FontError> {
    let n = glyphs.len();
    if n < 2 {
        return Ok(());
    }
    runs.clear();
    let mut fwd_end = 0usize;
    let mut fwd_cluster = 0u32;
    let mut i = 0usize;
    while i < n {
        let start = i;
        let span_end = grapheme_group_end(glyphs, start);
        i = span_end;
        let eff = |k: usize, fe: usize, fc: u32| if k < fe { fc } else { glyphs[k].cluster };
        let first_c = eff(start, fwd_end, fwd_cluster);
        let last_c = eff(span_end - 1, fwd_end, fwd_cluster);
        let mut min_c = first_c;
        for k in start + 1..span_end {
            min_c = min_c.min(eff(k, fwd_end, fwd_cluster));
        }
        if span_end - start >= 2 && min_c != last_c {
            let mut ext = span_end;
            while ext < n && glyphs[ext].cluster == last_c {
                ext += 1;
            }
            if ext > span_end {
                fwd_end = ext;
                fwd_cluster = min_c;
            }
        }
        let mut run_start = u32::try_from(start).map_err(|_| FontError::Overflow)?;
        if span_end - start >= 2 && min_c != first_c {
            while let Some(&(prev_start, prev_c, _)) = runs.last() {
                if prev_c != first_c {
                    break;
                }
                run_start = prev_start;
                runs.pop();
            }
        }
        if runs.last().is_none_or(|&(_, prev_c, _)| prev_c != min_c) {
            runs.try_reserve(1).map_err(|_| FontError::OutOfMemory)?;
            runs.push((run_start, min_c, 0));
        }
    }
    for k in 0..runs.len() {
        let start = runs[k].0 as usize;
        let end = runs.get(k + 1).map_or(n, |next| next.0 as usize);
        let c = runs[k].1;
        for g in &mut glyphs[start..end] {
            g.cluster = c;
        }
    }
    runs.clear();
    Ok(())
}

/// Reverses grapheme groups (via [`grapheme_group_end`]) in `glyphs` while keeping marks and other
/// continuations in logical order after their base (matching HarfRust `reverse_graphemes`).
///
/// When `merge_clusters` is `true` (monotone cluster levels), merges each reversed group to its
/// minimum cluster so post-flip clusters stay monotone across the run.
fn reverse_graphemes(glyphs: &mut [Slot], merge_clusters: bool) {
    let n = glyphs.len();
    if n < 2 {
        return;
    }
    let mut start = 0usize;
    while start < n {
        let end = grapheme_group_end(glyphs, start);
        if merge_clusters && end - start >= 2 {
            merge_cluster_range(glyphs, start, end);
        }
        glyphs[start..end].reverse();
        start = end;
    }
    glyphs.reverse();
}

/// Mirrors HarfRust `ensure_native_direction` (`shape.rs:601-657`) for natively-LTR scripts
/// forced RTL (such as `U+202E` RLO): reverses grapheme groups (merging clusters under monotone
/// cluster levels) and returns `true` so shaping runs in LTR without a final reversal, keeping
/// `[base, mark1, mark2]` order inside each cluster.
pub(crate) fn flip_rtl_to_native_ltr(
    script: Tag,
    target_rtl: bool,
    cluster_level: BufferClusterLevel,
    glyphs: &mut [Slot],
) -> bool {
    if !target_rtl || script_native_direction(script) != Some(Direction::Ltr) {
        return false;
    }
    reverse_graphemes(glyphs, cluster_level.is_monotone());
    true
}

/// Enforces non-decreasing logical-order clusters after substitutions and reorderings when input
/// clusters started non-decreasing.
pub(crate) fn enforce_monotone_clusters(glyphs: &mut [Slot]) {
    if glyphs.len() < 2 {
        return;
    }
    let mut suffix_min = glyphs[glyphs.len() - 1].cluster;
    for i in (0..glyphs.len() - 1).rev() {
        if glyphs[i].cluster > suffix_min {
            glyphs[i].cluster = suffix_min;
        } else {
            suffix_min = glyphs[i].cluster;
        }
    }
}

/// Returns `true` when `glyphs` currently has non-decreasing logical-order clusters.
#[inline]
pub(crate) fn is_non_decreasing_clusters(glyphs: &[Slot]) -> bool {
    glyphs.windows(2).all(|w| w[0].cluster <= w[1].cluster)
}

/// Logical-order pre- and post-context characters decoded for Arabic/Syriac/USE joining without
/// querying `cmap`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContextChars {
    pre: [char; MAX_CONTEXT_CODEPOINTS],
    pre_len: usize,
    post: [char; MAX_CONTEXT_CODEPOINTS],
    post_len: usize,
}

impl ContextChars {
    pub const EMPTY: Self = Self {
        pre: ['\0'; MAX_CONTEXT_CODEPOINTS],
        pre_len: 0,
        post: ['\0'; MAX_CONTEXT_CODEPOINTS],
        post_len: 0,
    };

    #[inline]
    pub fn pre(&self) -> &[char] {
        &self.pre[..self.pre_len]
    }

    #[inline]
    pub fn post(&self) -> &[char] {
        &self.post[..self.post_len]
    }
}

/// Lazily decodes raw pre-context (nearest-first) and post-context (nearest-first) codepoints into
/// logical-order `GlyphId` arrays on first cross-boundary read, and decodes `char` arrays without
/// querying `cmap` when a joining shaper inspects neighboring characters.
#[derive(Debug)]
pub(crate) struct LazyContext<'a> {
    pre_rev: &'a [u32],
    post_fwd: &'a [u32],
    cmap: &'a Cmap<'a>,
    ascii_cmap: Option<&'a [u16; 128]>,
    pre_gids: OnceCell<[GlyphId; MAX_CONTEXT_CODEPOINTS]>,
    post_gids: OnceCell<[GlyphId; MAX_CONTEXT_CODEPOINTS]>,
    is_rtl: bool,
    #[cfg(test)]
    mapped_codepoints: Cell<usize>,
    #[cfg(test)]
    char_decodes: Cell<usize>,
}

impl<'a> LazyContext<'a> {
    #[inline]
    pub fn new(pre_rev: &'a [u32], post_fwd: &'a [u32], cmap: &'a Cmap<'a>, is_rtl: bool) -> Self {
        let pre_len = pre_rev.len().min(MAX_CONTEXT_CODEPOINTS);
        let post_len = post_fwd.len().min(MAX_CONTEXT_CODEPOINTS);
        Self {
            pre_rev: &pre_rev[..pre_len],
            post_fwd: &post_fwd[..post_len],
            cmap,
            ascii_cmap: None,
            pre_gids: OnceCell::new(),
            post_gids: OnceCell::new(),
            is_rtl,
            #[cfg(test)]
            mapped_codepoints: Cell::new(0),
            #[cfg(test)]
            char_decodes: Cell::new(0),
        }
    }

    #[inline]
    pub fn with_ascii_cmap(mut self, ascii_cmap: Option<&'a [u16; 128]>) -> Self {
        self.ascii_cmap = ascii_cmap;
        self
    }

    #[inline]
    pub fn pre_gids(&self) -> &[GlyphId] {
        if self.pre_rev.is_empty() {
            return &[];
        }
        let gids = match self.pre_gids.get() {
            Some(gids) => gids,
            None => self.init_pre_gids(),
        };
        &gids[..self.pre_rev.len()]
    }

    #[inline]
    pub fn post_gids(&self) -> &[GlyphId] {
        if self.post_fwd.is_empty() {
            return &[];
        }
        let gids = match self.post_gids.get() {
            Some(gids) => gids,
            None => self.init_post_gids(),
        };
        &gids[..self.post_fwd.len()]
    }

    #[inline]
    pub fn chars(&self) -> ContextChars {
        let mut out = ContextChars {
            pre: ['\0'; MAX_CONTEXT_CODEPOINTS],
            pre_len: self.pre_rev.len(),
            post: ['\0'; MAX_CONTEXT_CODEPOINTS],
            post_len: self.post_fwd.len(),
        };
        for (dst, &cp) in out.pre.iter_mut().zip(self.pre_rev.iter().rev()) {
            *dst = char::from_u32(cp).unwrap_or('\u{FFFD}');
        }
        for (dst, &cp) in out.post.iter_mut().zip(self.post_fwd.iter()) {
            *dst = char::from_u32(cp).unwrap_or('\u{FFFD}');
        }
        #[cfg(test)]
        self.char_decodes.set(self.char_decodes.get() + 1);
        out
    }

    #[cold]
    #[inline(never)]
    fn init_pre_gids(&self) -> &[GlyphId; MAX_CONTEXT_CODEPOINTS] {
        self.pre_gids.get_or_init(|| {
            let mut out = [GlyphId::NOTDEF; MAX_CONTEXT_CODEPOINTS];
            for (dst, &cp) in out.iter_mut().zip(self.pre_rev.iter().rev()) {
                *dst = map_ctx_gid(cp, self.cmap, self.ascii_cmap, self.is_rtl);
            }
            #[cfg(test)]
            self.mapped_codepoints
                .set(self.mapped_codepoints.get() + self.pre_rev.len());
            out
        })
    }

    #[cold]
    #[inline(never)]
    fn init_post_gids(&self) -> &[GlyphId; MAX_CONTEXT_CODEPOINTS] {
        self.post_gids.get_or_init(|| {
            let mut out = [GlyphId::NOTDEF; MAX_CONTEXT_CODEPOINTS];
            for (dst, &cp) in out.iter_mut().zip(self.post_fwd.iter()) {
                *dst = map_ctx_gid(cp, self.cmap, self.ascii_cmap, self.is_rtl);
            }
            #[cfg(test)]
            self.mapped_codepoints
                .set(self.mapped_codepoints.get() + self.post_fwd.len());
            out
        })
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.pre_rev.is_empty() && self.post_fwd.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn is_pre_decoded(&self) -> bool {
        self.pre_gids.get().is_some()
    }

    #[cfg(test)]
    pub(crate) fn is_post_decoded(&self) -> bool {
        self.post_gids.get().is_some()
    }

    #[cfg(test)]
    pub(crate) fn mapped_codepoints(&self) -> usize {
        self.mapped_codepoints.get()
    }

    #[cfg(test)]
    pub(crate) fn char_decodes(&self) -> usize {
        self.char_decodes.get()
    }

    #[cfg(test)]
    pub(crate) fn decode_eager(&self) {
        let _ = self.pre_gids();
        let _ = self.post_gids();
    }
}

#[inline]
fn map_ctx_gid(
    cp: u32,
    cmap: &Cmap<'_>,
    ascii_cmap: Option<&[u16; 128]>,
    is_rtl: bool,
) -> GlyphId {
    if !is_rtl
        && cp < 128
        && let Some(lut) = ascii_cmap
    {
        return GlyphId(lut[cp as usize]);
    }
    let Some(ch) = char::from_u32(cp) else {
        return cmap.map_codepoint(cp).unwrap_or(GlyphId::NOTDEF);
    };
    if is_rtl
        && let Some(gid) = rune_unicode::bidi_mirroring_glyph(ch)
            .mirroring_glyph
            .and_then(|m| cmap.map(m))
    {
        return gid;
    }
    cmap.map(ch).unwrap_or(GlyphId::NOTDEF)
}
/// Maps an iterator of `(cluster, char)` into internal shaping slots with RTL mirroring and
/// variation-selector (`cmap` format 14) folding.
///
/// Unsupported and standalone variation selectors stay in the buffer (matching HarfRust
/// `normalize::handle_variation_selector_cluster`) so `GSUB` can match them before post-position
/// default-ignorable hiding.
pub(crate) fn populate_glyphs(
    chars: impl Iterator<Item = (u32, char)>,
    cmap: &Cmap<'_>,
    ascii_cmap: Option<&[u16; 128]>,
    is_rtl: bool,
    out: &mut Vec<Slot>,
) -> Result<(), FontError> {
    let hint = chars.size_hint().0;
    if hint > 0 {
        try_reserve(out, hint)?;
    }
    let mut iter = chars.peekable();
    while let Some((cluster, ch)) = iter.next() {
        let (mapped_ch, allow_rtlm, mut gid) = if !is_rtl
            && (ch as u32) < 128
            && let Some(lut) = ascii_cmap
        {
            (ch, false, GlyphId(lut[ch as usize]))
        } else {
            // Match HarfBuzz `rotate_chars`: skip `rtlm` on glyphs already mirrored via cmap.
            let (mapped_ch, allow_rtlm) = if is_rtl {
                match rune_unicode::bidi_mirroring_glyph(ch)
                    .mirroring_glyph
                    .filter(|&m| cmap.map(m).is_some())
                {
                    Some(m) => (m, false),
                    None => (ch, true),
                }
            } else {
                (ch, false)
            };
            (
                mapped_ch,
                allow_rtlm,
                cmap.map(mapped_ch).unwrap_or(GlyphId::NOTDEF),
            )
        };
        if !is_variation_selector(mapped_ch)
            && let Some(&(_, next_ch)) = iter.peek()
            && is_variation_selector(next_ch)
        {
            match cmap.map_variant(mapped_ch, next_ch) {
                Some(VariationGlyph::Found(vg)) => {
                    gid = vg;
                    let _ = iter.next();
                }
                Some(VariationGlyph::UseDefault) if gid != GlyphId::NOTDEF => {
                    let _ = iter.next();
                }
                _ => {}
            }
        }
        try_reserve(out, 1)?;
        out.push(Slot {
            gid,
            cluster,
            codepoint: mapped_ch,
            allow_rtlm,
            ..Slot::default()
        });
    }
    Ok(())
}

/// Matches HarfRust `CharExt::is_variation_selector` (Mongolian FVS1–4 are routed to `GSUB`).
#[inline]
const fn is_variation_selector(ch: char) -> bool {
    let cp = ch as u32;
    (cp >= 0xFE00 && cp <= 0xFE0F) || (cp >= 0xE0100 && cp <= 0xE01EF)
}
