//! Damage by tile hash: a tile whose painting inputs hash the same as last frame's holds the
//! same pixels, since the window's buffer keeps them between frames. A tile's inputs are what
//! it draws (`Bins::tile`, culled to what can show): each instance's 128 bytes in order, the
//! layer plans its scope records stand for, whether it starts cleared or covered and the clear
//! colour, the atlas generation for glyphs and the image texels images sample.

use std::sync::Mutex;

use rune_core::fx::FxHashMap;

use super::Scene;
use super::bin::{Bins, Show, Solid, TILE_H, TILE_W, covers, interior};
use super::image_stamps::{CropKey, ImageStamps};
use super::raster::Exec;
use super::shade::{Clip, is_slanted};
use rune_paint::{INSTANCE_WORDS, Instance, Kind, SpatialNode, shader_consts};

/// Minimum instance count before per-instance damage hashing splits across pool workers.
const PARALLEL_HASH_MIN: usize = 2048;
/// Instances per parallel damage-hash chunk.
const HASH_CHUNK: usize = 512;
/// Minimum binned entries before per-tile hash reduction splits across pool workers.
const PARALLEL_TILE_HASH_MIN: usize = 4096;
/// Tiles per parallel tile-hash chunk.
const TILE_HASH_CHUNK: usize = 16;

/// FxHash's step, word by word.
#[inline]
fn mix(h: u64, w: u64) -> u64 { (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95) }

/// Mixes a layer's [`Show`] discriminant and inline cutout hole payload into `h`.
#[inline]
fn mix_show(mut h: u64, bins: &Bins, show: Show) -> u64 {
    match show {
        Show::Hidden => mix(h, 0),
        Show::Flat => mix(h, 1),
        Show::InlineCutout(slot) => {
            h = mix(h, 2);
            if let Some(spec) = bins.inline_cutouts.get(slot as usize) {
                let count = usize::from(spec.hole_count).min(spec.holes.len());
                h = mix(h, u64::from(spec.hole_count));
                for &hole in &spec.holes[..count] {
                    let b = hole.map(f32::to_bits);
                    h = mix(
                        mix(h, u64::from(b[0]) | (u64::from(b[1]) << 32)),
                        u64::from(b[2]) | (u64::from(b[3]) << 32),
                    );
                }
            } else {
                h = mix(h, u64::from(slot));
            }
            h
        }
        Show::Render => mix(h, 3),
    }
}

#[inline]
fn base_hash(scene: &Scene<'_>) -> u64 {
    let clear = scene.clear.map(f32::to_bits);
    let stops = scene.fade_stops.map(f32::to_bits);
    let h = mix(mix(0, u64::from(clear[0]) | u64::from(clear[1]) << 32), u64::from(clear[2]) | u64::from(clear[3]) << 32);
    let h = mix(h, u64::from(stops[0]) | u64::from(stops[1]) << 32);
    mix(h, u64::from(scene.lcd) | (u64::from(scene.srgb_blend) << 1))
}

const _: () = assert!(std::mem::size_of::<SpatialNode>() % 8 == 0);

/// Mixes the effective spatial node chain for `sid` (including all fields of every node the
/// renderer reads up to the 4-level parent limit) into `h`, so a tile's hash changes whenever
/// a spatial instance binned into it renders differently.
#[inline]
fn mix_spatial(nodes: &[SpatialNode], sid: u16, mut h: u64) -> u64 {
    if sid == 0 {
        return h;
    }
    let mut cur = sid;
    for _ in 0..4 {
        let node = crate::spatial_node_at(nodes, cur);
        for w in bytemuck::bytes_of(&node).as_chunks::<8>().0 {
            h = mix(h, u64::from_ne_bytes(*w));
        }
        let parent = ((node.meta >> 8) & 0xFF) as u16;
        if parent == 0 || parent == cur {
            break;
        }
        cur = parent;
    }
    h
}

/// Each tile's hash into `out`, from each instance's hash, made once into `each`.
pub(super) fn hashes(
    scene: &Scene<'_>,
    bins: &Bins,
    each: &mut Vec<u64>,
    out: &mut Vec<u64>,
    flats: &mut Vec<(u32, Flat)>,
    stamps: &mut ImageStamps,
    exec: &dyn Exec,
) {
    each.clear();
    each.resize(scene.instances.len(), 0);
    if exec.threads() > 1 && scene.instances.len() >= PARALLEL_HASH_MIN {
        let work = Mutex::new((0usize, each.chunks_mut(HASH_CHUNK)));
        let misses: Mutex<FxHashMap<CropKey, u64>> = Mutex::new(FxHashMap::default());
        let stamps_ref: &ImageStamps = stamps;
        exec.run(&|| loop {
            let next = {
                let mut guard = work.lock().unwrap_or_else(|e| e.into_inner());
                guard.1.next().map(|chunk| {
                    let start = guard.0;
                    guard.0 += chunk.len();
                    (start, chunk)
                })
            };
            let Some((start, chunk)) = next else { break };
            for (off, slot) in chunk.iter_mut().enumerate() {
                let n = start + off;
                let b = bins.bounds[n];
                if b[2] > b[0] && b[3] > b[1] {
                    *slot = instance_shared(scene, bins, n, stamps_ref, &misses);
                }
            }
        });
        let collected = misses.into_inner().unwrap_or_else(|e| e.into_inner());
        if !collected.is_empty() {
            stamps.absorb_misses(collected);
        }
    } else {
        for (n, b) in bins.bounds.iter().enumerate() {
            if b[2] > b[0] && b[3] > b[1] {
                each[n] = instance(scene, bins, n, stamps);
            }
        }
    }
    // Turned layers (`raster::turn`), CPU-effect layers, and inline leaf cutouts (`raster::cutout`)
    // draw only through their end: their end stands for their whole scope. `bins.layers` is sorted
    // by ascending `begin` with properly nested spans, so any matching inner scope inside an outer
    // matching scope is skipped here (its `bounds[end]` is already empty), avoiding O(depth * N)
    // re-hashing while computing each `k` at most once.
    let mut covered_end = 0usize;
    for l in bins.layers.iter().filter(|l| ((l.turn.is_some() || l.cpu_effect) && l.show == Show::Render) || matches!(l.show, Show::InlineCutout(_))) {
        let end = l.end as usize;
        if end <= covered_end {
            continue;
        }
        covered_end = end;
        let mut h = each[end];
        for k in l.begin as usize..end {
            h = mix(h, instance(scene, bins, k, stamps));
        }
        each[end] = h;
    }
    // A cached layer composites its retained bitmap through its end in O(1) without hashing inner
    // instances: mix the opening marker (rect, clip, fade, opacity, key) and bitmap generation.
    for l in bins.layers.iter().filter(|l| l.cache_ref.is_some() && l.show == Show::Render) {
        let Some(cr) = l.cache_ref else { continue };
        let end = l.end as usize;
        let mut h = mix(each[end], instance(scene, bins, l.begin as usize, stamps));
        h = mix(mix(h, cr.key.0), cr.key.1);
        h = mix(h, cr.generation);
        h = mix(h, u64::from(cr.width) | (u64::from(cr.height) << 32));
        each[end] = h;
    }
    // Skip touching `scene.instances[n]` unless `bins.bounds[n]` is wide and tall enough to cover
    // at least one tile (including partial viewport-edge tiles).
    let (w, h) = scene.size;
    let last_w = if w.is_multiple_of(TILE_W) { TILE_W } else { w % TILE_W };
    let last_h = if h.is_multiple_of(TILE_H) { TILE_H } else { h % TILE_H };
    flats.clear();
    for (n, b) in bins.bounds.iter().enumerate() {
        if b[2] <= b[0] || b[3] <= b[1] { continue; }
        let min_w = if b[2] as u32 == w { last_w } else { TILE_W };
        let min_h = if b[3] as u32 == h { last_h } else { TILE_H };
        if (b[2] - b[0]) as u32 >= min_w && (b[3] - b[1]) as u32 >= min_h
            && let Some(f) = flat(&scene.instances[n])
        {
            flats.push((n as u32, f));
        }
    }
    let flat_slice: &[(u32, Flat)] = flats;
    let base = base_hash(scene);
    let tile_count = bins.tile_count();
    out.clear();
    out.resize(tile_count, 0);
    let each_slice: &[u64] = each;
    if exec.threads() > 1 && bins.len() >= PARALLEL_TILE_HASH_MIN {
        let work = Mutex::new((0usize, out.chunks_mut(TILE_HASH_CHUNK)));
        exec.run(&|| loop {
            let next = {
                let mut guard = work.lock().unwrap_or_else(|e| e.into_inner());
                guard.1.next().map(|chunk| {
                    let start = guard.0;
                    guard.0 += chunk.len();
                    (start, chunk)
                })
            };
            let Some((start, chunk)) = next else { break };
            for (off, slot) in chunk.iter_mut().enumerate() {
                *slot = tile(scene, bins, each_slice, start + off, base, flat_slice);
            }
        });
    } else {
        for (t, slot) in out.iter_mut().enumerate() {
            *slot = tile(scene, bins, each_slice, t, base, flat_slice);
        }
    }
}

/// Tile `t`'s hash again, after instances in it changed (`each` already holds theirs), reusing
/// `flats` as scratch across dirty tiles.
pub(super) fn rehash(
    scene: &Scene<'_>,
    bins: &Bins,
    each: &[u64],
    flats: &mut Vec<(u32, Flat)>,
    t: usize,
) -> u64 {
    flats.clear();
    for &n in bins.tile(t) {
        if let Some(f) = flat(&scene.instances[n as usize]) {
            flats.push((n, f));
        }
    }
    tile(scene, bins, each, t, base_hash(scene), flats)
}

/// Common non-image instance inputs: its 128 bytes, clipped bounds, layer plan, or glyph resets.
#[inline]
fn instance_base(scene: &Scene<'_>, bins: &Bins, n: usize) -> u64 {
    let i = &scene.instances[n];
    let words: &[u32; INSTANCE_WORDS] = bytemuck::cast_ref(i);
    let mut h = 0;
    for w in words.as_chunks::<2>().0 { h = mix(h, u64::from(w[0]) | u64::from(w[1]) << 32); }
    let sid = i.spatial_id();
    if sid != 0 {
        h = mix_spatial(scene.spatial_nodes, sid, h);
    }
    let b = bins.bounds[n];
    h = mix(mix(h, (b[0] as u32 as u64) | (b[1] as u32 as u64) << 32), (b[2] as u32 as u64) | (b[3] as u32 as u64) << 32);
    match i.kind() {
        Some(Kind::Layer | Kind::LayerEnd) => {
            if let Some(&p) = bins.scope.get(&(n as u32)) {
                let l = &bins.layers[p as usize];
                let b = l.bounds;
                h = mix(mix(h, (b[0] as u32 as u64) | (b[1] as u32 as u64) << 32), (b[2] as u32 as u64) | (b[3] as u32 as u64) << 32);
                h = mix_show(h, bins, l.show);
            }
        }
        Some(Kind::Glyph) => { h = mix(h, scene.atlas_resets); }
        Some(Kind::Effect) if scene.cpu_effects => {
            if let Some(d) = scene.effect_backdrop_at(n as u32) {
                h = mix(h, u64::from(d.coalesce) | 2);
                if let Some(r) = d.rect_px {
                    let b = r.map(f32::to_bits);
                    h = mix(mix(h, u64::from(b[0]) | (u64::from(b[1]) << 32)), u64::from(b[2]) | (u64::from(b[3]) << 32));
                }
            }
        }
        Some(Kind::BackdropBlur) if i.params[2] == rune_paint::BACKDROP_FILTER_PARAM => {
            if let Some(m) = scene.backdrop_filter_at(n as u32) {
                h = mix(h, 1);
                for pair in m.as_slice().chunks_exact(2) {
                    h = mix(h, u64::from(pair[0].to_bits()) | (u64::from(pair[1].to_bits()) << 32));
                }
            } else {
                h = mix(h, 0);
            }
        }
        Some(
            Kind::Image | Kind::Rect | Kind::Shadow | Kind::Inset | Kind::Gradient | Kind::Segment
            | Kind::Triangle | Kind::Dashed | Kind::Radial | Kind::Effect | Kind::BackdropBlur,
        ) | None => {}
    }
    h
}

/// One instance's inputs: its bytes, and what they stand for elsewhere (a layer's plan, the
/// atlas's evictions for a glyph, an image's cached texel crop digest).
pub(super) fn instance(scene: &Scene<'_>, bins: &Bins, n: usize, stamps: &mut ImageStamps) -> u64 {
    let h = instance_base(scene, bins, n);
    let i = &scene.instances[n];
    if i.kind() == Some(Kind::Image) { stamps.hash_image(scene, i, h) } else { h }
}

fn instance_shared(
    scene: &Scene<'_>,
    bins: &Bins,
    n: usize,
    stamps: &ImageStamps,
    misses: &Mutex<FxHashMap<CropKey, u64>>,
) -> u64 {
    let h = instance_base(scene, bins, n);
    let i = &scene.instances[n];
    if i.kind() == Some(Kind::Image) { stamps.hash_image_shared(scene, i, h, misses) } else { h }
}

/// A box whose one colour fills a whole tile draws only that colour there, wherever its edges
/// are: a tile it fills takes its colour, not its bytes, so a panel that grows or a window card
/// that resizes leaves the tiles inside it clean. Boxes big enough to fill a tile; each with the
/// rect its corners and its clip's edges can't reach (a tile inside that is filled without
/// asking).
pub(super) struct Flat {
    solid: Solid,
    clip: Clip,
    token: u64,
    sure: [f32; 4],
}

fn flat(i: &Instance) -> Option<Flat> {
    if i.spatial_id() != 0 || i.kind() != Some(Kind::Rect) || i.rect[2] < TILE_W as f32 || i.rect[3] < TILE_H as f32 { return None; }
    let solid = interior(i)?;
    let clip = Clip::of(i);
    let fill: &[u32; 4] = bytemuck::cast_ref(&i.fill);
    let m = solid.radii.iter().fold(0.0f32, |a, r| a.max(r.abs())) + solid.inset + 1.0;
    let e = solid.edges;
    let inset = clip.inset();
    let cm = clip.radii.map_or(0.0, |r| r.iter().fold(0.0f32, |a, v| a.max(v.abs()))) + 1.0;
    let c = clip.rect;
    let sure = [(e[0] + m).max(c[0] + inset[0] + cm), (e[1] + m).max(c[1] + inset[1] + cm), (e[2] - m).min(c[2] - inset[2] - cm), (e[3] - m).min(c[3] - inset[3] - cm)];
    let token = mix(mix(0x5a5a, u64::from(fill[0]) | u64::from(fill[1]) << 32), u64::from(fill[2]) | u64::from(fill[3]) << 32);
    Some(Flat { solid, clip, token, sure })
}

/// Advances `cur` to the first index in strictly ascending `flats[cur..]` with `entry.0 >= target`,
/// using exponential (galloping) search (`1, 2, 4, 8, ...`) followed by `partition_point`.
#[inline]
fn gallop_flat(flats: &[(u32, Flat)], mut cur: usize, target: u32) -> usize {
    let len = flats.len();
    if cur >= len || flats[cur].0 >= target {
        return cur;
    }
    let mut step = 1usize;
    loop {
        let next = cur.saturating_add(step);
        if next >= len || flats[next].0 >= target {
            let hi = next.min(len);
            return cur + 1 + flats[cur + 1..hi].partition_point(|f| f.0 < target);
        }
        cur = next;
        step <<= 1;
    }
}

/// Whether `i` is a non-scope primitive whose clip evaluates to `0.0` at every pixel centre in `r`
/// (e.g. a scrolling item reaching `r` only through `Instance::pixel_bounds`'s 1 px clip guard band).
#[inline]
fn clipped_out(i: &Instance, r: [u32; 4]) -> bool {
    if r[2] <= r[0] || r[3] <= r[1] {
        return true;
    }
    if i.spatial_id() != 0 {
        return false;
    }
    let c = i.clip;
    let (x0, y0) = (r[0] as f32 + 0.5, r[1] as f32 + 0.5);
    let (x1, y1) = ((r[2] - 1) as f32 + 0.5, (r[3] - 1) as f32 + 0.5);
    let outside = !(c[2] > c[0] && c[3] > c[1])
        || x1 - c[0] <= -0.5
        || y1 - c[1] <= -0.5
        || c[2] - x0 <= -0.5
        || c[3] - y0 <= -0.5;
    outside
        && matches!(
            i.kind(),
            Some(
                Kind::Rect | Kind::Shadow | Kind::Glyph | Kind::Inset | Kind::Gradient
                | Kind::Segment | Kind::Triangle | Kind::Image | Kind::Dashed | Kind::Radial
            )
        )
        && i.fill.iter().all(|v| v.is_finite())
}

/// Whether `i` is a non-rounded, axis-aligned `Kind::Rect` whose coverage evaluates to `0.0` at
/// every pixel centre in `r` (e.g. a flush sibling reaching `r` only via `GROW_RECT_PAD`).
#[inline]
fn rect_outside(i: &Instance, r: [u32; 4]) -> bool {
    if r[2] <= r[0] || r[3] <= r[1] {
        return true;
    }
    if i.spatial_id() != 0
        || i.kind() != Some(Kind::Rect)
        || i.radii != [0.0; 4]
        || is_slanted(i)
        || !(i.rect[2] >= 0.0 && i.rect[3] >= 0.0)
        || !i.rect.iter().all(|v| v.is_finite())
        || !i.params.iter().all(|v| v.is_finite())
        || !i.fill.iter().all(|v| v.is_finite())
        || (i.params[0] > 0.0
            && (!i.border.iter().all(|v| v.is_finite()) || !i.uv.iter().all(|v| v.is_finite())))
    {
        return false;
    }
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let center = [i.rect[0] + half[0], i.rect[1] + half[1]];
    if !(center[0].is_finite() && center[1].is_finite()) {
        return false;
    }
    let (x0, y0) = (r[0] as f32 + 0.5, r[1] as f32 + 0.5);
    let (x1, y1) = ((r[2] - 1) as f32 + 0.5, (r[3] - 1) as f32 + 0.5);
    let qx = (center[0].clamp(x0, x1) - center[0]).abs() - half[0];
    let qy = (center[1].clamp(y0, y1) - center[1]).abs() - half[1];
    let d = qx.max(qy);
    let span = i.params[2].max(shader_consts::SOFT_MIN) * 2.0;
    d.is_finite() && span.is_finite() && 0.5 - d / span <= 0.0
}

/// Whether `i` is a non-scope primitive guaranteed to contribute zero coverage to every pixel in `r`.
#[inline]
pub(super) fn invisible_in(i: &Instance, r: [u32; 4]) -> bool {
    clipped_out(i, r) || rect_outside(i, r)
}

#[inline]
fn mix_tail(scene: &Scene<'_>, each: &[u64], ri: [u32; 4], mut hash: u64, entries: &[u32]) -> u64 {
    for &n in entries {
        let idx = n as usize;
        if !clipped_out(&scene.instances[idx], ri) {
            hash = mix(hash, each[idx]);
        }
    }
    hash
}

/// Tile `t`'s hash: how it starts, then each instance it draws, by its colour where it fills the
/// tile (`flat_slice`, strictly sorted ascending alongside `bins.tile(t)`), else by its inputs.
fn tile(
    scene: &Scene<'_>,
    bins: &Bins,
    each: &[u64],
    t: usize,
    base: u64,
    flat_slice: &[(u32, Flat)],
) -> u64 {
    let mut hash = mix(mix(base, u64::from(bins.covered[t])), u64::from(bins.quiet[t]));
    let entries = bins.tile(t);
    let Some(&first_n) = entries.first() else {
        return hash;
    };
    let (w, h) = scene.size;
    let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
    let ri = [tx * TILE_W, ty * TILE_H, ((tx + 1) * TILE_W).min(w), ((ty + 1) * TILE_H).min(h)];
    let Some(&(last_flat_idx, _)) = flat_slice.last().filter(|f| first_n <= f.0) else {
        return mix_tail(scene, each, ri, hash, entries);
    };
    let r = ri.map(|v| v as f32);
    let mut f_cur = flat_slice.partition_point(|f| f.0 < first_n);
    for (pos, &n) in entries.iter().enumerate() {
        if n > last_flat_idx {
            return mix_tail(scene, each, ri, hash, &entries[pos..]);
        }
        let idx = n as usize;
        if clipped_out(&scene.instances[idx], ri) {
            continue;
        }
        if flat_slice[f_cur].0 < n {
            f_cur = gallop_flat(flat_slice, f_cur, n);
            if f_cur == flat_slice.len() {
                return mix_tail(scene, each, ri, hash, &entries[pos..]);
            }
        }
        let token = if flat_slice[f_cur].0 == n
            && bounds_cover(bins.bounds[idx], r)
            && (inside(r, flat_slice[f_cur].1.sure)
                || covers(Some(&flat_slice[f_cur].1.solid), &flat_slice[f_cur].1.clip, r))
        {
            flat_slice[f_cur].1.token
        } else {
            each[idx]
        };
        hash = mix(hash, token);
    }
    hash
}

fn bounds_cover(b: [i32; 4], r: [f32; 4]) -> bool {
    (b[0] as f32) <= r[0] && (b[1] as f32) <= r[1] && (b[2] as f32) >= r[2] && (b[3] as f32) >= r[3]
}

fn inside(r: [f32; 4], o: [f32; 4]) -> bool { r[0] >= o[0] && r[1] >= o[1] && r[2] <= o[2] && r[3] <= o[3] }

/// Rectangles a frame's damage is merged into at most.
pub(super) const MAX_RECTS: usize = 8;

/// Stack-backed list of up to [`MAX_RECTS`] damage rectangles (`[x0, y0, x1, y1)`), avoiding
/// per-frame heap allocation when tracking or merging damage.
#[derive(Clone, Copy, Default)]
pub(super) struct RectList {
    items: [[u32; 4]; MAX_RECTS],
    len: u8,
}

impl PartialEq for RectList {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for RectList {}

impl std::fmt::Debug for RectList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl RectList {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.len = 0;
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[[u32; 4]] {
        &self.items[..usize::from(self.len)]
    }

    #[inline]
    pub(super) fn to_vec(self) -> Vec<[u32; 4]> {
        if self.len == 0 {
            Vec::new()
        } else {
            self.as_slice().to_vec()
        }
    }

    /// Adds `r`, merging the least-wasteful pair inline on the stack when full.
    pub(super) fn add_merged(&mut self, r: [u32; 4]) {
        let len = usize::from(self.len);
        if len < MAX_RECTS {
            self.items[len] = r;
            self.len += 1;
            return;
        }
        let mut buf = [[0u32; 4]; MAX_RECTS + 1];
        buf[..MAX_RECTS].copy_from_slice(&self.items);
        buf[MAX_RECTS] = r;
        let mut count = MAX_RECTS + 1;
        merge_slice(&mut buf, &mut count, MAX_RECTS);
        self.items.copy_from_slice(&buf[..MAX_RECTS]);
        self.len = count as u8;
    }
}

impl std::ops::Deref for RectList {
    type Target = [[u32; 4]];

    #[inline]
    fn deref(&self) -> &[[u32; 4]] {
        self.as_slice()
    }
}

/// Reusable spill scratch and peak-demand tracker for [`rects_into`].
#[derive(Default)]
pub(super) struct RectScratch {
    runs: Vec<[u32; 4]>,
    open_by_col: Vec<u32>,
    areas: Vec<u64>,
    best_b: Vec<u32>,
    best_waste: Vec<u64>,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_runs: usize,
}

impl RectScratch {
    pub(super) fn clear(&mut self) {
        self.runs.clear();
        self.open_by_col.clear();
        self.areas.clear();
        self.best_b.clear();
        self.best_waste.clear();
    }

    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    pub(super) fn trim_unused(&mut self) {
        let peak = if self.peak_runs > MAX_RECTS { self.peak_runs } else { 0 };
        self.peak_runs = 0;
        super::shrink_hysteresis(&mut self.runs, peak);
        super::shrink_hysteresis(&mut self.open_by_col, peak);
        super::shrink_hysteresis(&mut self.areas, peak);
        super::shrink_hysteresis(&mut self.best_b, peak);
        super::shrink_hysteresis(&mut self.best_waste, peak);
    }

    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)),
        allow(dead_code)
    )]
    pub(super) fn release_all(&mut self) {
        self.peak_runs = 0;
        super::clear_and_release(&mut self.runs);
        super::clear_and_release(&mut self.open_by_col);
        super::clear_and_release(&mut self.areas);
        super::clear_and_release(&mut self.best_b);
        super::clear_and_release(&mut self.best_waste);
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.runs.capacity()
            + self.open_by_col.capacity()
            + self.areas.capacity()
            + self.best_b.capacity()
            + self.best_waste.capacity()
    }
}

/// Dirty tiles as at most [`MAX_RECTS`] pixel rectangles `[x0, y0, x1, y1)` written into `out`:
/// runs along each tile row, stacked where consecutive rows have the same run, staying inline on
/// the stack for `<= MAX_RECTS` runs and spilling into reusable `scratch` only when merging is
/// required.
pub(super) fn rects_into(
    dirty: &[u32],
    cols: u32,
    size: (u32, u32),
    scratch: &mut RectScratch,
    out: &mut RectList,
) {
    out.clear();
    if dirty.is_empty() || cols == 0 { return; }
    let mut spilled = false;
    let mut k = 0;
    while k < dirty.len() {
        let (t0, row) = (dirty[k], dirty[k] / cols);
        let mut t1 = t0;
        while k + 1 < dirty.len() && dirty[k + 1] == t1 + 1 && dirty[k + 1] / cols == row {
            k += 1;
            t1 += 1;
        }
        k += 1;
        let c0 = t0 % cols;
        let r = [
            c0 * TILE_W,
            row * TILE_H,
            ((t1 % cols + 1) * TILE_W).min(size.0),
            ((row + 1) * TILE_H).min(size.1),
        ];
        if !spilled {
            let len = usize::from(out.len);
            if let Some(p) =
                out.items[..len].iter_mut().find(|p| p[0] == r[0] && p[2] == r[2] && p[3] == r[1])
            {
                p[3] = r[3];
            } else if len < MAX_RECTS {
                out.items[len] = r;
                out.len += 1;
            } else {
                scratch.runs.clear();
                scratch.runs.extend_from_slice(&out.items);
                scratch.runs.push(r);
                // Seed the latest run per start column; rows arrive in order so earlier runs at
                // the same column already ended strictly above any subsequent row.
                scratch.open_by_col.clear();
                scratch.open_by_col.resize(cols as usize, u32::MAX);
                for (idx, item) in scratch.runs.iter().enumerate() {
                    scratch.open_by_col[(item[0] / TILE_W) as usize] = idx as u32;
                }
                spilled = true;
            }
            continue;
        }
        let col = c0 as usize;
        let slot = scratch.open_by_col[col] as usize;
        if slot < scratch.runs.len() {
            let p = &mut scratch.runs[slot];
            if p[0] == r[0] && p[2] == r[2] && p[3] == r[1] {
                p[3] = r[3];
                continue;
            }
        }
        scratch.open_by_col[col] = scratch.runs.len() as u32;
        scratch.runs.push(r);
    }
    if spilled {
        scratch.peak_runs = scratch.peak_runs.max(scratch.runs.len());
        merge_slice_indexed(scratch, MAX_RECTS);
        let len = scratch.runs.len();
        out.items[..len].copy_from_slice(&scratch.runs);
        out.len = len as u8;
    }
}

#[inline]
fn rect_area(r: &[u32; 4]) -> u64 { u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]) }

#[inline]
fn rect_union(a: &[u32; 4], b: &[u32; 4]) -> [u32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

#[inline]
fn rect_waste(a: &[u32; 4], area_a: u64, b: &[u32; 4], area_b: u64) -> u64 {
    rect_area(&rect_union(a, b)).saturating_sub(area_a + area_b)
}

#[inline]
fn best_pair_in_row(runs: &[[u32; 4]], areas: &[u64], a: usize, n: usize) -> (u32, u64) {
    let (ra, aa) = (&runs[a], areas[a]);
    let (mut bb, mut bw) = (a as u32 + 1, u64::MAX);
    for b in a + 1..n {
        let waste = rect_waste(ra, aa, &runs[b], areas[b]);
        if waste < bw { (bb, bw) = (b as u32, waste); }
    }
    (bb, bw)
}

/// Merges rectangles into their bounding boxes pairwise, the pair that wastes least first, until
/// at most `max` are left.
fn merge_slice(runs: &mut [[u32; 4]], len: &mut usize, max: usize) {
    while *len > max {
        let mut best = (0, 1, u64::MAX);
        for a in 0..*len {
            let (ra, aa) = (&runs[a], rect_area(&runs[a]));
            for b in a + 1..*len {
                let waste = rect_waste(ra, aa, &runs[b], rect_area(&runs[b]));
                if waste < best.2 { best = (a, b, waste); }
            }
        }
        *len -= 1;
        let b = runs[best.1];
        runs[best.1] = runs[*len];
        runs[best.0] = rect_union(&runs[best.0], &b);
    }
}

/// Spilled counterpart of [`merge_slice`]: caches each row's least-wasteful partner `b > a` so
/// merges update incrementally while keeping exact `(waste, a, b)` tie-breaking and
/// `swap_remove(b)` order.
fn merge_slice_indexed(scratch: &mut RectScratch, max: usize) {
    let runs = &mut scratch.runs;
    let mut n = runs.len();
    if n <= max { return; }
    if max == 0 { runs.clear(); return; }
    let (areas, best_b, best_waste) = (&mut scratch.areas, &mut scratch.best_b, &mut scratch.best_waste);
    areas.clear();
    areas.extend(runs.iter().map(rect_area));
    best_b.resize(n, 0);
    best_waste.resize(n, u64::MAX);
    for a in 0..n - 1 { (best_b[a], best_waste[a]) = best_pair_in_row(runs, areas, a, n); }
    while n > max {
        let (mut a_star, mut bw_star) = (0usize, u64::MAX);
        for a in 0..n - 1 {
            if best_waste[a] < bw_star { (a_star, bw_star) = (a, best_waste[a]); }
        }
        let b_star = best_b[a_star] as usize;
        let last = n - 1;
        n = last;
        let merged = rect_union(&runs[a_star], &runs[b_star]);
        (runs[a_star], areas[a_star]) = (merged, rect_area(&merged));
        if b_star != last {
            runs[b_star] = runs[last];
            areas[b_star] = areas[last];
        }
        if n <= max { break; }
        let (ra_star, aa_star) = (runs[a_star], areas[a_star]);
        for a in 0..n - 1 {
            let cur_b = best_b[a] as usize;
            if a == a_star || a == b_star || cur_b == a_star || cur_b == b_star || cur_b == last {
                (best_b[a], best_waste[a]) = best_pair_in_row(runs, areas, a, n);
                continue;
            }
            let (ra, aa) = (&runs[a], areas[a]);
            let (mut bb, mut bw) = (cur_b as u32, best_waste[a]);
            if a < a_star {
                let w = rect_waste(ra, aa, &ra_star, aa_star);
                if (w, a_star as u32) < (bw, bb) { (bb, bw) = (a_star as u32, w); }
            }
            if a < b_star && b_star < n {
                let w = rect_waste(ra, aa, &runs[b_star], areas[b_star]);
                if (w, b_star as u32) < (bw, bb) { (bb, bw) = (b_star as u32, w); }
            }
            (best_b[a], best_waste[a]) = (bb, bw);
        }
    }
    runs.truncate(n);
}

#[cfg(test)]
#[path = "damage_tests.rs"]
mod tests;

#[cfg(test)]
mod coalesce_tests {
    use super::{
        MAX_RECTS, RectList, RectScratch, TILE_H, TILE_W, merge_slice, merge_slice_indexed,
        rects_into,
    };

    fn next_u32(state: &mut u64, bound: u32) -> u32 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        (x % u64::from(bound)) as u32
    }

    fn ref_rects(dirty: &[u32], cols: u32, size: (u32, u32)) -> Vec<[u32; 4]> {
        let (mut runs, mut k): (Vec<[u32; 4]>, usize) = (Vec::new(), 0);
        while k < dirty.len() {
            let (t0, row) = (dirty[k], dirty[k] / cols);
            let mut t1 = t0;
            while k + 1 < dirty.len() && dirty[k + 1] == t1 + 1 && dirty[k + 1] / cols == row {
                k += 1;
                t1 += 1;
            }
            k += 1;
            let r = [(t0 % cols) * TILE_W, row * TILE_H, ((t1 % cols + 1) * TILE_W).min(size.0), ((row + 1) * TILE_H).min(size.1)];
            match runs.iter_mut().find(|p| p[0] == r[0] && p[2] == r[2] && p[3] == r[1]) {
                Some(p) => p[3] = r[3],
                None => runs.push(r),
            }
        }
        let mut len = runs.len();
        merge_slice(&mut runs, &mut len, MAX_RECTS);
        runs.truncate(len);
        runs
    }

    #[test]
    fn indexed_merge_matches_reference_with_ties_and_edges() {
        let mut scratch = RectScratch::default();
        scratch.runs = vec![[0, 0, 10, 10], [20, 0, 30, 10]];
        merge_slice_indexed(&mut scratch, 0);
        assert!(scratch.runs.is_empty());
        assert_eq!(scratch.areas.capacity() + scratch.best_b.capacity() + scratch.best_waste.capacity(), 0);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for case in 0..80usize {
            let n = if case < 8 { 20 } else { 2 + next_u32(&mut seed, 31) as usize };
            let max = 1 + (case % MAX_RECTS);
            let input: Vec<[u32; 4]> = match case {
                0..=3 => vec![[16, 16, 80, 48]; n],
                4..=7 => (0..n as u32).map(|i| if i >= 12 { [0, 0, 4096, 4096] } else { [i * 128, 0, i * 128 + 32, 32] }).collect(),
                _ => (0..n).map(|_| {
                    let span = if case % 2 == 0 { 4 } else { 64 };
                    let (x, y) = (next_u32(&mut seed, span) * 16, next_u32(&mut seed, span) * 16);
                    [x, y, x + 16 + next_u32(&mut seed, 4) * 16, y + 16 + next_u32(&mut seed, 4) * 16]
                }).collect(),
            };
            let (mut want, mut want_len) = (input.clone(), input.len());
            merge_slice(&mut want, &mut want_len, max);
            want.truncate(want_len);
            scratch.runs = input;
            merge_slice_indexed(&mut scratch, max);
            assert_eq!(scratch.runs, want, "case {case} (n={n}, max={max})");
        }
    }

    #[test]
    fn rects_into_open_by_col_and_scratch_capacity() {
        let (mut scratch, mut out) = (RectScratch::default(), RectList::default());
        rects_into(&[0, 1], 0, (0, 0), &mut scratch, &mut out);
        assert!(out.is_empty() && scratch.capacity() == 0);
        let (cols, size, mut dirty) = (6u32, (350, 500), Vec::new());
        for row in 0..16u32 {
            dirty.push(row * cols);
            if row % 2 == 0 || row >= 10 { dirty.push(row * cols + 1); }
            if row % 2 == 0 { dirty.push(row * cols + 5); }
        }
        rects_into(&dirty, cols, size, &mut scratch, &mut out);
        assert_eq!(out.as_slice(), ref_rects(&dirty, cols, size).as_slice());
        assert!(scratch.capacity() > 0);
        scratch.release_all();
        assert_eq!(scratch.capacity(), 0);
        rects_into(&[0, 1, cols, cols + 1], cols, size, &mut scratch, &mut out);
        assert_eq!(scratch.capacity(), 0);
        rects_into(&dirty, cols, size, &mut scratch, &mut out);
        scratch.trim_unused();
        scratch.trim_unused();
        assert_eq!(scratch.capacity(), 0);
    }
}
