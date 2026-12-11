//! Scrolling by moving pixels: when a frame's content moved by a whole number of pixels inside a
//! clip that stayed put (a scroll view), the rows of the buffer that hold it are moved by that
//! much, and only the tiles that came out different repaint (the strip that scrolled in, and
//! anything that didn't move with the content).
//!
//! A tile counts as moved only if what draws there is, instance for instance and in order,
//! what drew `dy` rows away last frame: each the same bytes but for every point it places moved
//! by `dy` (`Instance::translate_geometry`: its rect, and a segment's ends, a wrapped image's
//! placement, an outline glyph's pen, a hole's centre), and its clip's, or a clip that stayed
//! put and is whole over both places; or the same bytes where it paints one colour over both
//! places. Those draw the same pixels `dy` rows away.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::Scene;
use super::bin::{Bins, Show, Solid, TILE_H, TILE_W, covers, cut, interior};
use super::image_stamps::ImageStamps;
use super::shade::{Clip, has_sides, is_slanted};
use crate::render::instance::shader_consts;
use crate::render::{INSTANCE_WORDS, Instance, Kind, word};

/// What the last frame drew, kept for the next frame's comparison.
pub(super) struct Prev {
    pub instances: Vec<Instance>,
    pub bins: Bins,
    /// Sorted `(instance_index, texel_hash)` pairs for `Kind::Image` instances in `instances`,
    /// hashed from the atlas texels sampled on that frame.
    pub image_hashes: Vec<(u32, u64)>,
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

/// Rows `rect` of the new frame come from `dy` rows up of the old buffer (down when negative);
/// `clean[t]` says tile `t` needs nothing more.
pub(super) struct Shift<'a> {
    pub rect: [u32; 4],
    pub dy: i32,
    pub clean: &'a [bool],
}

/// Reusable scratch buffers for [`plan`], retained on [`CpuPainter`](super::CpuPainter) so
/// steady scrolling frames avoid per-frame allocations and release memory on trim/rest.
#[derive(Default)]
pub(super) struct ScrollScratch {
    by_key: Vec<(u64, u32)>,
    votes: Vec<((i32, [u32; 4]), u32)>,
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
            + self.votes.capacity() * std::mem::size_of::<((i32, [u32; 4]), u32)>()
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
pub(crate) struct ScrollBlit {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub width: u32,
    pub height: u32,
}

impl ScrollBlit {
    /// Source rectangle `[x0, y0, x1, y1)` strictly inside the target surface.
    pub(crate) const fn src_rect(self) -> [u32; 4] {
        [self.src_x, self.src_y, self.src_x + self.width, self.src_y + self.height]
    }

    /// Destination rectangle `[x0, y0, x1, y1)` strictly inside the target surface.
    pub(crate) const fn dst_rect(self) -> [u32; 4] {
        [self.dst_x, self.dst_y, self.dst_x + self.width, self.dst_y + self.height]
    }

    /// Whether this self-copy is non-empty, moves vertically (`src_y != dst_y`), and keeps both
    /// source and destination rectangles strictly inside `size`.
    pub(crate) const fn is_valid_for(self, size: (u32, u32)) -> bool {
        match (
            self.src_x.checked_add(self.width),
            self.src_y.checked_add(self.height),
            self.dst_x.checked_add(self.width),
            self.dst_y.checked_add(self.height),
        ) {
            (Some(src_x1), Some(src_y1), Some(dst_x1), Some(dst_y1)) => {
                self.width > 0
                    && self.height > 0
                    && self.src_x == self.dst_x
                    && self.src_y != self.dst_y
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
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)),
    allow(dead_code)
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UploadPlan<'a> {
    pub blit: Option<ScrollBlit>,
    pub uploads: &'a [[u32; 4]],
    pub present_rects: &'a [[u32; 4]],
}

/// Validates `scrolled` against a `size` surface and turns it into source/destination copy bounds.
pub(super) fn blit_for(scrolled: Option<([u32; 4], i32)>, size: (u32, u32)) -> Option<ScrollBlit> {
    let ([x0, y0, x1, y1], dy) = scrolled?;
    if dy == 0 || x1 <= x0 || y1 <= y0 || x1 > size.0 || y1 > size.1 {
        return None;
    }
    let src_y0 = i64::from(y0) - i64::from(dy);
    let src_y1 = i64::from(y1) - i64::from(dy);
    if src_y0 < 0 || src_y1 > i64::from(size.1) {
        return None;
    }
    let blit = ScrollBlit {
        src_x: x0,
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
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)),
    allow(dead_code)
)]
pub(super) fn rects_within_bounds(rects: &[[u32; 4]], size: (u32, u32)) -> bool {
    rects.iter().all(|&[x0, y0, x1, y1]| x0 <= x1 && x1 <= size.0 && y0 <= y1 && y1 <= size.1)
}

/// Whether any backdrop blur's sampled region (including its 1 px bilinear border) overlaps the
/// source or destination rectangle of `blit`.
pub(super) fn blur_overlaps_blit(blurs: &[(u32, super::backdrop::Record)], blit: ScrollBlit) -> bool {
    let src = blit.src_rect();
    let dst = blit.dst_rect();
    blurs.iter().any(|(_, rec)| {
        let bx0 = (rec.region[0].floor().max(0.0) as u32).saturating_sub(1);
        let by0 = (rec.region[1].floor().max(0.0) as u32).saturating_sub(1);
        let bx1 = (rec.region[2].ceil().max(0.0) as u32).saturating_add(1);
        let by1 = (rec.region[3].ceil().max(0.0) as u32).saturating_add(1);
        let overlaps = |r: [u32; 4]| bx0 < r[2] && bx1 > r[0] && by0 < r[3] && by1 > r[1];
        overlaps(src) || overlaps(dst)
    })
}

fn words(i: &Instance) -> &[u32; INSTANCE_WORDS] { bytemuck::cast_ref(i) }

/// An instance's bytes with every y-coordinate moved by a vertical scroll left out.
fn key(i: &Instance) -> u64 {
    let skip = (1u32 << word::RECT_Y) | (1u32 << word::CLIP_Y0) | (1u32 << word::CLIP_Y1) | i.points().y_words_mask();
    let mut h = 0u64;
    for (k, &w) in words(i).iter().enumerate() {
        if (skip >> k) & 1 != 0 { continue; }
        h = (h.rotate_left(5) ^ u64::from(w)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h
}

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

/// The shift that explains this frame, if one does: the whole-pixel `dy` most of the moved
/// instances agree on, inside the clip they share.
pub(super) fn plan<'a>(
    prev: &Prev,
    scene: &Scene<'_>,
    bins: &Bins,
    stamps: &ImageStamps,
    exec: &dyn super::raster::Exec,
    scratch: &'a mut ScrollScratch,
) -> Option<Shift<'a>> {
    scratch.used_since_trim = true;
    let old = &prev.instances;
    let voter = |i: &Instance| matches!(i.kind(), Some(Kind::Glyph | Kind::Rect));
    // The old voters by key, sorted: those with one key are a run.
    scratch.by_key.clear();
    scratch.by_key.extend(
        old.iter().enumerate().filter(|(_, i)| voter(i)).map(|(m, i)| (key(i), m as u32)),
    );
    scratch.peak_by_key = scratch.peak_by_key.max(scratch.by_key.len());
    scratch.by_key.sort_unstable();
    // Votes for (dy, the clip the content stayed inside); a frame has a handful of each.
    scratch.votes.clear();
    for i in scene.instances.iter().filter(|i| voter(i)) {
        let k = key(i);
        let at = scratch.by_key.partition_point(|e| e.0 < k);
        // One vote each, for the smallest move that explains it: repeated glyphs (a column of
        // the same letter in code) match other lines too, and staying put (0) beats them.
        let dy = scratch.by_key[at..]
            .iter()
            .take_while(|e| e.0 == k)
            .map(|e| &old[e.1 as usize])
            .filter(|o| i.clip == o.clip)
            .filter_map(|o| {
                let dy = i.rect[1] - o.rect[1];
                (dy.fract() == 0.0 && dy.abs() < scene.size.1 as f32 && moved_by(i, o, dy as i32))
                    .then_some(dy)
            })
            .min_by(|a, b| a.abs().total_cmp(&b.abs()));
        let Some(dy) = dy else { continue };
        let vote = (dy as i32, i.clip.map(f32::to_bits));
        match scratch.votes.iter_mut().find(|v| v.0 == vote) {
            Some(v) => v.1 += 1,
            None => scratch.votes.push((vote, 1)),
        }
    }
    scratch.peak_votes = scratch.peak_votes.max(scratch.votes.len());
    // The move most agree on, if more in its clip moved by it than stayed put.
    let &((dy, clip_bits), count) =
        scratch.votes.iter().filter(|v| v.0.0 != 0).max_by_key(|v| v.1)?;
    if count < 8 || scratch.votes.iter().any(|v| v.0 == (0, clip_bits) && v.1 >= count) {
        return None;
    }
    let clip = clip_bits.map(f32::from_bits);
    // Rows whose centres are where the clip is whole, now and `dy` rows back.
    let c = Clip::of(&Instance { clip, ..bytemuck::Zeroable::zeroed() });
    let inset = c.inset();
    let (w, h) = (scene.size.0 as f32, scene.size.1 as f32);
    let whole = [
        (clip[0] + inset[0]).max(0.0),
        (clip[1] + inset[1]).max(0.0),
        (clip[2] - inset[2]).min(w),
        (clip[3] - inset[3]).min(h),
    ];
    let y0 = whole[1].max(whole[1] + dy as f32);
    let y1 = whole[3].min(whole[3] + dy as f32);
    let rect = [
        (whole[0] - 0.5).ceil().max(0.0) as u32,
        (y0 - 0.5).ceil().max(0.0) as u32,
        ((whole[2] - 0.5).floor() + 1.0).max(0.0) as u32,
        ((y1 - 0.5).floor() + 1.0).max(0.0) as u32,
    ];
    if rect[2] <= rect[0] || rect[3] <= rect[1] {
        return None;
    }
    // A backdrop blur's pixels never move: its record is in place in the old tiles that held it,
    // so no tile drawn from them counts as moved.
    if prev.bins.cols != bins.cols {
        return None;
    }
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
        for a in &mut scratch.clean_atomic {
            *a.get_mut() = false;
        }
        scratch.clean_atomic.resize_with(tile_count, || AtomicBool::new(false));
    } else {
        scratch.clean_atomic.truncate(tile_count);
        for a in &mut scratch.clean_atomic {
            *a.get_mut() = false;
        }
    }
    let clean_atomic: &[AtomicBool] = &scratch.clean_atomic;
    let next = AtomicU32::new(0);
    exec.run(&|| loop {
        let ty = next.fetch_add(1, Ordering::Relaxed);
        if ty >= bins.rows { break; }
        for tx in 0..bins.cols {
            let t = (ty * bins.cols + tx) as usize;
            let r = [
                tx * TILE_W,
                ty * TILE_H,
                ((tx + 1) * TILE_W).min(scene.size.0),
                ((ty + 1) * TILE_H).min(scene.size.1),
            ];
            if !bins.quiet[t] && tile_moved(prev, scene, bins, stamps, new_images, t, r, dy) {
                clean_atomic[t].store(true, Ordering::Relaxed);
            }
        }
    });
    scratch.clean_bool.clear();
    scratch.clean_bool.extend(scratch.clean_atomic.iter_mut().map(|a| *a.get_mut()));
    Some(Shift { rect, dy, clean: &scratch.clean_bool })
}

/// Whether tile `t` (pixels `r`) draws what the old frame drew `dy` rows back.
#[allow(clippy::too_many_arguments)]
fn tile_moved(
    prev: &Prev,
    scene: &Scene<'_>,
    bins: &Bins,
    stamps: &ImageStamps,
    new_images: &[(u32, u64)],
    t: usize,
    r: [u32; 4],
    dy: i32,
) -> bool {
    let back = [r[0] as i32, r[1] as i32 - dy, r[2] as i32, r[3] as i32 - dy];
    if back[1] < 0 || back[3] > scene.size.1 as i32 { return false; }
    let ob = &prev.bins;
    // What drew over the old rows: the old tiles that held them (one, or two when `dy` isn't a
    // whole number of tiles), each in painter order, merged, those reaching the rows kept.
    let (tx, oty) = (r[0] / TILE_W, back[1] as u32 / TILE_H);
    let upper = ob.tile((oty * ob.cols + tx) as usize);
    let lower = if (back[3] as u32).div_ceil(TILE_H) > oty + 1 && oty + 1 < ob.rows { ob.tile(((oty + 1) * ob.cols + tx) as usize) } else { &[] };
    let reaches = |m: u32| {
        let b = ob.bounds[m as usize];
        b[0] < back[2] && b[2] > back[0] && b[1] < back[3] && b[3] > back[1]
    };
    let (mut a, mut b) = (0, 0);
    let mut olds = std::iter::from_fn(|| loop {
        let m = match (upper.get(a), lower.get(b)) {
            (Some(&x), Some(&y)) if x == y => { a += 1; b += 1; x }
            (Some(&x), Some(&y)) if x < y => { a += 1; x }
            (_, Some(&y)) => { b += 1; y }
            (Some(&x), None) => { a += 1; x }
            (None, None) => return None,
        };
        if reaches(m) { return Some(m); }
    });
    let both = [r[0] as f32, r[1].min(back[1] as u32) as f32, r[2] as f32, r[3].max(back[3] as u32) as f32];
    let tile = [r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32];
    let matches = |n: u32, m: u32| {
        let new_r = cut(bins.bounds[n as usize], tile);
        let old_r = cut(prev.bins.bounds[m as usize], back);
        new_r == [old_r[0], old_r[1] + dy, old_r[2], old_r[3] + dy] && same(scene, bins, prev, stamps, new_images, n, m, dy, both)
    };
    let mut news = bins.tile(t).iter().copied();
    // When tile `t` starts with an opaque box covering all of `r`, `Bins` culled everything
    // before it; if `back` straddles an old tile that box didn't cover whole, `olds` still
    // carries those occluded instances ahead of it, so skip to the matching opaque box in `TOP`.
    if bins.covered[t] {
        let Some(n0) = news.next() else { return false };
        if !olds.any(|m| prev.bins.within[m as usize] == super::bin::TOP && matches(n0, m)) {
            return false;
        }
    }
    news.all(|n| olds.next().is_some_and(|m| matches(n, m))) && olds.next().is_none()
}

/// Whether new instance `n` draws over the tile what old instance `m` drew `dy` rows back:
/// moved with the content, or one colour over `both` (the tile and its old place together).
#[allow(clippy::too_many_arguments)]
fn same(
    scene: &Scene<'_>,
    bins: &Bins,
    prev: &Prev,
    stamps: &ImageStamps,
    new_images: &[(u32, u64)],
    n: u32,
    m: u32,
    dy: i32,
    both: [f32; 4],
) -> bool {
    let (a, b) = (&scene.instances[n as usize], &prev.instances[m as usize]);
    let (wa, wb) = (words(a), words(b));
    let kind = a.kind();
    if !movable(kind) { return false; }
    let marker = matches!(kind, Some(Kind::Layer | Kind::LayerEnd));
    // A turned or cached layer's end composites an offscreen buffer whose source coordinates do
    // not live in the `LayerEnd` marker bytes.
    if marker && (bins.scope.get(&n).is_some_and(|&p| bins.layers[p as usize].turn.is_some() || bins.layers[p as usize].cache_ref.is_some())
        || prev.bins.scope.get(&m).is_some_and(|&q| prev.bins.layers[q as usize].turn.is_some() || prev.bins.layers[q as usize].cache_ref.is_some())) { return false; }
    if wa == wb {
        // In place: it must look the same everywhere it reaches over both.
        return if marker { layer_same(bins, prev, n, m, 0) && layer_covers(scene, bins, n, both) } else { flat_over(a, both) || rows_alike(a, both) };
    }
    if !moved_by(a, b, dy) { return false; }
    // An animated or mutated image rewrites texels in place at unchanged atlas UVs, so never treat
    // a scrolled `Kind::Image` as unchanged unless its page stamp is unchanged or its sampled
    // atlas texels match the prior frame.
    if kind == Some(Kind::Image)
        && stamps.page_changed(scene, a)
        && !image_same(prev, new_images, n, m)
    {
        return false;
    }
    // Its clip moved with it, or stayed put and cuts every row over both places alike.
    let clip_moved = a.clip[1] == b.clip[1] + dy as f32 && a.clip[3] == b.clip[3] + dy as f32;
    let clip_kept = a.clip[1] == b.clip[1] && a.clip[3] == b.clip[3] && clip_rows_alike(&Clip::of(a), both);
    if !clip_moved && !clip_kept { return false; }
    !marker || layer_same(bins, prev, n, m, dy)
}

/// Whether `a` is `b` with every point it places moved down `dy` rows (its clip aside), bit
/// for bit.
fn moved_by(a: &Instance, b: &Instance, dy: i32) -> bool {
    let mut shifted = *b;
    shifted.translate_geometry(0.0, dy as f32);
    let (wa, ws) = (words(a), words(&shifted));
    a.rect[1] == b.rect[1] + dy as f32 && (0..INSTANCE_WORDS).all(|k| k == word::CLIP_Y0 || k == word::CLIP_Y1 || wa[k] == ws[k])
}

/// Whether the layer plans of markers `n` (new) and `m` (old) are the same `dy` rows apart.
fn layer_same(bins: &Bins, prev: &Prev, n: u32, m: u32, dy: i32) -> bool {
    let (Some(&p), Some(&q)) = (bins.scope.get(&n), prev.bins.scope.get(&m)) else { return false };
    let (l, o) = (&bins.layers[p as usize], &prev.bins.layers[q as usize]);
    // A hole moves with its layer (`Instance::points`).
    let hole = if o.hole[3] > 0.0 { [o.hole[0], o.hole[1] + dy as f32, o.hole[2], o.hole[3]] } else { o.hole };
    l.show == o.show && l.additive == o.additive && l.hole == hole
        && l.bounds == [o.bounds[0], o.bounds[1] + dy, o.bounds[2], o.bounds[3] + dy]
}

/// Whether a layer in place composites the same over `both`: its target covers them, with no
/// hole and its clip whole there.
fn layer_covers(scene: &Scene<'_>, bins: &Bins, n: u32, both: [f32; 4]) -> bool {
    let Some(&p) = bins.scope.get(&n) else { return false };
    let l = &bins.layers[p as usize];
    if l.show != Show::Render { return true; }
    let b = l.bounds.map(|v| v as f32);
    let begin = &scene.instances[l.begin as usize];
    l.hole[3] <= 0.0 && b[1] <= both[1] && b[3] >= both[3] && clip_rows_alike(&Clip::of(begin), both)
}

/// Whether an instance in place draws every row of `r` alike: a box or a shadow whose rows
/// there are all in its straight middle, far enough from its top and bottom edges and corners
/// that what it draws depends on x alone, inside a clip that cuts them alike.
fn rows_alike(i: &Instance, r: [f32; 4]) -> bool {
    let (top, bottom) = (r[1] + 0.5, r[3] - 0.5);
    let middle = |margin: f32| top >= i.rect[1] + margin && bottom <= i.rect[1] + i.rect[3] - margin;
    let reach = i.radii.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let alike = match i.kind() {
        // `sd_rounded` there is `|x| - half width`, or deep inside past the border's reach.
        Some(Kind::Rect) => !has_sides(i) && !is_slanted(i) && middle(reach + 4.0 * (i.params[0].max(0.0) + i.params[2].max(shader_consts::SOFT_MIN)) + 4.0),
        // `shadow_row`'s samples and its interior test are the same on every row there.
        Some(Kind::Shadow) => i.uv[2] <= 0.0 && {
            let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
            let corner = reach.min(half[0].min(half[1]));
            middle(corner + shader_consts::SHADOW_INSIDE_SIGMA * i.params[2].max(shader_consts::SHADOW_MIN_SIGMA) + 1.0)
        },
        Some(
            Kind::Glyph | Kind::Inset | Kind::Gradient | Kind::Segment | Kind::Triangle
            | Kind::Image | Kind::Layer | Kind::LayerEnd | Kind::Dashed | Kind::Radial
            | Kind::Effect | Kind::BackdropBlur,
        ) | None => false,
    };
    alike && clip_rows_alike(&Clip::of(i), r)
}

/// Whether `clip` cuts every row of `r` alike: they're all where its top and bottom edges, their
/// fades and its corners don't reach.
fn clip_rows_alike(c: &Clip, r: [f32; 4]) -> bool {
    let inset = c.inset();
    let (mut top, mut bottom) = (inset[1], inset[3]);
    if let Some(radii) = c.radii {
        let (t, b) = Solid { edges: c.rect, radii, inset: 0.5 }.bands();
        (top, bottom) = (top.max(t + 1.0), bottom.max(b + 1.0));
    }
    r[1] + 0.5 >= c.rect[1] + top && r[3] - 0.5 <= c.rect[3] - bottom
}

/// Whether a box in place paints one colour over all of `r`.
fn flat_over(i: &Instance, r: [f32; 4]) -> bool {
    i.kind() == Some(Kind::Rect) && interior(i).is_some_and(|s| covers(Some(&s), &Clip::of(i), r))
}

#[cfg(test)]
#[path = "scroll_tests.rs"]
mod tests;
