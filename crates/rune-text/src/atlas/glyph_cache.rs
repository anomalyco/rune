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
/// A line not flattened yet.
const UNFLAT: u32 = u32::MAX;

const UNKNOWN: u8 = 0;
const PLACED: u8 = 1;
const EMPTY: u8 = 2;
const COLOR: u8 = 3;
const NO_MASK: AtlasGlyph = AtlasGlyph { page: 0, x: 0, y: 0, w: 0, h: 0, left: 0, top: 0, lcd: false };

/// Packs a `ColorGlyph` into `Glyph::mask` without growing `size_of::<Glyph>()`.
/// Returns `None` when dimensions or offsets exceed packed `u16`/`i16` bounds.
#[inline]
fn color_as_mask(c: ColorGlyph) -> Option<AtlasGlyph> {
    let (w, h) = (u16::try_from(c.w).ok()?, u16::try_from(c.h).ok()?);
    let (left, top) = (i16::try_from(c.left).ok()?, i16::try_from(c.top).ok()?);
    Some(AtlasGlyph { x: c.index as u16, y: (c.index >> 16) as u16, w, h, left, top, page: 0, lcd: false })
}

/// Unpacks a `ColorGlyph` stored when `Glyph::state == COLOR`.
#[inline]
fn mask_as_color(m: AtlasGlyph) -> ColorGlyph {
    ColorGlyph {
        index: u32::from(m.x) | (u32::from(m.y) << 16),
        used: true,
        left: i32::from(m.left),
        top: i32::from(m.top),
        w: u32::from(m.w),
        h: u32::from(m.h),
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
}

#[derive(Clone, Copy)]
struct Glyph {
    id: u32,
    /// The run's pen before this glyph and the glyph's own offset (device px, before `k`).
    rel: f32,
    x: f32,
    y: f32,
    /// Start byte of the cluster this glyph belongs to (its first byte for a ligature).
    byte: u32,
    mask: AtlasGlyph,
    face: u16,
    /// The x and y phases, and the ink's raster bucket, its mask was looked up at.
    sub: [u8; 2],
    bucket: u8,
    state: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<Glyph>() <= 40);

impl Entry {
    fn size(&self) -> usize {
        size_of::<Self>() + size_of::<Layout<Ink>>() + self.inks.capacity()
            + self.lines.capacity() * size_of::<(u32, u32)>()
            + self.glyphs.capacity() * size_of::<Glyph>()
            + self.faces.capacity() * size_of::<(Face, u32, u32)>()
            + self.coords.capacity() * size_of::<i16>()
    }

    fn clear(&mut self, lines: usize) {
        self.lines.clear();
        self.lines.resize(lines, (UNFLAT, UNFLAT));
        self.glyphs.clear();
        self.faces.clear();
        self.coords.clear();
    }

    fn shrink_to_fit(&mut self) {
        self.inks.shrink_to_fit();
        self.lines.shrink_to_fit();
        self.glyphs.shrink_to_fit();
        self.faces.shrink_to_fit();
        self.coords.shrink_to_fit();
    }

    /// Records line `i`'s glyphs, as [`TextSystem::glyphs_in_band`] walks them.
    /// Returns `false` if the entry's run table would exceed `u16::MAX` faces (caller falls back
    /// to direct emission for the remaining lines).
    fn flatten(&mut self, layout: &Layout<Ink>, i: usize, table: &mut Vec<u32>, coords: &mut Vec<i16>) -> bool {
        let Some(line) = layout.get(i) else { return true };
        let start = self.glyphs.len() as u32;
        let faces_start = self.faces.len();
        let coords_start = self.coords.len();
        super::glyph_emit::line_glyph_bytes(&line, table);
        let mut gi = 0usize;
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else { continue };
            if crate::is_hidden_size(glyph_run.run().font_size()) {
                gi += glyph_run.glyphs().count();
                continue;
            }
            let Ok(face_idx) = u16::try_from(self.faces.len()) else {
                self.glyphs.truncate(start as usize);
                self.faces.truncate(faces_start);
                self.coords.truncate(coords_start);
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
                self.glyphs.push(Glyph { id: g.id, rel, x: g.x, y: g.y, byte, mask: NO_MASK, face: face_idx, sub: [0; 2], bucket: 0, state: UNKNOWN });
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
        let at = Rc::as_ptr(layout) as usize;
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

    /// Drops orphaned entries and the spare buffer while shrinking per-entry buffers during soft
    /// trims (`idle_rest == false`); at idle rest (`idle_rest == true`) additionally evicts cold
    /// entries not painted on the latest frame and enforces `IDLE_BYTES` / `IDLE_ENTRIES`.
    pub(crate) fn trim(&mut self, idle_rest: bool) {
        self.trim_with(idle_rest, |_| false);
    }

    /// Like [`Self::trim`], additionally evicting during soft trims (`idle_rest == false`) any
    /// entry older than `SOFT_TRIM_STALE_FRAMES` frames whose `Rc<Layout>` is held solely by
    /// `TextSystem`'s layout cache (`strong_count() == 1 && is_cache_only(layout_ptr)`), never
    /// evicting mounted `Keep::Owned` / `ParagraphLayout` / `layout_live` entries.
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
                refs > 1
                    || frame.saturating_sub(e.used) <= SOFT_TRIM_STALE_FRAMES
                    || !is_cache_only(k.layout)
            }
        });
        let mut bytes = 0usize;
        for e in self.entries.values_mut() {
            e.shrink_to_fit();
            bytes += e.size();
        }
        self.bytes = bytes;
        if !idle_rest {
            let cap = (self.entries.len().saturating_mul(2)).max(64);
            if self.entries.capacity() > cap {
                self.entries.shrink_to(cap);
            }
            self.sync_gauge();
            return;
        }
        if self.bytes > IDLE_BYTES || self.entries.len() > IDLE_ENTRIES {
            let mut order: Vec<(u64, usize, Key)> =
                self.entries.iter().map(|(&k, e)| (e.used, e.size(), k)).collect();
            order.sort_unstable_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.layout.cmp(&b.2.layout))
                    .then_with(|| a.2.inks.cmp(&b.2.inks))
                    .then_with(|| a.2.apple.cmp(&b.2.apple))
            });
            for (_, _, key) in order {
                if self.bytes <= IDLE_BYTES && self.entries.len() <= IDLE_ENTRIES {
                    break;
                }
                if let Some(e) = self.entries.remove(&key) {
                    self.bytes = self.bytes.saturating_sub(e.size());
                }
            }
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
                        single.insert(Rc::as_ptr(l) as usize);
                    }
                }
                TextLayout::Columns(c) => {
                    if Rc::weak_count(&c.layout) > 0 {
                        single.insert(Rc::as_ptr(&c.layout) as usize);
                    }
                }
                TextLayout::Paragraphs(p) => {
                    let g = group_count;
                    let mut any = false;
                    for q in &p.paragraphs {
                        if Rc::weak_count(&q.layout) > 0 {
                            para_groups.insert(Rc::as_ptr(&q.layout) as usize, g);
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
            layout: Rc::as_ptr(layout) as usize,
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
        let mut overflow_at = None;
        for i in start..end {
            if entry.lines[i].0 == UNFLAT {
                if !entry.flatten(layout, i, &mut table, &mut coords) {
                    overflow_at = Some(i);
                    break;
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
                if g.state == COLOR {
                    g.state = UNKNOWN;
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
                    if g.state != COLOR {
                        g.state = UNKNOWN;
                    }
                }
            }
            let g = entry.glyphs[gi];
            let f = &entry.faces[g.face as usize];
            if face != Some(g.face) {
                (face, baseline, size) = (Some(g.face), (origin[1] + f.0.baseline * k).round(), f.0.size * k);
            }
            let at = if k == 1.0 { [origin[0] + g.rel + g.x, baseline + g.y] }
                else { [origin[0] + (g.rel + g.x) * k, baseline + g.y * k] };
            let ink = if self.ink_spans.is_empty() { 0 } else { self.ink_at(g.byte, cursor) };
            let out_byte = if bytes { g.byte } else { 0 };
            if g.state == COLOR {
                let c = mask_as_color(g.mask);
                self.touch_color_glyph(c.index);
                #[cfg(test)]
                { self.color_replays += 1; }
                out.push(c.quad(at[0], at[1], self.glide, ink, out_byte));
                continue;
            }
            let ([fx, fy], sub) = place(at, size, self.glide, quarters);
            let bucket = entry.inks.get(ink as usize).or(entry.inks.first()).copied().unwrap_or(0);
            if g.sub == sub && g.bucket == bucket && g.state == PLACED {
                self.atlas.touch(u16::from(g.mask.page), g.mask.texels());
                out.push(atlas_quad(g.mask, fx, fy, ink, out_byte));
                continue;
            }
            if g.sub == sub && g.bucket == bucket && g.state == EMPTY {
                continue;
            }
            let placed = self.push_glyph(&f.0, &entry.coords[f.1 as usize..f.2 as usize], g.id, at, k, ink, out_byte, out);
            let g = &mut entry.glyphs[gi];
            (g.state, g.sub, g.bucket, g.mask) = match placed {
                Placed::Atlas(mask, sub) => (PLACED, sub, bucket, mask),
                Placed::Empty(sub) => (EMPTY, sub, bucket, NO_MASK),
                Placed::Color(c) => match color_as_mask(c) {
                    Some(mask) => (COLOR, [0; 2], 0, mask),
                    None => (UNKNOWN, [0; 2], 0, NO_MASK),
                },
                Placed::Other => (UNKNOWN, [0; 2], 0, NO_MASK),
            };
        }
    }
}

#[cfg(test)]
#[path = "glyph_cache_tests.rs"]
mod tests;
