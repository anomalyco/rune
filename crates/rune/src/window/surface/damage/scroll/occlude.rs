//! Bounded stationary opaque-occluder tracking for GPU [`super::plan_scroll`].
//!
//! Runs one `O(N)` reverse scan over `old` (zero per-frame heap allocations via
//! [`super::ScrollScratch`]) collecting up to [`MAX_SCROLL_OCCLUDERS`] stationary opaque
//! `Kind::Rect` boxes at layer depth `0` or inside stationary, opaque (`opacity == 1.0`),
//! `SourceOver` / `BlendMode::Normal` scroll-safe `Kind::Layer` scopes.
//!
//! Subtracting active later occluders (`inst_idx > i`) from earlier non-hazard stationary
//! instances lets nested opaque sheets and panels scroll-blit cleanly over stationary full-screen
//! background images without dragging stale texels, while translucent sheets (`fill[3] < 1.0`),
//! translucent layers, `Kind::Effect`, and `Kind::BackdropBlur` `+3σ` halos fail closed.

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
pub(super) const MAX_SCROLL_OCCLUDERS: usize = 8;
/// Hard cap on remainder rectangles produced when subtracting occluders from one box.
const MAX_REMAINDER_RECTS: usize = 32;

/// Stationary opaque `Kind::Rect` at `inst_idx` in `old` whose conservative opaque interior
/// `rect` unconditionally overwrites pixels drawn by earlier instances (`< inst_idx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScrollOccluder {
    pub(super) inst_idx: u32,
    pub(super) rect: [u32; 4],
}

/// Stack-backed list of exposed remainder rectangles after subtracting later occluders.
#[derive(Clone, Copy, Debug)]
pub(super) struct RemainderRects {
    rects: [[u32; 4]; MAX_REMAINDER_RECTS],
    len: usize,
}

impl RemainderRects {
    #[inline]
    pub(super) fn as_slice(&self) -> &[[u32; 4]] {
        &self.rects[..self.len]
    }
}

#[inline]
fn contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

fn push_occluder(out: &mut Vec<ScrollOccluder>, occ: ScrollOccluder) {
    if out.iter().any(|e| contains(e.rect, occ.rect)) {
        return;
    }
    if out.len() < MAX_SCROLL_OCCLUDERS {
        out.push(occ);
        return;
    }
    let area = area_u64(occ.rect);
    if let Some((idx, smallest)) = out
        .iter()
        .enumerate()
        .min_by_key(|&(_, e)| area_u64(e.rect))
        && area > area_u64(smallest.rect)
    {
        out[idx] = occ;
    }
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
fn carve_blur_guard(out: &mut Vec<ScrollOccluder>, cut: [u32; 4]) {
    let mut tmp = [ScrollOccluder { inst_idx: 0, rect: [0; 4] }; MAX_SCROLL_OCCLUDERS * 4];
    let mut tmp_len = 0usize;
    for occ in out.drain(..) {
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
    for &occ in &tmp[..tmp_len] {
        push_occluder(out, occ);
    }
}

/// Collects up to [`MAX_SCROLL_OCCLUDERS`] stationary opaque `Kind::Rect` occluders from `old`
/// via one bounded `O(N)` reverse scan, guarding against `Kind::BackdropBlur` `+3σ` halos and
/// clearing active occluders across `Kind::Effect`.
pub(super) fn collect_stationary_occluders(
    old: &[Instance],
    old_tags: &[Tag],
    old_layer_end: &[u32],
    size: (u32, u32),
    has_layers: bool,
    layer_clips: &mut Vec<Option<[u32; 4]>>,
    out: &mut Vec<ScrollOccluder>,
) {
    out.clear();
    layer_clips.clear();
    if size.0 == 0 || size.1 == 0 {
        return;
    }
    let full = [0, 0, size.0, size.1];
    for (i, inst) in old.iter().enumerate().rev() {
        match inst.kind() {
            Some(Kind::LayerEnd) if has_layers => {
                let begin = old_layer_end.get(i).copied().unwrap_or(u32::MAX) as usize;
                let next_clip = if begin < i && matches!(old_tags[begin], Tag::Stationary(_)) {
                    layer_opaque_clip(&old[begin], size).and_then(|c| match layer_clips.last() {
                        None => Some(c),
                        Some(&Some(parent)) => intersect_rect(parent, c),
                        Some(&None) => None,
                    })
                } else {
                    None
                };
                layer_clips.push(next_clip);
            }
            Some(Kind::Layer) if has_layers => {
                layer_clips.pop();
            }
            Some(Kind::BackdropBlur) => {
                if !out.is_empty() {
                    match backdrop_blur_expanded_bounds(inst, size) {
                        Some(Some(blur_exp)) => carve_blur_guard(out, blur_exp),
                        Some(None) => {}
                        None => out.clear(),
                    }
                }
            }
            Some(Kind::Effect) | None => {
                out.clear();
            }
            Some(Kind::Rect) if matches!(old_tags[i], Tag::Stationary(_)) => {
                let active_clip = match layer_clips.last() {
                    None => Some(full),
                    Some(&c) => c,
                };
                if let Some(clip) = active_clip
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
                        push_occluder(out, ScrollOccluder { inst_idx: i as u32, rect });
                    }
                }
            }
            Some(_) => {}
        }
    }
}

/// Subtracts every active occluder in `occluders` with `inst_idx > before_idx` from `rect`,
/// returning the conservative exposed remainder pieces on the stack (zero heap allocations).
pub(super) fn subtract_later_occluders(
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