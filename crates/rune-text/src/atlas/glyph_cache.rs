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

use super::glyph_emit::{Placed, atlas_quad, first_line_in_band, place};
use crate::*;

/// Bytes all entries may hold before the least recently painted go.
const MAX_BYTES: usize = 4 << 20;
/// Entries kept at most.
const MAX_ENTRIES: usize = 2048;
/// Live entry bytes (`GlyphCache::bytes`) retained at most across `TextSystem::rest()` once cold
/// entries not painted on the latest frame go; `rune.text.caches` also reflects map table capacity.
const IDLE_BYTES: usize = 1 << 20;
/// Entries retained at most across `TextSystem::rest()`.
const IDLE_ENTRIES: usize = 512;
/// One paragraph's share: past it, an entry drops its lines and starts again from what shows.
const ENTRY_BYTES: usize = 1 << 20;
/// Frames since last paint before soft trim (`GlyphCache::trim(false)`) evicts entries whose
/// `Rc<Layout>` is only held by the stale layout cache (`strong_count() == 1`).
const SOFT_TRIM_STALE_FRAMES: u64 = 120;
/// Frames since last paint before active soft trim evicts an offscreen entry even while its
/// `Rc<Layout>` is still held by a mounted/memoized node (`~3.6 s` at 165 Hz).
const MOUNTED_COLD_FRAMES: u64 = 600;
/// Soft active byte ceiling during `GlyphCache::trim_with(false, ...)`: if surviving entries
/// still exceed this after age-based eviction, LRU entries older than `SOFT_TRIM_STALE_FRAMES`
/// are evicted down to this budget.
const ACTIVE_SOFT_BYTES: usize = 1536 << 10;
/// A line not flattened yet.
const UNFLAT: u32 = u32::MAX;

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
    const fn unpack_atlas(self) -> AtlasGlyph {
        AtlasGlyph {
            x: (self.a & 0x7FF) as u16,
            y: ((self.a >> 11) & 0x7FF) as u16,
            w: (self.b & 0xFFF) as u16,
            h: ((self.b >> 12) & 0xFFF) as u16,
            left: self.left,
            top: self.top,
            page: ((self.a >> 22) & 0xF) as u8,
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
    /// The atlas clock the masks below were looked up under.
    clock: u64,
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
            let at = self.coords.len() as u32;
            self.coords.extend_from_slice(coords);
            self.faces.push((face, at, self.coords.len() as u32));
            let mut rel = glyph_run.offset();
            for g in glyph_run.glyphs() {
                let byte = table.get(gi).copied().unwrap_or(0);
                gi += 1;
                self.push_glyph(g.id, rel, g.x, g.y, byte, face_idx);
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
    fn retained_bytes(&self) -> usize {
        let slack = self.entries.capacity().saturating_sub(self.entries.len())
            * size_of::<(Key, Entry)>();
        let spare = self.spare.as_ref().map_or(0, Entry::size);
        self.bytes.saturating_add(slack).saturating_add(spare)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.retained_bytes());
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize { self.gauge.bytes() }

    /// Drops `layout`'s entries, so a layout re-broken in place stays at its address
    /// (`Rc::make_mut` moves a value that weak references still point to).
    pub(crate) fn forget(&mut self, layout: &Rc<Layout<Ink>>) {
        if Rc::weak_count(layout) == 0 {
            return;
        }
        let at = Rc::as_ptr(layout).addr();
        for (_, e) in self.entries.extract_if(|k, _| k.layout == at) {
            retire(&mut self.spare, e);
        }
        self.bytes = self.entries.values().map(Entry::size).sum();
        self.sync_gauge();
    }

    /// Drops every entry, for layouts shaped in fonts that no longer apply.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.spare = None;
        self.bytes = 0;
        self.sync_gauge();
    }

    /// Drops every entry and frees the cache table and spare buffers (`TextSystem::release_masks`).
    pub(crate) fn release(&mut self) {
        self.entries = Default::default();
        self.spare = None;
        self.bytes = 0;
        self.sync_gauge();
    }

    /// During soft trims (`idle_rest == false`), drops orphaned entries, the spare buffer, and
    /// offscreen entries unpainted for `>= MOUNTED_COLD_FRAMES` frames, shrinks per-entry buffers,
    /// and evicts `> SOFT_TRIM_STALE_FRAMES` LRU entries down to `ACTIVE_SOFT_BYTES`; at idle
    /// rest (`idle_rest == true`), keeps only latest-frame entries within `IDLE_BYTES` /
    /// `IDLE_ENTRIES`.
    pub(crate) fn trim(&mut self, idle_rest: bool) {
        self.trim_with(idle_rest, |_| false);
    }

    /// Like [`Self::trim`], additionally evicting during soft trims (`idle_rest == false`) any
    /// entry older than `SOFT_TRIM_STALE_FRAMES` frames whose `Rc<Layout>` is held solely by
    /// `TextSystem`'s layout cache (`strong_count() == 1 && is_cache_only(layout_ptr)`), any
    /// offscreen entry unpainted for at least `MOUNTED_COLD_FRAMES` frames even when `refs > 1`,
    /// and (if bytes still exceed `ACTIVE_SOFT_BYTES`) LRU entries older than
    /// `SOFT_TRIM_STALE_FRAMES` down to `ACTIVE_SOFT_BYTES`.
    pub(crate) fn trim_with(&mut self, idle_rest: bool, mut is_cache_only: impl FnMut(usize) -> bool) {
        self.spare = None;
        let frame = self.frame;
        self.entries.retain(|k, e| {
            let refs = e.layout.strong_count();
            if refs == 0 {
                return false;
            }
            if idle_rest {
                e.used == frame
            } else {
                let age = frame.saturating_sub(e.used);
                age < MOUNTED_COLD_FRAMES
                    && (refs > 1 || age <= SOFT_TRIM_STALE_FRAMES || !is_cache_only(k.layout))
            }
        });
        let mut bytes = 0usize;
        for e in self.entries.values_mut() {
            e.shrink_to_fit();
            bytes += e.size();
        }
        self.bytes = bytes;
        if !idle_rest {
            if self.bytes > ACTIVE_SOFT_BYTES {
                self.evict_lru_to(ACTIVE_SOFT_BYTES, usize::MAX, |e| {
                    frame.saturating_sub(e.used) > SOFT_TRIM_STALE_FRAMES
                });
            }
            let cap = (self.entries.len().saturating_mul(2)).max(64);
            if self.entries.capacity() > cap {
                self.entries.shrink_to(cap);
            }
            self.sync_gauge();
            return;
        }
        if self.bytes > IDLE_BYTES || self.entries.len() > IDLE_ENTRIES {
            self.evict_lru_to(IDLE_BYTES, IDLE_ENTRIES, |_| true);
        }
        if self.entries.is_empty() {
            self.entries = Default::default();
        } else {
            let cap = self.entries.len().max(16);
            if self.entries.capacity() > cap.saturating_mul(2) {
                self.entries.shrink_to(cap);
            }
        }
        self.sync_gauge();
    }

    fn evict_lru_to(&mut self, max_bytes: usize, max_entries: usize, eligible: impl Fn(&Entry) -> bool) {
        let mut order: Vec<(u64, usize, Key)> = self
            .entries
            .iter()
            .filter(|(_, e)| eligible(e))
            .map(|(&k, e)| (e.used, e.size(), k))
            .collect();
        order.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.layout.cmp(&b.2.layout))
                .then_with(|| a.2.inks.cmp(&b.2.inks))
                .then_with(|| a.2.apple.cmp(&b.2.apple))
        });
        for (_, _, key) in order {
            if self.bytes <= max_bytes && self.entries.len() <= max_entries {
                break;
            }
            if let Some(e) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(e.size());
            }
        }
    }

    /// Drops entries whose layout is gone, then the least recently painted while over budget.
    pub(crate) fn begin_frame(&mut self) {
        self.frame += 1;
        self.spare = None;
        let before = self.entries.len();
        for (_, e) in self.entries.extract_if(|_, e| e.layout.strong_count() == 0) {
            retire(&mut self.spare, e);
        }
        if self.entries.len() != before {
            self.bytes = self.entries.values().map(Entry::size).sum();
        }
        if self.bytes > MAX_BYTES || self.entries.len() > MAX_ENTRIES {
            let mut order: Vec<(u64, Key)> = self.entries.iter().map(|(k, e)| (e.used, *k)).collect();
            order.sort_unstable_by_key(|e| e.0);
            for (_, key) in order {
                if self.bytes <= MAX_BYTES * 3 / 4 && self.entries.len() <= MAX_ENTRIES * 3 / 4 {
                    break;
                }
                if let Some(e) = self.entries.remove(&key) {
                    self.bytes -= e.size();
                }
            }
        }
        self.sync_gauge();
    }

    /// Marks cached entries belonging to any visible `TextLayout` in `layouts` as used on the
    /// current frame so an upcoming `TextSystem::rest()` preserves visible layouts even when the
    /// latest frame served them from `PaintKeep` or `TextQuads` without querying `GlyphCache`.
    /// For multi-paragraph `TextLayout::Paragraphs`, only paragraphs matching that layout's newest
    /// cached frame are touched so scrolled-off paragraphs still evict.
    pub(crate) fn touch_text_layouts<'a>(&mut self, layouts: impl Iterator<Item = &'a TextLayout>) {
        if self.entries.is_empty() {
            return;
        }
        type FxSet = std::collections::HashSet<usize, std::hash::BuildHasherDefault<rune_motion::Fx>>;
        type FxMap = HashMap<usize, u32, std::hash::BuildHasherDefault<rune_motion::Fx>>;
        let mut single = FxSet::default();
        let mut para_groups = FxMap::default();
        let mut group_count = 0u32;
        for tl in layouts {
            match tl {
                TextLayout::Single(l) => {
                    if Rc::weak_count(l) > 0 {
                        single.insert(Rc::as_ptr(l).addr());
                    }
                }
                TextLayout::Columns(c) => {
                    if Rc::weak_count(&c.layout) > 0 {
                        single.insert(Rc::as_ptr(&c.layout).addr());
                    }
                }
                TextLayout::Paragraphs(p) => {
                    let g = group_count;
                    let mut any = false;
                    for q in &p.paragraphs {
                        if Rc::weak_count(&q.layout) > 0 {
                            para_groups.insert(Rc::as_ptr(&q.layout).addr(), g);
                            any = true;
                        }
                    }
                    if any {
                        group_count += 1;
                    }
                }
                TextLayout::Custom(_) => {}
            }
        }
        if single.is_empty() && para_groups.is_empty() {
            return;
        }
        let frame = self.frame;
        if para_groups.is_empty() {
            for (k, e) in &mut self.entries {
                if single.contains(&k.layout) {
                    e.used = frame;
                }
            }
            return;
        }
        let mut newest = vec![0u64; group_count as usize];
        for (k, e) in &self.entries {
            if let Some(&g) = para_groups.get(&k.layout) {
                let slot = &mut newest[g as usize];
                *slot = (*slot).max(e.used);
            }
        }
        for (k, e) in &mut self.entries {
            if single.contains(&k.layout)
                || para_groups.get(&k.layout).is_some_and(|&g| e.used == newest[g as usize])
            {
                e.used = frame;
            }
        }
    }

    #[doc(hidden)]
    pub fn len(&self) -> usize { self.entries.len() }

    #[doc(hidden)]
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    #[doc(hidden)]
    pub fn bytes(&self) -> usize { self.bytes }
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

impl TextSystem {
    /// [`Self::glyphs_in_band`] for a layout a node paints frame after frame: the first frame
    /// flattens the lines it shows, later ones replay them. Same quads, same order.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_band_cached(
        &mut self,
        layout: &Rc<Layout<Ink>>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        band: std::ops::Range<f32>,
        out: &mut Vec<GlyphQuad>,
    ) {
        let lo = first_line_in_band(layout, band.start);
        let mut hi = lo;
        while layout.get(hi).is_some_and(|l| l.metrics().block_min_coord <= band.end) {
            hi += 1;
        }
        self.glyphs_in_lines_cached(layout, lo..hi, origin, k, bytes, out);
    }

    /// Like [`Self::glyphs_in_band_cached`], emitting only the visual lines in `line_range`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn glyphs_in_lines_cached(
        &mut self,
        layout: &Rc<Layout<Ink>>,
        line_range: std::ops::Range<usize>,
        origin: [f32; 2],
        k: f32,
        bytes: bool,
        out: &mut Vec<GlyphQuad>,
    ) {
        let end = line_range.end.min(layout.len());
        let start = line_range.start.min(end);
        if start >= end {
            return;
        }
        let mut cache = std::mem::take(&mut self.glyph_cache);
        let skia = self.direct_write();
        let apple = self.glyph_key_tag(skia);
        let inks = if skia { self.windows.inks() } else { self.apple.inks() };
        let key = Key {
            layout: Rc::as_ptr(layout).addr(),
            inks: inks.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)),
            apple,
        };
        let frame = cache.frame;
        let (entry, before) = match cache.entries.entry(key) {
            std::collections::hash_map::Entry::Occupied(o) => {
                let size = o.get().size();
                (o.into_mut(), size)
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                let mut e = cache.spare.take().unwrap_or_default();
                e.layout = Rc::downgrade(layout);
                e.inks.clear();
                e.inks.extend_from_slice(inks);
                (e.k, e.clock, e.color_epoch, e.used) = (k.to_bits(), self.atlas.clock, self.color_epoch, frame);
                e.clear(layout.len());
                (v.insert(e), 0)
            }
        };
        let fits = entry.k == k.to_bits() && entry.inks == inks;
        // A raster factor in motion changes every frame: draw directly until it rests.
        if !fits && entry.used + 1 >= frame {
            self.glyph_cache = cache;
            return self.glyphs_in_lines(layout, start..end, origin, k, bytes, out);
        }
        if !fits || entry.glyphs.len() * size_of::<Glyph>() > ENTRY_BYTES {
            (entry.k, entry.inks, entry.clock, entry.color_epoch) = (k.to_bits(), inks.to_vec(), self.atlas.clock, self.color_epoch);
            entry.clear(layout.len());
        }
        entry.used = frame;
        let mut table = std::mem::take(&mut self.cluster_scratch);
        let mut coords = std::mem::take(&mut self.coords_scratch);
        let mut cursor = 0usize;
        let mut cleared_faces = false;
        let mut overflow_at = None;
        for i in start..end {
            if entry.lines[i].0 == UNFLAT {
                if !entry.flatten(layout, i, &mut table, &mut coords) {
                    if !cleared_faces && !entry.faces.is_empty() {
                        cleared_faces = true;
                        entry.clear(layout.len());
                        if !entry.flatten(layout, i, &mut table, &mut coords) {
                            overflow_at = Some(i);
                            break;
                        }
                    } else {
                        overflow_at = Some(i);
                        break;
                    }
                }
                cache.flattened += 1;
            }
            self.replay(entry, i, origin, k, bytes, &mut cursor, out);
        }
        self.cluster_scratch = table;
        self.coords_scratch = coords;
        cache.bytes = (cache.bytes + entry.size()).saturating_sub(before);
        cache.sync_gauge();
        self.glyph_cache = cache;
        if let Some(from) = overflow_at {
            self.glyphs_in_lines(layout, from..end, origin, k, bytes, out);
        }
    }

    /// Line `i`'s quads from `entry`, positioned as [`Self::glyphs_in_band`] positions them.
    #[allow(clippy::too_many_arguments)]
    fn replay(&mut self, entry: &mut Entry, i: usize, origin: [f32; 2], k: f32, bytes: bool, cursor: &mut usize, out: &mut Vec<GlyphQuad>) {
        if entry.color_epoch != self.color_epoch {
            // Colour glyphs compacted or cleared: re-resolve only colour glyph indices.
            entry.color_epoch = self.color_epoch;
            for g in &mut entry.glyphs {
                if g.state() == COLOR {
                    g.set_unknown();
                }
            }
        }
        let (start, end) = entry.lines[i];
        let (mut face, mut baseline, mut size) = (None, 0.0, 0.0);
        let quarters = self.quarter_pens();
        for gi in start as usize..end as usize {
            if entry.clock != self.atlas.clock {
                // A page went: every alpha-atlas mask is looked up again; colour glyphs live outside it.
                entry.clock = self.atlas.clock;
                for g in &mut entry.glyphs {
                    if g.state() != COLOR {
                        g.set_unknown();
                    }
                }
            }
            let g = entry.glyphs[gi];
            let g_face = g.face();
            let f = &entry.faces[g_face as usize];
            if face != Some(g_face) {
                (face, baseline, size) = (Some(g_face), (origin[1] + f.0.baseline * k).round(), f.0.size * k);
            }
            let at = if k == 1.0 { [origin[0] + g.rel + g.x, baseline + g.y] }
                else { [origin[0] + (g.rel + g.x) * k, baseline + g.y * k] };
            let ink = if self.ink_spans.is_empty() { 0 } else { self.ink_at(g.byte, cursor) };
            let out_byte = if bytes { g.byte } else { 0 };
            let state = g.state();
            if state == COLOR {
                let c = mask_as_color(g.mask);
                self.touch_color_glyph(c.index);
                #[cfg(test)]
                { self.color_replays += 1; }
                out.push(c.quad(at[0], at[1], self.glide, ink, out_byte));
                continue;
            }
            let ([fx, fy], sub) = place(at, size, self.glide, quarters);
            let bucket = entry.inks.get(ink as usize).or(entry.inks.first()).copied().unwrap_or(0);
            if let Some(sub_p) = pack_sub(sub)
                && bucket <= MAX_BUCKET
                && g.sub_packed() == sub_p
                && g.bucket() == bucket
            {
                if state == PLACED {
                    let mask = g.mask.unpack_atlas();
                    self.atlas.touch(u16::from(mask.page), mask.texels());
                    out.push(atlas_quad(mask, fx, fy, ink, out_byte));
                    continue;
                }
                if state == EMPTY {
                    continue;
                }
            }
            let gid = entry.glyph_id(gi);
            let placed = self.push_glyph(&f.0, &entry.coords[f.1 as usize..f.2 as usize], gid, at, k, ink, out_byte, out);
            let g = &mut entry.glyphs[gi];
            match placed {
                Placed::Atlas(mask, sub) => match PackedMask::pack_atlas(mask, sub, bucket) {
                    Some(packed) => g.set_state(PLACED, packed),
                    None => g.set_unknown(),
                },
                Placed::Empty(sub) => match PackedMask::pack_empty(sub, bucket) {
                    Some(packed) => g.set_state(EMPTY, packed),
                    None => g.set_unknown(),
                },
                Placed::Color(c) => match color_as_mask(c) {
                    Some(packed) => g.set_state(COLOR, packed),
                    None => g.set_unknown(),
                },
                Placed::Other => g.set_unknown(),
            }
        }
    }
}

#[cfg(test)]
#[path = "glyph_cache_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "glyph_cache_trim_tests.rs"]
mod trim_tests;
