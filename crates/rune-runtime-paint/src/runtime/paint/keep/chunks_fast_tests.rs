//! Differential tests for precomputed root-scroll ownership in `chunks` / `bg_safe` and
//! linearized virtual-origin reconciliation in `buffers`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;
use rune_motion::{Mount, NodeId, NodeSpec, Rect, Scene};
use rune_paint::{Instance, Kind, MAX_SPATIAL_NODES, NO_CLIP, SpatialNode, pack_kind_spatial};
use rune_runtime::runtime::RuntimeCore;
use rune_runtime::runtime::paint::damage_emit::{bg_safe_get, bg_safe_set, exact_int_clip};
use rune_runtime::runtime::paint::spatial::{DrawChunk, SpatialEntry, SpatialKind};

use crate::el::virtual_list::SCENE_ORIGIN_SPAN;
use crate::runtime::motion::scene_access::SceneReadCtx;
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::helpers::SameBandSubtree;
use crate::runtime::paint::inh::Inh;
use crate::runtime::types::{Node, NodeFlags, TreeState};
use crate::{Cx, El, Env, Runtime, el};

use super::super::buffers::{PaintKeepBuffersCoreExt, SceneStamp};
use super::super::{PaintRec, SCAN_MOVED};
use super::{LoopSpatialPatch, build_root_scroll_owners, compute_scroll_bg_safe_mask};

const VP: [f32; 4] = [0.0, 0.0, 100.0, 100.0];
const VP_SIZE: (u32, u32) = (100, 100);
const EXACT_CLIP: [f32; 4] = [10.0, 10.0, 50.0, 50.0];
const FRAC_CLIP: [f32; 4] = [10.5, 10.0, 50.0, 50.0];

fn empty_view(_: &(), _: &mut Cx<()>) -> El { el() }

fn new_runtime() -> Runtime<()> {
    crate::register_paint_hooks();
    Runtime::new((), empty_view, (100.0, 100.0), Env::new(true, 1.0))
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    *state = x;
    x
}

fn entry_of(kind: SpatialKind, parent: u16, id: u64) -> SpatialEntry {
    SpatialEntry { parent, node_id: NodeId(id), kind, ..SpatialEntry::IDENTITY }
}

fn rect_inst(sid: u16, rect: [f32; 4]) -> Instance {
    let mut inst = Instance::zeroed();
    inst.params[1] = pack_kind_spatial(Kind::Rect, sid);
    (inst.rect, inst.fill, inst.clip) = (rect, [1.0, 1.0, 1.0, 1.0], NO_CLIP);
    inst
}

fn ref_finish_mask(entries: &[SpatialEntry], chunks: &[DrawChunk], init_mask: [u64; 4], min_ci: usize) -> [u64; 4] {
    let mut mask = init_mask;
    if mask == [0; 4] { return mask; }
    let len = entries.len().min(MAX_SPATIAL_NODES);
    for (sid, root) in entries[..len].iter().enumerate().skip(1) {
        if !root.is_scroll() || root.parent != 0 { continue; }
        let sid_u16 = sid as u16;
        let first_own = chunks.iter().position(|ch| {
            let mut s = ch.spatial_id;
            if s == sid_u16 { return true; }
            if s == 0 { return false; }
            let Some(first) = entries.get(usize::from(s)) else { return false; };
            if first.is_sticky() || first.is_rigid_translate() { return first.parent == sid_u16; }
            while s != 0 && s != sid_u16 {
                let Some(e) = entries.get(usize::from(s)) else { return false; };
                if !e.is_scroll() || e.parent >= s { return false; }
                s = e.parent;
            }
            s == sid_u16
        });
        if first_own.is_some_and(|pos| pos > min_ci) { mask[sid / 64] &= !(1u64 << (sid % 64)); }
    }
    mask
}

fn ref_first_own(entries: &[SpatialEntry], chunks: &[DrawChunk], nodes: &[SpatialNode]) -> [usize; MAX_SPATIAL_NODES] {
    let len = entries.len().min(nodes.len()).min(MAX_SPATIAL_NODES);
    let (mut first_own, mut remaining) = ([0usize; MAX_SPATIAL_NODES], 0usize);
    for (sid, (entry, node)) in entries[..len].iter().zip(&nodes[..len]).enumerate().skip(1) {
        if entry.is_scroll() && entry.parent == 0 && exact_int_clip(node.clip, VP_SIZE).is_some() {
            first_own[sid] = usize::MAX;
            remaining += 1;
        }
    }
    if remaining == 0 { return first_own; }
    for (ci, ch) in chunks.iter().enumerate() {
        let csid = usize::from(ch.spatial_id);
        if csid < len && first_own[csid] == usize::MAX { first_own[csid] = ci; remaining -= 1; }
        if let Some(e) = entries.get(csid) {
            if e.is_scroll() {
                let mut anc = usize::from(e.parent);
                while anc != 0 && anc < len && entries[anc].is_scroll() {
                    if first_own[anc] == usize::MAX { first_own[anc] = ci; remaining -= 1; }
                    let next = usize::from(entries[anc].parent);
                    if next >= anc { break; }
                    anc = next;
                }
            } else if e.is_sticky() || e.is_rigid_translate() {
                let parent = usize::from(e.parent);
                if parent < len && first_own[parent] == usize::MAX { first_own[parent] = ci; remaining -= 1; }
            }
        }
        if remaining == 0 { break; }
    }
    first_own
}

fn check_bg_safe_poison(entries: &[SpatialEntry], nodes: &[SpatialNode], base_sids: &[u16], poison_pos: usize, label: &str) {
    let poison_inst = [rect_inst(0, [20.0, 20.0, 10.0, 10.0])];
    let mut chunks: Vec<DrawChunk> = base_sids.iter().enumerate().map(|(i, sid)| {
        DrawChunk { chunk_id: (i + 1) as u64, revision: 1, spatial_id: *sid, range: 0..0, local_bounds: [0, 0, 0, 0] }
    }).collect();
    chunks.insert(poison_pos, DrawChunk { chunk_id: 99_999, revision: 1, spatial_id: 0, range: 0..1, local_bounds: [0, 0, 100, 100] });
    let actual = compute_scroll_bg_safe_mask(&poison_inst, &chunks, entries, nodes, VP);
    let expected_first = ref_first_own(entries, &chunks, nodes);
    let first_oob = chunks.iter().position(|c| usize::from(c.spatial_id) >= nodes.len());
    let len = entries.len().min(nodes.len()).min(MAX_SPATIAL_NODES);
    let mut expected = [0u64; 4];
    for (sid, (entry, node)) in entries[..len].iter().zip(&nodes[..len]).enumerate().skip(1) {
        if entry.is_scroll() && entry.parent == 0 && exact_int_clip(node.clip, VP_SIZE).is_some()
            && expected_first[sid] <= poison_pos && first_oob.is_none_or(|oob| expected_first[sid] <= oob)
        {
            bg_safe_set(&mut expected, sid);
        }
    }
    assert_eq!(actual, expected, "{label}: bg_safe mask mismatch");
}

fn run_finish_mask(
    core: &mut RuntimeCore, entries: &[SpatialEntry], nodes: &[SpatialNode],
    chunk_sids: &[u16], init_mask: [u64; 4], patched: &[u32],
) -> ([u64; 4], Vec<DrawChunk>) {
    core.instances = chunk_sids.iter().map(|sid| rect_inst(*sid, [10.0, 10.0, 10.0, 10.0])).collect();
    let chunks: Vec<DrawChunk> = chunk_sids.iter().enumerate().map(|(ci, sid)| {
        DrawChunk { chunk_id: (ci + 1) as u64, revision: 1, spatial_id: *sid, range: ci..(ci + 1), local_bounds: [10, 10, 20, 20] }
    }).collect();
    {
        let sp = &mut core.paint.spatial;
        (sp.entries, sp.nodes, sp.draw_chunks) = (entries.to_vec(), nodes.to_vec(), chunks.clone());
        sp.prev_draw_chunks.clear();
        sp.has_layer_effects_in_chunks = false;
        (sp.scroll_bg_safe_mask, sp.frame_vp, sp.last_damage_gen, sp.prev_vp_size) = (init_mask, VP, 1, Some(VP_SIZE));
    }
    let stamp = core.instances_digest_key();
    core.paint.spatial.draw_chunks_stamp = stamp;
    let patch = LoopSpatialPatch::begin(core, stamp, VP);
    patch.finish(core, patched);
    (core.paint.spatial.scroll_bg_safe_mask, chunks)
}

#[test]
fn root_scroll_owners_and_masks_match_reference_edges() {
    use SpatialKind::{LiveRect, RigidTranslate, Scroll, Sticky};
    assert_eq!(build_root_scroll_owners(&[]), [0u16; MAX_SPATIAL_NODES]);
    assert_eq!(build_root_scroll_owners(&[SpatialEntry::IDENTITY]), [0u16; MAX_SPATIAL_NODES]);
    let entries = vec![
        SpatialEntry::IDENTITY,
        entry_of(Scroll, 0, 1), entry_of(Scroll, 1, 2), entry_of(Scroll, 2, 3),            // 1..=3: root & nested scroll -> 1
        entry_of(Sticky, 1, 4), entry_of(RigidTranslate, 1, 5),                            // 4..=5: sticky/rigid under root -> 1
        entry_of(Sticky, 2, 6), entry_of(RigidTranslate, 2, 7), entry_of(Sticky, 4, 8),    // 6..=8: nested sticky/rigid -> 0
        entry_of(Scroll, 4, 9), entry_of(Scroll, 5, 10), entry_of(LiveRect, 1, 11),        // 9..=11: scroll under sticky/rigid, live rect -> 0
        entry_of(Sticky, 0, 12), entry_of(Scroll, 13, 13),                                 // 12..=13: sticky under 0, self-loop -> 0
        entry_of(Scroll, 15, 14), entry_of(Scroll, 14, 15), entry_of(Scroll, 17, 16),      // 14..=16: 2-cycle, forward scroll -> 0
        entry_of(Scroll, 0, 17), entry_of(Sticky, 17, 18),                                 // 17..=18: root 17 & sticky -> 17
        entry_of(Scroll, 999, 19), entry_of(Sticky, 20, 20),                               // 19..=20: OOB parent, sticky self-loop -> 0
        entry_of(Sticky, 22, 21), entry_of(Scroll, 0, 22),                                 // 21..=22: forward sticky, root 22 -> 22
    ];
    let expected: [u16; 23] = [0, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 17, 17, 0, 0, 22, 22];
    assert_eq!(&build_root_scroll_owners(&entries)[..expected.len()], &expected);

    let mut nodes = vec![SpatialNode::IDENTITY; entries.len()];
    for node in nodes.iter_mut().skip(1) { node.clip = EXACT_CLIP; }
    let mut rt = new_runtime();
    let core = rt.core_mut();
    let sids: Vec<u16> = vec![0, 3, 0, 18, 2, 16, 21, 999];
    let mut init_mask = [0u64; 4];
    for sid in [0usize, 1, 6, 17, 22, 200] { bg_safe_set(&mut init_mask, sid); }
    for min_ci in 0usize..7 {
        let (got, chunks) = run_finish_mask(core, &entries, &nodes, &sids, init_mask, &[min_ci as u32]);
        assert_eq!(got, ref_finish_mask(&entries, &chunks, init_mask, min_ci), "min_ci={min_ci}");
        assert!(bg_safe_get(got, 0) && bg_safe_get(got, 6) && bg_safe_get(got, 200));
    }
    assert_eq!(run_finish_mask(core, &entries, &nodes, &sids, init_mask, &[]).0, init_mask);
    assert_eq!(run_finish_mask(core, &entries, &nodes, &sids, [0; 4], &[0]).0, [0; 4]);

    let mut full_e = vec![SpatialEntry::IDENTITY; MAX_SPATIAL_NODES];
    (full_e[254], full_e[255]) = (entry_of(Scroll, 0, 254), entry_of(Scroll, 0, 255));
    let mut full_n = vec![SpatialNode::IDENTITY; MAX_SPATIAL_NODES];
    (full_n[254].clip, full_n[255].clip) = (EXACT_CLIP, EXACT_CLIP);
    let mut full_m = [0u64; 4];
    bg_safe_set(&mut full_m, 254);
    bg_safe_set(&mut full_m, 255);
    let got_hi = run_finish_mask(core, &full_e, &full_n, &[0, 255], full_m, &[0]).0;
    assert!(bg_safe_get(got_hi, 254) && !bg_safe_get(got_hi, 255));
    check_bg_safe_poison(&full_e, &full_n, &[255], 1, "full-255-before");
    check_bg_safe_poison(&full_e, &full_n, &[255], 0, "full-255-after");
}

#[test]
fn root_scroll_owners_and_masks_match_reference_randomized() {
    let kinds = [SpatialKind::Scroll, SpatialKind::Sticky, SpatialKind::LiveRect, SpatialKind::RigidTranslate];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rt = new_runtime();
    let core = rt.core_mut();
    for trial in 0usize..240 {
        let len = 2 + (next_u64(&mut seed) as usize % 36);
        let malformed = trial >= 160;
        let mut entries = Vec::with_capacity(len);
        entries.push(SpatialEntry::IDENTITY);
        for s in 1..len {
            let kind = kinds[next_u64(&mut seed) as usize % kinds.len()];
            let parent = if !malformed {
                if next_u64(&mut seed) % 3 == 0 { 0 } else { (next_u64(&mut seed) as usize % s) as u16 }
            } else {
                match next_u64(&mut seed) % 5 {
                    0 => 0,
                    1 => (next_u64(&mut seed) as usize % s) as u16,
                    2 => s as u16,
                    3 => (s + (next_u64(&mut seed) as usize % (len - s))) as u16,
                    _ => (len + (next_u64(&mut seed) as usize % 8)) as u16,
                }
            };
            entries.push(entry_of(kind, parent, s as u64));
        }
        let mut nodes = vec![SpatialNode::IDENTITY; len];
        for node in nodes.iter_mut().skip(1) { node.clip = if next_u64(&mut seed) % 4 == 0 { FRAC_CLIP } else { EXACT_CLIP }; }
        let c_len = 1 + (next_u64(&mut seed) as usize % 48);
        let mut sids: Vec<u16> = (0..c_len).map(|_| (next_u64(&mut seed) as usize % (len + 2)) as u16).collect();
        let min_ci = next_u64(&mut seed) as usize % c_len;
        sids[min_ci] = (next_u64(&mut seed) as usize % len) as u16;
        let init_mask = [next_u64(&mut seed), next_u64(&mut seed), next_u64(&mut seed), next_u64(&mut seed)];
        let (got, chunks) = run_finish_mask(core, &entries, &nodes, &sids, init_mask, &[min_ci as u32]);
        assert_eq!(got, ref_finish_mask(&entries, &chunks, init_mask, min_ci), "trial={trial} malformed={malformed}");
        if !malformed {
            let poison_pos = next_u64(&mut seed) as usize % (c_len + 1);
            check_bg_safe_poison(&entries, &nodes, &sids, poison_pos, "rand-preorder");
        }
    }
}

fn check_virtual_reconcile(
    core: &mut RuntimeCore, specs: &[(u64, Option<usize>, bool, bool)], extra_index: &[(u64, usize)],
    cur: &[(NodeId, f64)], prev: &[(NodeId, f64)], row_deltas: &[(usize, f64)],
    n: usize, sync_topo: bool, label: &str,
) {
    let slot_cap = specs.len();
    core.tree = TreeState::new();
    for spec in specs {
        let mut node = Node::tombstone();
        node.id = NodeId(spec.0);
        node.set_parent(spec.1);
        node.flags.set(NodeFlags::VIRTUAL_LIST, spec.2);
        assert!(core.tree.push_node_for_test(node) < slot_cap);
    }
    if sync_topo {
        core.tree.sync_topo();
        let mut freed = false;
        for (slot, spec) in specs.iter().enumerate() {
            if !spec.3 { assert_eq!(core.tree.free_slot(slot).id, NodeId(spec.0)); freed = true; }
        }
        if freed { core.tree.sync_topo(); }
    }
    core.tree.node_index.rebuild(slot_cap);
    for (slot, spec) in specs.iter().enumerate() { if spec.3 { core.tree.node_index.insert(NodeId(spec.0), slot); } }
    for extra in extra_index { core.tree.node_index.insert(NodeId(extra.0), extra.1); }
    core.tree.node_index.mark_synced(core.tree.live_len());

    core.scene = Scene::new();
    for row in row_deltas {
        if core.tree.is_alive(row.0) {
            core.scene.insert(core.tree.node(row.0).id, NodeSpec::new(Rect::new(0.0, 100.0, 20.0, 10.0)), Mount::Initial);
        }
    }
    assert!(core.scene.frame_at(0.0).exited.is_empty());
    let mut prev_stamps: Vec<SceneStamp> = vec![SceneStamp::NONE; slot_cap.max(1)];
    for row in row_deltas {
        if core.tree.is_alive(row.0) {
            let cur_s = SceneStamp::capture(SceneReadCtx::new(&core.tree, &core.commit.layout, &core.scene), core.tree.node(row.0));
            assert!(cur_s.rect[0].is_finite(), "{label}: row {} not presented", row.0);
            prev_stamps[row.0] = SceneStamp { rect: [cur_s.rect[0], cur_s.rect[1] + row.1 as f32, cur_s.rect[2], cur_s.rect[3]], state_hash: cur_s.state_hash };
        }
    }

    let mut ref_stepped: Vec<(u32, f64)> = Vec::new();
    for c_item in cur {
        let Some(p_item) = prev.iter().find(|p| p.0 == c_item.0) else { continue; };
        let delta = c_item.1 - p_item.1;
        if delta == 0.0 || !delta.is_finite() || (delta % SCENE_ORIGIN_SPAN) != 0.0 || delta.abs() >= 65_536.0 || f64::from(delta as f32) != delta { continue; }
        if let Some(list_idx) = core.tree.slot_of_id(c_item.0) && list_idx < n { ref_stepped.push((list_idx as u32, delta)); }
    }
    let mut ref_flags = vec![SCAN_MOVED; slot_cap];
    for (s_idx, entry) in ref_stepped.iter().enumerate() {
        let li = entry.0 as usize;
        let overlaps = ref_stepped.iter().enumerate().any(|(o, oe)| {
            let oi = oe.0 as usize;
            o != s_idx && (li == oi || core.tree.contains_descendant(li, oi) || core.tree.contains_descendant(oi, li))
        });
        if overlaps { continue; }
        let mut sub = SameBandSubtree::descendants(&core.tree, li);
        while let Some(j) = sub.next(&core.tree) {
            if j >= slot_cap || core.tree.node(j).virtual_list() { continue; }
            let ps = prev_stamps[j];
            if ps.rect[0].is_finite() && ((f64::from(100.0f32) + entry.1) - f64::from(ps.rect[1])) == 0.0 { ref_flags[j] &= !SCAN_MOVED; }
        }
    }

    core.paint.spatial.frame_enabled = false;
    {
        let k = core.paint.keep.or_insert();
        (k.cur_virtual_origins, k.prev_virtual_origins) = (cur.to_vec(), prev.to_vec());
        k.stepped_virtual_origins.clear();
        (k.scan_flags, k.prev, k.inh, k.prev_scene_stamps) = (vec![SCAN_MOVED; slot_cap], vec![PaintRec::default(); slot_cap], vec![Inh::default(); slot_cap], prev_stamps);
    }
    core.reconcile_virtual_origin_steps(n, true);
    let k = core.paint.keep.or_insert();
    assert!(k.stepped_virtual_origins.is_sorted_by_key(|e| e.0), "{label}: unsorted stepped");
    let mut got: Vec<(u32, u64)> = k.stepped_virtual_origins.iter().map(|e| (e.0, e.1.to_bits())).collect();
    let mut exp: Vec<(u32, u64)> = ref_stepped.iter().map(|e| (e.0, e.1.to_bits())).collect();
    got.sort_unstable();
    exp.sort_unstable();
    assert_eq!(got, exp, "{label}: stepped mismatch");
    assert_eq!(k.scan_flags, ref_flags, "{label}: scan_flags mismatch");
}

#[test]
fn reconcile_virtual_origins_matches_reference_edges_and_randomized() {
    let s = SCENE_ORIGIN_SPAN;
    let mut rt = new_runtime();
    let core = rt.core_mut();
    let specs = vec![
        (1, None, false, true), (2, Some(4), true, true), (3, Some(1), false, true), (4, Some(4), false, true),
        (5, Some(0), true, true), (6, Some(0), true, true), (7, Some(5), false, true), (8, Some(0), true, true),
        (9, Some(7), false, true), (10, Some(0), true, true), (11, Some(9), false, true), (12, Some(0), true, false),
    ];
    let cur = vec![(NodeId(2), s), (NodeId(5), -s), (NodeId(6), 0.0), (NodeId(6), s), (NodeId(8), s), (NodeId(10), 2.0 * s), (NodeId(12), s), (NodeId(12), 2.0 * s), (NodeId(50), s), (NodeId(99), s)];
    let prev = vec![(NodeId(2), 0.0), (NodeId(5), 0.0), (NodeId(6), 0.0), (NodeId(6), s), (NodeId(8), s), (NodeId(8), 0.0), (NodeId(10), 0.0), (NodeId(12), 0.0), (NodeId(50), 0.0)];
    check_virtual_reconcile(core, &specs, &[(12, 11), (50, 9)], &cur, &prev, &[(2, s), (3, -s), (6, s), (8, s), (10, 2.0 * s)], specs.len(), true, "edges");

    let bridge = vec![(1, Some(3), true, true), (2, Some(0), false, true), (3, None, true, true), (4, Some(2), false, true)];
    check_virtual_reconcile(core, &bridge, &[], &[(NodeId(1), s), (NodeId(3), s)], &[(NodeId(1), 0.0), (NodeId(3), 0.0)], &[(1, s)], 3, true, "bridge-past-n");

    let cyc = vec![(1, Some(1), true, true), (2, Some(0), true, true), (3, Some(2), true, true), (4, Some(2), false, true)];
    check_virtual_reconcile(core, &cyc, &[], &[(NodeId(1), s), (NodeId(2), s), (NodeId(3), s)], &[(NodeId(1), 0.0), (NodeId(2), 0.0), (NodeId(3), 0.0)], &[(3, s)], 4, false, "cycle");

    let mut seed = 0x517C_C1B7_2722_0A95u64;
    let deltas = [0.0, s, -s, 2.0 * s, 100.0, 65_536.0, -65_536.0, f64::NAN, f64::INFINITY];
    for _ in 0usize..64 {
        let lists = 1 + (next_u64(&mut seed) as usize % 20);
        let mut order: Vec<usize> = (0..lists).collect();
        for i in (1..lists).rev() { order.swap(i, next_u64(&mut seed) as usize % (i + 1)); }
        let mut parents: Vec<Option<usize>> = vec![None; lists];
        for (pos, slot) in order.iter().enumerate().skip(1) {
            if next_u64(&mut seed) % 3 != 0 { parents[*slot] = Some(order[next_u64(&mut seed) as usize % pos]); }
        }
        let mut r_specs: Vec<(u64, Option<usize>, bool, bool)> = parents.iter().enumerate().map(|(i, p)| ((i + 1) as u64, *p, true, true)).collect();
        let r_rows: Vec<(usize, f64)> = (0..lists).map(|i| { r_specs.push(((lists + i + 1) as u64, Some(i), false, true)); (lists + i, s) }).collect();
        let mut r_cur: Vec<(NodeId, f64)> = (0..lists).map(|_| (NodeId(1 + (next_u64(&mut seed) % (lists as u64 + 2))), deltas[next_u64(&mut seed) as usize % deltas.len()])).collect();
        let mut r_prev: Vec<(NodeId, f64)> = (0..lists).map(|_| (NodeId(1 + (next_u64(&mut seed) % (lists as u64 + 2))), if next_u64(&mut seed) % 4 == 0 { s } else { 0.0 })).collect();
        r_cur.sort_by_key(|e| e.0.0);
        r_prev.sort_by_key(|e| e.0.0);
        check_virtual_reconcile(core, &r_specs, &[], &r_cur, &r_prev, &r_rows, r_specs.len(), true, "rand");
    }
}

#[test]
fn reconcile_virtual_origins_spills_past_256_stack_bitset() {
    let s = SCENE_ORIGIN_SPAN;
    let mut rt = new_runtime();
    let core = rt.core_mut();
    for count in [0usize, 1, 2, 63, 64, 65, 127, 128, 129, 254, 255, 256, 257, 258, 299, 300] {
        let mut specs: Vec<(u64, Option<usize>, bool, bool)> = (0..count).map(|i| {
            let p = if i == 0 && count > 256 { Some(256) } else if i == 257 && count > 257 { Some(255) } else { None };
            ((i + 1) as u64, p, true, true)
        }).collect();
        let mut rows: Vec<(usize, f64)> = Vec::with_capacity(count);
        let mut cur: Vec<(NodeId, f64)> = Vec::with_capacity(count + 1);
        let mut prev: Vec<(NodeId, f64)> = Vec::with_capacity(count + 1);
        for i in 0..count {
            specs.push(((count + i + 1) as u64, Some(i), false, true));
            rows.push((count + i, s));
            cur.push((NodeId((i + 1) as u64), s));
            prev.push((NodeId((i + 1) as u64), 0.0));
        }
        let mut extra: Vec<(u64, usize)> = Vec::new();
        if count == 300 {
            extra.push((999, 258));
            cur.push((NodeId(999), s));
            prev.push((NodeId(999), 0.0));
        }
        check_virtual_reconcile(core, &specs, &extra, &cur, &prev, &rows, specs.len(), true, "spill");
    }
}
