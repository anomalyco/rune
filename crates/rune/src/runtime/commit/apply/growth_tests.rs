//! Unit tests for growth-stack row order merging and end-riding predicates.
use super::*;
use crate::growth::{FoldGlide, GrowTrack};
use rune_motion::Spring;

fn naive_merge(old_order: &[NodeId], new_ids: &[NodeId], keep_removed: &HashSet<NodeId>) -> Vec<NodeId> {
    let new_set: HashSet<NodeId> = new_ids.iter().copied().collect();
    let mut order = Vec::new();
    let mut ni = 0;
    for &old in old_order {
        if new_set.contains(&old) {
            while ni < new_ids.len() && new_ids[ni] != old {
                if !order.contains(&new_ids[ni]) {
                    order.push(new_ids[ni]);
                }
                ni += 1;
            }
            if !order.contains(&old) {
                order.push(old);
            }
            ni += 1;
        } else if keep_removed.contains(&old) {
            order.push(old);
        }
    }
    for &id in &new_ids[ni.min(new_ids.len())..] {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

#[test]
fn a_streaming_or_paced_row_never_rides_the_end() {
    let fold = Some((FoldGlide { spring: Spring::new(0.18, 0.0), feather: None }, 900.0));
    let mut g = GrowTrack::settled(640.0);
    g.set_kind(false, true, fold);
    g.retarget(120.0);
    g.hide_above(12.0);
    assert!(g.lift() > 0.0 && rides_from_end(&g), "a lifted fold does ride the end");
    g.set_kind(true, false, fold);
    assert!(g.lift() > 0.0 && !rides_from_end(&g), "a streaming row keeps its lift but never rides the end: {g:?}");
    g.set_kind(false, true, fold);
    assert!(g.paced() && !rides_from_end(&g), "a row still climbing off its stream never rides the end");
}

#[test]
fn merge_growth_order_matches_linear_dedupe_across_threshold() {
    let ids = |xs: &[u64]| xs.iter().copied().map(NodeId).collect::<Vec<_>>();
    let cases: Vec<(Vec<NodeId>, Vec<NodeId>, Vec<NodeId>)> = vec![
        // Empty / small (<= ORDER_SET_THRESHOLD)
        (ids(&[]), ids(&[1, 2, 1, 3]), ids(&[])),
        (ids(&[1, 2, 3, 4]), ids(&[4, 2, 5, 1]), ids(&[3])),
        // Boundary (old + new == 8 vs 9)
        (ids(&[1, 2, 3, 4]), ids(&[3, 1, 5, 4]), ids(&[2])),
        (ids(&[1, 2, 3, 4, 5]), ids(&[4, 2, 6, 1]), ids(&[3, 5])),
        // Duplicate leaving rows, duplicate new rows, and interleaved reorders (> threshold)
        (
            ids(&[10, 20, 30, 30, 40, 50, 60, 70]),
            ids(&[99, 60, 20, 20, 88, 10, 40, 77, 10]),
            ids(&[30, 70]),
        ),
        // Large reversed & interleaved stack with partial removals
        (
            (0u64..120).map(NodeId).collect(),
            (0u64..120).rev().filter(|x| x % 3 != 0).chain(200..240).map(NodeId).collect(),
            (0u64..120).filter(|x| x % 6 == 0).map(NodeId).collect(),
        ),
    ];
    let mut order = Vec::new();
    let mut order_seen = HashSet::default();
    for (old_order, new_ids, kept) in cases {
        let new_set: HashSet<NodeId> = new_ids.iter().copied().collect();
        let keep_set: HashSet<NodeId> = kept.iter().copied().collect();
        let expected = naive_merge(&old_order, &new_ids, &keep_set);
        merge_growth_order(&old_order, &new_ids, &new_set, &mut order, &mut order_seen, |id, _| {
            keep_set.contains(&id)
        });
        assert_eq!(order, expected, "mismatch for old={} new={}", old_order.len(), new_ids.len());
        assert!(order_seen.is_empty(), "scratch set cleared after merge");
    }
}

#[test]
fn causal_pinned_deltas_walk_order_top_to_bottom_across_grow_and_close() {
    let upper = NodeId(1);
    let mid = NodeId(2);
    let lower_closing = NodeId(3);
    let order = [upper, mid, lower_closing];
    // Push lower_closing BEFORE upper (as `merge_growth_order` does before the surviving rows loop).
    let deltas = [(lower_closing, -20.0), (upper, 20.0)];
    let mut pinned_after = HashMap::default();
    let (mut spare, mut avail) = (0.0_f64, 5.0_f64);

    apply_causal_pinned_deltas(&order, &deltas, &mut pinned_after, &mut spare, &mut avail);

    assert_eq!(pinned_after.get(&upper).copied(), Some(20.0), "upper row must record full +20 pt causal prefix");
    assert_eq!(pinned_after.get(&lower_closing).copied(), Some(-20.0), "lower closing row cancels against post-upper avail=25 pt");
    assert!((avail - 5.0).abs() < 1e-9 && spare == 0.0, "final overflow budget preserved");
    let prefix_at_mid = pinned_after.get(&upper).copied().unwrap_or(0.0);
    let prefix_after_lower = prefix_at_mid + pinned_after.get(&lower_closing).copied().unwrap_or(0.0);
    assert_eq!(prefix_at_mid, 20.0);
    assert_eq!(prefix_after_lower, 0.0);
}
