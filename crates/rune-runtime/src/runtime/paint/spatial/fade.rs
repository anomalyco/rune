//! Nested soft-fade chain checks, fractional hard-edge AA conflict detection, and fade-isolation
//! tracking for [`super::SpatialTree`].

#![forbid(unsafe_code)]

use rune_el::runtime::rect::intersect;
use rune_paint::{SPATIAL_FLAG_FRAC_CLIP, SpatialNode, unpack_fade};

use super::super::soft_edges::{in_fade, inherit_fade};
use super::{
    MAX_FADE_CHAIN_DEPTH, OPEN_EDGE, SpatialEntry, fade_edge_mask, has_nonzero_fade, translate_clip,
};

#[inline]
pub(super) fn soft_fade_edge_mask(entries: &[SpatialEntry], mut sid: u16) -> u8 {
    let mut m = 0u8;
    while sid != 0 {
        let Some(e) = entries.get(usize::from(sid)) else { break; };
        if e.is_scroll() {
            m |= fade_edge_mask(e.fade.0)
                | fade_edge_mask(e.outer_fade.0)
                | if e.has_edge_fade {
                    u8::from(e.scroll_axes[0]) * 5 | u8::from(e.scroll_axes[1]) * 10
                } else {
                    0
                };
        }
        if e.parent >= sid { break; }
        sid = e.parent;
    }
    m
}

#[inline]
pub(super) fn can_chain_soft_fade(
    entries: &[SpatialEntry],
    parent_sid: u16,
    own_mask: u8,
    has_round: bool,
) -> bool {
    let Some(p) = entries.get(usize::from(parent_sid)) else { return false; };
    let next = if parent_sid == 0 {
        1
    } else if p.has_potential_fade || has_round {
        p.max_chain_depth.saturating_add(1)
    } else {
        p.max_chain_depth
    };
    next <= MAX_FADE_CHAIN_DEPTH && (soft_fade_edge_mask(entries, parent_sid) & own_mask) == 0
}

#[inline]
pub(super) fn active_fade_window(
    entries: &[SpatialEntry],
    nodes: &[SpatialNode],
    sid: u16,
) -> Option<([f32; 2], [f32; 4], [f32; 4], [f32; 4])> {
    let (s_idx, mut chain, mut n) = (usize::from(sid), [0u16; MAX_FADE_CHAIN_DEPTH as usize], 0usize);
    let cur_node = nodes.get(s_idx)?;
    let (mut cur, mut win_clip) = (s_idx, cur_node.clip);
    while cur != 0 {
        let e = entries.get(cur)?;
        win_clip = intersect(win_clip, nodes.get(cur)?.clip);
        if e.is_scroll() && has_nonzero_fade(e.fade.0) && n < chain.len() {
            chain[n] = cur as u16;
            n += 1;
        }
        let next = usize::from(e.parent);
        if next >= cur { break; }
        cur = next;
    }
    if n == 0 { return None; }
    let first = entries[usize::from(chain[n - 1])];
    let p_off0 = nodes.get(usize::from(first.parent)).map_or([0.0; 2], |p| p.offset);
    let (mut fade, mut origin) = (first.fade.0, translate_clip(first.fade.1, p_off0));
    for &idx in chain[..n - 1].iter().rev() {
        let e = entries[usize::from(idx)];
        let p_off = nodes.get(usize::from(e.parent)).map_or([0.0; 2], |p| p.offset);
        inherit_fade(&mut fade, &mut origin, win_clip, translate_clip(e.fade.1, p_off), e.fade.0);
    }
    Some((cur_node.offset, win_clip, fade, origin))
}

#[inline]
fn edge_in_packed_fade(edge: f32, anchor: f32, width: f32, off: f32, is_hi: bool) -> bool {
    if !width.is_finite() { return true; }
    let w = width.abs();
    if w <= 0.0 || off >= 1.0 || anchor.abs() >= OPEN_EDGE { return false; }
    let rem = ((1.0 - off) * w + w * 0.01 + 1.0).max(0.0);
    if !is_hi {
        edge >= anchor - 0.5 && edge <= anchor + rem + 0.5
    } else {
        edge <= anchor + 0.5 && edge >= anchor - rem - 0.5
    }
}

/// Returns `true` when chained node `sid` and any ancestor on its `fade_parent` chain would
/// multiply partial anti-aliasing on a shared/near fractional clip edge (`|ce - ae| < 1 px`),
/// a fractional edge inside the other's active soft fade, or a rounded clip paired with a
/// fractional clip. Integer device-pixel edges stay exact (`0.0` or `1.0` at pixel centers).
#[inline]
pub(super) fn has_dup_aa_frac_clip(nodes: &[SpatialNode], sid: usize) -> bool {
    let Some(&c) = nodes.get(sid) else { return false; };
    let c_frac = (c.meta & SPATIAL_FLAG_FRAC_CLIP) != 0;
    let mut anc = ((c.meta >> 8) & 0xFF) as usize;
    for _ in 0..MAX_FADE_CHAIN_DEPTH {
        if anc == 0 || anc >= sid { break; }
        let Some(&a) = nodes.get(anc) else { break; };
        let a_frac = (a.meta & SPATIAL_FLAG_FRAC_CLIP) != 0;
        if c_frac || a_frac {
            if (c.fade[3] != 0 && a_frac) || (a.fade[3] != 0 && c_frac) { return true; }
            let (cw, co) = if (c.fade[0] | c.fade[1] | c.fade[2]) != 0 {
                unpack_fade(c.fade)
            } else {
                ([0.0; 4], [0.0; 4])
            };
            let (aw, ao) = if (a.fade[0] | a.fade[1] | a.fade[2]) != 0 {
                unpack_fade(a.fade)
            } else {
                ([0.0; 4], [0.0; 4])
            };
            for k in 0..4 {
                let (ce, ae, is_hi) = (c.clip[k], a.clip[k], k >= 2);
                if !ce.is_finite() || !ae.is_finite() { return true; }
                let cf = ce.abs() < OPEN_EDGE && ce.fract() != 0.0;
                let af = ae.abs() < OPEN_EDGE && ae.fract() != 0.0;
                if cf && af && (ce - ae).abs() < 1.0 { return true; }
                if cf && edge_in_packed_fade(ce, ae, aw[k], ao[k], is_hi) { return true; }
                if af && edge_in_packed_fade(ae, ce, cw[k], co[k], is_hi) { return true; }
            }
        }
        anc = ((a.meta >> 8) & 0xFF) as usize;
    }
    false
}

/// Returns `true` when any recorded fade-isolatable rect in scope `sid` now intersects `sid`'s
/// active window clip and at least one active soft-fade edge.
#[inline]
pub(super) fn iso_rect_enters_fade(
    entries: &[SpatialEntry],
    nodes: &[SpatialNode],
    rects: &[(u16, u32, [f32; 4])],
    sid: u16,
) -> bool {
    if rects.is_empty() || !rects.iter().any(|&(s, _, _)| s == sid) { return false; }
    let Some((off, sp_clip, sp_fade, sp_origin)) = active_fade_window(entries, nodes, sid) else {
        return false;
    };
    if !(sp_clip[2] > sp_clip[0] && sp_clip[3] > sp_clip[1]) { return false; }
    rects.iter().any(|&(s, _, r)| {
        if s != sid { return false; }
        let wr = [r[0] + off[0], r[1] + off[1], r[2] + off[0], r[3] + off[1]];
        wr[2] > sp_clip[0]
            && wr[0] < sp_clip[2]
            && wr[3] > sp_clip[1]
            && wr[1] < sp_clip[3]
            && in_fade(wr, sp_clip, sp_fade, sp_origin)
    })
}

/// Propagates prior-frame fade-isolatable rect entries across a `PaintKeep` copy `o..o+len -> i..`.
#[inline]
pub(super) fn copy_kept_iso_rects(
    prev: &[(u16, u32, [f32; 4])],
    cur: &mut Vec<(u16, u32, [f32; 4])>,
    i: usize,
    o: usize,
    len: usize,
    cur_sid: u16,
) {
    if cur_sid == 0 { return; }
    let o_end = o.saturating_add(len);
    for &(s, idx, r) in prev {
        let idx = idx as usize;
        if s == cur_sid && idx >= o && idx < o_end {
            cur.push((cur_sid, (i + (idx - o)) as u32, r));
        }
    }
}
