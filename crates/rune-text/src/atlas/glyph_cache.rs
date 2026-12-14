//! Each painted paragraph's glyphs, flattened out of Parley once, so a frame where the text
//! didn't change replays them instead of walking Parley's runs and looking up every glyph's
//! atlas mask again.
//!
//! An entry belongs to one `Rc<Layout>` (held weakly, so its address can't be reused while the
//! entry lives), one raster factor, the ink buckets that choose dilation and the pipeline. It
//! keeps per line each glyph's pen inputs and the atlas mask it last drew at its phases. A
//! frame recomputes every position from the origin with the same arithmetic as
//! [`TextSystem::glyphs_in_band`], so quads come out bit for bit the same; a glyph whose phase
//! moved, or any glyph after the atlas evicts a page, asks the atlas again.
use std::rc::Weak;

use crate::*;

mod replay;
mod retain;

/// Bytes all entries may hold before the least recently painted go (1.25 MiB desktop).
#[cfg(not(target_arch = "wasm32"))]
const MAX_BYTES: usize = 1280 << 10;
/// Bytes all entries may hold on `wasm32` before the least recently painted go (2 MiB).
#[cfg(target_arch = "wasm32")]
const MAX_BYTES: usize = 2 * 1024 * 1024;
/// Entries kept at most.
#[cfg(not(target_arch = "wasm32"))]
const MAX_ENTRIES: usize = 2048;
/// Entries kept at most on `wasm32`.
#[cfg(target_arch = "wasm32")]
const MAX_ENTRIES: usize = 1024;
/// Live entry bytes (`GlyphCache::bytes`) retained at most across `TextSystem::rest()` once cold
/// entries not painted on the latest frame go; `rune.text.caches` also reflects map table capacity.
#[cfg(not(target_arch = "wasm32"))]
const IDLE_BYTES: usize = 1 << 20;
/// Live entry bytes (`GlyphCache::bytes`) retained at most across `TextSystem::rest()` on `wasm32` (512 KiB).
#[cfg(target_arch = "wasm32")]
const IDLE_BYTES: usize = 512 * 1024;
/// Entries retained at most across `TextSystem::rest()`.
const IDLE_ENTRIES: usize = 512;
/// One paragraph's share: past it, an entry drops its lines and starts again from what shows.
const ENTRY_BYTES: usize = 1 << 20;
/// Frames since last paint before soft trim (`GlyphCache::trim(false)`) evicts entries whose
/// `Rc<Layout>` is only held by the stale layout cache (`strong_count() == 1`).
const SOFT_TRIM_STALE_FRAMES: u64 = 120;
/// Frames since last paint before active soft trim evicts an offscreen entry even while its
/// `Rc<Layout>` is still held by a mounted/memoized node (`~1.5 s` at 120 Hz / `~1.1 s` at 165 Hz).
const MOUNTED_COLD_FRAMES: u64 = 180;
/// Soft active byte ceiling during `GlyphCache::trim_with(false, ...)`: if surviving entries
/// still exceed this after age-based eviction, LRU entries older than `SOFT_TRIM_STALE_FRAMES`
/// are evicted down to this budget.
const ACTIVE_SOFT_BYTES: usize = 512 << 10;
/// A line not flattened yet.
const UNFLAT: u32 = u32::MAX;
/// Number of recycled `Entry` buffers kept in `GlyphCache::spare_ring` for superseded paragraphs.
const SPARE_RING_LEN: usize = 4;

const UNKNOWN: u8 = 0;
const PLACED: u8 = 1;
const EMPTY: u8 = 2;
const COLOR: u8 = 3;

/// Sentinel `Glyph::id` indicating the full `u32` glyph ID lives in `Entry::large_ids`.
const LARGE_GLYPH_ID: u16 = u16::MAX;
/// Maximum run (`Entry::faces`) index representable in `Glyph`'s 14-bit `face` field (`0..=16_383`).
const MAX_FACE_IDX: u16 = (1 << 14) - 1;
/// Maximum ink luminance bucket in `PackedMask.a`'s top 4 bits (`0..=15`; Skia `0..=7`, macOS `0..=4`).
const MAX_BUCKET: u8 = (1 << 4) - 1;
/// Maximum x subpixel phase (`0..60`, `coretext_match::PHASES = 60.0`) in 6 bits (`0..=63`).
const MAX_SUBPX: u8 = (1 << 6) - 1;
/// Maximum y subpixel phase (`0..4`, `GLIDE_PHASES = 4`) in 2 bits (`0..=3`).
const MAX_SUBPY: u8 = (1 << 2) - 1;
/// Maximum atlas origin coordinate (`< ATLAS_SIZE = 2048`; `Shelf::alloc` caps at `2046`) in 11 bits.
const MAX_ATLAS_XY: u16 = (1 << 11) - 1;
/// Maximum atlas mask width/height (`<= ATLAS_SIZE = 2048`) in 12 bits (`0..=4095`).
const MAX_ATLAS_WH: u16 = (1 << 12) - 1;
/// Maximum atlas page (`< MAX_OVERFLOW_PAGES = 8`) in 4 bits (`0..=15`).
const MAX_ATLAS_PAGE: u8 = (1 << 4) - 1;

const FACE_MASK: u16 = MAX_FACE_IDX;
const STATE_SHIFT: u32 = 14;
const BUCKET_SHIFT: u32 = 28;
const _: () = assert!(UNKNOWN == 0);

/// Packs `[subpx, subpy]` into one byte `(subpy << 6) | subpx`, returning `None` out of range.
#[inline]
const fn pack_sub(sub: [u8; 2]) -> Option<u8> {
    if sub[0] <= MAX_SUBPX && sub[1] <= MAX_SUBPY { Some((sub[1] << 6) | sub[0]) } else { None }
}

#[cfg(test)]
#[inline]
const fn unpack_sub(packed: u8) -> [u8; 2] {
    [packed & MAX_SUBPX, packed >> 6]
}

/// 12-byte packed mask payload stored inside [`Glyph`]:
/// - `PLACED`: `a = x:11 | y:11 | page:4 | lcd:1 | spare:1 | bucket:4`, `b = w:12 | h:12 | subpx:6 | subpy:2`, `left`/`top: i16`.
/// - `EMPTY`: `a = bucket:4 << 28`, `b = ((subpy << 6) | subpx) << 24`, `left = 0`, `top = 0`.
/// - `COLOR`: `a = c.index: u32`, `b = w:16 | h:16`, `left`/`top: i16` (`bucket` is unused).
/// - `UNKNOWN`: all zeros.
#[derive(Clone, Copy)]
struct PackedMask {
    a: u32,
    b: u32,
    left: i16,
    top: i16,
}

const _: () = assert!(size_of::<PackedMask>() == 12);

impl PackedMask {
    const ZERO: Self = Self { a: 0, b: 0, left: 0, top: 0 };

    #[inline]
    fn pack_atlas(m: AtlasGlyph, sub: [u8; 2], bucket: u8) -> Option<Self> {
        let sub = pack_sub(sub)?;
        if bucket > MAX_BUCKET
            || m.x > MAX_ATLAS_XY
            || m.y > MAX_ATLAS_XY
            || m.w > MAX_ATLAS_WH
            || m.h > MAX_ATLAS_WH
            || m.page > MAX_ATLAS_PAGE
        {
            return None;
        }
        let a = u32::from(m.x)
            | (u32::from(m.y) << 11)
            | (u32::from(m.page) << 22)
            | (u32::from(m.lcd) << 26)
            | (u32::from(bucket) << BUCKET_SHIFT);
        let b = u32::from(m.w) | (u32::from(m.h) << 12) | (u32::from(sub) << 24);
        Some(Self { a, b, left: m.left, top: m.top })
    }

    #[inline]
    fn pack_empty(sub: [u8; 2], bucket: u8) -> Option<Self> {
        let sub = pack_sub(sub)?;
        if bucket > MAX_BUCKET {
            return None;
        }
        Some(Self { a: u32::from(bucket) << BUCKET_SHIFT, b: u32::from(sub) << 24, left: 0, top: 0 })
    }

    #[inline]
    const fn page(self) -> u8 {
        ((self.a >> 22) & 0xF) as u8
    }

    #[inline]
    const fn unpack_atlas(self) -> AtlasGlyph {
        AtlasGlyph {
            x: (self.a & 0x7FF) as u16,
            y: ((self.a >> 11) & 0x7FF) as u16,
            w: (self.b & 0xFFF) as u16,
            h: ((self.b >> 12) & 0xFFF) as u16,
            left: self.left,
            top: self.top,
            page: self.page(),
            lcd: ((self.a >> 26) & 1) != 0,
        }
    }
}

/// Packs a `ColorGlyph` into `Glyph::mask` without growing `size_of::<Glyph>()`,
/// preserving all 32 bits of `c.index`. Returns `None` when dimensions or offsets exceed
/// packed `u16`/`i16` bounds.
#[inline]
fn color_as_mask(c: ColorGlyph) -> Option<PackedMask> {
    let (w, h) = (u16::try_from(c.w).ok()?, u16::try_from(c.h).ok()?);
    let (left, top) = (i16::try_from(c.left).ok()?, i16::try_from(c.top).ok()?);
    Some(PackedMask { a: c.index, b: u32::from(w) | (u32::from(h) << 16), left, top })
}

/// Unpacks a `ColorGlyph` stored when `Glyph::state() == COLOR`.
#[inline]
fn mask_as_color(m: PackedMask) -> ColorGlyph {
    ColorGlyph {
        index: m.a,
        used: true,
        left: i32::from(m.left),
        top: i32::from(m.top),
        w: m.b & 0xFFFF,
        h: m.b >> 16,
    }
}

#[derive(Default)]
#[doc(hidden)]
pub struct GlyphCache {
    entries: HashMap<Key, Entry, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    bytes: usize,
    gauge: crate::layout::cache::CacheLease,
    frame: u64,
    /// The buffers of an entry whose layout went this frame, for the next new entry to grow
    /// into. A streamed text's new layout replaces its last each commit, and its lines come
    /// into view over the frames after, so they flatten into room it already has.
    spare: Option<Entry>,
    /// 4-slot spare ring fed when `ParagraphLayout` supersedes a paragraph's `Rc<Layout<Ink>>`
    /// (or `forget` drops one) so subsequent flattens reuse `inks`/`lines`/`faces`/`glyphs`
    /// with zero allocations.
    spare_ring: [Option<Entry>; SPARE_RING_LEN],
    spare_ring_head: u8,
    /// Lines flattened out of Parley, a running count.
    #[doc(hidden)]
    pub flattened: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    layout: usize,
    inks: u64,
    apple: u8,
}

#[derive(Default)]
struct Entry {
    layout: Weak<Layout<Ink>>,
    inks: Vec<u8>,
    k: u32,
    /// Fast-path guard matching `Atlas::clock`; when unequal, per-page `page_gens` and
    /// `global_clock` determine whether any cached glyph on this entry actually invalidated.
    atlas_clock: u64,
    /// The `Atlas::global_clock()` (non-page-eviction invalidations) the masks were looked up under.
    global_clock: u64,
    /// Per-page eviction generations stamped for every atlas page referenced by this entry.
    page_gens: [u64; MAX_OVERFLOW_PAGES],
    /// Bitmask of atlas pages `0..MAX_OVERFLOW_PAGES` currently referenced by `PLACED` glyphs.
    page_mask: u8,
    /// The `TextSystem::color_epoch` the colour glyphs below were looked up under.
    color_epoch: u64,
    used: u64,
    /// Per line, its glyphs' range (`UNFLAT` until it first paints).
    lines: Vec<(u32, u32)>,
    glyphs: Vec<Glyph>,
    /// One per glyph run, with its normalized coordinates' range in `coords`.
    faces: Vec<(Face, u32, u32)>,
    coords: Vec<i16>,
    /// Sparse `(glyph_idx, full_id)` side table for glyph IDs `>= LARGE_GLYPH_ID` (0 B on native).
    large_ids: Vec<(u32, u32)>,
}

#[derive(Clone, Copy)]
struct Glyph {
    /// The run's pen before this glyph and the glyph's own offset (device px, before `k`).
    rel: f32,
    x: f32,
    y: f32,
    /// Start byte of the cluster this glyph belongs to (its first byte for a ligature).
    byte: u32,
    /// Packed atlas mask (`PLACED`), subpixel/bucket (`EMPTY`), or colour glyph (`COLOR`).
    mask: PackedMask,
    /// Glyph ID (`0..65_535`), or `LARGE_GLYPH_ID` when stored in `Entry::large_ids`.
    id: u16,
    /// Packed `face:14 | state:2`.
    meta: u16,
}

const _: () = assert!(size_of::<Glyph>() == 32);

impl Glyph {
    #[inline]
    const fn new(id: u16, rel: f32, x: f32, y: f32, byte: u32, face: u16) -> Self {
        Self { rel, x, y, byte, mask: PackedMask::ZERO, id, meta: face & FACE_MASK }
    }

    #[inline]
    const fn face(self) -> u16 { self.meta & FACE_MASK }

    #[inline]
    const fn state(self) -> u8 { (self.meta >> STATE_SHIFT) as u8 }

    #[inline]
    const fn bucket(self) -> u8 { (self.mask.a >> BUCKET_SHIFT) as u8 }

    #[inline]
    const fn sub_packed(self) -> u8 { (self.mask.b >> 24) as u8 }

    #[inline]
    fn set_unknown(&mut self) {
        self.meta &= FACE_MASK;
        self.mask = PackedMask::ZERO;
    }

    #[inline]
    fn set_state(&mut self, state: u8, mask: PackedMask) {
        debug_assert!(state <= COLOR);
        self.meta = (self.meta & FACE_MASK) | (u16::from(state & 0x3) << STATE_SHIFT);
        self.mask = mask;
    }
}

impl Entry {
    fn size(&self) -> usize {
        size_of::<Self>() + size_of::<Layout<Ink>>() + self.inks.capacity()
            + self.lines.capacity() * size_of::<(u32, u32)>()
            + self.glyphs.capacity() * size_of::<Glyph>()
            + self.faces.capacity() * size_of::<(Face, u32, u32)>()
            + self.coords.capacity() * size_of::<i16>()
            + self.large_ids.capacity() * size_of::<(u32, u32)>()
    }

    fn clear(&mut self, lines: usize) {
        self.lines.clear();
        self.lines.resize(lines, (UNFLAT, UNFLAT));
        self.glyphs.clear();
        self.faces.clear();
        self.coords.clear();
        self.large_ids.clear();
        self.page_mask = 0;
    }

    fn shrink_to_fit(&mut self) {
        self.inks.shrink_to_fit();
        self.lines.shrink_to_fit();
        self.glyphs.shrink_to_fit();
        self.faces.shrink_to_fit();
        self.coords.shrink_to_fit();
        self.large_ids.shrink_to_fit();
    }

    #[inline]
    fn push_glyph(&mut self, id: u32, rel: f32, x: f32, y: f32, byte: u32, face: u16) {
        let small = match u16::try_from(id) {
            Ok(v) if v != LARGE_GLYPH_ID => v,
            _ => {
                self.large_ids.push((self.glyphs.len() as u32, id));
                LARGE_GLYPH_ID
            }
        };
        self.glyphs.push(Glyph::new(small, rel, x, y, byte, face));
    }

    #[cold]
    #[inline(never)]
    fn large_glyph_id(&self, glyph_idx: u32) -> u32 {
        self.large_ids
            .binary_search_by_key(&glyph_idx, |&(idx, _)| idx)
            .map_or(u32::from(LARGE_GLYPH_ID), |pos| self.large_ids[pos].1)
    }

    #[inline]
    fn glyph_id(&self, glyph_idx: usize) -> u32 {
        let id = self.glyphs[glyph_idx].id;
        if id != LARGE_GLYPH_ID { u32::from(id) } else { self.large_glyph_id(glyph_idx as u32) }
    }

    /// Records line `i`'s glyphs, as [`TextSystem::glyphs_in_band`] walks them.
    /// Returns `false` if the entry's run table would exceed `MAX_FACE_IDX` faces (caller clears
    /// and re-flattens once for the visible band, or falls back directly if one band overflows).
    fn flatten(&mut self, layout: &Layout<Ink>, i: usize, table: &mut Vec<u32>, coords: &mut Vec<i16>) -> bool {
        let Some(line) = layout.get(i) else { return true };
        let start = self.glyphs.len() as u32;
        let faces_start = self.faces.len();
        let coords_start = self.coords.len();
        let large_start = self.large_ids.len();
        super::glyph_emit::line_glyph_bytes(&line, table);
        let mut gi = 0usize;
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else { continue };
            if crate::is_hidden_size(glyph_run.run().font_size()) {
                gi += glyph_run.glyphs().count();
                continue;
            }
            let Some(face_idx) = u16::try_from(self.faces.len()).ok().filter(|&idx| idx <= MAX_FACE_IDX) else {
                self.glyphs.truncate(start as usize);
                self.faces.truncate(faces_start);
                self.coords.truncate(coords_start);
                self.large_ids.truncate(large_start);
                return false;
            };
            let face = Face::of(&glyph_run, coords);
            let shift_x = crate::layout::mono_cells::center_shift_px(glyph_run.style().brush.0, face.size);
            let at = self.coords.len() as u32;
            self.coords.extend_from_slice(coords);
            self.faces.push((face, at, self.coords.len() as u32));
            let mark_ys = crate::layout::symbol_spacing::run_mark_y_offsets(&glyph_run);
            let mut rel = glyph_run.offset();
            for (run_gi, g) in glyph_run.glyphs().enumerate() {
                let byte = table.get(gi).copied().unwrap_or(0);
                gi += 1;
                let gy = mark_ys.as_ref().and_then(|ys| ys.get(run_gi).copied()).unwrap_or(g.y);
                self.push_glyph(g.id, rel, g.x + shift_x, gy, byte, face_idx);
                rel += g.advance;
            }
        }
        debug_assert_eq!(gi, table.len());
        self.lines[i] = (start, self.glyphs.len() as u32);
        true
    }
}

impl GlyphCache {
    #[inline]
    pub(crate) fn retained_bytes(&self) -> usize {
        let slack = self.entries.capacity().saturating_sub(self.entries.len())
            * size_of::<(Key, Entry)>();
        let spare = self.spare.as_ref().map_or(0, Entry::size)
            + self
                .spare_ring
                .iter()
                .filter_map(|s| s.as_ref())
                .map(Entry::size)
                .sum::<usize>();
        self.bytes.saturating_add(slack).saturating_add(spare)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.retained_bytes());
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize { self.gauge.bytes() }

    /// Immediately retires cached glyph entries for a superseded paragraph layout into the 4-slot
    /// spare ring so the replacement paragraph flattens into existing buffers with zero allocs.
    pub(crate) fn retire_superseded(&mut self, layout: &Rc<Layout<Ink>>) {
        if Rc::weak_count(layout) == 0 || self.entries.is_empty() {
            return;
        }
        let at = Rc::as_ptr(layout).addr();
        let mut removed = 0usize;
        for (_, e) in self.entries.extract_if(|k, _| k.layout == at) {
            removed = removed.saturating_add(e.size());
            push_spare(&mut self.spare_ring, &mut self.spare_ring_head, e);
        }
        if removed > 0 {
            self.bytes = self.bytes.saturating_sub(removed);
            self.sync_gauge();
        }
    }

    /// Drops `layout`'s entries, so a layout re-broken in place stays at its address
    /// (`Rc::make_mut` moves a value that weak references still point to).
    pub(crate) fn forget(&mut self, layout: &Rc<Layout<Ink>>) {
        if Rc::weak_count(layout) == 0 {
            return;
        }
        let at = Rc::as_ptr(layout).addr();
        let mut removed = 0usize;
        for (_, e) in self.entries.extract_if(|k, _| k.layout == at) {
            removed = removed.saturating_add(e.size());
            push_spare(&mut self.spare_ring, &mut self.spare_ring_head, e);
        }
        if removed > 0 {
            self.bytes = self.bytes.saturating_sub(removed);
            self.sync_gauge();
        }
    }

    /// Drops every entry, for layouts shaped in fonts that no longer apply.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.spare = None;
        self.spare_ring = Default::default();
        self.spare_ring_head = 0;
        self.bytes = 0;
        self.sync_gauge();
    }

    /// Drops every entry and frees the cache table and spare buffers (`TextSystem::release_masks`).
    pub(crate) fn release(&mut self) {
        self.entries = Default::default();
        self.spare = None;
        self.spare_ring = Default::default();
        self.spare_ring_head = 0;
        self.bytes = 0;
        self.sync_gauge();
    }

    #[doc(hidden)]
    pub fn len(&self) -> usize { self.entries.len() }

    #[doc(hidden)]
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    #[doc(hidden)]
    pub fn bytes(&self) -> usize { self.bytes }
}

/// Retires `e` into the 4-slot spare ring (clearing its weak layout handle) when its complete
/// retained heap size fits within `ENTRY_BYTES`.
fn push_spare(spare_ring: &mut [Option<Entry>; SPARE_RING_LEN], head: &mut u8, mut e: Entry) {
    if e.size() > ENTRY_BYTES {
        return;
    }
    e.layout = Weak::new();
    if let Some(slot) = spare_ring.iter_mut().find(|s| s.is_none()) {
        *slot = Some(e);
        return;
    }
    let idx = (*head as usize) % SPARE_RING_LEN;
    spare_ring[idx] = Some(e);
    *head = ((idx + 1) % SPARE_RING_LEN) as u8;
}

/// Takes a recycled `Entry` buffer, preferring `spare` (seeded by `begin_frame`) and then
/// the roomiest slot in the 4-slot `spare_ring`.
fn take_spare(spare: &mut Option<Entry>, spare_ring: &mut [Option<Entry>; SPARE_RING_LEN]) -> Option<Entry> {
    if let Some(e) = spare.take() {
        return Some(e);
    }
    let best = spare_ring
        .iter()
        .enumerate()
        .filter_map(|(i, slot)| slot.as_ref().map(|e| (i, e.glyphs.capacity())))
        .max_by_key(|&(_, cap)| cap)
        .map(|(i, _)| i)?;
    spare_ring[best].take()
}

/// Keeps the roomiest of the entries that went this frame, up to one paragraph's share, and
/// lets go of its layout, so one re-broken in place stays where it is.
fn retire(spare: &mut Option<Entry>, mut e: Entry) {
    let room = |e: &Entry| e.glyphs.capacity();
    if room(&e) * size_of::<Glyph>() <= ENTRY_BYTES && spare.as_ref().is_none_or(|s| room(s) < room(&e)) {
        e.layout = Weak::new();
        *spare = Some(e);
    }
}

/// Retires an evicted entry into `spare` (keeping the roomiest) and spills displaced or additional
/// entries into the 4-slot `spare_ring` when its complete retained heap size fits within
/// `ENTRY_BYTES`, clearing each weak layout handle.
fn retire_with_ring(
    spare: &mut Option<Entry>,
    spare_ring: &mut [Option<Entry>; SPARE_RING_LEN],
    head: &mut u8,
    mut e: Entry,
) {
    if e.size() > ENTRY_BYTES {
        return;
    }
    e.layout = Weak::new();
    if spare.as_ref().is_none_or(|s| s.glyphs.capacity() < e.glyphs.capacity()) {
        if let Some(prev) = spare.replace(e) {
            push_spare(spare_ring, head, prev);
        }
    } else {
        push_spare(spare_ring, head, e);
    }
}

#[cfg(test)]
#[path = "glyph_cache_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "glyph_cache_trim_tests.rs"]
mod trim_tests;
#[cfg(test)]
mod spare_ring_tests {
    use super::*;

    #[test]
    fn glyph_cache_four_slot_spare_ring_recycles_superseded_buffers() {
        let mut ts = TextSystem::default();
        ts.set_glyph_inks(Color::WHITE, &[]);
        let style = TextStyle::new(14.0, 400.0);
        let all = f32::NEG_INFINITY..f32::INFINITY;
        let mut out = Vec::new();

        // Populate 4 distinct painted layouts in GlyphCache.
        let olds: Vec<Rc<Layout<Ink>>> = (0..4)
            .map(|i| {
                let s = format!("Superseded paragraph {i} with enough glyphs to reserve capacity.");
                let l = Rc::new((*ts.layout_rich(&s, &[], style, 2.0, None)).clone());
                out.clear();
                ts.glyphs_in_band_cached(&l, [0.0, 0.0], 1.0, false, all.clone(), &mut out);
                l
            })
            .collect();
        assert_eq!(ts.glyph_cache.len(), 4);

        let min_cap = ts
            .glyph_cache
            .entries
            .values()
            .map(|e| e.glyphs.capacity())
            .min()
            .unwrap();
        assert!(min_cap > 0);

        // Retire all 4 superseded layouts into the 4-slot spare ring.
        for l in &olds {
            ts.glyph_cache.retire_superseded(l);
        }
        assert_eq!(ts.glyph_cache.len(), 0);
        assert_eq!(
            ts.glyph_cache.spare_ring.iter().filter(|s| s.is_some()).count(),
            SPARE_RING_LEN,
            "all 4 spare ring slots should be populated",
        );
        assert!(ts.glyph_cache.retained_bytes() > 0, "retained_bytes accounts for spare_ring");

        // Paint 4 new shorter layouts: each pops from spare_ring and reuses the existing Vec capacity.
        let news: Vec<Rc<Layout<Ink>>> = (0..4)
            .map(|i| {
                let s = format!("New {i}");
                let l = Rc::new((*ts.layout_rich(&s, &[], style, 2.0, None)).clone());
                out.clear();
                ts.glyphs_in_band_cached(&l, [0.0, 0.0], 1.0, false, all.clone(), &mut out);
                l
            })
            .collect();
        assert_eq!(ts.glyph_cache.len(), 4);
        assert_eq!(
            ts.glyph_cache.spare_ring.iter().filter(|s| s.is_some()).count(),
            0,
            "all 4 spare ring slots should be consumed",
        );
        for e in ts.glyph_cache.entries.values() {
            assert!(
                e.glyphs.capacity() >= min_cap,
                "reused entry capacity {} must be >= retired capacity {min_cap}",
                e.glyphs.capacity(),
            );
        }

        // Retiring 5 entries wraps cleanly inside 4 slots and clear() empties the ring.
        for l in &news {
            ts.glyph_cache.retire_superseded(l);
        }
        let fifth = Rc::new((*ts.layout_rich("Fifth layout wrapping ring", &[], style, 2.0, None)).clone());
        out.clear();
        ts.glyphs_in_band_cached(&fifth, [0.0, 0.0], 1.0, false, all, &mut out);
        ts.glyph_cache.retire_superseded(&fifth);
        assert_eq!(ts.glyph_cache.spare_ring.iter().filter(|s| s.is_some()).count(), SPARE_RING_LEN);
        ts.glyph_cache.clear();
        assert_eq!(ts.glyph_cache.spare_ring.iter().filter(|s| s.is_some()).count(), 0);
        ts.glyph_cache.release();
        assert_eq!(ts.glyph_cache.retained_bytes(), 0);
    }
}
