//! Per-node copied-quads cache for still text (`paint_content`), bounded in entries and bytes.
use super::*;
use crate::text::LayoutId;

/// Entries kept at most across all text nodes and paragraphs.
pub(in crate::runtime) const MAX_TEXT_QUAD_ENTRIES: usize = 4096;
/// Heap bytes all entries may hold before LRU eviction (at 24 B per `GlyphQuad`, 2 MiB holds
/// ~17% more glyphs than the previous 4 MiB cap at 56 B).
pub(in crate::runtime) const MAX_TEXT_QUAD_BYTES: usize = 2 << 20;
/// Active `TrimUnused` soft byte target: unseen offscreen entries LRU-evict down to this cap
/// while currently visible/seen entries stay warm.
pub(in crate::runtime) const ACTIVE_SOFT_TEXT_QUAD_BYTES: usize = 1 << 20;
/// Entries kept at most across `RuntimeCore::rest()` once off-screen entries are evicted.
pub(in crate::runtime) const IDLE_TEXT_QUAD_ENTRIES: usize = 1024;
/// Live entry bytes (`TextQuads::bytes`) kept at most across `RuntimeCore::rest()` once
/// off-screen entries are evicted; `rune.runtime.text_quads` also reflects map table capacity.
pub(in crate::runtime) const IDLE_TEXT_QUAD_BYTES: usize = 512 << 10;
const PRUNE_FRAMES: u64 = 64;
const ACTIVE_STALE_PIECE_FRAMES: u64 = 16;
const MAX_SPARE_BYTES: usize = 32 << 10;

/// Per-glyph `(fill, coverage)` style deduplicated per entry (`base_style` inline on `Entry`,
/// additional styles in `extra_styles`), compared by raw `f32::to_bits` for bit-exact parity.
#[derive(Clone, Copy, Default)]
pub(super) struct QuadStyle {
    fill: [f32; 4],
    coverage: f32,
}

const _: () = assert!(size_of::<QuadStyle>() == 20);

impl QuadStyle {
    #[inline]
    fn of(i: &Instance) -> Self {
        Self {
            fill: i.fill,
            coverage: i.params[3],
        }
    }
    #[inline]
    fn bits(self) -> ([u32; 4], u32) {
        (self.fill.map(f32::to_bits), self.coverage.to_bits())
    }
}

/// Low 14 bits of `GlyphQuad::meta`: `0` = `base_style`, `1..=16383` = `extra_styles[i - 1]`.
const STYLE_IDX_MASK: u16 = 0x3FFF;
const MAX_EXTRA_STYLES: usize = STYLE_IDX_MASK as usize;
const META_LCD_BIT: u16 = 1 << 14;
const META_EXTRA_UV_BIT: u16 = 1 << 15;
const STYLE_MAP_THRESHOLD: usize = 8;

/// Compact cached rasterized glyph quad (24 B vs 128 B `Instance`). Omitted `Instance` fields
/// are constant for atlas glyphs (`radii[1..] == 0`, `border == 0`, `params[0] == 0`,
/// `params[1] == KIND_GLYPH`), hoisted per entry (`base_style`, `extra_styles`, `extra_uvs`),
/// or overwritten on emit (`clip`, `fade`).
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct GlyphQuad {
    rect: [f32; 4],      // 16 B
    uv_or_idx: [u16; 2], // 4 B: integer (u0, v0) OR u32 index into extra_uvs
    page: u16,           // 2 B
    meta: u16,           // 2 B: bits 0..14 = style_idx, bit 14 = lcd, bit 15 = has_extra_uv
}

const _: () = assert!(size_of::<GlyphQuad>() == 24);

/// Returns `Some([u0, v0])` iff `uv` round-trips bit-identically as `[u0 as f32, v0 as f32, 0.0, 0.0]`.
#[inline]
fn pack_inline_uv(uv: [f32; 4]) -> Option<[u16; 2]> {
    let (u, v, lim) = (uv[0], uv[1], u16::MAX as f32);
    if uv[2].to_bits() != 0
        || uv[3].to_bits() != 0
        || !(0.0..=lim).contains(&u)
        || !(0.0..=lim).contains(&v)
    {
        return None;
    }
    let (iu, iv) = (u as u16, v as u16);
    let ok = (iu as f32).to_bits() == u.to_bits() && (iv as f32).to_bits() == v.to_bits();
    ok.then_some([iu, iv])
}

impl GlyphQuad {
    #[inline]
    fn pack(inst: &Instance, style_idx: u16, uv_or_idx: [u16; 2], extra_uv: bool) -> Self {
        let (page, lcd) = (inst.params[2] as u16, inst.radii[0] != 0.0);
        debug_assert!(style_idx <= STYLE_IDX_MASK);
        let want_radii = [lcd as u8 as f32, 0.0, 0.0, 0.0].map(f32::to_bits);
        debug_assert_eq!(inst.radii.map(f32::to_bits), want_radii);
        debug_assert_eq!(inst.border.map(f32::to_bits), [0u32; 4]);
        debug_assert_eq!(inst.params[0].to_bits(), 0);
        debug_assert_eq!(inst.params[1].to_bits(), KIND_GLYPH.to_bits());
        debug_assert_eq!(inst.params[2].to_bits(), (page as f32).to_bits());
        let flags =
            if lcd { META_LCD_BIT } else { 0 } | if extra_uv { META_EXTRA_UV_BIT } else { 0 };
        Self {
            rect: inst.rect,
            uv_or_idx,
            page,
            meta: style_idx | flags,
        }
    }
}

type Slot = (NodeId, usize);
type SpareBufs = (Vec<GlyphQuad>, Vec<(u16, u32)>);

/// Geometry and draw-state fingerprint at the origin where a text piece's quads were recorded.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct QuadMeta {
    pub(in crate::runtime) key: u64,
    pub(in crate::runtime) origin: [f32; 2],
    /// `[min_x1, min_y1, max_x0, max_y0]` across `instances`, for exact `O(1)` unclipped checks.
    pub(in crate::runtime) cull: [f32; 4],
    /// `[min_x0, min_y0, max_x1, max_y1]` across `instances`, for zero-crossing checks.
    pub(in crate::runtime) bounds: [f32; 4],
    /// Conservative glyph-bearing window `(2.0 * em * s + 4.0).max(16.0)` around `0.0`.
    pub(in crate::runtime) margin: f32,
    /// Minimum `[x, y]` origin needed to keep every glyph pen in `band` non-negative.
    pub(in crate::runtime) lead: [f32; 2],
    pub(in crate::runtime) ltr_unindented: bool,
}

pub(in crate::runtime) struct CachedQuads<'a> {
    pub(super) instances: &'a [GlyphQuad],
    pub(super) base_style: QuadStyle,
    pub(super) extra_styles: &'a [QuadStyle],
    pub(super) extra_uvs: &'a [[f32; 4]],
    pub(in crate::runtime) pages: &'a [(u16, u32)],
    pub(in crate::runtime) delta: [f32; 2],
    pub(in crate::runtime) cull: [f32; 4],
}

impl CachedQuads<'_> {
    #[inline]
    fn to_inst(&self, q: GlyphQuad, dx: f32, dy: f32, clip: [f32; 4], fade: [u32; 4]) -> Instance {
        let mut rect = q.rect;
        if dx != 0.0 {
            rect[0] += dx;
        }
        if dy != 0.0 {
            rect[1] += dy;
        }
        let sidx = (q.meta & STYLE_IDX_MASK) as usize;
        let style = if sidx == 0 {
            self.base_style
        } else {
            self.extra_styles[sidx - 1]
        };
        let lcd = (q.meta & META_LCD_BIT) != 0;
        let [u, v] = q.uv_or_idx;
        let uv = if (q.meta & META_EXTRA_UV_BIT) == 0 {
            [u as f32, v as f32, 0.0, 0.0]
        } else {
            self.extra_uvs[(u32::from(u) | (u32::from(v) << 16)) as usize]
        };
        Instance {
            rect,
            radii: [lcd as u8 as f32, 0.0, 0.0, 0.0],
            fill: style.fill,
            border: [0.0; 4],
            params: [0.0, KIND_GLYPH, q.page as f32, style.coverage],
            uv,
            clip,
            fade,
        }
    }

    /// Appends the cached piece's visible instances translated by `self.delta` under `clip` and
    /// `packed_fade`, returning the number of emitted glyphs.
    pub(in crate::runtime) fn emit_into(
        &self,
        out: &mut Vec<Instance>,
        cycles: &mut super::keep::cycle::CyclePaint,
        clip: [f32; 4],
        packed_fade: [u32; 4],
    ) -> usize {
        let [dx, dy] = self.delta;
        let all_in = self.cull[2] + dx <= clip[2]
            && self.cull[0] + dx >= clip[0]
            && self.cull[3] + dy <= clip[3]
            && self.cull[1] + dy >= clip[1];
        if all_in {
            out.reserve(self.instances.len());
            for &q in self.instances {
                let inst = self.to_inst(q, dx, dy, clip, packed_fade);
                let [x0, y0, w, h] = inst.rect;
                cycles.glyph([x0, y0, x0 + w, y0 + h], true);
                out.push(inst);
            }
            return self.instances.len();
        }
        let before = out.len();
        for &q in self.instances {
            let (x0, y0) = (q.rect[0] + dx, q.rect[1] + dy);
            let (x1, y1) = (x0 + q.rect[2], y0 + q.rect[3]);
            let clipped = y0 > clip[3] || y1 < clip[1] || x0 > clip[2] || x1 < clip[0];
            cycles.glyph([x0, y0, x1, y1], !clipped);
            if !clipped {
                out.push(self.to_inst(q, dx, dy, clip, packed_fade));
            }
        }
        out.len() - before
    }
}

struct Entry {
    layout: LayoutId,
    meta: QuadMeta,
    base_style: QuadStyle,
    complete: bool,
    instances: Vec<GlyphQuad>,
    pages: Vec<(u16, u32)>,
    extra_styles: Box<[QuadStyle]>,
    extra_uvs: Box<[[f32; 4]]>,
    used: u64,
    stamp: u64,
}

fn entry_bytes(inst_cap: usize, page_cap: usize, styles: usize, uvs: usize) -> usize {
    size_of::<(Slot, Entry)>()
        + inst_cap * size_of::<GlyphQuad>()
        + page_cap * size_of::<(u16, u32)>()
        + styles * size_of::<QuadStyle>()
        + uvs * size_of::<[f32; 4]>()
}

impl Entry {
    #[inline]
    fn heap_bytes(&self) -> usize {
        let (ic, pc) = (self.instances.capacity(), self.pages.capacity());
        entry_bytes(ic, pc, self.extra_styles.len(), self.extra_uvs.len())
    }
}

type StyleMap = HashMap<([u32; 4], u32), u16>;
type PackedSides = (QuadStyle, Box<[QuadStyle]>, Box<[[f32; 4]]>);

fn intern_style(
    style: QuadStyle,
    bits: ([u32; 4], u32),
    extra: &mut Vec<QuadStyle>,
    map: &mut Option<StyleMap>,
) -> Option<u16> {
    if let Some(idx) = match map.as_ref() {
        Some(m) => m.get(&bits).copied(),
        None => extra
            .iter()
            .position(|s| s.bits() == bits)
            .map(|p| (p + 1) as u16),
    } {
        return Some(idx);
    }
    if extra.len() >= MAX_EXTRA_STYLES {
        return None;
    }
    extra.push(style);
    let idx = extra.len() as u16;
    if let Some(m) = map.as_mut() {
        m.insert(bits, idx);
    } else if extra.len() >= STYLE_MAP_THRESHOLD {
        *map = Some(
            extra
                .iter()
                .enumerate()
                .map(|(i, s)| (s.bits(), (i + 1) as u16))
                .collect(),
        );
    }
    Some(idx)
}

/// Packs `src` into 24 B `GlyphQuad`s and copies `src_pages`, returning inline `base_style` plus
/// exact-sized side slices. Returns `None` if `src` exceeds 16,383 extra styles or `u32::MAX` UVs.
fn fill_bufs(
    insts: &mut Vec<GlyphQuad>,
    pages: &mut Vec<(u16, u32)>,
    src: &[Instance],
    src_pages: &[(u16, u32)],
) -> Option<PackedSides> {
    insts.clear();
    pages.clear();
    if insts.capacity() > src.len().saturating_mul(2).max(16) {
        insts.shrink_to(src.len().max(8));
    }
    if pages.capacity() > src_pages.len().saturating_mul(2).max(8) {
        pages.shrink_to(src_pages.len().max(4));
    }
    let Some(first) = src.first() else {
        pages.extend_from_slice(src_pages);
        return Some((QuadStyle::default(), Box::default(), Box::default()));
    };

    let base_style = QuadStyle::of(first);
    let base_bits = base_style.bits();
    let (mut last_bits, mut last_idx) = (base_bits, 0u16);
    let (mut styles, mut map, mut uvs) = (Vec::new(), None, Vec::new());

    insts.reserve(src.len());
    for inst in src {
        let style = QuadStyle::of(inst);
        let bits = style.bits();
        let style_idx = if bits == last_bits {
            last_idx
        } else if bits == base_bits {
            (last_bits, last_idx) = (base_bits, 0);
            0
        } else {
            let Some(idx) = intern_style(style, bits, &mut styles, &mut map) else {
                insts.clear();
                return None;
            };
            (last_bits, last_idx) = (bits, idx);
            idx
        };
        let (uv_or_idx, extra_uv) = match pack_inline_uv(inst.uv) {
            Some(uv) => (uv, false),
            None => {
                let Ok(idx) = u32::try_from(uvs.len()) else {
                    insts.clear();
                    return None;
                };
                uvs.push(inst.uv);
                ([idx as u16, (idx >> 16) as u16], true)
            }
        };
        insts.push(GlyphQuad::pack(inst, style_idx, uv_or_idx, extra_uv));
    }
    pages.extend_from_slice(src_pages);
    Some((
        base_style,
        styles.into_boxed_slice(),
        uvs.into_boxed_slice(),
    ))
}

#[inline]
fn valid_axis_delta(old: f32, new: f32) -> Option<f32> {
    const MAX_COORD: f32 = 16_384.0;
    let d = new - old;
    let ok = d.is_finite()
        && d != 0.0
        && d == d.trunc()
        && old + d == new
        && (new * 256.0).fract() == 0.0
        && new.abs() < MAX_COORD
        && old.abs() < MAX_COORD;
    ok.then_some(d)
}

fn translation_delta(
    meta: &QuadMeta,
    instances: &[GlyphQuad],
    origin: [f32; 2],
    clip: [f32; 4],
    tk: f32,
    raster: f32,
) -> Option<[f32; 2]> {
    let same_x = origin[0].to_bits() == meta.origin[0].to_bits();
    let same_y = origin[1].to_bits() == meta.origin[1].to_bits();
    if same_x && same_y {
        return Some([0.0, 0.0]);
    }
    if instances.is_empty() || tk != 1.0 || raster != 1.0 {
        return None;
    }
    let m = meta.margin;
    let dx = if same_x {
        0.0
    } else {
        let d = valid_axis_delta(meta.origin[0], origin[0])?;
        let ltr =
            meta.ltr_unindented && meta.origin[0] >= meta.lead[0] && origin[0] >= meta.lead[0];
        let safe = ltr
            || (meta.bounds[0] > m && meta.bounds[0] + d > m)
            || (meta.bounds[2] < -m && meta.bounds[2] + d < -m);
        safe.then_some(d)?
    };
    let dy = if same_y {
        0.0
    } else {
        let d = valid_axis_delta(meta.origin[1], origin[1])?;
        let lead = meta.origin[1] >= meta.lead[1] && origin[1] >= meta.lead[1];
        let safe_fast = lead
            || (meta.bounds[1] > m && meta.bounds[1] + d > m)
            || (meta.bounds[3] < -m && meta.bounds[3] + d < -m);
        if !safe_fast
            && instances.iter().any(|q| {
                let (y0, y1) = (q.rect[1], q.rect[1] + q.rect[3]);
                y0.min(y0 + d) <= m
                    && y1.max(y1 + d) >= -m
                    && y1 + d + 1.0 >= clip[1]
                    && y0 + d - 1.0 <= clip[3]
            })
        {
            return None;
        }
        d
    };
    Some([dx, dy])
}

static TEXT_QUADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.text_quads");

#[inline]
fn spare_bytes(spare: &Option<SpareBufs>) -> usize {
    spare.as_ref().map_or(0, |(si, sp)| {
        si.capacity() * size_of::<GlyphQuad>() + sp.capacity() * size_of::<(u16, u32)>()
    })
}

/// Each still text piece's quads as it last drew them, keyed by `(NodeId, piece_index)` so a
/// changing text drops its superseded quads immediately instead of holding every recent value
/// until the 64-frame sweep. Bounded in entries and heap bytes with least-recently-used eviction.
pub(in crate::runtime) struct TextQuads {
    entries: HashMap<Slot, Entry>,
    spare: Option<SpareBufs>,
    bytes: usize,
    frame: u64,
    stamp: u64,
    max_entries: usize,
    max_bytes: usize,
    gauge: procwatch::Lease,
}

impl TextQuads {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            entries: HashMap::default(),
            spare: None,
            bytes: 0,
            frame: 0,
            stamp: 0,
            max_entries: MAX_TEXT_QUAD_ENTRIES,
            max_bytes: MAX_TEXT_QUAD_BYTES,
            gauge: procwatch::Lease::empty(&TEXT_QUADS_GAUGE),
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        let cap_slack = self.entries.capacity().saturating_sub(self.entries.len());
        self.bytes + cap_slack * size_of::<(Slot, Entry)>() + spare_bytes(&self.spare)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.retained_bytes());
        }
    }

    fn stash_spare(
        spare: &mut Option<SpareBufs>,
        max_bytes: usize,
        mut insts: Vec<GlyphQuad>,
        mut pages: Vec<(u16, u32)>,
    ) {
        insts.clear();
        pages.clear();
        let cap =
            insts.capacity() * size_of::<GlyphQuad>() + pages.capacity() * size_of::<(u16, u32)>();
        if cap > 0 && cap <= MAX_SPARE_BYTES && cap <= max_bytes && spare_bytes(spare) < cap {
            *spare = Some((insts, pages));
        }
    }

    fn retain_entries(&mut self, mut keep: impl FnMut(Slot, &Entry) -> bool) {
        let bytes = &mut self.bytes;
        self.entries.retain(|&slot, e| {
            let k = keep(slot, e);
            if !k {
                *bytes -= e.heap_bytes();
            }
            k
        });
    }

    fn evict_lru_to(
        &mut self,
        max_entries: usize,
        max_bytes: usize,
        keep_stamp: u64,
        stash: bool,
        eligible: impl Fn(Slot, &Entry) -> bool,
    ) {
        if self.entries.len() <= max_entries && self.bytes <= max_bytes {
            return;
        }
        let mut order: Vec<(u64, Slot)> = self
            .entries
            .iter()
            .filter(|&(&slot, e)| eligible(slot, e))
            .map(|(&slot, e)| (e.stamp, slot))
            .collect();
        order.sort_unstable_by_key(|&(stamp, _)| stamp);
        for (stamp, slot) in order {
            if self.entries.len() <= max_entries && self.bytes <= max_bytes {
                break;
            }
            if stamp != keep_stamp
                && let Some(old) = self.entries.remove(&slot)
            {
                self.bytes -= old.heap_bytes();
                if stash {
                    Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
                }
            }
        }
    }

    #[inline]
    pub(super) fn begin_frame(&mut self) {
        self.frame += 1;
        if !self.frame.is_multiple_of(PRUNE_FRAMES) || self.entries.is_empty() {
            return;
        }
        let before = self.entries.len();
        let (frame, bytes) = (self.frame, &mut self.bytes);
        let (spare, max_b) = (&mut self.spare, self.max_bytes);
        self.entries.retain(|_, e| {
            let keep = frame - e.used < PRUNE_FRAMES;
            if !keep {
                *bytes -= e.heap_bytes();
                let i = std::mem::take(&mut e.instances);
                let p = std::mem::take(&mut e.pages);
                Self::stash_spare(spare, max_b, i, p);
            }
            keep
        });
        if self.entries.len() != before {
            self.sync_gauge();
        }
    }

    /// Returns cached quads when `(node, piece)` still holds `layout` under `key` and can
    /// translate bit-identically to `origin`. Leaves superseded entries in place on a miss so
    /// `insert` overwrites their buffers without bucket churn.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn get(
        &mut self,
        node: NodeId,
        piece: usize,
        layout: LayoutId,
        key: u64,
        origin: [f32; 2],
        clip: [f32; 4],
        tk: f32,
        raster: f32,
    ) -> Option<CachedQuads<'_>> {
        if self.entries.is_empty() {
            return None;
        }
        let e = self.entries.get_mut(&(node, piece))?;
        if !e.complete || e.layout != layout || e.meta.key != key {
            return None;
        }
        let delta = translation_delta(&e.meta, &e.instances, origin, clip, tk, raster)?;
        self.stamp += 1;
        (e.used, e.stamp) = (self.frame, self.stamp);
        Some(CachedQuads {
            instances: &e.instances,
            base_style: e.base_style,
            extra_styles: &e.extra_styles,
            extra_uvs: &e.extra_uvs,
            pages: &e.pages,
            delta,
            cull: e.meta.cull,
        })
    }

    #[inline]
    pub(super) fn remove(&mut self, node: NodeId, piece: usize) {
        if !self.entries.is_empty()
            && let Some(old) = self.entries.remove(&(node, piece))
        {
            self.bytes -= old.heap_bytes();
            Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
            self.sync_gauge();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert(
        &mut self,
        node: NodeId,
        piece: usize,
        layout: LayoutId,
        meta: QuadMeta,
        complete: bool,
        src: &[Instance],
        src_pages: &[(u16, u32)],
    ) {
        let slot = (node, piece);
        if self.max_entries == 0 || entry_bytes(src.len(), src_pages.len(), 0, 0) > self.max_bytes {
            self.remove(node, piece);
            return;
        }
        let newest = if let Some(e) = self.entries.get_mut(&slot) {
            self.bytes -= e.heap_bytes();
            let filled = fill_bufs(&mut e.instances, &mut e.pages, src, src_pages);
            let cost = filled.as_ref().map_or(usize::MAX, |(_, s, u)| {
                entry_bytes(e.instances.capacity(), e.pages.capacity(), s.len(), u.len())
            });
            let Some((base, styles, uvs)) = filled.filter(|_| cost <= self.max_bytes) else {
                if let Some(old) = self.entries.remove(&slot) {
                    Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
                }
                self.sync_gauge();
                return;
            };
            self.stamp += 1;
            let s = self.stamp;
            (e.layout, e.meta, e.complete, e.used, e.stamp) =
                (layout, meta, complete, self.frame, s);
            (e.base_style, e.extra_styles, e.extra_uvs) = (base, styles, uvs);
            self.bytes += cost;
            s
        } else {
            let (mut insts, mut pages) = self.spare.take().unwrap_or_default();
            let Some((base, styles, uvs)) = fill_bufs(&mut insts, &mut pages, src, src_pages)
            else {
                Self::stash_spare(&mut self.spare, self.max_bytes, insts, pages);
                self.sync_gauge();
                return;
            };
            let cost = entry_bytes(insts.capacity(), pages.capacity(), styles.len(), uvs.len());
            if cost > self.max_bytes {
                self.sync_gauge();
                return;
            }
            self.stamp += 1;
            self.bytes += cost;
            self.entries.insert(
                slot,
                Entry {
                    layout,
                    meta,
                    base_style: base,
                    complete,
                    instances: insts,
                    pages,
                    extra_styles: styles,
                    extra_uvs: uvs,
                    used: self.frame,
                    stamp: self.stamp,
                },
            );
            self.stamp
        };
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(newest);
        }
        self.sync_gauge();
    }

    /// Drops every cached quad entry and spare buffer, freeing their heap storage.
    pub(in crate::runtime) fn clear(&mut self) {
        (self.entries, self.spare, self.bytes) = (HashMap::default(), None, 0);
        self.sync_gauge();
    }

    /// Active soft trim (`TrimUnused`): drops unmounted nodes and spare buffers, drops stale
    /// secondary/superseded multi-piece entries not used recently, shrinks per-entry `Vec` slack
    /// over 25%, and LRU-evicts unseen offscreen entries (`!is_seen(id)`) down to
    /// `ACTIVE_SOFT_TEXT_QUAD_BYTES` while keeping currently visible/seen entries warm.
    pub(in crate::runtime) fn trim_unused(
        &mut self,
        is_mounted: impl Fn(NodeId) -> bool,
        is_seen: impl Fn(NodeId) -> bool,
    ) {
        self.trim_pass(false, is_mounted, is_seen);
    }

    /// Drops cached quads for unkept nodes and shrinks the bucket table. When `idle_rest == false`,
    /// runs an active soft trim treating every `keep_node` match as mounted and seen.
    pub(in crate::runtime) fn rest(&mut self, idle_rest: bool, keep_node: impl Fn(NodeId) -> bool) {
        self.trim_pass(idle_rest, &keep_node, &keep_node);
    }

    fn trim_pass(
        &mut self,
        idle: bool,
        keep_node: impl Fn(NodeId) -> bool,
        is_seen: impl Fn(NodeId) -> bool,
    ) {
        self.spare = None;
        self.retain_entries(|(id, _), _| keep_node(id));
        if self.entries.keys().any(|&(_, piece)| piece > 0) {
            let mut newest: HashMap<NodeId, u64> = HashMap::default();
            for (&(id, _), e) in &self.entries {
                let u = newest.entry(id).or_insert(e.used);
                *u = (*u).max(e.used);
            }
            let frame = self.frame;
            self.retain_entries(|(id, piece), e| {
                let superseded = newest.get(&id).is_some_and(|&u| e.used < u);
                if idle {
                    !superseded
                } else {
                    let stale = frame.saturating_sub(e.used) >= ACTIVE_STALE_PIECE_FRAMES;
                    !(stale && (superseded || (piece > 0 && !is_seen(id))))
                }
            });
        }
        let shrink =
            |len: usize, cap: usize| cap > len && (idle || (cap - len).saturating_mul(4) > cap);
        for e in self.entries.values_mut() {
            let before = e.heap_bytes();
            if shrink(e.instances.len(), e.instances.capacity()) {
                e.instances.shrink_to_fit();
            }
            if shrink(e.pages.len(), e.pages.capacity()) {
                e.pages.shrink_to_fit();
            }
            self.bytes = self.bytes - before + e.heap_bytes();
        }
        let max_e = if idle {
            self.max_entries.min(IDLE_TEXT_QUAD_ENTRIES)
        } else {
            usize::MAX
        };
        let cap_b = self.max_bytes.min(if idle {
            IDLE_TEXT_QUAD_BYTES
        } else {
            ACTIVE_SOFT_TEXT_QUAD_BYTES
        });
        self.evict_lru_to(max_e, cap_b, u64::MAX, false, |(id, _), _| {
            idle || !is_seen(id)
        });
        let len = self.entries.len();
        if len == 0 {
            self.entries = HashMap::default();
        } else {
            let cap = if idle {
                len.max(16)
            } else {
                len.saturating_mul(2).max(64)
            };
            let lim = if idle { cap.saturating_mul(2) } else { cap };
            if self.entries.capacity() > lim {
                self.entries.shrink_to(cap);
            }
        }
        self.sync_gauge();
    }

    fn evict(&mut self, keep_stamp: u64) {
        if self.max_entries == 0 || self.max_bytes == 0 {
            self.entries.clear();
            (self.spare, self.bytes) = (None, 0);
            return;
        }
        let max_e = (self.max_entries - self.max_entries / 4).max(1);
        let max_b = self.max_bytes - self.max_bytes / 4;
        self.evict_lru_to(max_e, max_b, keep_stamp, true, |_, _| true);
    }
}

#[cfg(test)]
impl TextQuads {
    pub(in crate::runtime) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(in crate::runtime) fn bytes(&self) -> usize {
        self.bytes
    }
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }
    pub(in crate::runtime) fn set_limits(&mut self, max_entries: usize, max_bytes: usize) {
        (self.max_entries, self.max_bytes, self.spare) = (max_entries, max_bytes, None);
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(u64::MAX);
        }
        self.sync_gauge();
    }
    pub(super) fn instance_ptr_and_cap(
        &self,
        n: NodeId,
        p: usize,
    ) -> Option<(*const GlyphQuad, usize)> {
        let e = self.entries.get(&(n, p))?;
        Some((e.instances.as_ptr(), e.instances.capacity()))
    }
    pub(super) fn cached_pages(&self, n: NodeId, p: usize) -> Option<&[(u16, u32)]> {
        self.entries.get(&(n, p)).map(|e| e.pages.as_slice())
    }
}

#[cfg(test)]
#[path = "quads_tests.rs"]
mod tests;
