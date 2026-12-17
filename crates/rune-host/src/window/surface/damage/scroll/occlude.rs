//! Bounded stationary opaque-occluder tracking for GPU [`super::plan_scroll`].
//!
//! Runs one `O(N)` reverse scan over `old` using fixed-capacity inline arrays (zero heap
//! allocations, even on the first scroll frame) to collect up to [`MAX_SCROLL_OCCLUDERS`]
//! stationary opaque `Kind::Rect` boxes at layer depth `0` or inside stationary, opaque
//! (`opacity == 1.0`), `SourceOver` / `BlendMode::Normal` scroll-safe `Kind::Layer` scopes.
//!
//! Subtracting active later occluders (`inst_idx > i`) from earlier non-hazard stationary
//! instances lets nested opaque sheets and panels scroll-blit cleanly over stationary full-screen
//! background images without dragging stale texels, while translucent sheets (`fill[3] < 1.0`),
//! translucent layers, non-normal / alpha-erasing `BlendMode` or cutout-hole descendants,
//! `Kind::Effect`, and `Kind::BackdropBlur` `+3σ` halos fail closed.

#![forbid(unsafe_code)]

use crate::render::{
    Instance, Kind, corner_extent, occluder_opaque_box_max_area, unpack_clip_radii,
};

use super::super::diff::{area_u64, intersect_rect};
use super::Tag;
use super::geom::{
    backdrop_blur_expanded_bounds, clip_fade_inset, is_stationary_enclosing_scroll_layer,
};

/// Maximum distinct stationary opaque occluders tracked per scroll plan.
#[doc(hidden)] pub const MAX_SCROLL_OCCLUDERS: usize = 8;
/// Hard cap on remainder rectangles produced when subtracting occluders from one box.
const MAX_REMAINDER_RECTS: usize = 32;
/// Fixed inline nesting depth for enclosing layer clip tracking; deeper nesting fails closed.
const MAX_OCCLUDER_LAYER_DEPTH: usize = 32;

/// Stationary opaque `Kind::Rect` at `inst_idx` in `old` whose conservative opaque interior
/// `rect` unconditionally overwrites pixels drawn by earlier instances (`< inst_idx`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ScrollOccluder {
    #[doc(hidden)] pub inst_idx: u32,
    #[doc(hidden)] pub rect: [u32; 4],
}

/// Fixed-capacity inline list of up to [`MAX_SCROLL_OCCLUDERS`] stationary opaque occluders
/// (zero heap allocations, even on the first call).
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct ScrollOccluders {
    items: [ScrollOccluder; MAX_SCROLL_OCCLUDERS],
    len: usize,
}

impl ScrollOccluders {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    #[doc(hidden)] pub fn as_slice(&self) -> &[ScrollOccluder] {
        &self.items[..self.len]
    }

    #[inline]
    fn clear(&mut self) {
        self.len = 0;
    }

    fn push(&mut self, occ: ScrollOccluder) {
        if self.items[..self.len].iter().any(|e| contains(e.rect, occ.rect)) {
            return;
        }
        if self.len < MAX_SCROLL_OCCLUDERS {
            self.items[self.len] = occ;
            self.len += 1;
            return;
        }
        let area = area_u64(occ.rect);
        if let Some((idx, smallest)) = self.items[..self.len]
            .iter()
            .enumerate()
            .min_by_key(|&(_, e)| area_u64(e.rect))
            && area > area_u64(smallest.rect)
        {
            self.items[idx] = occ;
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&ScrollOccluder) -> bool) {
        let mut write = 0usize;
        for read in 0..self.len {
            if keep(&self.items[read]) {
                self.items[write] = self.items[read];
                write += 1;
            }
        }
        self.len = write;
    }
}

/// Stack-backed list of exposed remainder rectangles after subtracting later occluders.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RemainderRects {
    rects: [[u32; 4]; MAX_REMAINDER_RECTS],
    len: usize,
}

impl RemainderRects {
    #[inline]
    #[doc(hidden)] pub fn as_slice(&self) -> &[[u32; 4]] {
        &self.rects[..self.len]
    }
}

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct LayerClipEntry {
    begin: u32,
    end: u32,
    clip: Option<[u32; 4]>,
}

/// Fixed-capacity inline stack of open enclosing layers during reverse occluder collection.
#[doc(hidden)] pub struct LayerClipStack {
    entries: [LayerClipEntry; MAX_OCCLUDER_LAYER_DEPTH],
    len: usize,
    overflow_depth: usize,
}

impl LayerClipStack {
    #[inline]
    fn new() -> Self {
        Self {
            entries: [LayerClipEntry::default(); MAX_OCCLUDER_LAYER_DEPTH],
            len: 0,
            overflow_depth: 0,
        }
    }

    #[inline]
    fn active_clip(&self, full: [u32; 4]) -> Option<[u32; 4]> {
        if self.overflow_depth > 0 {
            return None;
        }
        if self.len == 0 {
            Some(full)
        } else {
            self.entries[self.len - 1].clip
        }
    }

    #[inline]
    fn outermost_range(&self) -> Option<(u32, u32)> {
        (self.len > 0).then(|| (self.entries[0].begin, self.entries[0].end))
    }

    #[inline]
    fn push(&mut self, begin: u32, end: u32, clip: Option<[u32; 4]>) {
        if self.overflow_depth == 0 && self.len < MAX_OCCLUDER_LAYER_DEPTH {
            self.entries[self.len] = LayerClipEntry { begin, end, clip };
            self.len += 1;
        } else {
            self.overflow_depth += 1;
        }
    }

    #[inline]
    fn pop(&mut self) {
        if self.overflow_depth > 0 {
            self.overflow_depth -= 1;
        } else if self.len > 0 {
            self.len -= 1;
        }
    }

    #[inline]
    fn poison_all(&mut self) {
        for entry in &mut self.entries[..self.len] {
            entry.clip = None;
        }
    }
}

#[inline]
fn contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

/// Conservative integer clip box where a stationary, opaque (`fill[3] == 1.0`), `SourceOver` /
/// `BlendMode::Normal` scroll-safe `Kind::Layer` preserves unit alpha onto its parent pass.
/// Returns `None` for any translucent, cutout, cached, or non-normal layer so interior occluders
/// are never exported across its boundary.
fn layer_opaque_clip(inst: &Instance, size: (u32, u32)) -> Option<[u32; 4]> {
    if !is_stationary_enclosing_scroll_layer(inst) || inst.fill[3] != 1.0 {
        return None;
    }
    let cw = inst.clip[2] - inst.clip[0];
    let ch = inst.clip[3] - inst.clip[1];
    if !(cw.is_finite() && ch.is_finite() && cw > 0.0 && ch > 0.0) {
        return None;
    }
    let base_inset = clip_fade_inset(inst.fade)?;
    let to_box = |inset: [f32; 4]| -> Option<[u32; 4]> {
        let (w, h) = (size.0 as f32, size.1 as f32);
        let x0 = (inst.clip[0] + inset[0] + 0.5).ceil().clamp(0.0, w) as u32;
        let y0 = (inst.clip[1] + inset[1] + 0.5).ceil().clamp(0.0, h) as u32;
        let x1 = (inst.clip[2] - inset[2] - 0.5).floor().clamp(0.0, w) as u32;
        let y1 = (inst.clip[3] - inset[3] - 0.5).floor().clamp(0.0, h) as u32;
        (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
    };
    if inst.fade[3] == 0 {
        return to_box(base_inset);
    }
    let radii = unpack_clip_radii(inst.fade[3]);
    let max_r = (cw * 0.5).min(ch * 0.5);
    let mut reach = [0.0f32; 4];
    for (dst, &r) in reach.iter_mut().zip(&radii) {
        if !r.is_finite() {
            return None;
        }
        *dst = if r < 0.0 {
            corner_extent(-(-r).min(max_r))
        } else {
            r.min(max_r)
        };
    }
    let [r_tl, r_tr, r_br, r_bl] = reach;
    let v_box = to_box([
        base_inset[0],
        base_inset[1].max(r_tl.max(r_tr) + 0.5),
        base_inset[2],
        base_inset[3].max(r_bl.max(r_br) + 0.5),
    ]);
    let h_box = to_box([
        base_inset[0].max(r_tl.max(r_bl) + 0.5),
        base_inset[1],
        base_inset[2].max(r_tr.max(r_br) + 0.5),
        base_inset[3],
    ]);
    match (v_box, h_box) {
        (Some(v), Some(h)) => Some(if area_u64(v) >= area_u64(h) { v } else { h }),
        (Some(b), None) | (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Removes `cut` from every active occluder in `out` in place (stack-backed, zero heap allocs).
fn carve_blur_guard(out: &mut ScrollOccluders, cut: [u32; 4]) {
    let mut tmp = [ScrollOccluder::default(); MAX_SCROLL_OCCLUDERS * 4];
    let mut tmp_len = 0usize;
    for &occ in out.as_slice() {
        let r = occ.rect;
        if r[2] <= cut[0] || cut[2] <= r[0] || r[3] <= cut[1] || cut[3] <= r[1] {
            tmp[tmp_len] = occ;
            tmp_len += 1;
            continue;
        }
        let ix0 = r[0].max(cut[0]);
        let iy0 = r[1].max(cut[1]);
        let ix1 = r[2].min(cut[2]);
        let iy1 = r[3].min(cut[3]);
        for piece in [
            (r[1] < iy0).then_some([r[0], r[1], r[2], iy0]),
            (iy1 < r[3]).then_some([r[0], iy1, r[2], r[3]]),
            (r[0] < ix0 && iy0 < iy1).then_some([r[0], iy0, ix0, iy1]),
            (ix1 < r[2] && iy0 < iy1).then_some([ix1, iy0, r[2], iy1]),
        ]
        .into_iter()
        .flatten()
        {
            tmp[tmp_len] = ScrollOccluder { inst_idx: occ.inst_idx, rect: piece };
            tmp_len += 1;
        }
    }
    out.clear();
    for &occ in &tmp[..tmp_len] {
        out.push(occ);
    }
}

/// Collects up to [`MAX_SCROLL_OCCLUDERS`] stationary opaque `Kind::Rect` occluders from `old`
/// via one bounded `O(N)` reverse scan (zero heap allocations), guarding against
/// `Kind::BackdropBlur` `+3σ` halos, non-normal / cutout-hole layer descendants, and `Kind::Effect`.
#[doc(hidden)] pub fn collect_stationary_occluders(
    old: &[Instance],
    old_tags: &[Tag],
    old_layer_end: &[u32],
    size: (u32, u32),
    has_layers: bool,
) -> ScrollOccluders {
    let mut out = ScrollOccluders::default();
    if size.0 == 0 || size.1 == 0 {
        return out;
    }
    let mut layer_clips = LayerClipStack::new();
    let full = [0, 0, size.0, size.1];
    for (i, inst) in old.iter().enumerate().rev() {
        match inst.kind() {
            Some(Kind::LayerEnd) if has_layers => {
                let begin = old_layer_end.get(i).copied().unwrap_or(u32::MAX) as usize;
                // A non-normal `BlendMode` (e.g. `DstOut`, `DstIn`, `SrcIn`, `Xor`) or circular
                // cutout hole inside an enclosing layer can punch through earlier opaque rects in
                // that layer's offscreen target, so poison all open enclosing layers and drop any
                // occluders already collected from inside the outermost open layer.
                let taints_enclosing = begin >= i
                    || !old[begin].layer_blend_mode().is_normal()
                    || old[begin].radii != [0.0; 4];
                if taints_enclosing {
                    layer_clips.poison_all();
                    if let Some((outer_begin, outer_end)) = layer_clips.outermost_range() {
                        out.retain(|o| o.inst_idx < outer_begin || o.inst_idx > outer_end);
                    }
                    layer_clips.push(u32::try_from(begin).unwrap_or(u32::MAX), i as u32, None);
                } else {
                    let next_clip = if matches!(old_tags[begin], Tag::Stationary(_)) {
                        layer_opaque_clip(&old[begin], size).and_then(|c| {
                            layer_clips
                                .active_clip(full)
                                .and_then(|parent| intersect_rect(parent, c))
                        })
                    } else {
                        None
                    };
                    layer_clips.push(begin as u32, i as u32, next_clip);
                }
            }
            Some(Kind::Layer) if has_layers => {
                layer_clips.pop();
            }
            Some(Kind::BackdropBlur) => {
                if !out.is_empty() {
                    match backdrop_blur_expanded_bounds(inst, size) {
                        Some(Some(blur_exp)) => carve_blur_guard(&mut out, blur_exp),
                        Some(None) => {}
                        None => out.clear(),
                    }
                }
            }
            Some(Kind::Effect) | None => {
                out.clear();
                layer_clips.poison_all();
            }
            Some(Kind::Rect) if matches!(old_tags[i], Tag::Stationary(_)) => {
                if let Some(clip) = layer_clips.active_clip(full)
                    && let Some(opaque) = occluder_opaque_box_max_area(inst)
                {
                    let x0 = opaque[0].ceil().max(0.0).min(size.0 as f32) as u32;
                    let y0 = opaque[1].ceil().max(0.0).min(size.1 as f32) as u32;
                    let x1 = opaque[2].floor().max(0.0).min(size.0 as f32) as u32;
                    let y1 = opaque[3].floor().max(0.0).min(size.1 as f32) as u32;
                    if x1 > x0
                        && y1 > y0
                        && let Some(rect) = intersect_rect([x0, y0, x1, y1], clip)
                    {
                        out.push(ScrollOccluder { inst_idx: i as u32, rect });
                    }
                }
            }
            Some(_) => {}
        }
    }
    out
}

/// Subtracts every active occluder in `occluders` with `inst_idx > before_idx` from `rect`,
/// returning the conservative exposed remainder pieces on the stack (zero heap allocations).
#[doc(hidden)] pub fn subtract_later_occluders(
    rect: [u32; 4],
    before_idx: usize,
    occluders: &[ScrollOccluder],
) -> RemainderRects {
    let mut cur = [[0u32; 4]; MAX_REMAINDER_RECTS];
    let mut cur_len = 1usize;
    cur[0] = rect;
    let mut next = [[0u32; 4]; MAX_REMAINDER_RECTS];

    for &occ in occluders {
        if (occ.inst_idx as usize) <= before_idx {
            continue;
        }
        let o = occ.rect;
        let mut next_len = 0usize;
        let mut overflowed = false;
        for &r in &cur[..cur_len] {
            if r[2] <= o[0] || o[2] <= r[0] || r[3] <= o[1] || o[3] <= r[1] {
                if next_len >= MAX_REMAINDER_RECTS {
                    overflowed = true;
                    break;
                }
                next[next_len] = r;
                next_len += 1;
                continue;
            }
            if next_len + 4 > MAX_REMAINDER_RECTS {
                overflowed = true;
                break;
            }
            let ix0 = r[0].max(o[0]);
            let iy0 = r[1].max(o[1]);
            let ix1 = r[2].min(o[2]);
            let iy1 = r[3].min(o[3]);
            if r[1] < iy0 {
                next[next_len] = [r[0], r[1], r[2], iy0];
                next_len += 1;
            }
            if iy1 < r[3] {
                next[next_len] = [r[0], iy1, r[2], r[3]];
                next_len += 1;
            }
            if r[0] < ix0 && iy0 < iy1 {
                next[next_len] = [r[0], iy0, ix0, iy1];
                next_len += 1;
            }
            if ix1 < r[2] && iy0 < iy1 {
                next[next_len] = [ix1, iy0, r[2], iy1];
                next_len += 1;
            }
        }
        if overflowed {
            break;
        }
        cur[..next_len].copy_from_slice(&next[..next_len]);
        cur_len = next_len;
        if cur_len == 0 {
            break;
        }
    }

    RemainderRects { rects: cur, len: cur_len }
}