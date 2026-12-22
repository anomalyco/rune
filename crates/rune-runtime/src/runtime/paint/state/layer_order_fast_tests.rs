use crate::el::{RoleTag, Visual, VisualFlags};
use crate::runtime::types::{
    Node, NodeColdSlot, NodeFlags, NodeGeomFlags, NodeKey, NodeLayoutFlags, NodePath, NodeTables,
    ParentIdx, TreeState,
};
use rune_layout::SlotId;
use rune_motion::NodeId;

use super::{NONE, PaintState, move_before, order_exit_pairs, place_exit_slots};

fn bare_node(id: u64, parent: Option<usize>) -> Node {
    Node {
        id: NodeId(id), path: NodePath::empty(), key: NodeKey::NONE, handlers: Default::default(),
        cold: NodeColdSlot::NONE, vis: Visual::default(), taffy: SlotId::default(), epoch: 1u32,
        flags: NodeFlags::default(), parent_idx: ParentIdx::from_option(parent),
        role_tag: RoleTag::GROUP, vis_flags: VisualFlags::default(),
        hover_within_idx: NodeTables::NO_HOVER_WITHIN, motion_idx: NodeTables::DEFAULT_MOTION,
        geom_flags: NodeGeomFlags::ZERO, layout_flags: NodeLayoutFlags::default(),
        lang_idx: NodeTables::NO_LANG,
    }
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13u32;
    x ^= x >> 7u32;
    x ^= x << 17u32;
    *state = x;
    x
}

fn reference_order_pairs(input: &[(u32, u32)], ex: &[usize]) -> Vec<(u32, u32)> {
    let mut placed = input.to_vec();
    if placed.len() <= 1 {
        return placed;
    }
    let ex_pos = |e: u32| ex.iter().position(|&s| s == e as usize).unwrap_or(usize::MAX);
    rune_core::sort::small_sort_unstable_by(&mut placed, |a, b| {
        (ex_pos(a.0), a.0, a.1) < (ex_pos(b.0), b.0, b.1)
    });
    let mut ordered = Vec::with_capacity(placed.len());
    let mut done = vec![false; placed.len()];
    for _ in 0..placed.len() {
        let mut progressed = false;
        for idx in 0..placed.len() {
            if done[idx] { continue; }
            let s = placed[idx].1;
            let blocked = placed.iter().zip(done.iter()).any(|(it, d)| !*d && it.0 == s);
            if !blocked {
                done[idx] = true;
                ordered.push(placed[idx]);
                progressed = true;
            }
        }
        if !progressed { break; }
    }
    for (idx, item) in placed.iter().copied().enumerate() {
        if !done[idx] { ordered.push(item); }
    }
    ordered
}

fn reference_place_exit_slots(
    first: &mut [u32],
    next: &mut [u32],
    tree: &TreeState,
    n: usize,
    rank: &impl Fn(usize) -> (i32, u16),
) {
    let mut placed: Vec<(u32, u32)> = Vec::with_capacity(tree.exit_slots.len());
    for (&exit_id, &before_id) in &tree.exit_slots {
        let Some(e) = tree.slot_of_id(exit_id) else { continue };
        let Some(s) = tree.slot_of_id(before_id) else { continue };
        if e >= n || s >= n || e == s || tree.parent_of(e) != tree.parent_of(s) { continue; }
        if (tree.has_sticky || tree.has_paint_order) && rank(e) != rank(s) { continue; }
        placed.push((e as u32, s as u32));
    }
    let ordered = reference_order_pairs(&placed, tree.exiting_slots_slice());
    if ordered.len() <= 8 {
        for (e, s) in ordered {
            move_before(first, next, tree.parent_of(e as usize).map_or(0, |p| p + 1), e, s);
        }
        return;
    }
    let mut prev = vec![NONE; n];
    for &head in first.iter().take(n + 1) {
        let mut cur = head;
        while cur != NONE {
            let nxt = next[cur as usize];
            if nxt != NONE { prev[nxt as usize] = cur; }
            cur = nxt;
        }
    }
    for (e, s) in ordered {
        let (eu, su) = (e as usize, s as usize);
        if next[eu] == s { continue; }
        let parent = tree.parent_of(eu).map_or(0, |p| p + 1);
        let (pe, ae) = (prev[eu], next[eu]);
        if pe != NONE { next[pe as usize] = ae; } else { first[parent] = ae; }
        if ae != NONE { prev[ae as usize] = pe; }
        let ps = prev[su];
        next[eu] = s;
        prev[eu] = ps;
        prev[su] = e;
        if ps != NONE { next[ps as usize] = e; } else { first[parent] = e; }
    }
}

fn run_fast_order(
    input: &[(u32, u32)],
    ex: &[usize],
    n: usize,
    round: &mut Vec<u32>,
    table: &mut Vec<u32>,
    order: &mut Vec<u32>,
) -> Vec<(u32, u32)> {
    if input.len() <= 1 {
        return input.to_vec();
    }
    let mut chunks: Vec<[u32; 2]> = input.iter().map(|it| [it.0, it.1]).collect();
    order_exit_pairs(&mut chunks, ex, n, round, table, order);
    assert_eq!(table.len(), n);
    assert!(table.iter().all(|&v| v == NONE), "table must stay reset to NONE");
    if order.is_empty() {
        return chunks.iter().map(|c| (c[0], c[1])).collect();
    }
    assert_eq!(order.len(), chunks.len());
    order.iter().map(|&idx| (chunks[idx as usize][0], chunks[idx as usize][1])).collect()
}

fn build_tree(parents: &[Option<usize>], exiting_order: &[usize]) -> TreeState {
    let mut tree = TreeState::new();
    let n = parents.len();
    for (slot, &parent) in parents.iter().enumerate() {
        assert_eq!(tree.push_node_for_test(bare_node((slot + 1) as u64, parent)), slot);
    }
    for &slot in exiting_order {
        tree.set_slot_exiting_for_test(slot, true);
    }
    tree.node_index.rebuild(n);
    for slot in 0..n {
        tree.node_index.insert(NodeId((slot + 1) as u64), slot);
    }
    tree.node_index.mark_synced(n);
    tree.sync_topo();
    tree
}

fn init_sibling_lists(tree: &TreeState, n: usize) -> (Vec<u32>, Vec<u32>) {
    let mut first = vec![NONE; n + 1];
    let mut next = vec![NONE; n];
    for (i, _) in tree.walk_nodes_rev() {
        let parent = tree.parent_of(i).map_or(0, |p| p + 1);
        next[i] = first[parent];
        first[parent] = i as u32;
    }
    (first, next)
}

#[test]
fn order_empty_singleton_and_threshold_sizes() {
    let (mut round, mut table, mut order) = (Vec::new(), Vec::new(), Vec::new());
    for m in 0..=9usize {
        let n = m + 4;
        let input: Vec<(u32, u32)> = (0..m).map(|i| (i as u32, (i + 1) as u32)).collect();
        let ex: Vec<usize> = (0..m).rev().collect();
        assert_eq!(run_fast_order(&input, &ex, n, &mut round, &mut table, &mut order), reference_order_pairs(&input, &ex), "m={m}");
        assert_eq!(run_fast_order(&input, &[], n, &mut round, &mut table, &mut order), reference_order_pairs(&input, &[]), "m={m} empty ex");
    }
}

#[test]
fn order_chains_trees_cycles_and_self_loops() {
    let (mut round, mut table, mut order) = (Vec::new(), Vec::new(), Vec::new());

    // 500-node forward chain (500 rounds) and reverse chain (1 round, identity fast path).
    let fwd_len = 500usize;
    let fwd: Vec<(u32, u32)> = (0..fwd_len).map(|i| (i as u32, (i + 1) as u32)).collect();
    let ex_fwd: Vec<usize> = (0..fwd_len).collect();
    let expected_fwd: Vec<(u32, u32)> = fwd.iter().copied().rev().collect();
    assert_eq!(run_fast_order(&fwd, &ex_fwd, fwd_len + 1, &mut round, &mut table, &mut order), expected_fwd);
    let ex_rev: Vec<usize> = (0..fwd_len).rev().collect();
    assert_eq!(run_fast_order(&fwd, &ex_rev, fwd_len + 1, &mut round, &mut table, &mut order), expected_fwd);
    assert!(order.is_empty(), "single-round reverse chain uses identity fast path");

    // 64-node forward chain directly against the reference triple loop.
    let mid: Vec<(u32, u32)> = (0..64usize).map(|i| (i as u32, (i + 1) as u32)).collect();
    let ex_mid: Vec<usize> = (0..64usize).collect();
    assert_eq!(run_fast_order(&mid, &ex_mid, 65, &mut round, &mut table, &mut order), reference_order_pairs(&mid, &ex_mid));

    let cases: &[(&[(u32, u32)], &[usize], usize)] = &[
        // Multi-branch trees sharing anchor 5 (ex order preserved for independent pairs).
        (&[(1, 5), (2, 5), (3, 2), (4, 2)], &[4, 1, 3, 2], 8),
        // Self-loops alongside acyclic items.
        (&[(0, 0), (1, 2), (3, 3), (2, 4)], &[0, 1, 2, 3], 6),
        // Pure 2-cycle and 3-cycle.
        (&[(0, 1), (1, 0)], &[0, 1], 4),
        (&[(2, 0), (0, 1), (1, 2)], &[0, 1, 2], 4),
        // Tree hanging off a cycle (0 -> 1 -> 2 -> 1, 3 -> 0, 4 -> 5 acyclic).
        (&[(0, 1), (1, 2), (2, 1), (3, 0), (4, 5)], &[0, 1, 2, 3, 4], 8),
        // Round-0 acyclic after cycle (must NOT trigger identity skip).
        (&[(0, 1), (1, 0), (2, 5)], &[0, 1, 2], 6),
        // Disconnected components.
        (&[(0, 1), (1, 9), (4, 3), (3, 8), (6, 7), (7, 6)], &[0, 4, 6, 1, 3, 7], 12),
    ];
    for (ci, case) in cases.iter().enumerate() {
        let (input, ex, n) = *case;
        assert_eq!(run_fast_order(input, ex, n, &mut round, &mut table, &mut order), reference_order_pairs(input, ex), "case {ci}");
    }

    let all_cyc: [(u32, u32); 3] = [(0, 1), (1, 0), (2, 2)];
    assert_eq!(run_fast_order(&all_cyc, &[0, 1, 2], 4, &mut round, &mut table, &mut order), reference_order_pairs(&all_cyc, &[0, 1, 2]));
    assert!(order.is_empty(), "all-cycle input uses identity fast path");
}

#[test]
fn order_duplicate_ex_non_exiting_oob_and_duplicate_e() {
    let (mut round, mut table, mut order) = (vec![77u32; 19], vec![99u32; 31], vec![55u32; 13]);
    let input: [(u32, u32); 5] = [(2, 5), (0, 2), (4, 5), (1, 4), (3, 5)];
    let ex: [usize; 7] = [999, 2, 4, 2, 0, 500, 4];
    assert_eq!(run_fast_order(&input, &ex, 8, &mut round, &mut table, &mut order), reference_order_pairs(&input, &ex));

    let dup_e: [(u32, u32); 6] = [(1, 2), (0, 1), (1, 3), (2, 4), (3, 4), (1, 2)];
    assert_eq!(run_fast_order(&dup_e, &[0, 1, 2, 3], 6, &mut round, &mut table, &mut order), reference_order_pairs(&dup_e, &[0, 1, 2, 3]));

    let dup_cyc: [(u32, u32); 5] = [(0, 1), (1, 2), (1, 3), (3, 1), (2, 4)];
    assert_eq!(run_fast_order(&dup_cyc, &[0, 1, 2, 3], 6, &mut round, &mut table, &mut order), reference_order_pairs(&dup_cyc, &[0, 1, 2, 3]));
}

#[test]
fn order_randomized_matches_reference() {
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let (mut round, mut table, mut order) = (Vec::new(), Vec::new(), Vec::new());
    for seed in 0..1_200usize {
        let m = (xorshift64(&mut rng) as usize) % 33;
        let n = (m + ((xorshift64(&mut rng) as usize) % 16)).max(1);
        let allow_dup_e = seed % 20 == 0 && n > 1;
        let mut used = vec![false; n];
        let mut input = Vec::with_capacity(m);
        for _ in 0..m {
            let mut e = (xorshift64(&mut rng) as usize) % n;
            if !allow_dup_e {
                while used[e] { e = (e + 1) % n; }
                used[e] = true;
            }
            input.push((e as u32, ((xorshift64(&mut rng) as usize) % n) as u32));
        }
        let ex_len = (xorshift64(&mut rng) as usize) % (n + 6);
        let ex: Vec<usize> = (0..ex_len).map(|_| (xorshift64(&mut rng) as usize) % (n + 2)).collect();
        assert_eq!(run_fast_order(&input, &ex, n, &mut round, &mut table, &mut order), reference_order_pairs(&input, &ex), "seed={seed}");
    }
}

#[test]
fn place_exit_slots_matches_reference_across_threshold_and_filters() {
    let mut rng = 0xA076_1D64_78BD_642Fu64;
    let (mut pairs, mut round, mut table, mut order) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for m in [0usize, 1, 2, 7, 8, 9, 10, 12, 20] {
        let (group_b, n) = (m + 3, m + 6);
        let mut parents = vec![Some(0usize); n];
        parents[0] = None;
        parents[group_b + 1] = Some(group_b);
        parents[group_b + 2] = Some(group_b);
        let mut ex: Vec<usize> = (1..=m).collect();
        for i in (1..ex.len()).rev() {
            ex.swap(i, (xorshift64(&mut rng) as usize) % (i + 1));
        }
        let mut tree = build_tree(&parents, &ex);
        tree.has_paint_order = true;
        for i in 1..=m {
            let target = 1 + ((xorshift64(&mut rng) as usize) % (m + 2));
            tree.exit_slots.insert(NodeId((i + 1) as u64), NodeId((target + 1) as u64));
        }
        // Filtered entries: cross-parent, missing id, self-loop.
        tree.exit_slots.insert(NodeId((group_b + 2) as u64), NodeId(2));
        tree.exit_slots.insert(NodeId(99_999), NodeId(2));
        tree.exit_slots.insert(NodeId(2), NodeId(2));
        if m >= 2 {
            let dup = ex[0];
            tree.exiting_slots_mut().push(dup);
        }
        let rank = |slot: usize| if slot == m + 2 { (1i32, 0u16) } else { (0i32, 0u16) };
        let (mut f_fast, mut n_fast) = init_sibling_lists(&tree, n);
        let (mut f_ref, mut n_ref) = (f_fast.clone(), n_fast.clone());
        place_exit_slots(&mut f_fast, &mut n_fast, &tree, n, &rank, &mut pairs, &mut round, &mut table, &mut order);
        reference_place_exit_slots(&mut f_ref, &mut n_ref, &tree, n, &rank);
        assert_eq!((f_fast, n_fast), (f_ref, n_ref), "m={m}");
        assert!(pairs.is_empty() && round.is_empty() && table.is_empty() && order.is_empty());
    }
}

#[test]
fn update_layer_paint_order_reuses_scratch_and_matches_reference() {
    let (m, n) = (12usize, 15usize);
    let mut parents = vec![Some(0usize); n];
    parents[0] = None;
    let ex: Vec<usize> = (1..=m).collect();
    let mut tree = build_tree(&parents, &ex);
    for i in 1..=m {
        tree.exit_slots.insert(NodeId((i + 1) as u64), NodeId((i + 2) as u64));
    }
    let mut paint = PaintState::new();
    let zero_rank = |_: usize| (0i32, 0u16);
    let run = |p: &mut PaintState, t: &TreeState| {
        p.update_layer_paint_order(t, None, &[], |_| false, |_| false, |i| t.node(i).geom_flags.is_exiting());
    };
    let snap = |p: &PaintState| [
        (p.order_lifted.as_ptr(), p.order_lifted.capacity()),
        (p.order_lifted_pos.as_ptr(), p.order_lifted_pos.capacity()),
        (p.order_base_rank.as_ptr(), p.order_base_rank.capacity()),
        (p.order_above.as_ptr(), p.order_above.capacity()),
    ];
    run(&mut paint, &tree);
    let warmed = snap(&paint);
    assert!(warmed.iter().all(|entry| entry.1 > 0), "all 4 scratch buffers warmed");
    assert!(paint.order_lifted.is_empty() && paint.order_lifted_pos.is_empty() && paint.order_base_rank.is_empty() && paint.order_above.is_empty());
    let (mut f_ref, mut n_ref) = init_sibling_lists(&tree, n);
    reference_place_exit_slots(&mut f_ref, &mut n_ref, &tree, n, &zero_rank);
    assert_eq!((&paint.order_first, &paint.order_next), (&f_ref, &n_ref));

    // Repeat with rotated targets (including a cycle on step 4): 0 reallocs.
    for step in 0..5usize {
        tree.exit_slots.clear();
        for i in 1..=m {
            let target = if step == 4 && i == m { 1 } else { 1 + ((i + step) % (m + 1)) };
            tree.exit_slots.insert(NodeId((i + 1) as u64), NodeId((target + 1) as u64));
        }
        run(&mut paint, &tree);
        assert_eq!(snap(&paint), warmed, "step {step}: scratch reallocated");
        assert!(paint.order_base_rank.is_empty() && paint.order_above.is_empty());
        let (mut rf, mut rn) = init_sibling_lists(&tree, n);
        reference_place_exit_slots(&mut rf, &mut rn, &tree, n, &zero_rank);
        assert_eq!((&paint.order_first, &paint.order_next), (&rf, &rn), "step {step}");
    }

    // 150 randomized end-to-end multi-parent trees against the reference.
    let mut rng = 0xD1B5_4A32_D192_ED03u64;
    for seed in 0..150usize {
        let count = 4 + ((xorshift64(&mut rng) as usize) % 24);
        let mut ps = vec![None; count];
        ps[1] = Some(0);
        ps[2] = Some(0);
        for slot in ps.iter_mut().skip(3) {
            *slot = Some((xorshift64(&mut rng) as usize) % 3);
        }
        let leaf_cnt = count - 3;
        let ex_cnt = (xorshift64(&mut rng) as usize) % (leaf_cnt.min(16) + 1);
        let mut pool: Vec<usize> = (3..count).collect();
        for i in (1..pool.len()).rev() {
            pool.swap(i, (xorshift64(&mut rng) as usize) % (i + 1));
        }
        let mut t = build_tree(&ps, &pool[..ex_cnt]);
        for &e in &pool[..ex_cnt] {
            if xorshift64(&mut rng) % 4 != 0 {
                let target = 3 + ((xorshift64(&mut rng) as usize) % leaf_cnt);
                t.exit_slots.insert(NodeId((e + 1) as u64), NodeId((target + 1) as u64));
            }
        }
        let (mut rf, mut rn) = init_sibling_lists(&t, count);
        reference_place_exit_slots(&mut rf, &mut rn, &t, count, &zero_rank);
        let mut ref_paint = Vec::new();
        let mut cur = rf[0];
        while cur != NONE {
            let cu = cur as usize;
            ref_paint.push(cur);
            if rf[cu + 1] != NONE { cur = rf[cu + 1]; continue; }
            loop {
                let cu = cur as usize;
                if rn[cu] != NONE { cur = rn[cu]; break; }
                match t.parent_of(cu) {
                    Some(p) => cur = p as u32,
                    None => { cur = NONE; break; }
                }
            }
        }
        if ref_paint.iter().copied().eq(t.walk_nodes().map(|(i, _)| i as u32)) { ref_paint.clear(); }
        run(&mut paint, &t);
        assert_eq!(paint.layer_paint_order(), ref_paint.as_slice(), "seed={seed}");
    }
}
