//! Scrolling and sliding by moving pixels: when a frame's content moved by a whole number of
//! pixels `(dx, dy)` inside a clip that stayed put or moved with it (a scroll view or sliding
//! pane), the pixels of the buffer that hold it are moved by that much, and only the tiles that
//! came out different repaint (the exposed strips that moved in, and anything that didn't move
//! with the content).
//!
//! A tile counts as moved only if what draws there is, instance for instance and in order,
//! what drew `(dx, dy)` pixels away last frame: each the same bytes but for every point it places
//! moved by `(dx, dy)` (`Instance::translate_geometry`: its rect, and a segment's ends, a wrapped
//! image's placement, an outline glyph's pen, a hole's centre), and its clip's edges moved with it
//! or whole over both places; or the same bytes where it paints alike over both places. Those draw
//! the same pixels `(dx, dy)` away.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::Scene;
use super::bin::{Bins, Show, Solid, TILE_H, TILE_W, covers, cut, interior};
use super::image_stamps::ImageStamps;
use super::shade::{Clip, has_sides, is_slanted};
use rune_paint::{INSTANCE_WORDS, Instance, Kind, SpatialNode, corner_extent, shader_consts, word};

mod spatial;
use self::spatial::{clip_edges_compatible, effective_instance, overlap_rect, spatial_compatible};

/// What the last frame drew, kept for the next frame's comparison.
pub(super) struct Prev {
    pub instances: Vec<Instance>,
    /// The previous frame's flattened spatial node table.
    pub spatial_nodes: Vec<SpatialNode>,
    pub bins: Bins,
    /// Sorted `(instance_index, texel_hash)` pairs for `Kind::Image` instances in `instances`,
    /// hashed from the atlas texels sampled on that frame.
    pub image_hashes: Vec<(u32, u64)>,
    /// Glyph atlas eviction counter (`Scene::atlas_resets`) on that frame, guarding moved
    /// `Kind::Glyph` instances against UV reuse across an atlas reset.
    pub atlas_resets: u64,
    /// Scene-wide switches (`Scene::flags`, with `fade_stops` as bit patterns) on that frame.
    pub(super) flags: super::Flags,
}

impl Prev {
    /// Collects sorted `(instance_index, texel_hash)` pairs for every `Kind::Image` instance in
    /// `scene` whose atlas page covers its UV rectangle, reusing cached crop digests from
    /// `stamps` when available.
    pub(super) fn collect_image_hashes(
        scene: &Scene<'_>,
        stamps: &ImageStamps,
        out: &mut Vec<(u32, u64)>,
    ) {
        out.clear();
        for (idx, inst) in scene.instances.iter().enumerate() {
            if inst.kind() == Some(Kind::Image)
                && let Some(hash) = stamps.crop_digest(scene, inst)
            {
                out.push((idx as u32, hash));
            }
        }
    }

    /// Updates or removes the cached texel hash for `Kind::Image` instance `idx` after an
    /// in-place `recoloured` repaint so a subsequent scroll compares against the latest pixels.
    pub(super) fn update_image_hash(
        &mut self,
        idx: u32,
        scene: &Scene<'_>,
        stamps: &ImageStamps,
    ) {
        let pos = self.image_hashes.binary_search_by_key(&idx, |&(i, _)| i);
        match (stamps.crop_digest(scene, &scene.instances[idx as usize]), pos) {
            (Some(hash), Ok(at)) => self.image_hashes[at].1 = hash,
            (Some(hash), Err(at)) => self.image_hashes.insert(at, (idx, hash)),
            (None, Ok(at)) => {
                self.image_hashes.remove(at);
            }
            (None, Err(_)) => {}
        }
    }

    /// Removes any cached texel hash for instance `idx` when a localized patch replaces a
    /// `Kind::Image` slot with a non-image primitive (such as `Shape::hidden`).
    pub(super) fn remove_image_hash(&mut self, idx: u32) {
        if let Ok(at) = self.image_hashes.binary_search_by_key(&idx, |&(i, _)| i) {
            self.image_hashes.remove(at);
        }
    }

    fn image_hash(&self, idx: u32) -> Option<u64> {
        lookup_image_hash(&self.image_hashes, idx)
    }
}

fn lookup_image_hash(hashes: &[(u32, u64)], idx: u32) -> Option<u64> {
    hashes.binary_search_by_key(&idx, |&(i, _)| i).ok().map(|at| hashes[at].1)
}

/// Whether scrolled `Kind::Image` instance `n` samples the exact same texels that previous-frame
/// instance `m` drew.
fn image_same(prev: &Prev, new_images: &[(u32, u64)], n: u32, m: u32) -> bool {
    matches!((prev.image_hash(m), lookup_image_hash(new_images, n)), (Some(old), Some(new)) if old == new)
}

/// Pixels in `rect` of the new frame come from `(dx, dy)` away in the old buffer (right/down
/// when positive); `clean[t]` says tile `t` needs nothing more.
pub(super) struct Shift<'a> {
    pub rect: [u32; 4],
    pub dx: i32,
    pub dy: i32,
    pub clean: &'a [bool],
}

/// Reusable scratch buffers for [`plan`], retained on [`CpuPainter`](super::CpuPainter) so
/// steady scrolling frames avoid per-frame allocations and release memory on trim/rest.
#[derive(Default)]
pub(super) struct ScrollScratch {
    by_key: Vec<(u64, u32)>,
    votes: Vec<((i32, i32), [u32; 4], u32)>,
    new_images: Vec<(u32, u64)>,
    clean_atomic: Vec<AtomicBool>,
    clean_bool: Vec<bool>,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    used_since_trim: bool,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_by_key: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_votes: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_new_images: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_tiles: usize,
}

impl ScrollScratch {
    /// Clears contents while keeping warm capacity across buffer swaps (`CpuPainter::forget`).
    pub(super) fn clear(&mut self) {
        self.by_key.clear();
        self.votes.clear();
        self.new_images.clear();
        self.clean_atomic.clear();
        self.clean_bool.clear();
    }

    /// Periodic soft trim during active drawing: drops buffers to empty when unused since the
    /// previous trim, otherwise shrinks post-burst slack using 2× hysteresis against recent peaks.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    pub(super) fn trim_unused(&mut self) {
        if !self.used_since_trim {
            self.release_all();
            return;
        }
        self.used_since_trim = false;
        super::shrink_hysteresis(&mut self.by_key, self.peak_by_key);
        super::shrink_hysteresis(&mut self.votes, self.peak_votes);
        super::shrink_hysteresis(&mut self.new_images, self.peak_new_images);
        super::shrink_hysteresis(&mut self.clean_atomic, self.peak_tiles);
        super::shrink_hysteresis(&mut self.clean_bool, self.peak_tiles);
        self.peak_by_key = 0;
        self.peak_votes = 0;
        self.peak_new_images = 0;
        self.peak_tiles = 0;
    }

    /// Releases every retained scratch allocation to zero capacity on window rest.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)),
        allow(dead_code)
    )]
    pub(super) fn release_all(&mut self) {
        super::clear_and_release(&mut self.by_key);
        super::clear_and_release(&mut self.votes);
        super::clear_and_release(&mut self.new_images);
        super::clear_and_release(&mut self.clean_atomic);
        super::clear_and_release(&mut self.clean_bool);
        self.used_since_trim = false;
        self.peak_by_key = 0;
        self.peak_votes = 0;
        self.peak_new_images = 0;
        self.peak_tiles = 0;
    }

    #[cfg(test)]
    pub(super) fn retained_bytes(&self) -> usize {
        self.by_key.capacity() * std::mem::size_of::<(u64, u32)>()
            + self.votes.capacity() * std::mem::size_of::<((i32, i32), [u32; 4], u32)>()
            + self.new_images.capacity() * std::mem::size_of::<(u32, u64)>()
            + self.clean_atomic.capacity() * std::mem::size_of::<AtomicBool>()
            + self.clean_bool.capacity() * std::mem::size_of::<bool>()
    }

    #[cfg(test)]
    pub(super) fn capacities(&self) -> (usize, usize, usize, usize) {
        (
            self.by_key.capacity(),
            self.votes.capacity(),
            self.clean_atomic.capacity(),
            self.clean_bool.capacity(),
        )
    }
}

/// One validated self-copy on a retained surface: copy `width × height` pixels from `(src_x, src_y)`
/// to `(dst_x, dst_y)`. Both source and destination rectangles lie strictly within target bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ScrollBlit {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub width: u32,
    pub height: u32,
}

impl ScrollBlit {
    /// Source rectangle `[x0, y0, x1, y1)` strictly inside the target surface.
    #[cfg(test)]
    pub(crate) const fn src_rect(self) -> [u32; 4] {
        [self.src_x, self.src_y, self.src_x + self.width, self.src_y + self.height]
    }

    /// Destination rectangle `[x0, y0, x1, y1)` strictly inside the target surface.
    #[cfg(test)]
    pub(crate) const fn dst_rect(self) -> [u32; 4] {
        [self.dst_x, self.dst_y, self.dst_x + self.width, self.dst_y + self.height]
    }

    /// Whether this self-copy is non-empty, shifts by at least one pixel horizontally or
    /// vertically (`src_x != dst_x || src_y != dst_y`), and keeps both source and destination
    /// rectangles strictly inside `size`.
    #[doc(hidden)]
    pub const fn is_valid_for(self, size: (u32, u32)) -> bool {
        match (
            self.src_x.checked_add(self.width),
            self.src_y.checked_add(self.height),
            self.dst_x.checked_add(self.width),
            self.dst_y.checked_add(self.height),
        ) {
            (Some(src_x1), Some(src_y1), Some(dst_x1), Some(dst_y1)) => {
                self.width > 0
                    && self.height > 0
                    && (self.src_x != self.dst_x || self.src_y != self.dst_y)
                    && src_x1 <= size.0
                    && src_y1 <= size.1
                    && dst_x1 <= size.0
                    && dst_y1 <= size.1
            }
            _ => false,
        }
    }
}

/// How a host with a retained surface updates it from a painted frame: an optional validated
/// in-surface scroll self-blit, the dirty-only `uploads` strips to copy from the CPU buffer
/// afterwards, and the conservative full changed footprint (`present_rects`) for non-scroll
/// presenters, captures, and after-present damage tracking.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct UploadPlan<'a> {
    pub blit: Option<ScrollBlit>,
    pub uploads: &'a [[u32; 4]],
    pub present_rects: &'a [[u32; 4]],
}

/// Validates `scrolled` against a `size` surface and turns it into source/destination copy bounds.
pub(super) fn blit_for(
    scrolled: Option<([u32; 4], (i32, i32))>,
    size: (u32, u32),
) -> Option<ScrollBlit> {
    let ([x0, y0, x1, y1], (dx, dy)) = scrolled?;
    if (dx == 0 && dy == 0) || x1 <= x0 || y1 <= y0 || x1 > size.0 || y1 > size.1 {
        return None;
    }
    let src_x0 = i64::from(x0) - i64::from(dx);
    let src_x1 = i64::from(x1) - i64::from(dx);
    let src_y0 = i64::from(y0) - i64::from(dy);
    let src_y1 = i64::from(y1) - i64::from(dy);
    if src_x0 < 0
        || src_x1 > i64::from(size.0)
        || src_y0 < 0
        || src_y1 > i64::from(size.1)
    {
        return None;
    }
    let blit = ScrollBlit {
        src_x: src_x0 as u32,
        src_y: src_y0 as u32,
        dst_x: x0,
        dst_y: y0,
        width: x1 - x0,
        height: y1 - y0,
    };
    blit.is_valid_for(size).then_some(blit)
}

/// Whether every rectangle in `rects` is well-formed and clamped strictly inside `size`.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
    allow(dead_code)
)]
pub(super) fn rects_within_bounds(rects: &[[u32; 4]], size: (u32, u32)) -> bool {
    rects.iter().all(|&[x0, y0, x1, y1]| x0 <= x1 && x1 <= size.0 && y0 <= y1 && y1 <= size.1)
}

fn words(i: &Instance) -> &[u32; INSTANCE_WORDS] { bytemuck::cast_ref(i) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis { Vertical, Horizontal, Both }

/// Cap per-key candidate scans in the 2D fallback pass so common repeated glyphs never go quadratic.
const MAX_2D_BUCKET: usize = 32;

/// An instance's bytes with coordinates moved along `axis` left out.
fn key_for(i: &Instance, axis: Axis) -> u64 {
    let y = (1u32 << word::RECT_Y) | (1u32 << word::CLIP_Y0) | (1u32 << word::CLIP_Y1) | i.points().y_words_mask();
    let x = (1u32 << word::RECT_X) | (1u32 << word::CLIP_X0) | (1u32 << word::CLIP_X1) | i.points().x_words_mask();
    let skip = match axis { Axis::Vertical => y, Axis::Horizontal => x, Axis::Both => x | y };
    let mut h = 0u64;
    for (k, &w) in words(i).iter().enumerate() {
        if (skip >> k) & 1 != 0 { continue; }
        h = (h.rotate_left(5) ^ u64::from(w)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h
}

#[cfg(test)]
fn key(i: &Instance) -> u64 { key_for(i, Axis::Vertical) }

#[cfg(test)]
fn key_x(i: &Instance) -> u64 { key_for(i, Axis::Horizontal) }

/// Kinds that draw the same pixels when every point they place moves (an effect slot or a
/// backdrop blur draws what's under it, which doesn't).
fn movable(kind: Option<Kind>) -> bool {
    match kind {
        Some(
            Kind::Rect | Kind::Shadow | Kind::Glyph | Kind::Inset | Kind::Gradient | Kind::Segment | Kind::Triangle
            | Kind::Image | Kind::Layer | Kind::LayerEnd | Kind::Dashed | Kind::Radial,
        ) => true,
        Some(Kind::Effect | Kind::BackdropBlur) | None => false,
    }
}

fn vote_axis(
    old: &[Instance],
    old_nodes: &[SpatialNode],
    scene: &Scene<'_>,
    scratch: &mut ScrollScratch,
    axis: Axis,
) -> Option<(i32, i32, [u32; 4])> {
    let voter = |i: &Instance| matches!(i.kind(), Some(Kind::Glyph | Kind::Rect));
    let new_nodes = scene.spatial_nodes;
    scratch.by_key.clear();
    scratch.by_key.extend(old.iter().enumerate().filter(|(_, i)| voter(i)).map(|(m, i)| (key_for(i, axis), m as u32)));
    scratch.peak_by_key = scratch.peak_by_key.max(scratch.by_key.len());
    rune_core::sort::sort_u64_u32_pairs(&mut scratch.by_key);
    scratch.votes.clear();
    let (max_dx, max_dy) = ((scene.size.0 as f32).min(i32::MAX as f32), (scene.size.1 as f32).min(i32::MAX as f32));
    for i in scene.instances.iter().filter(|i| voter(i)) {
        let k = key_for(i, axis);
        let at = scratch.by_key.partition_point(|e| e.0 < k);
        let bucket = &scratch.by_key[at..];
        let end = bucket.iter().take_while(|e| e.0 == k).count();
        if end == 0 || (axis == Axis::Both && end > MAX_2D_BUCKET) { continue; }
        // One vote each, for the smallest move that explains it: repeated glyphs match other
        // positions too, and staying put (0, 0) beats them.
        let a = effective_instance(new_nodes, i);
        let mut best: Option<(i32, i32, u32, Instance)> = None;
        for e in &bucket[..end] {
            let o = &old[e.1 as usize];
            let sid = o.spatial_id();
            let off = if sid == 0 { [0.0, 0.0] } else { crate::spatial_node_at(old_nodes, sid).offset };
            let ox = if off[0] != 0.0 { o.rect[0] + off[0] } else { o.rect[0] };
            let oy = if off[1] != 0.0 { o.rect[1] + off[1] } else { o.rect[1] };
            let dx = if axis == Axis::Vertical { 0.0 } else { a.rect[0] - ox };
            let dy = if axis == Axis::Horizontal { 0.0 } else { a.rect[1] - oy };
            if dx.fract() != 0.0 || dy.fract() != 0.0 || dx.abs() >= max_dx || dy.abs() >= max_dy { continue; }
            let (idx, idy) = (dx as i32, dy as i32);
            let dist = idx.unsigned_abs().saturating_add(idy.unsigned_abs());
            if best.is_some_and(|b| dist >= b.2) { continue; }
            let b = effective_instance(old_nodes, o);
            if !clip_edges_compatible(a.clip, b.clip, idx, idy) || !moved_by(&a, &b, idx, idy) { continue; }
            best = Some((idx, idy, dist, b));
            if dist == 0 { break; }
        }
        let Some((dx, dy, _, b)) = best else { continue };
        if dx == 0 && dy == 0 { continue; }
        let r = overlap_rect(&a, &b, dx, dy, scene.size);
        if r[2] <= r[0] || r[3] <= r[1] { continue; }
        match scratch.votes.iter_mut().find(|v| v.0 == (dx, dy)) {
            Some(v) => {
                v.1 = [v.1[0].min(r[0]), v.1[1].min(r[1]), v.1[2].max(r[2]), v.1[3].max(r[3])];
                v.2 += 1;
            }
            None => scratch.votes.push(((dx, dy), r, 1)),
        }
    }
    scratch.peak_votes = scratch.peak_votes.max(scratch.votes.len());
    let &((dx, dy), rect, count) = scratch.votes.iter().max_by_key(|v| v.2)?;
    (count >= 8 && rect[2] > rect[0] && rect[3] > rect[1]).then_some((dx, dy, rect))
}

/// The shift that explains this frame, if one does: the whole-pixel `(dx, dy)` most of the moved
/// instances agree on, across vertical, horizontal, and 2D shifts.
pub(super) fn plan<'a>(
    prev: &Prev,
    scene: &Scene<'_>,
    bins: &Bins,
    stamps: &ImageStamps,
    exec: &dyn super::raster::Exec,
    scratch: &'a mut ScrollScratch,
) -> Option<Shift<'a>> {
    scratch.used_since_trim = true;
    if prev.bins.cols != bins.cols || prev.bins.rows != bins.rows || !super::painter::same_render_flags(prev.flags, scene.flags()) { return None; }
    let old = &prev.instances;
    let old_nodes = &prev.spatial_nodes;
    let (dx, dy, rect) = vote_axis(old, old_nodes, scene, scratch, Axis::Vertical)
        .or_else(|| vote_axis(old, old_nodes, scene, scratch, Axis::Horizontal))
        .or_else(|| vote_axis(old, old_nodes, scene, scratch, Axis::Both))?;
    // Precompute current-frame texel hashes once per `Kind::Image` instance when any page stamp
    // changed or is untracked, so `same` verifies pixel content in O(log K) per tile without
    // re-hashing an image across every tile it spans.
    scratch.new_images.clear();
    if !prev.image_hashes.is_empty() && !stamps.pages_unchanged(scene) {
        Prev::collect_image_hashes(scene, stamps, &mut scratch.new_images);
    }
    scratch.peak_new_images = scratch.peak_new_images.max(scratch.new_images.len());
    let new_images: &[(u32, u64)] = &scratch.new_images;
    // Any tile may have moved whole: instance for instance is the test, not the rect. Tile rows
    // go to threads.
    let tile_count = bins.tile_count();
    scratch.peak_tiles = scratch.peak_tiles.max(tile_count);
    if scratch.clean_atomic.len() < tile_count {
        for a in &mut scratch.clean_atomic { *a.get_mut() = false; }
        scratch.clean_atomic.resize_with(tile_count, || AtomicBool::new(false));
    } else {
        scratch.clean_atomic.truncate(tile_count);
        for a in &mut scratch.clean_atomic { *a.get_mut() = false; }
    }
    let clean_atomic: &[AtomicBool] = &scratch.clean_atomic;
    let next = AtomicU32::new(0);
    exec.run(&|| loop {
        let ty = next.fetch_add(1, Ordering::Relaxed);
        if ty >= bins.rows { break; }
        for tx in 0..bins.cols {
            let t = (ty * bins.cols + tx) as usize;
            let r = [tx * TILE_W, ty * TILE_H, ((tx + 1) * TILE_W).min(scene.size.0), ((ty + 1) * TILE_H).min(scene.size.1)];
            if !bins.quiet[t] && tile_moved(prev, scene, bins, stamps, new_images, t, r, dx, dy) {
                clean_atomic[t].store(true, Ordering::Relaxed);
            }
        }
    });
    scratch.clean_bool.clear();
    scratch.clean_bool.extend(scratch.clean_atomic.iter_mut().map(|a| *a.get_mut()));
    Some(Shift { rect, dx, dy, clean: &scratch.clean_bool })
}

/// Whether tile `t` (pixels `r`) draws what the old frame drew `(dx, dy)` pixels back.
#[allow(clippy::too_many_arguments)]
fn tile_moved(
    prev: &Prev,
    scene: &Scene<'_>,
    bins: &Bins,
    stamps: &ImageStamps,
    new_images: &[(u32, u64)],
    t: usize,
    r: [u32; 4],
    dx: i32,
    dy: i32,
) -> bool {
    let back = [r[0] as i32 - dx, r[1] as i32 - dy, r[2] as i32 - dx, r[3] as i32 - dy];
    if back[0] < 0 || back[1] < 0 || back[2] > scene.size.0 as i32 || back[3] > scene.size.1 as i32 {
        return false;
    }
    let (back_u, ob) = (back.map(|v| v as u32), &prev.bins);
    // What drew over `back`: up to 2×2 old tiles when `dx`/`dy` are not tile-aligned, merged in
    // strictly ascending painter order, keeping only instances reaching `back`.
    let (otx, oty) = (back_u[0] / TILE_W, back_u[1] / TILE_H);
    let has_x1 = back_u[2].div_ceil(TILE_W) > otx + 1 && otx + 1 < ob.cols;
    let has_y1 = back_u[3].div_ceil(TILE_H) > oty + 1 && oty + 1 < ob.rows;
    let mut slices: [&[u32]; 4] = [&[]; 4];
    let mut n_slices = 1usize;
    slices[0] = ob.tile((oty * ob.cols + otx) as usize);
    if has_x1 { slices[n_slices] = ob.tile((oty * ob.cols + otx + 1) as usize); n_slices += 1; }
    if has_y1 {
        slices[n_slices] = ob.tile(((oty + 1) * ob.cols + otx) as usize);
        n_slices += 1;
        if has_x1 { slices[n_slices] = ob.tile(((oty + 1) * ob.cols + otx + 1) as usize); n_slices += 1; }
    }
    let reaches = |m: u32| {
        let b = ob.bounds[m as usize];
        b[0] < back[2] && b[2] > back[0] && b[1] < back[3] && b[3] > back[1] && !super::damage::invisible_in(&prev.instances[m as usize], back_u)
    };
    let mut pos = [0usize; 4];
    let mut olds = std::iter::from_fn(|| loop {
        let mut min_val = u32::MAX;
        let mut found = false;
        for (&slice, &p) in slices[..n_slices].iter().zip(&pos[..n_slices]) {
            if let Some(&v) = slice.get(p) && (!found || v < min_val) { min_val = v; found = true; }
        }
        if !found { return None; }
        for (&slice, p) in slices[..n_slices].iter().zip(&mut pos[..n_slices]) {
            if slice.get(*p) == Some(&min_val) { *p += 1; }
        }
        if reaches(min_val) { return Some(min_val); }
    });
    let (r_f, back_f) = (r.map(|v| v as f32), back.map(|v| v as f32));
    let both = [
        r[0].min(back[0] as u32) as f32,
        r[1].min(back[1] as u32) as f32,
        r[2].max(back[2] as u32) as f32,
        r[3].max(back[3] as u32) as f32,
    ];
    let tile = [r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32];
    let matches = |n: u32, m: u32| {
        let new_r = cut(bins.bounds[n as usize], tile);
        let old_r = cut(prev.bins.bounds[m as usize], back);
        new_r == [old_r[0] + dx, old_r[1] + dy, old_r[2] + dx, old_r[3] + dy]
            && same(scene, bins, prev, stamps, new_images, n, m, dx, dy, r_f, back_f, both)
    };
    let mut news = bins.tile(t).iter().copied().filter(|&n| !super::damage::invisible_in(&scene.instances[n as usize], r));
    // When tile `t` starts with an opaque box covering all of `r`, `Bins` culled everything
    // before it; if `back` straddles an old tile that box didn't cover whole, `olds` still
    // carries those occluded instances ahead of it, so skip to the matching opaque box in `TOP`.
    if bins.covered[t] {
        let Some(n0) = news.next() else { return false };
        if !olds.any(|m| prev.bins.within[m as usize] == super::bin::TOP && matches(n0, m)) { return false; }
    }
    news.all(|n| olds.next().is_some_and(|m| matches(n, m))) && olds.next().is_none()
}

/// Whether new instance `n` draws over the tile what old instance `m` drew `(dx, dy)` pixels back:
/// moved with the content, or invariant over `both` (the tile and its old place together).
#[allow(clippy::too_many_arguments)]
fn same(
    scene: &Scene<'_>,
    bins: &Bins,
    prev: &Prev,
    stamps: &ImageStamps,
    new_images: &[(u32, u64)],
    n: u32,
    m: u32,
    dx: i32,
    dy: i32,
    r: [f32; 4],
    back: [f32; 4],
    both: [f32; 4],
) -> bool {
    let (a_raw, b_raw) = (&scene.instances[n as usize], &prev.instances[m as usize]);
    let kind = a_raw.kind();
    if !movable(kind) { return false; }
    // Resolve `Layer` and `LayerEnd` before `words(a) == words(b)` so zero-payload `LayerEnd`
    // records compare via their opening `Kind::Layer` across `(dx, dy)` instead of `(0, 0)`.
    if matches!(kind, Some(Kind::Layer | Kind::LayerEnd)) {
        if b_raw.kind() != kind { return false; }
        if a_raw.spatial_id() != 0 || b_raw.spatial_id() != 0 { return false; }
        let (Some(&p), Some(&q)) = (bins.scope.get(&n), prev.bins.scope.get(&m)) else { return false };
        let (l, o) = (&bins.layers[p as usize], &prev.bins.layers[q as usize]);
        if l.turn.is_some() || l.cache_ref.is_some() || l.cpu_effect
            || o.turn.is_some() || o.cache_ref.is_some() || o.cpu_effect
        {
            return false;
        }
        return match (l.show, o.show) {
            (Show::InlineCutout(ls), Show::InlineCutout(os)) => inline_cutout_moved(
                scene, bins, prev, stamps, new_images, (l, ls), (o, os), (dx, dy), (r, back, both),
            ),
            (Show::InlineCutout(_), _) | (_, Show::InlineCutout(_)) => false,
            _ => scope_marker_same(scene, prev, (l, n), (o, m), (dx, dy), (r, back, both)),
        };
    }
    let (a_sid, b_sid) = (a_raw.spatial_id(), b_raw.spatial_id());
    if a_sid != 0 || b_sid != 0 {
        if a_sid != b_sid
            || !spatial_compatible(
                scene.spatial_nodes,
                &prev.spatial_nodes,
                a_sid,
                dx,
                dy,
                r,
                back,
                scene.fade_stops,
            )
        {
            return false;
        }
    }
    let (a_eff, b_eff);
    let (a, b): (&Instance, &Instance) = if a_sid == 0 && b_sid == 0 {
        (a_raw, b_raw)
    } else {
        a_eff = effective_instance(scene.spatial_nodes, a_raw);
        b_eff = effective_instance(&prev.spatial_nodes, b_raw);
        (&a_eff, &b_eff)
    };
    if words(a) == words(b) {
        // In place: it must look the same everywhere it reaches over both.
        return flat_over(a, both)
            || (a_sid == 0
                && ((dx == 0 && rows_alike(a, both, scene.dither)) || (dy == 0 && cols_alike(a, both))));
    }
    if !moved_by(a, b, dx, dy) { return false; }
    if scene.dither && is_dithered(a, kind) && !dither_shift_exact(a, b, dx, dy) { return false; }
    // A glyph atlas reset can reassign an atlas UV rectangle to a different glyph mask, so never
    // treat a shifted `Kind::Glyph` as unchanged across an eviction generation change.
    if kind == Some(Kind::Glyph) && prev.atlas_resets != scene.atlas_resets {
        return false;
    }
    // An animated or mutated image rewrites texels in place at unchanged atlas UVs, so never treat
    // a shifted `Kind::Image` as unchanged unless its page stamp is unchanged or its sampled
    // atlas texels match the prior frame.
    if kind == Some(Kind::Image) && stamps.page_changed(scene, a) && !image_same(prev, new_images, n, m) {
        return false;
    }
    clip_same(a, b, dx, dy, r, back, both)
}

/// Whether `a`'s clip over `r` evaluates identically to `b`'s clip over `back` (shifted by `dx, dy`).
fn clip_same(a: &Instance, b: &Instance, dx: i32, dy: i32, r: [f32; 4], back: [f32; 4], both: [f32; 4]) -> bool {
    if !(a.clip[2] > a.clip[0] && a.clip[3] > a.clip[1] && b.clip[2] > b.clip[0] && b.clip[3] > b.clip[1]) {
        return false;
    }
    let (fdx, fdy) = (dx as f32, dy as f32);
    let moved_x = a.clip[0] == b.clip[0] + fdx && a.clip[2] == b.clip[2] + fdx;
    let moved_y = a.clip[1] == b.clip[1] + fdy && a.clip[3] == b.clip[3] + fdy;
    if moved_x && moved_y { return true; }
    let ca = Clip::of(a);
    let inset = ca.inset();
    let ok_x0 = a.clip[0] == b.clip[0] + fdx || (r[0] + 0.5 >= a.clip[0] + inset[0] && back[0] + 0.5 >= b.clip[0] + inset[0]);
    let ok_y0 = a.clip[1] == b.clip[1] + fdy || (r[1] + 0.5 >= a.clip[1] + inset[1] && back[1] + 0.5 >= b.clip[1] + inset[1]);
    let ok_x1 = a.clip[2] == b.clip[2] + fdx || (r[2] - 0.5 <= a.clip[2] - inset[2] && back[2] - 0.5 <= b.clip[2] - inset[2]);
    let ok_y1 = a.clip[3] == b.clip[3] + fdy || (r[3] - 0.5 <= a.clip[3] - inset[3] && back[3] - 0.5 <= b.clip[3] - inset[3]);
    if !(ok_x0 && ok_y0 && ok_x1 && ok_y1) { return false; }
    if ca.radii.is_some() {
        if dx == 0 && a.clip == b.clip { return clip_axis_alike(&ca, both, false); }
        if dy == 0 && a.clip == b.clip { return clip_axis_alike(&ca, both, true); }
        let cb = Clip::of(b);
        return clip_axis_alike(&ca, r, false) && clip_axis_alike(&ca, r, true)
            && clip_axis_alike(&cb, back, false) && clip_axis_alike(&cb, back, true);
    }
    true
}

/// Whether `a` is `b` with every point it places moved by `(dx, dy)` (its clip aside), bit for bit.
fn moved_by(a: &Instance, b: &Instance, dx: i32, dy: i32) -> bool {
    let mut shifted = *b;
    shifted.translate_geometry(dx as f32, dy as f32);
    let (wa, ws) = (words(a), words(&shifted));
    a.rect[0] == b.rect[0] + dx as f32 && a.rect[1] == b.rect[1] + dy as f32
        && (0..INSTANCE_WORDS).all(|k| {
            k == word::CLIP_X0 || k == word::CLIP_Y0 || k == word::CLIP_X1 || k == word::CLIP_Y1 || wa[k] == ws[k]
        })
}

/// Whether `i` can emit dithered pixels when `Scene::dither` is enabled at `depth == 0`.
fn is_dithered(i: &Instance, kind: Option<Kind>) -> bool {
    match kind {
        Some(Kind::Shadow) => i.params[2] > 0.5 && i.fill[3] > 0.0,
        Some(Kind::Inset) => i.params[2] >= shader_consts::INSET_SHARP_SIGMA && i.fill[3] > 0.0,
        Some(Kind::Gradient) => if i.params[0] > 0.0 { i.border != i.uv } else { i.fill != i.uv },
        Some(Kind::Dashed) => (i.uv[3] <= 0.5 || i.uv[3].is_nan()) && i.fill != i.border,
        Some(Kind::Radial) => i.fill != i.border,
        _ => false,
    }
}

/// Whether shifting a dithered instance's origin by `(dx, dy)` stays exact in `f32` on every
/// moved axis so `grain`'s `floor` bucket cannot flip (e.g. `32.500004_f32 + 64.0 == 96.5`).
#[inline]
pub(super) fn dither_shift_exact(a: &Instance, b: &Instance, dx: i32, dy: i32) -> bool {
    const EXACT_INT_MAX: f32 = 16_777_216.0;
    let axis = |new: f32, old: f32, d: i32| {
        d == 0
            || (new.fract() == 0.0
                && old.fract() == 0.0
                && new.abs() <= EXACT_INT_MAX
                && old.abs() <= EXACT_INT_MAX
                && new as i64 == old as i64 + i64::from(d))
    };
    axis(a.rect[0], b.rect[0], dx) && axis(a.rect[1], b.rect[1], dy)
}

/// Whether an inline leaf cutout scope moved cleanly by `(dx, dy)` (outer marker, leaf, and holes).
#[allow(clippy::too_many_arguments)]
fn inline_cutout_moved(
    scene: &Scene<'_>, bins: &Bins, prev: &Prev, stamps: &ImageStamps, new_images: &[(u32, u64)],
    new_ic: (&super::bin::Layer, u32), old_ic: (&super::bin::Layer, u32),
    delta: (i32, i32), rects: ([f32; 4], [f32; 4], [f32; 4]),
) -> bool {
    let ((l, ls), (o, os), (dx, dy), (r, back, both)) = (new_ic, old_ic, delta, rects);
    if l.bounds != [o.bounds[0] + dx, o.bounds[1] + dy, o.bounds[2] + dx, o.bounds[3] + dy] { return false; }
    let (Some(sa), Some(sb)) = (bins.inline_cutouts.get(ls as usize), prev.bins.inline_cutouts.get(os as usize)) else { return false };
    let count = usize::from(sa.hole_count).min(sa.holes.len());
    if sa.hole_count != sb.hole_count || (0..count).any(|k| {
        let (ha, hb) = (sa.holes[k], sb.holes[k]);
        ha != [hb[0] + dx as f32, hb[1] + dy as f32, hb[2], hb[3]]
    }) { return false; }
    let (Some(ba), Some(bb)) = (scene.instances.get(l.begin as usize), prev.instances.get(o.begin as usize)) else { return false };
    let (Some(la), Some(lb)) = (scene.instances.get(sa.leaf as usize), prev.instances.get(sb.leaf as usize)) else { return false };
    if ba.spatial_id() != 0 || bb.spatial_id() != 0 || la.spatial_id() != 0 || lb.spatial_id() != 0 {
        return false;
    }
    moved_by(ba, bb, dx, dy) && clip_same(ba, bb, dx, dy, r, back, both)
        && moved_by(la, lb, dx, dy) && clip_same(la, lb, dx, dy, r, back, both)
        && !(la.kind() == Some(Kind::Image) && stamps.page_changed(scene, la) && !image_same(prev, new_images, sa.leaf, sb.leaf))
}

/// Whether non-inline layer scope markers `n` (new) and `m` (old) match `(dx, dy)` apart via their
/// opening `Kind::Layer` records (`tile_moved` already verifies clipped bounds shift inside `tile`).
fn scope_marker_same(
    scene: &Scene<'_>, prev: &Prev, (l, n): (&super::bin::Layer, u32), (o, m): (&super::bin::Layer, u32),
    (dx, dy): (i32, i32), (r, back, both): ([f32; 4], [f32; 4], [f32; 4]),
) -> bool {
    let (Some(ba), Some(bb)) = (scene.instances.get(l.begin as usize), prev.instances.get(o.begin as usize)) else { return false };
    if ba.kind() != Some(Kind::Layer) || bb.kind() != Some(Kind::Layer) { return false; }
    if ba.spatial_id() != 0 || bb.spatial_id() != 0 { return false; }
    if words(ba) == words(bb) {
        return layer_props_same(l, o, n, m, 0, 0) && layer_covers(scene, l, both, dx, dy);
    }
    moved_by(ba, bb, dx, dy) && clip_same(ba, bb, dx, dy, r, back, both) && layer_props_same(l, o, n, m, dx, dy)
}

fn layer_props_same(l: &super::bin::Layer, o: &super::bin::Layer, n: u32, m: u32, dx: i32, dy: i32) -> bool {
    let hole = if o.hole[3] > 0.0 { [o.hole[0] + dx as f32, o.hole[1] + dy as f32, o.hole[2], o.hole[3]] } else { o.hole };
    (n == l.begin) == (m == o.begin) && (n == l.end) == (m == o.end)
        && l.show == o.show && l.additive == o.additive && l.blend_mode == o.blend_mode && l.hole == hole
}

/// Whether a layer in place composites the same over `both`: its target covers them along every
/// shifted axis, with no hole and its clip whole there.
fn layer_covers(scene: &Scene<'_>, l: &super::bin::Layer, both: [f32; 4], dx: i32, dy: i32) -> bool {
    if !matches!(l.show, Show::Render | Show::InlineCutout(_)) { return true; }
    let b = l.bounds.map(|v| v as f32);
    let begin = &scene.instances[l.begin as usize];
    let c = Clip::of_stops(begin, begin.layer_fade_stops().unwrap_or(scene.fade_stops));
    l.hole[3] <= 0.0
        && (dx == 0 || (b[0] <= both[0] && b[2] >= both[2] && clip_axis_alike(&c, both, true)))
        && (dy == 0 || (b[1] <= both[1] && b[3] >= both[3] && clip_axis_alike(&c, both, false)))
}

/// Maximum corner reach along either axis, matching `shade::sd_rounded` / `sd_continuous`
/// (`CONTINUOUS_K * (-r).min(m)` for negative continuous radii, `r.min(m)` for circular radii).
fn corner_reach(i: &Instance) -> f32 {
    let m = (i.rect[2] * 0.5).min(i.rect[3] * 0.5).max(0.0);
    i.radii.iter().fold(0.0f32, |acc, &r| {
        acc.max(if r < 0.0 { corner_extent(-(-r).min(m)) } else { r.min(m) })
    })
}

/// Whether an instance in place draws every row of `r` alike: a box or a shadow whose rows
/// there are all in its straight middle, far enough from its top and bottom edges and corners
/// that what it draws depends on x alone, inside a clip that cuts them alike.
pub(super) fn rows_alike(i: &Instance, r: [f32; 4], dither: bool) -> bool {
    let (top, bottom) = (r[1] + 0.5, r[3] - 0.5);
    let middle = |margin: f32| top >= i.rect[1] + margin && bottom <= i.rect[1] + i.rect[3] - margin;
    let reach = corner_reach(i);
    let alike = match i.kind() {
        Some(Kind::Rect) => i.uv[2] >= 0.0 && !has_sides(i) && !is_slanted(i) && middle(reach + 4.0 * (i.params[0].max(0.0) + i.params[2].max(shader_consts::SOFT_MIN)) + 4.0),
        Some(Kind::Shadow) => !(dither && is_dithered(i, Some(Kind::Shadow))) && i.uv[2] <= 0.0 && middle(reach + shader_consts::SHADOW_INSIDE_SIGMA * i.params[2].max(shader_consts::SHADOW_MIN_SIGMA) + 1.0),
        Some(
            Kind::Glyph | Kind::Inset | Kind::Gradient | Kind::Segment | Kind::Triangle
            | Kind::Image | Kind::Layer | Kind::LayerEnd | Kind::Dashed | Kind::Radial
            | Kind::Effect | Kind::BackdropBlur,
        ) | None => false,
    };
    alike && clip_axis_alike(&Clip::of(i), r, false)
}

/// Whether an instance in place draws every column of `r` alike: a box whose columns there are all
/// in its straight middle, far enough from its left and right edges and corners that what it draws
/// depends on y alone, inside a clip that cuts them alike.
fn cols_alike(i: &Instance, r: [f32; 4]) -> bool {
    let (left, right) = (r[0] + 0.5, r[2] - 0.5);
    let reach = corner_reach(i);
    let margin = reach + 4.0 * (i.params[0].max(0.0) + i.params[2].max(shader_consts::SOFT_MIN)) + 4.0;
    matches!(i.kind(), Some(Kind::Rect)) && i.uv[2] >= 0.0 && !has_sides(i) && !is_slanted(i)
        && left >= i.rect[0] + margin && right <= i.rect[0] + i.rect[2] - margin
        && clip_axis_alike(&Clip::of(i), r, true)
}

/// Whether `clip` cuts every row (`horiz == false`) or column (`horiz == true`) of `r` alike:
/// all pixels lie past that axis's edges, fades, and rounded-corner bands.
fn clip_axis_alike(c: &Clip, r: [f32; 4], horiz: bool) -> bool {
    let inset = c.inset();
    let (lo_i, hi_i) = if horiz { (0, 2) } else { (1, 3) };
    let (mut lo, mut hi) = (inset[lo_i], inset[hi_i]);
    if let Some(radii) = c.radii {
        let solid = Solid { edges: c.rect, radii, inset: 0.5 };
        let (a, b) = if horiz { solid.h_bands() } else { solid.bands() };
        (lo, hi) = (lo.max(a + 1.0), hi.max(b + 1.0));
    }
    r[lo_i] + 0.5 >= c.rect[lo_i] + lo && r[hi_i] - 0.5 <= c.rect[hi_i] - hi
}

/// Whether a box in place paints one colour over all of `r`.
fn flat_over(i: &Instance, r: [f32; 4]) -> bool {
    i.kind() == Some(Kind::Rect) && interior(i).is_some_and(|s| covers(Some(&s), &Clip::of(i), r))
}

#[cfg(test)]
#[path = "scroll_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "scroll_2d_tests.rs"]
mod tests_2d;
