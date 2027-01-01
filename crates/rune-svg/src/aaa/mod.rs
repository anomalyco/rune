//! Skia's analytic anti-aliasing scan converter, which Chromium's raster fills an icon's path
//! with (anything its rect op doesn't take: more than one subpath, a polyline, a curve), ported
//! step for step from `SkScan_AAAPath.cpp`, `SkAnalyticEdge.cpp` and `SkEdgeBuilder.cpp` so its
//! pixels come out as Chromium's do. Its coverage is the path's area once every edge end is
//! snapped to a quarter pixel in y (a curve's mid points to a whole pixel where it runs steeply),
//! computed in 16.16 fixed point with Skia's own shortcuts: x snapped to 1/16 inside a row,
//! triangles to 5 bits, a pixel two edges cross in one row set rather than added. Masks up to 32
//! pixels wide and 1024 in all take Skia's mask blitter; larger ones its run blitter, which pins
//! alphas within 8 of 0 or 255.
//!
//! Paths within `|coord| <= 8191` and `4096 × 4096` bounds take the unclipped fast path directly;
//! larger or off-screen paths are clipped in `f64` to padded viewport tiles ([`clip`]) with
//! left-boundary winding preserved before fixed-point conversion. What's left out: the convex
//! walk (Skia takes it for a path it knows is convex; an icon's stroked outline or multi-part fill
//! never is).

mod accum;
mod blit;
mod clip;
#[cfg(test)]
mod clip_tests;
mod edge;
mod flatten;
mod raster;
#[cfg(test)]
mod raster_tests;
mod scan;
#[cfg(test)]
mod scan_tests;

pub use crate::geom::{Cap, Command, Fill, Format, Join, Origin, Placement, Point, Transform, Vector};
pub use raster::{Mask, Scratch, Style};

use crate::path_stroke::PathBuf as Path;

use blit::{RowScratch, blit_trapezoid_row, fixed_to_alpha};
use edge::{ACCURACY, Edge, EdgeList, Fixed, MAX, ONE, build_edges_into, ceil_to_fixed, ceil_to_int, floor_to_int};

/// Maximum inline mask size (`32 × 32` pixels plus leading and trailing sentinel bytes) kept on
/// the stack before spilling to [`AaaFillScratch::mask`].
const STACK_MASK_BYTES: usize = 32 * 32 + 2;
/// Maximum edge count whose sort-index buffer stays on the stack before spilling to
/// [`AaaFillScratch::order`].
const STACK_EDGE_ORDER: usize = 128;

/// Reusable scratch storage for Skia-matched AAA path fills ([`fill_bounded`]).
#[derive(Default, Debug)]
struct AaaFillScratch {
    edges: Vec<Edge>,
    order: Vec<usize>,
    mask: Vec<u8>,
    row: RowScratch,
}

impl AaaFillScratch {
    fn clear(&mut self) {
        self.edges.clear();
        self.order.clear();
        self.mask.clear();
        self.row.clear();
    }

    fn heap_bytes(&self) -> usize {
        self.edges
            .capacity()
            .saturating_mul(std::mem::size_of::<Edge>())
            .saturating_add(self.order.capacity().saturating_mul(std::mem::size_of::<usize>()))
            .saturating_add(self.mask.capacity())
            .saturating_add(self.row.heap_bytes())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rule {
    NonZero,
    EvenOdd,
    /// Complement of [`Self::NonZero`] (Skia `kInverseWinding`).
    InverseNonZero,
    /// Complement of [`Self::EvenOdd`] (Skia `kInverseEvenOdd`).
    InverseEvenOdd,
}

impl Rule {
    /// Returns `true` for [`Self::InverseNonZero`] and [`Self::InverseEvenOdd`].
    #[inline]
    pub const fn is_inverse(self) -> bool {
        matches!(self, Self::InverseNonZero | Self::InverseEvenOdd)
    }

    /// Strips the inverse bit, returning [`Self::NonZero`] or [`Self::EvenOdd`].
    #[inline]
    pub const fn non_inverse(self) -> Self {
        match self {
            Self::NonZero | Self::InverseNonZero => Self::NonZero,
            Self::EvenOdd | Self::InverseEvenOdd => Self::EvenOdd,
        }
    }

    /// Toggles between normal and inverse forms of the same winding rule.
    #[inline]
    pub const fn inverted(self) -> Self {
        match self {
            Self::NonZero => Self::InverseNonZero,
            Self::EvenOdd => Self::InverseEvenOdd,
            Self::InverseNonZero => Self::NonZero,
            Self::InverseEvenOdd => Self::EvenOdd,
        }
    }
}

/// Covers `out` (`w` × `h`, row-major, cleared first) with `path` in device pixels.
pub fn fill(path: &Path, rule: Rule, w: usize, h: usize, out: &mut [u8]) {
    out.fill(0);
    let _ = fill_bounded(path, rule, w, h, out);
}

/// Maximum absolute device-pixel coordinate accepted by [`fill_bounded`]'s unclipped fast path.
///
/// `edge::fdot6_to_fixed(edge::to_fdot6(v, ACCURACY))` shifts coordinates left by
/// `6 + ACCURACY + 10 = 18` bits into `i32`, so `|v| >= 8192` overflows 32-bit fixed point.
pub(crate) const MAX_AAA_COORD: f32 = 8191.0;

/// Covers only the clipped bounding rectangle `[x0, y0, x1, y1]` of `path` inside `out`
/// (`w` × `h`, row-major) without clearing or touching pixels outside that rectangle.
/// Returns `Some([x0, y0, x1, y1])` when at least one clipped pixel region was written.
pub fn fill_bounded(path: &Path, rule: Rule, w: usize, h: usize, out: &mut [u8]) -> Option<[u32; 4]> {
    let mut local = AaaFillScratch::default();
    fill_bounded_impl(path, rule, w, h, &mut local, false, FillOut::Strided(out))
}

/// Like [`fill_bounded`], reusing caller-owned `scratch` buffers across repeated path fills.
#[cfg(any(feature = "svg", test))]
pub(crate) fn fill_bounded_with_scratch(
    path: &Path,
    rule: Rule,
    w: usize,
    h: usize,
    scratch: &mut Scratch,
    out: &mut [u8],
) -> Option<[u32; 4]> {
    fill_bounded_impl(path, rule, w, h, &mut scratch.aaa_fill, true, FillOut::Strided(out))
}

/// Like [`fill_bounded_with_scratch`], writing tightly packed `(x1 - x0) * (y1 - y0)` row-major
/// coverage bytes at the start of `out` (growing `out` only when shorter than the tight rectangle).
/// Leaves `out` untouched on `None` and overwrites every byte of `out[..cw * ch]` on `Some`.
#[cfg(any(feature = "svg", test))]
pub(crate) fn fill_tight_with_scratch(
    path: &Path,
    rule: Rule,
    w: usize,
    h: usize,
    scratch: &mut Scratch,
    out: &mut Vec<u8>,
) -> Option<[u32; 4]> {
    fill_bounded_impl(path, rule, w, h, &mut scratch.aaa_fill, true, FillOut::Tight(out))
}

enum FillOut<'a> {
    Strided(&'a mut [u8]),
    #[cfg(any(feature = "svg", test))]
    Tight(&'a mut Vec<u8>),
}

fn fill_bounded_impl(
    path: &Path,
    rule: Rule,
    w: usize,
    h: usize,
    scratch: &mut AaaFillScratch,
    reuse_edges: bool,
    out: FillOut<'_>,
) -> Option<[u32; 4]> {
    if w == 0 || h == 0 {
        return None;
    }
    let needed = w.checked_mul(h)?;
    let short = match &out {
        FillOut::Strided(buf) => buf.len() < needed,
        #[cfg(any(feature = "svg", test))]
        FillOut::Tight(_) => false,
    };
    if short {
        return None;
    }
    let b = path.bounds();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (b.left(), b.top(), b.right(), b.bottom());
    if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
        return None;
    }
    let mut needs_clip = min_x.abs() > MAX_AAA_COORD
        || min_y.abs() > MAX_AAA_COORD
        || max_x.abs() > MAX_AAA_COORD
        || max_y.abs() > MAX_AAA_COORD;
    for p in path.points() {
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        if p.x.abs() > MAX_AAA_COORD || p.y.abs() > MAX_AAA_COORD {
            needs_clip = true;
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
    }
    if rule.is_inverse() {
        let w_u32 = u32::try_from(w).ok()?;
        let h_u32 = u32::try_from(h).ok()?;
        let buf: &mut [u8] = match out {
            FillOut::Strided(buf) => &mut buf[..needed],
            #[cfg(any(feature = "svg", test))]
            FillOut::Tight(buf) => {
                if buf.len() < needed {
                    buf.resize(needed, 0);
                }
                &mut buf[..needed]
            }
        };
        buf.fill(0);
        let _ = fill_bounded_impl(path, rule.non_inverse(), w, h, scratch, reuse_edges, FillOut::Strided(buf));
        for px in buf.iter_mut() {
            *px = 255 - *px;
        }
        return Some([0, 0, w_u32, h_u32]);
    }
    let (fx0, fy0, fx1, fy1) = (
        f64::from(min_x).floor(),
        f64::from(min_y).floor(),
        f64::from(max_x).ceil(),
        f64::from(max_y).ceil(),
    );
    let w_i32 = w.min(i32::MAX as usize) as i32;
    let h_i32 = h.min(i32::MAX as usize) as i32;
    let clip = [
        fx0.clamp(0.0, f64::from(w_i32)) as i32,
        fy0.clamp(0.0, f64::from(h_i32)) as i32,
        fx1.clamp(0.0, f64::from(w_i32)) as i32,
        fy1.clamp(0.0, f64::from(h_i32)) as i32,
    ];
    if clip[2] <= clip[0] || clip[3] <= clip[1] {
        return None;
    }
    if needs_clip || fx1 - fx0 > 4096.0 || fy1 - fy0 > 4096.0 {
        return fill_clipped_impl(path, rule, w, clip, scratch, reuse_edges, out);
    }
    let ir = [fx0 as i32, fy0 as i32, fx1 as i32, fy1 as i32];
    let mut edges = if reuse_edges {
        EdgeList::Borrowed(&mut scratch.edges)
    } else {
        EdgeList::new_stack()
    };
    build_edges_into(path, &mut edges);
    if edges.len() <= 2 {
        return None;
    }
    // Skia's mask blitter takes a region up to 32 wide and 1024 in all; its run blitter the rest.
    let (cw, ch) = (clip[2] - clip[0], clip[3] - clip[1]);
    let masked = cw <= 32 && ((cw + 3) & !3) * ch <= 1024;
    // Over the whole path, not just the canvas: Skia clips its edges to the canvas first, which
    // leaves the cover inside it as it was. Rows `iw` apart with a spare byte before the first
    // and after the last, as Skia's mask is: a write a pixel past a row's end lands on the next
    // row's first.
    let (iw, ih) = (ir[2].saturating_sub(ir[0]), ir[3].saturating_sub(ir[1]));
    if iw <= 0 || ih <= 0 || iw > 4096 || ih > 4096 || (iw as u64) * (ih as u64) > 4096 * 4096 {
        return None;
    }
    let mask_len = (iw as usize).checked_mul(ih as usize)?.checked_add(2)?;
    let mut mask_stack = [0u8; STACK_MASK_BYTES];
    let mask_data: &mut [u8] = if mask_len <= STACK_MASK_BYTES {
        &mut mask_stack[..mask_len]
    } else {
        scratch.mask.clear();
        scratch.mask.resize(mask_len, 0);
        &mut scratch.mask[..mask_len]
    };
    let mut mask = AaaMask { w: iw as usize, left: ir[0], top: ir[1], data: mask_data };
    let edge_slice = edges.as_mut_slice();
    sort_and_link(edge_slice, &mut scratch.order);
    let skip_intersect = path.points().len() > (ch * 2) as usize;
    walk_edges(
        edge_slice,
        rule,
        &mut mask,
        &mut scratch.row,
        ir[1],
        ir[3],
        ir[0] << 16,
        ir[2] << 16,
        skip_intersect,
    );
    let (cw_u, ch_u, iw_u) = (cw as usize, ch as usize, iw as usize);
    let src_x = (clip[0] - ir[0]) as usize;
    let src_y0 = (clip[1] - ir[1]) as usize;
    let (dst, dst_base, dst_stride) = match out {
        FillOut::Strided(buf) => (buf, clip[1] as usize * w + clip[0] as usize, w),
        #[cfg(any(feature = "svg", test))]
        FillOut::Tight(buf) => {
            let tight_len = cw_u.checked_mul(ch_u)?;
            if buf.len() < tight_len {
                buf.resize(tight_len, 0);
            }
            (&mut buf[..tight_len], 0, cw_u)
        }
    };
    for row in 0..ch_u {
        let src_start = 1 + (src_y0 + row) * iw_u + src_x;
        let dst_start = dst_base + row * dst_stride;
        let src_row = &mask.data[src_start..src_start + cw_u];
        let dst_row = &mut dst[dst_start..dst_start + cw_u];
        if masked {
            dst_row.copy_from_slice(src_row);
        } else {
            for (d, &a) in dst_row.iter_mut().zip(src_row) {
                *d = snap_alpha(a);
            }
        }
    }
    Some([clip[0] as u32, clip[1] as u32, clip[2] as u32, clip[3] as u32])
}

/// Rasterizes a non-inverse `path` into `clip = [cx0, cy0, cx1, cy1]` by clipping edges in `f64`
/// to padded `MAX_CLIP_TILE × MAX_CLIP_TILE` tiles before fixed-point conversion.
fn fill_clipped_impl(
    path: &Path,
    rule: Rule,
    w: usize,
    clip: [i32; 4],
    scratch: &mut AaaFillScratch,
    reuse_edges: bool,
    out: FillOut<'_>,
) -> Option<[u32; 4]> {
    let (cw, ch) = (clip[2] - clip[0], clip[3] - clip[1]);
    let masked = cw <= 32 && ((cw + 3) & !3) * ch <= 1024;
    let single_tile = cw <= clip::MAX_CLIP_TILE && ch <= clip::MAX_CLIP_TILE;
    let mut edges = if reuse_edges {
        EdgeList::Borrowed(&mut scratch.edges)
    } else {
        EdgeList::new_stack()
    };
    if single_tile {
        clip::build_clipped_edges_into(path, clip, &mut edges);
        if edges.len() <= 2 {
            return None;
        }
    }
    let (cw_u, ch_u) = (cw as usize, ch as usize);
    let (dst, dst_base, dst_stride) = match out {
        FillOut::Strided(buf) => (buf, clip[1] as usize * w + clip[0] as usize, w),
        #[cfg(any(feature = "svg", test))]
        FillOut::Tight(buf) => {
            let tight_len = cw_u.checked_mul(ch_u)?;
            if buf.len() < tight_len {
                buf.resize(tight_len, 0);
            }
            (&mut buf[..tight_len], 0, cw_u)
        }
    };
    let pad = clip::CLIP_PAD;
    let mut mask_stack = [0u8; STACK_MASK_BYTES];
    let mut ty0 = clip[1];
    while ty0 < clip[3] {
        let ty1 = ty0.saturating_add(clip::MAX_CLIP_TILE).min(clip[3]);
        let th = ty1 - ty0;
        let th_u = th as usize;
        let mut tx0 = clip[0];
        while tx0 < clip[2] {
            let tx1 = tx0.saturating_add(clip::MAX_CLIP_TILE).min(clip[2]);
            let tw = tx1 - tx0;
            let tw_u = tw as usize;
            if !single_tile {
                clip::build_clipped_edges_into(path, [tx0, ty0, tx1, ty1], &mut edges);
            }
            let tile_dst_base =
                dst_base + (ty0 - clip[1]) as usize * dst_stride + (tx0 - clip[0]) as usize;
            if edges.len() <= 2 {
                for row in 0..th_u {
                    let start = tile_dst_base + row * dst_stride;
                    dst[start..start + tw_u].fill(0);
                }
            } else {
                let iw = tw + pad * 2;
                let iw_u = iw as usize;
                let mask_len = iw_u.checked_mul(th_u)?.checked_add(2)?;
                let mask_data: &mut [u8] = if mask_len <= STACK_MASK_BYTES {
                    let slice = &mut mask_stack[..mask_len];
                    slice.fill(0);
                    slice
                } else {
                    scratch.mask.clear();
                    scratch.mask.resize(mask_len, 0);
                    &mut scratch.mask[..mask_len]
                };
                let mut mask = AaaMask { w: iw_u, left: -pad, top: 0, data: mask_data };
                let edge_slice = edges.as_mut_slice();
                sort_and_link(edge_slice, &mut scratch.order);
                let skip_intersect = path.points().len() > (th_u.saturating_mul(2));
                walk_edges(
                    edge_slice,
                    rule,
                    &mut mask,
                    &mut scratch.row,
                    0,
                    th,
                    (-pad) << 16,
                    (tw + pad) << 16,
                    skip_intersect,
                );
                let src_x = pad as usize;
                for row in 0..th_u {
                    let src_start = 1 + row * iw_u + src_x;
                    let dst_start = tile_dst_base + row * dst_stride;
                    let src_row = &mask.data[src_start..src_start + tw_u];
                    let dst_row = &mut dst[dst_start..dst_start + tw_u];
                    if masked {
                        dst_row.copy_from_slice(src_row);
                    } else {
                        for (d, &a) in dst_row.iter_mut().zip(src_row) {
                            *d = snap_alpha(a);
                        }
                    }
                }
            }
            tx0 = tx1;
        }
        ty0 = ty1;
    }
    Some([clip[0] as u32, clip[1] as u32, clip[2] as u32, clip[3] as u32])
}

/// `RunBasedAdditiveBlitter::snapAlpha`.
fn snap_alpha(a: u8) -> u8 {
    if a > 247 {
        255
    } else if a < 8 {
        0
    } else {
        a
    }
}

pub(super) struct AaaMask<'a> {
    pub(super) w: usize,
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) data: &'a mut [u8],
}

impl AaaMask<'_> {
    pub(super) fn at(&mut self, y: i32, x: i32) -> Option<&mut u8> {
        let i = 1 + (y - self.top) as i64 * self.w as i64 + (x - self.left) as i64;
        usize::try_from(i).ok().and_then(|i| self.data.get_mut(i))
    }

    #[inline]
    pub(super) fn span_mut(&mut self, y: i32, x: i32, len: usize) -> &mut [u8] {
        self.span_mut_with_skip(y, x, len).1
    }

    /// Returns `(skip, slice)` matching `self.at(y, x + i)` for `i in 0..len` in flat-buffer
    /// order (preserving Skia's leading/trailing sentinel bytes and cross-row wrap), where `skip`
    /// counts leading negative-offset pixels omitted before `self.data[0]`.
    #[inline]
    pub(super) fn span_mut_with_skip(&mut self, y: i32, x: i32, len: usize) -> (usize, &mut [u8]) {
        if len == 0 {
            return (0, &mut []);
        }
        let dy = i64::from(y) - i64::from(self.top);
        let dx = i64::from(x) - i64::from(self.left);
        let Ok(w) = i64::try_from(self.w) else {
            return (0, &mut []);
        };
        let Some(start) = dy.checked_mul(w).and_then(|row| row.checked_add(dx + 1)) else {
            return (0, &mut []);
        };
        let data_len = self.data.len();
        if start >= 0 {
            let lo = usize::try_from(start).unwrap_or(data_len).min(data_len);
            let hi = lo.saturating_add(len).min(data_len);
            return (0, &mut self.data[lo..hi]);
        }
        let skip = start.unsigned_abs();
        if skip >= len as u64 {
            return (0, &mut []);
        }
        let skip_u = skip as usize;
        let hi = (len - skip_u).min(data_len);
        (skip_u, &mut self.data[..hi])
    }
}

/// Sorts the edges after the sentinels by top, x and slope, and links them between the head
/// (0) and the tail (1).
fn sort_and_link(edges: &mut [Edge], order_buf: &mut Vec<usize>) {
    let count = edges.len().saturating_sub(2);
    if count <= STACK_EDGE_ORDER {
        let mut stack = [0usize; STACK_EDGE_ORDER];
        let order = &mut stack[..count];
        for (i, slot) in order.iter_mut().enumerate() {
            *slot = i + 2;
        }
        sort_and_link_slice(edges, order);
    } else {
        order_buf.clear();
        order_buf.extend(2..edges.len());
        sort_and_link_slice(edges, order_buf);
    }
}

fn sort_and_link_slice(edges: &mut [Edge], order: &mut [usize]) {
    rune_core::sort::small_sort_unstable_by(order, |&a, &b| {
        let (ea, eb) = (&edges[a], &edges[b]);
        (ea.upper_y, ea.x, ea.dx, a) < (eb.upper_y, eb.x, eb.dx, b)
    });
    let mut prev = 0;
    for &i in order.iter() {
        edges[prev].next = i;
        edges[i].prev = prev;
        prev = i;
    }
    edges[prev].next = 1;
    edges[1].prev = prev;
    edges[0].prev = usize::MAX;
    edges[1].next = usize::MAX;
}

fn remove_edge(e: &mut [Edge], i: usize) {
    let (p, n) = (e[i].prev, e[i].next);
    e[p].next = n;
    e[n].prev = p;
}

fn insert_edge_after(e: &mut [Edge], i: usize, after: usize) {
    let n = e[after].next;
    e[i].prev = after;
    e[i].next = n;
    e[n].prev = i;
    e[after].next = i;
}

fn has_prev(e: &[Edge], i: usize) -> bool {
    e[i].prev != usize::MAX
}

fn backward_insert_edge_based_on_x(e: &mut [Edge], i: usize) {
    let x = e[i].x;
    let mut prev = e[i].prev;
    while has_prev(e, prev) && e[prev].x > x {
        prev = e[prev].prev;
    }
    if e[prev].next != i {
        remove_edge(e, i);
        insert_edge_after(e, i, prev);
    }
}

fn backward_insert_start(e: &[Edge], mut prev: usize, x: Fixed) -> usize {
    while has_prev(e, prev) && e[prev].x > x {
        prev = e[prev].prev;
    }
    prev
}

fn update_next_next_y(y: Fixed, next_y: Fixed, nn: &mut Fixed) {
    if y > next_y && y < *nn {
        *nn = y;
    }
}

fn check_intersection(e: &[Edge], i: usize, next_y: Fixed, nn: &mut Fixed) {
    let p = e[i].prev;
    if has_prev(e, p) && e[p].x.wrapping_add(e[p].dx) > e[i].x.wrapping_add(e[i].dx) {
        *nn = next_y + (ONE >> ACCURACY);
    }
}

fn check_intersection_fwd(e: &[Edge], i: usize, next_y: Fixed, nn: &mut Fixed) {
    let n = e[i].next;
    if n != usize::MAX && e[n].next != usize::MAX && e[i].x.wrapping_add(e[i].dx) > e[n].x.wrapping_add(e[n].dx) {
        *nn = next_y + (ONE >> ACCURACY);
    }
}

fn insert_new_edges(e: &mut [Edge], mut new: usize, y: Fixed, nn: &mut Fixed) {
    if e[new].upper_y > y {
        update_next_next_y(e[new].upper_y, y, nn);
        return;
    }
    let prev = e[new].prev;
    if e[prev].x <= e[new].x {
        while e[new].upper_y <= y {
            check_intersection(e, new, y, nn);
            update_next_next_y(e[new].lower_y, y, nn);
            new = e[new].next;
        }
        update_next_next_y(e[new].upper_y, y, nn);
        return;
    }
    let mut start = backward_insert_start(e, prev, e[new].x);
    loop {
        let next = e[new].next;
        let mut placed = false;
        loop {
            if e[start].next == new {
                placed = true;
                break;
            }
            let after = e[start].next;
            if e[after].x >= e[new].x {
                break;
            }
            start = after;
        }
        if !placed {
            remove_edge(e, new);
            insert_edge_after(e, new, start);
        }
        check_intersection(e, new, y, nn);
        check_intersection_fwd(e, new, y, nn);
        update_next_next_y(e[new].lower_y, y, nn);
        start = new;
        new = next;
        if e[new].upper_y > y {
            break;
        }
    }
    update_next_next_y(e[new].upper_y, y, nn);
}

fn edges_too_close(e: &[Edge], prev: usize, next: usize, lower_y: Fixed) -> bool {
    next != usize::MAX && prev != usize::MAX && e[next].upper_y < lower_y && e[prev].x.saturating_add(ONE) >= e[next].x.saturating_sub(e[next].dx.saturating_abs())
}

fn edges_too_close_rite(prev_rite: i32, ul: Fixed, ll: Fixed) -> bool {
    prev_rite > floor_to_int(ul) || prev_rite > floor_to_int(ll)
}

/// `aaa_walk_edges`, for a non-inverse fill into a mask.
#[allow(clippy::too_many_arguments)]
fn walk_edges(
    e: &mut [Edge],
    rule: Rule,
    mask: &mut AaaMask<'_>,
    row_scratch: &mut RowScratch,
    start_y: i32,
    stop_y: i32,
    left_clip: Fixed,
    right_clip: Fixed,
    skip_intersect: bool,
) {
    const HEAD: usize = 0;
    e[HEAD].x = left_clip;
    e[HEAD].upper_x = left_clip;
    e[1].x = right_clip;
    e[1].upper_x = right_clip;
    let mut y = e[e[HEAD].next].upper_y.max(start_y << 16);
    let mut nn = MAX;
    {
        let mut i = e[HEAD].next;
        while e[i].upper_y <= y {
            e[i].go_y(y);
            update_next_next_y(e[i].lower_y, y, &mut nn);
            i = e[i].next;
        }
        update_next_next_y(e[i].upper_y, y, &mut nn);
    }
    let winding_mask = if rule == Rule::EvenOdd { 1 } else { -1 };
    // Each row advances y by at least a quarter pixel; this only stops a malformed list.
    for _ in 0..(stop_y - start_y + 2) * 64 {
        let mut w = 0;
        let mut in_interval = false;
        let mut prev_x = e[HEAD].x;
        let mut next_y = nn.min(ceil_to_fixed(y + 1));
        let mut curr = e[HEAD].next;
        let mut left_e = HEAD;
        let mut left = left_clip;
        let mut left_dy = 0;
        let mut prev_rite = floor_to_int(left_clip);
        nn = MAX;
        let mut y_shift = 0;
        if (next_y - y) & (ONE >> 2) != 0 {
            y_shift = 2;
            next_y = y + (ONE >> 2);
        } else if (next_y - y) & (ONE >> 1) != 0 {
            y_shift = 1;
        }
        let full_alpha = fixed_to_alpha(next_y - y);
        let row = floor_to_int(y);
        while e[curr].upper_y <= y {
            w += e[curr].winding;
            let prev_in = in_interval;
            in_interval = (w & winding_mask) != 0;
            let is_left = in_interval && !prev_in;
            let is_rite = !in_interval && prev_in;
            if is_rite {
                let rite = e[curr].x;
                e[curr].go_y_shift(next_y, y_shift);
                let next_left = left_clip.max(e[left_e].x);
                let rite = right_clip.min(rite);
                let next_rite = right_clip.min(e[curr].x);
                let close = full_alpha == 0xFF
                    && (edges_too_close_rite(prev_rite, left, e[left_e].x) || edges_too_close(e, curr, e[curr].next, next_y));
                blit_trapezoid_row(mask, row_scratch, row, left, rite, next_left, next_rite, left_dy, e[curr].dy, full_alpha, close);
                prev_rite = ceil_to_int(rite.max(e[curr].x));
            } else {
                if is_left {
                    left = e[curr].x.max(left_clip);
                    left_dy = e[curr].dy;
                    left_e = curr;
                }
                e[curr].go_y_shift(next_y, y_shift);
            }
            let next = e[curr].next;
            while e[curr].lower_y <= next_y {
                if e[curr].curve_count == 0 {
                    break;
                }
                e[curr].keep_continuous();
                if !e[curr].update() {
                    break;
                }
            }
            if e[curr].lower_y <= next_y {
                remove_edge(e, curr);
            } else {
                update_next_next_y(e[curr].lower_y, next_y, &mut nn);
                let new_x = e[curr].x;
                if new_x < prev_x {
                    backward_insert_edge_based_on_x(e, curr);
                } else {
                    prev_x = new_x;
                }
                if !skip_intersect {
                    check_intersection(e, curr, next_y, &mut nn);
                }
            }
            curr = next;
        }
        if in_interval {
            let close = full_alpha == 0xFF && edges_too_close(e, e[left_e].prev, left_e, next_y);
            blit_trapezoid_row(mask, row_scratch, row, left, right_clip, left_clip.max(e[left_e].x), right_clip, left_dy, 0, full_alpha, close);
        }
        y = next_y;
        if y >= stop_y << 16 {
            break;
        }
        insert_new_edges(e, curr, y, &mut nn);
    }
}
