//! Bounded LRU bank of recent [`PaintKeep`] previous-frame snapshots for cross-tab reuse.
//!
//! When switching between tabs (`Tab A -> Tab B -> Tab A`), `PaintKeep`'s single `prev` arena
//! would otherwise treat every incoming parked subtree node as `new` and repaint it from scratch.
//! On frames where fewer than half of sampled `NodeId`s match `prev`, [`PaintBank`] swaps in a
//! matching compatible snapshot in `O(1)` (zero `memcpy`) and moves the outgoing snapshot into the
//! bank. Every swapped-in node still undergoes `PaintKeep`'s full `epoch`, `own`, `inh`, focus,
//! link, `PageTrack` glyph-atlas generation, and per-node [`BankStamp`] validation (covering
//! `same_paint_pose` fields, resting exact `f64` world origin, local size, resolved inset,
//! epoch-relevant flags, elision, and `TextLayout` identity) before any instance slice is copied.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::mem::swap;

use rune_motion::{NodeId, Phase, Presented, Scene};
use rune_paint::Instance;

use crate::runtime::paint::inh::{Inh, InhCold, InhMod};
use crate::runtime::paint::state::{BitVec, StickyFrameTable};
use crate::runtime::types::{Node, NodeGeom, SlotTopo, TreeState};
use crate::text::{MAX_OVERFLOW_PAGES, TextLayout, TextSystem};

use super::buffers::SceneStamp;
use super::reserve_twin_headroom;
use super::shift::{ShiftRec, ShiftedColdEntry};
use super::{NONE, PaintKeep, PaintRec, SCAN_MOVED, bits};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
const MAX_BANK_FRAMES: usize = 4;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
const MAX_BANK_FRAMES: usize = 0;

pub(super) const ENABLED: bool = MAX_BANK_FRAMES > 0;
const MAX_BANK_BYTES: usize = 8 << 20;
pub(super) const MIN_BANK_NODES: usize = 64;
const SAMPLE_COUNT: usize = 16;
const MAX_LINEAR_SCAN_NODES: usize = 8_192;
const NAN_BITS: u32 = f32::NAN.to_bits();
const ONE_BITS: u32 = 1.0_f32.to_bits();
const ZERO_BITS: u32 = 0.0_f32.to_bits();

/// Compact per-node scene + layout stamp stored alongside each banked frame.
///
/// `NONE` encodes any node that cannot be proven bit-identical in `O(1)` without an ancestor walk
/// (unsettled/moving/animating/non-present nodes, mismatched/unsettled ancestors, unsnapped or rotated/scaled
/// geometry, editable/secure/table-overflow nodes, or waiting/multi-column/custom text layouts).
/// Matched nodes with `NONE` on either side are conservatively marked `SCAN_MOVED` and repainted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct BankStamp {
    origin: [u64; 2],
    rect: [u32; 4],
    pose: u64,
    layout: u64,
}

const _: () = assert!(std::mem::size_of::<BankStamp>() == 48);

impl Default for BankStamp {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

impl BankStamp {
    pub(super) const NONE: Self = Self {
        origin: [0; 2],
        rect: [NAN_BITS; 4],
        pose: 0,
        layout: 0,
    };

    #[inline(always)]
    pub(super) fn matches(self, other: Self) -> bool {
        self.rect[0] != NAN_BITS && self == other
    }

    #[inline]
    fn from_stationary(
        scene: &Scene,
        n: &Node,
        geom: NodeGeom<'_>,
        text: &TextSystem,
        p: &Presented,
        origin: [f64; 2],
        exact_size: [f32; 2],
    ) -> Self {
        if n.input.is_some() || n.is_secure() || n.has_table_overflow() || n.layout_released() {
            return Self::NONE;
        }
        let layout_tag: (u8, u64) = match n.text_layout() {
            None => (0, 0),
            Some(TextLayout::Single(l)) => match text.layout_id(l) {
                Some(id) if id != 0 => (1, id),
                _ => return Self::NONE,
            },
            Some(TextLayout::Paragraphs(pl)) if !pl.waiting() => (2, pl.id().get()),
            Some(_) => return Self::NONE,
        };
        let mut ph = rune_motion::Fx::default();
        bits(
            &mut ph,
            &[
                p.opacity,
                p.blur,
                p.transform.translate.x,
                p.transform.translate.y,
                p.transform.scale.x,
                p.transform.scale.y,
                p.transform.rotate,
                p.anchor.x,
                p.anchor.y,
                p.draw,
            ],
        );
        bits(&mut ph, &p.radius.0);
        bits(&mut ph, &[p.fill.r, p.fill.g, p.fill.b, p.fill.a]);
        bits(&mut ph, &p.mask.inset.0);
        bits(&mut ph, &p.mask.feather.0);
        ph.write_u8(u8::from(p.in_flow));
        ph.write_u32(p.flags);
        // Hash every live settled track on `n.id` (order-independent, covering all interaction
        // and custom props such as `P_GROUP_REST`, `P_DASH_PHASE`, and `P_CONIC_ANGLE` without a
        // per-property whitelist, and returning `(0, 0)` immediately when `n.id` has no tracks).
        let (track_count, track_hash) = scene.store().node_tracks_fingerprint(n.id);
        ph.write_u32(track_count);
        ph.write_u64(track_hash);

        let mut lh = rune_motion::Fx::default();
        let (gw, gh) = geom.size(n);
        let inset = geom.inset(n);
        bits(&mut lh, &[gw, gh, exact_size[0], exact_size[1], inset[0], inset[1], inset[2], inset[3]]);
        (n.flags.epoch_bits(), n.text_epoch(), layout_tag.0, layout_tag.1).hash(&mut lh);
        if let Some(elided) = n.elided.as_ref() {
            (1u8, elided.head, elided.tail).hash(&mut lh);
        } else {
            lh.write_u8(0);
        }

        Self {
            origin: [origin[0].to_bits(), origin[1].to_bits()],
            rect: [
                p.rect.x.to_bits(),
                p.rect.y.to_bits(),
                p.rect.w.to_bits(),
                p.rect.h.to_bits(),
            ],
            pose: ph.finish(),
            layout: lh.finish(),
        }
    }
}

#[inline]
fn resolve_resting_top_down(
    scene: &Scene,
    tree: &TreeState,
    geom: NodeGeom<'_>,
    inh: Option<&[Inh]>,
    stack: &mut Vec<(usize, NodeId, [f64; 2])>,
    i: usize,
) -> Option<(Presented, [f64; 2], [f32; 2])> {
    let n = tree.node(i);
    let (parent_id, parent_origin) = match n.parent() {
        None => {
            stack.clear();
            (None, [0.0, 0.0])
        }
        Some(pr) => {
            // Preorder DFS: only pop entries strictly deeper/later (`top_i > pr`) so skipping an
            // ineligible child subtree never discards an ancestor needed by later siblings.
            while let Some(&(top_i, _, _)) = stack.last() {
                if top_i == pr || tree.contains_descendant(top_i, pr) {
                    break;
                }
                stack.pop();
            }
            let &(top_i, pr_id, pr_origin) = stack.last()?;
            if top_i != pr {
                return None;
            }
            (Some(pr_id), pr_origin)
        }
    };
    let (p, origin, exact_size) =
        crate::runtime::motion::scene_access::presented_stationary_top_down(crate::runtime::motion::scene_access::SceneReadCtx::from_geom(tree, geom, scene), i, n.id, parent_id, parent_origin)?;
    if p.phase != Phase::Present
        || scene.store().is_node_animating(n.id)
        || !p.rect.x.is_finite()
        || !p.rect.y.is_finite()
        || !p.rect.w.is_finite()
        || !p.rect.h.is_finite()
    {
        return None;
    }
    let snap_disabled = n.vis_flags.no_pixel_snap()
        || inh.is_some_and(|slice| slice.get(i).is_some_and(|h| h.snap_off()))
        || p.transform.scale.x.to_bits() != ONE_BITS
        || p.transform.scale.y.to_bits() != ONE_BITS
        || p.transform.rotate.to_bits() != ZERO_BITS;
    if snap_disabled {
        return None;
    }
    // Only propagate `origin` when no ancestor intent bits are active (required by
    // `presented_stationary_top_down`'s `anc_parent_intent == 0` contract).
    if (p.flags & 0xFFFF_0000) == 0 && crate::runtime::paint::helpers::tree_has_child_any_band(tree, i) {
        stack.push((i, n.id, origin));
    }
    Some((p, origin, exact_size))
}

/// Frame-level invariant stamp guarding incremental [`BankStamp`] reuse against mutations that
/// bypass `Node::epoch` and `PaintKeep::moved` (lazy paragraph fills, eager-cull row release,
/// deferred offscreen text patches, direct `AnimationStore` track removals/replacement, text
/// epoch changes, or shared paint-key / sticky-state transitions).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StampGuard {
    pub(super) text_fill_gen: u64, pub(super) text_release_gen: u64,
    pub(super) eager_cull_release_gen: u64,
    pub(super) defer_patch_gen: u64,
    pub(super) defer_flag_gen: u64,
    pub(super) store_mut_gen: u64,
    pub(super) track_remove_gen: u64,
    pub(super) live_track_count: usize,
    pub(super) text_epoch: u64,
    pub(super) key: Option<u64>,
    pub(super) has_sticky: bool,
}

/// Captures per-node [`BankStamp`] entries incrementally on non-bank-swapped frames by bulk-copying
/// `prev_stamps[o..o + len]` across `keep_copy` / `keep_copy_siblings` and `copy_shifted` / `copy_shifted_or_siblings` spans whose parent
/// sits on `origin_stack` at the bit-identical previous origin with no `SCAN_MOVED` ancestor (and
/// bulk-filling [`BankStamp::NONE`] when the parent is off `origin_stack`), recomputing only the
/// remaining dirty or rejected-span nodes top-down. Returns `Some((copied, recomputed))`, or `None`
/// to fail closed to [`capture_all`] if recorded spans are empty or malformed.
pub(super) fn capture_incremental(
    out: &mut Vec<BankStamp>,
    prev_stamps: &[BankStamp],
    prev_recs: &[PaintRec],
    old: &[u32],
    scan_flags: &[u8],
    bank: &mut PaintBank,
    scene: &Scene,
    tree: &TreeState,
    geom: NodeGeom<'_>,
    text: &TextSystem,
    inh: &[Inh],
) -> Option<(usize, usize)> {
    let n = tree.slot_cap();
    if prev_stamps.len() != prev_recs.len() || old.len() != n || scan_flags.len() != n || n != tree.live_len() {
        return None;
    }
    if bank.kept_spans.is_empty() {
        return None;
    }
    if bank.kept_spans.len() > 1 && !bank.kept_spans.windows(2).all(|w| w[0].1 <= w[1].0) {
        rune_core::sort::small_sort_unstable_by(&mut bank.kept_spans, |a, b| a.0 < b.0);
    }
    let mut prev_end = 0usize;
    for &(s, e, o) in &bank.kept_spans {
        let (su, eu, ou) = (s as usize, e as usize, o as usize);
        if su < prev_end || su >= eu || eu > n || ou.saturating_add(eu - su) > prev_stamps.len() {
            return None;
        }
        prev_end = eu;
    }

    out.clear();
    reserve_twin_headroom(out, n, 64);
    let spans = &bank.kept_spans;
    let origin_stack = &mut bank.origin_stack;
    let moved_stack = &mut bank.moved_stack;
    origin_stack.clear();
    moved_stack.clear();

    let (mut i, mut si, mut copied, mut recomputed) = (0usize, 0usize, 0usize, 0usize);
    while i < n {
        if let Some(&(s, e, o)) = spans.get(si)
            && i == s as usize
        {
            si += 1;
            let (end, ou) = (e as usize, o as usize);
            let len = end - i;
            let can_reuse = match tree.node(i).parent() {
                None => {
                    origin_stack.clear();
                    moved_stack.clear();
                    prev_recs[ou].parent_slot == NONE
                }
                Some(pr) => {
                    while let Some(&top) = moved_stack.last() {
                        if top <= pr {
                            break;
                        }
                        moved_stack.pop();
                    }
                    let anc_moved = moved_stack.last().copied() == Some(pr);
                    while let Some(&(top_i, _, _)) = origin_stack.last() {
                        if top_i <= pr {
                            break;
                        }
                        origin_stack.pop();
                    }
                    if let Some(&(top_i, pr_id, pr_origin)) = origin_stack.last()
                        && top_i == pr
                    {
                        if anc_moved {
                            false
                        } else {
                            let pr_o = old[pr];
                            pr_o != NONE && {
                                let pr_ou = pr_o as usize;
                                let r = prev_recs[ou];
                                r.parent_slot == pr_o
                                    && prev_recs.get(pr_ou).is_some_and(|rp| rp.id == pr_id)
                                    && prev_stamps.get(pr_ou).is_some_and(|ps| {
                                        ps.rect[0] != NAN_BITS
                                            && ps.origin == [pr_origin[0].to_bits(), pr_origin[1].to_bits()]
                                    })
                            }
                        }
                    } else {
                        // `pr` is not on `origin_stack`, so every node in this complete sibling
                        // span `[i, end)` under `pr` resolves to `BankStamp::NONE` regardless of
                        // previous stamps or `anc_moved`.
                        out.resize(out.len() + len, BankStamp::NONE);
                        copied += len;
                        i = end;
                        continue;
                    }
                }
            };
            if can_reuse {
                out.extend_from_slice(&prev_stamps[ou..ou + len]);
                copied += len;
                i = end;
                continue;
            }
        }

        let anc_moved = if moved_stack.is_empty() {
            false
        } else if let Some(pr) = tree.node(i).parent() {
            while let Some(&top) = moved_stack.last() {
                if top <= pr {
                    break;
                }
                moved_stack.pop();
            }
            moved_stack.last().copied() == Some(pr)
        } else {
            moved_stack.clear();
            false
        };
        let self_moved = (scan_flags[i] & SCAN_MOVED) != 0 || old[i] == NONE;
        if (anc_moved || self_moved)
            && crate::runtime::paint::helpers::tree_has_child_any_band(tree, i)
        {
            moved_stack.push(i);
        }
        let stamp = match resolve_resting_top_down(scene, tree, geom, Some(inh), origin_stack, i) {
            Some((p, origin, exact_size)) => {
                BankStamp::from_stationary(scene, tree.node(i), geom, text, &p, origin, exact_size)
            }
            None => BankStamp::NONE,
        };
        out.push(stamp);
        recomputed += 1;
        i += 1;
    }
    debug_assert_eq!(out.len(), n);
    Some((copied, recomputed))
}

/// Captures per-node [`BankStamp`] entries in a single `O(N)` top-down preorder pass using
/// `scene.presented_stationary_top_down` (never walking ancestor chains).
pub(super) fn capture_all(
    out: &mut Vec<BankStamp>,
    bank: &mut PaintBank,
    scene: &Scene,
    tree: &TreeState,
    geom: NodeGeom<'_>,
    text: &TextSystem,
    inh: &[Inh],
) {
    let cap = tree.slot_cap();
    out.clear(); reserve_twin_headroom(out, cap, 64); out.resize(cap, BankStamp::NONE);
    bank.origin_stack.clear();
    for i in crate::runtime::paint::helpers::iter_all_slots(tree) {
        out[i] = match resolve_resting_top_down(scene, tree, geom, Some(inh), &mut bank.origin_stack, i) {
            Some((p, origin, exact_size)) => BankStamp::from_stationary(scene, tree.node(i), geom, text, &p, origin, exact_size),
            None => BankStamp::NONE,
        };
    }
}

/// Marks any matched node whose current resting [`BankStamp`] differs from the swapped-in banked
/// frame's `prev_bank_stamps` entry as `SCAN_MOVED`, in a single `O(N)` top-down pass.
/// When `capture` is `true`, also populates `k.cur_bank_stamps` (pending [`mask_snap_off`] once
/// `inh_scratch` is built) so `keep_end` does not compute every resting stamp a second time.
pub(super) fn mark_mismatched_stamps(
    k: &mut PaintKeep,
    scene: &Scene,
    tree: &TreeState,
    geom: NodeGeom<'_>,
    text: &TextSystem,
    capture: bool,
) {
    let cap = tree.slot_cap();
    k.cur_bank_stamps.clear();
    if capture { reserve_twin_headroom(&mut k.cur_bank_stamps, cap, 64); k.cur_bank_stamps.resize(cap, BankStamp::NONE); }
    k.bank.origin_stack.clear();
    for i in crate::runtime::paint::helpers::iter_all_slots(tree) {
        // Always advance `origin_stack` even when `old[i] == NONE` or `SCAN_MOVED` so unchanged
        // parked descendants inside a newly mounted/moved resting container retain their origin.
        let resolved = resolve_resting_top_down(scene, tree, geom, None, &mut k.bank.origin_stack, i);
        let o = k.old[i];
        let already_moved = (k.scan_flags[i] & SCAN_MOVED) != 0;
        let cur = if capture || (o != NONE && !already_moved) {
            match resolved {
                Some((p, origin, exact_size)) => BankStamp::from_stationary(scene, tree.node(i), geom, text, &p, origin, exact_size),
                None => BankStamp::NONE,
            }
        } else {
            BankStamp::NONE
        };
        if capture { k.cur_bank_stamps[i] = cur; }
        if o == NONE || already_moved {
            continue;
        }
        let prev = k.prev_bank_stamps.get(o as usize).copied().unwrap_or(BankStamp::NONE);
        if !cur.matches(prev) {
            k.scan_flags[i] |= SCAN_MOVED;
        }
    }
}

/// Clears pre-captured [`BankStamp`] entries inside any `inh[i].snap_off()` subtree (matching
/// `resolve_resting_top_down` with `Some(inh)` without recomputing every stamp). Zero heap
/// allocations when no node has `snap_off()`.
pub(super) fn mask_snap_off(stamps: &mut [BankStamp], tree: &TreeState, inh: &[Inh]) {
    let mut stack: Vec<usize> = Vec::new();
    for i in crate::runtime::paint::helpers::iter_all_slots(tree) {
        if i >= stamps.len() { continue; }
        let anc_suppressed = if stack.is_empty() {
            false
        } else if let Some(pr) = tree.node(i).parent() {
            while let Some(&top) = stack.last() {
                if top == pr || tree.contains_descendant(top, pr) { break; }
                stack.pop();
            }
            stack.last().copied() == Some(pr)
        } else {
            stack.clear();
            false
        };
        if anc_suppressed || inh.get(i).is_some_and(|h| h.snap_off()) {
            stamps[i] = BankStamp::NONE;
            if crate::runtime::paint::helpers::tree_has_child_any_band(tree, i) {
                stack.push(i);
            }
        }
    }
}

struct ParkedPaintFrame {
    key: u64,
    atlas_stamp: (u64, u64, u64, u64),
    prev_gens: [u64; MAX_OVERFLOW_PAGES],
    prev_vp: [f32; 4],
    prev_max_id: u64,
    has_marks: bool,
    prev_has_outlines: bool,
    prev_has_sticky: bool,
    prev_any_screen_box: bool,
    prev_plain_own: Option<u64>,
    prev_focus: Option<String>,
    prev_focus_flags: (bool, bool, bool),
    prev_default_ring: Option<NodeId>,
    prev_link_nodes: [Option<NodeId>; 2],

    prev: Vec<PaintRec>, prev_topo: Vec<SlotTopo>, prev_root_slot: Option<u32>, prev_dense_preorder: bool,
    prev_rec_extras: Vec<[u32; 2]>,
    prev_shift: Vec<ShiftRec>,
    prev_shift_origins: Vec<[f32; 4]>,
    instances: Vec<Instance>,
    marks: Vec<u32>,
    hits: Vec<(NodeId, [f32; 4])>,
    wheel: Vec<(NodeId, [f32; 4])>,
    overlay: Vec<[f32; 4]>,
    help: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    drop: Vec<(NodeId, [f32; 4], usize)>,
    drawn: Vec<[f32; 4]>,
    drawn_scale: Vec<f32>,
    seen: BitVec,
    inh: Vec<Inh>,
    inh_clips: Vec<([f32; 4], [f32; 4])>,
    inh_cold: Vec<InhCold>,
    inh_mods: Vec<InhMod>,
    sticky_frame: StickyFrameTable,
    prev_pages: Vec<(u16, u32)>,
    prev_images: Vec<crate::pixels::Held>,
    prev_dot_cycles: Vec<super::cycle::dot_cycle::KeptDotCycle>,
    prev_virtual_origins: Vec<(NodeId, f64)>,
    prev_scene_stamps: Vec<SceneStamp>,
    prev_bank_stamps: Vec<BankStamp>,

    bytes: usize,
}

#[inline(always)]
fn vb<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline(always)]
fn vl<T>(v: &[T]) -> usize {
    v.len().saturating_mul(std::mem::size_of::<T>())
}

impl ParkedPaintFrame {
    /// Preflight lower-bound byte estimate using `.len()` so oversized frames are rejected before
    /// cloning any `Vec` out of `k`.
    fn estimated_bytes(k: &PaintKeep) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(vl(&k.prev)).saturating_add(vl(&k.prev_topo))
            .saturating_add(vl(&k.prev_rec_extras))
            .saturating_add(vl(&k.prev_shift))
            .saturating_add(vl(&k.prev_shift_origins))
            .saturating_add(vl(&k.instances))
            .saturating_add(vl(&k.marks))
            .saturating_add(vl(&k.hits))
            .saturating_add(vl(&k.wheel))
            .saturating_add(vl(&k.overlay))
            .saturating_add(vl(&k.help))
            .saturating_add(vl(&k.drop))
            .saturating_add(vl(&k.drawn))
            .saturating_add(vl(&k.drawn_scale))
            .saturating_add(k.seen.heap_bytes())
            .saturating_add(vl(&k.inh))
            .saturating_add(vl(&k.inh_clips))
            .saturating_add(vl(&k.inh_cold))
            .saturating_add(vl(&k.inh_mods))
            .saturating_add(k.sticky_frame.retained_bytes())
            .saturating_add(vl(&k.prev_pages))
            .saturating_add(vl(&k.prev_images))
            .saturating_add(vl(&k.prev_dot_cycles))
            .saturating_add(vl(&k.prev_virtual_origins))
            .saturating_add(vl(&k.prev_scene_stamps))
            .saturating_add(vl(&k.prev_bank_stamps))
            .saturating_add(k.prev_focus.as_ref().map_or(0, String::len))
    }

    fn compute_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(vb(&self.prev)).saturating_add(vb(&self.prev_topo))
            .saturating_add(vb(&self.prev_rec_extras))
            .saturating_add(vb(&self.prev_shift))
            .saturating_add(vb(&self.prev_shift_origins))
            .saturating_add(vb(&self.instances))
            .saturating_add(vb(&self.marks))
            .saturating_add(vb(&self.hits))
            .saturating_add(vb(&self.wheel))
            .saturating_add(vb(&self.overlay))
            .saturating_add(vb(&self.help))
            .saturating_add(vb(&self.drop))
            .saturating_add(vb(&self.drawn))
            .saturating_add(vb(&self.drawn_scale))
            .saturating_add(self.seen.heap_bytes())
            .saturating_add(vb(&self.inh))
            .saturating_add(vb(&self.inh_clips))
            .saturating_add(vb(&self.inh_cold))
            .saturating_add(vb(&self.inh_mods))
            .saturating_add(self.sticky_frame.retained_bytes())
            .saturating_add(vb(&self.prev_pages))
            .saturating_add(vb(&self.prev_images))
            .saturating_add(vb(&self.prev_dot_cycles))
            .saturating_add(vb(&self.prev_virtual_origins))
            .saturating_add(vb(&self.prev_scene_stamps))
            .saturating_add(vb(&self.prev_bank_stamps))
            .saturating_add(self.prev_focus.as_ref().map_or(0, String::capacity))
    }

    fn clone_from_keep(k: &PaintKeep, key: u64) -> Option<Box<Self>> {
        if Self::estimated_bytes(k) > MAX_BANK_BYTES {
            return None;
        }
        let mut out = Box::new(Self {
            key,
            atlas_stamp: k.atlas_stamp,
            prev_gens: k.page_track.prev_gens(),
            prev_vp: k.prev_vp,
            prev_max_id: k.prev_max_id,
            has_marks: k.has_marks,
            prev_has_outlines: k.prev_has_outlines,
            prev_has_sticky: k.prev_has_sticky,
            prev_any_screen_box: k.prev_any_screen_box,
            prev_plain_own: k.prev_plain_own,
            prev_focus: k.prev_focus.clone(),
            prev_focus_flags: k.prev_focus_flags,
            prev_default_ring: k.prev_default_ring,
            prev_link_nodes: k.prev_link_nodes,
            prev: k.prev.clone(), prev_topo: k.prev_topo.clone(), prev_root_slot: k.prev_root_slot, prev_dense_preorder: k.prev_dense_preorder,
            prev_rec_extras: k.prev_rec_extras.clone(),
            prev_shift: k.prev_shift.clone(),
            prev_shift_origins: k.prev_shift_origins.clone(),
            instances: k.instances.clone(),
            marks: k.marks.clone(),
            hits: k.hits.clone(),
            wheel: k.wheel.clone(),
            overlay: k.overlay.clone(),
            help: k.help.clone(),
            drop: k.drop.clone(),
            drawn: k.drawn.clone(),
            drawn_scale: k.drawn_scale.clone(),
            seen: k.seen.clone(),
            inh: k.inh.clone(),
            inh_clips: k.inh_clips.clone(),
            inh_cold: k.inh_cold.clone(),
            inh_mods: k.inh_mods.clone(),
            sticky_frame: k.sticky_frame.clone(),
            prev_pages: k.prev_pages.clone(),
            prev_images: k.prev_images.clone(),
            prev_dot_cycles: k.prev_dot_cycles.clone(),
            prev_virtual_origins: k.prev_virtual_origins.clone(),
            prev_scene_stamps: k.prev_scene_stamps.clone(),
            prev_bank_stamps: k.prev_bank_stamps.clone(),
            bytes: 0,
        });
        out.bytes = out.compute_bytes();
        (out.bytes <= MAX_BANK_BYTES).then_some(out)
    }

    fn swap_with_keep(&mut self, k: &mut PaintKeep, outgoing_key: u64) {
        self.key = outgoing_key;
        swap(&mut self.atlas_stamp, &mut k.atlas_stamp);
        k.page_track.swap_prev_gens(&mut self.prev_gens);
        swap(&mut self.prev_vp, &mut k.prev_vp);
        swap(&mut self.prev_max_id, &mut k.prev_max_id);
        swap(&mut self.has_marks, &mut k.has_marks);
        swap(&mut self.prev_has_outlines, &mut k.prev_has_outlines);
        swap(&mut self.prev_has_sticky, &mut k.prev_has_sticky);
        swap(&mut self.prev_any_screen_box, &mut k.prev_any_screen_box);
        swap(&mut self.prev_plain_own, &mut k.prev_plain_own);
        swap(&mut self.prev_focus, &mut k.prev_focus);
        swap(&mut self.prev_focus_flags, &mut k.prev_focus_flags);
        swap(&mut self.prev_default_ring, &mut k.prev_default_ring);
        swap(&mut self.prev_link_nodes, &mut k.prev_link_nodes);

        swap(&mut self.prev, &mut k.prev); swap(&mut self.prev_topo, &mut k.prev_topo); swap(&mut self.prev_root_slot, &mut k.prev_root_slot); swap(&mut self.prev_dense_preorder, &mut k.prev_dense_preorder); k.prev_dense_sub.clear();
        swap(&mut self.prev_rec_extras, &mut k.prev_rec_extras);
        swap(&mut self.prev_shift, &mut k.prev_shift);
        swap(&mut self.prev_shift_origins, &mut k.prev_shift_origins);
        swap(&mut self.instances, &mut k.instances);
        swap(&mut self.marks, &mut k.marks);
        swap(&mut self.hits, &mut k.hits);
        swap(&mut self.wheel, &mut k.wheel);
        swap(&mut self.overlay, &mut k.overlay);
        swap(&mut self.help, &mut k.help);
        swap(&mut self.drop, &mut k.drop);
        swap(&mut self.drawn, &mut k.drawn);
        swap(&mut self.drawn_scale, &mut k.drawn_scale);
        swap(&mut self.seen, &mut k.seen);
        swap(&mut self.inh, &mut k.inh);
        swap(&mut self.inh_clips, &mut k.inh_clips);
        swap(&mut self.inh_cold, &mut k.inh_cold);
        swap(&mut self.inh_mods, &mut k.inh_mods);
        swap(&mut self.sticky_frame, &mut k.sticky_frame);
        swap(&mut self.prev_pages, &mut k.prev_pages);
        swap(&mut self.prev_images, &mut k.prev_images);
        swap(&mut self.prev_dot_cycles, &mut k.prev_dot_cycles);
        swap(&mut self.prev_virtual_origins, &mut k.prev_virtual_origins);
        swap(&mut self.prev_scene_stamps, &mut k.prev_scene_stamps);
        swap(&mut self.prev_bank_stamps, &mut k.prev_bank_stamps);

        self.bytes = self.compute_bytes();

        // Keep side-table remap arrays sized to the newly swapped-in `prev` side tables.
        k.clip_remap.clear();
        k.clip_remap.resize(k.inh_clips.len(), 0);
        k.cold_remap.clear();
        k.cold_remap.resize(k.inh_cold.len(), 0);
        k.shifted_cold_remap.clear();
        k.shifted_cold_remap.resize(k.inh_cold.len(), ShiftedColdEntry::default());
        k.mod_remap.clear();
        k.mod_remap.resize(k.inh_mods.len(), 0);
        k.origin_remap.clear();
        k.origin_remap.resize(k.prev_shift_origins.len(), 0);
        k.sticky_remap.clear();
        k.sticky_remap.resize(k.sticky_frame.frames_len(), 0);
        k.prev_inh_mods_mutated = true;
        k.prev_nodes_gen = None;
        k.fits_stamp = None;
        k.old_identity_len = None;
        k.end_nodes_gen = None;
        k.end_present_count = 0; k.prev_topo_gen = None;
        k.base_cache = None;
        k.prev_lifted_gen = None;
        k.prev_paint_epoch = None;
        k.cur_layer_order_gen = None;
        k.same_layer_order = false;
        k.lifted_stamp = None;
        k.prev_cache_spans.clear();
        k.prev_cache_overflow = true;
        k.prev_growth_dirty.clear();
        k.prev_growth_dirty_overflow = true;
        k.prev_exiting_start = 0;
        k.deferred_recs.clear();
        k.deferred_recs_all = false;
        k.deferred_recs_stamp = None;
        k.clear_same_id_topo();
        k.bank.on_retry();
        k.swapped_from_bank = true;
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct PaintBank {
    entries: VecDeque<Box<ParkedPaintFrame>>,
    total_bytes: usize,
    origin_stack: Vec<(usize, NodeId, [f64; 2])>,
    moved_stack: Vec<usize>,
    /// Disjoint `(start, end, old_start)` spans copied by `keep_copy`, `keep_copy_siblings`, or
    /// non-rebased `copy_shifted` / `copy_shifted_or_siblings` this paint; each span covers
    /// complete sibling subtrees sharing one parent.
    kept_spans: Vec<(u32, u32, u32)>,
    cur_stamp_guard: Option<StampGuard>,
    prev_stamp_guard: Option<StampGuard>,
    #[cfg(any(test, feature = "test-helpers"))]
    last_copied_stamps: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    last_recomputed_stamps: usize,
}

impl PaintBank {
    #[inline]
    pub(super) fn on_swap(&mut self) {
        self.prev_stamp_guard = self.cur_stamp_guard.take();
        self.kept_spans.clear();
    }

    #[inline]
    pub(super) fn on_retry(&mut self) {
        self.cur_stamp_guard = None;
        self.prev_stamp_guard = None;
        self.kept_spans.clear();
    }

    #[inline(always)]
    pub(super) fn has_prev_guard(&self) -> bool {
        self.prev_stamp_guard.is_some()
    }

    #[inline]
    pub(super) fn can_capture_incremental(&self, guard: StampGuard) -> bool {
        !self.kept_spans.is_empty() && self.prev_stamp_guard == Some(guard)
    }

    #[inline]
    pub(super) fn record_kept_span(&mut self, start: u32, end: u32, old_start: u32, tree: &TreeState) {
        // Coalesce only adjacent spans sharing the same parent so `capture_incremental`'s single
        // per-span `origin_stack` / `moved_stack` check stays exact.
        if let Some(last) = self.kept_spans.last_mut()
            && last.1 == start
            && last.2.checked_add(last.1 - last.0) == Some(old_start)
            && tree.node(last.0 as usize).parent() == tree.node(start as usize).parent()
        {
            last.1 = end;
            return;
        }
        self.kept_spans.push((start, end, old_start));
    }

    #[inline]
    pub(super) fn finish_capture(&mut self, guard: Option<StampGuard>, copied: usize, recomputed: usize) {
        self.cur_stamp_guard = guard;
        self.kept_spans.clear();
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.last_copied_stamps = copied;
            self.last_recomputed_stamps = recomputed;
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        let _ = (copied, recomputed);
    }

    #[inline]
    pub fn clear(&mut self) {
        if !self.entries.is_empty() {
            self.entries = VecDeque::new();
            self.total_bytes = 0;
        }
        self.origin_stack.clear();
        self.moved_stack.clear();
        self.on_retry();
    }

    #[inline]
    pub fn shrink_scratch(&mut self, idle_rest: bool) {
        self.origin_stack.clear();
        self.moved_stack.clear();
        // `rest` / `trim_unused` may also defer overscan rows or call `Scene::shrink_to_live()`,
        // which can mutate `text_layout` / retired tracks without bumping `Node::epoch`.
        self.on_retry();
        if idle_rest || self.origin_stack.capacity() > 64 {
            self.origin_stack = Vec::new();
        }
        if idle_rest || self.moved_stack.capacity() > 64 {
            self.moved_stack = Vec::new();
        }
        if idle_rest || self.kept_spans.capacity() > 64 {
            self.kept_spans = Vec::new();
        }
    }

    #[inline]
    pub fn retained_bytes(&self) -> usize {
        self.total_bytes
            .saturating_add(
                self.entries.capacity().saturating_mul(std::mem::size_of::<Box<ParkedPaintFrame>>()),
            )
            .saturating_add(vb(&self.origin_stack))
            .saturating_add(vb(&self.moved_stack))
            .saturating_add(vb(&self.kept_spans))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    pub fn frame_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    pub(super) fn last_copied_stamps(&self) -> usize {
        self.last_copied_stamps
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    pub(super) fn last_recomputed_stamps(&self) -> usize {
        self.last_recomputed_stamps
    }

    fn push(&mut self, entry: Box<ParkedPaintFrame>) {
        if !ENABLED || entry.bytes > MAX_BANK_BYTES {
            return;
        }
        while self.entries.len() >= MAX_BANK_FRAMES
            || self.total_bytes.saturating_add(entry.bytes) > MAX_BANK_BYTES
        {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(entry.bytes);
        self.entries.push_back(entry);
    }

    fn retain_compatible(&mut self, key: u64, atlas_stamp: (u64, u64, u64, u64)) {
        if self.entries.is_empty() {
            return;
        }
        let mut removed = 0usize;
        self.entries.retain(|e| {
            let ok = e.key == key
                && e.atlas_stamp.2 == atlas_stamp.2
                && e.atlas_stamp.3 == atlas_stamp.3;
            if !ok {
                removed = removed.saturating_add(e.bytes);
            }
            ok
        });
        self.total_bytes = self.total_bytes.saturating_sub(removed);
    }
}

#[inline]
fn count_sample_hits(samples: &[(usize, NodeId)], prev: &[PaintRec]) -> usize {
    let allow_scan = prev.len() <= MAX_LINEAR_SCAN_NODES;
    let mut hits = 0usize;
    for &(idx, id) in samples {
        if prev.get(idx).is_some_and(|r| r.id == id)
            || (allow_scan && prev.iter().any(|r| r.id == id))
        {
            hits += 1;
        }
    }
    hits
}

/// Inspects a small strided sample of `nodes` against `k.prev`; when fewer than half match (e.g.
/// a tab switch), swaps in the best-matching compatible snapshot from `k.bank` (or records the
/// outgoing frame on a cold switch if it fits within `MAX_BANK_BYTES`).
#[inline]
pub fn maybe_swap_for_frame(
    k: &mut PaintKeep,
    tree: &TreeState,
    key: u64,
    atlas_stamp: (u64, u64, u64, u64),
) {
    let (n, cap) = (tree.live_len(), tree.slot_cap());
    if !ENABLED || n < MIN_BANK_NODES || k.prev.len() < MIN_BANK_NODES { return; }
    if k.key != Some(key) || k.prev_bank_stamps.len() != k.prev.len() { return; }
    let step = (cap / SAMPLE_COUNT).max(1);
    let (mut samples, mut count, mut idx) = ([(0usize, NodeId(0)); SAMPLE_COUNT], 0usize, step / 2);
    while count < SAMPLE_COUNT && idx < cap {
        if tree.is_alive(idx) { samples[count] = (idx, tree.node(idx).id); count += 1; idx += step; } else { idx += 1; }
    }
    let samples = &samples[..count];
    // Fast-path exact index match for steady same-tab frames (16 array loads).
    if samples.iter().filter(|&&(i, id)| k.prev.get(i).is_some_and(|r| r.id == id)).count() * 2 >= count {
        return;
    }
    let cur_hits = count_sample_hits(samples, &k.prev);
    if cur_hits * 2 >= count {
        return;
    }
    k.bank.retain_compatible(key, atlas_stamp);
    let mut best: Option<(usize, usize)> = None;
    for (bi, entry) in k.bank.entries.iter().enumerate() {
        let hits = count_sample_hits(samples, &entry.prev);
        if hits > cur_hits && hits >= 4 && best.is_none_or(|(_, bh)| hits > bh) {
            best = Some((bi, hits));
        }
    }
    if let Some((bi, _)) = best
        && let Some(mut entry) = k.bank.entries.remove(bi)
    {
        k.bank.total_bytes = k.bank.total_bytes.saturating_sub(entry.bytes);
        entry.swap_with_keep(k, key);
        k.bank.push(entry);
    } else if let Some(cloned) = ParkedPaintFrame::clone_from_keep(k, key) {
        k.bank.push(cloned);
    }
}
