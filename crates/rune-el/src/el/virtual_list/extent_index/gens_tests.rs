use super::*;

#[test]
fn append_from_empty_skip_first_collapses_uniform_tail_without_shifting() {
    let mut dst = LeafGens::Uniform(0);
    dst.append_from(0, LeafGens::Mixed(vec![1, 7, 7, 7]), 4, true);
    assert_eq!(dst, LeafGens::Uniform(7));
    assert_eq!(dst.heap_bytes(), 0);

    let mut dst_two = LeafGens::Uniform(0);
    dst_two.append_from(0, LeafGens::Mixed(vec![1, 9]), 2, true);
    assert_eq!(dst_two, LeafGens::Uniform(9));
    assert_eq!(dst_two.heap_bytes(), 0);

    let mut dst_mixed = LeafGens::Uniform(0);
    dst_mixed.append_from(0, LeafGens::Mixed(vec![1, 7, 8, 7]), 4, true);
    assert_eq!(dst_mixed, LeafGens::Mixed(vec![7, 8, 7]));

    let mut dst_uniform = LeafGens::Uniform(0);
    dst_uniform.append_from(0, LeafGens::Uniform(12), 5, true);
    assert_eq!(dst_uniform, LeafGens::Uniform(12));
}

#[test]
fn append_from_empty_handles_short_and_non_skipped_inputs() {
    let mut unchanged_one = LeafGens::Uniform(99);
    unchanged_one.append_from(0, LeafGens::Mixed(vec![5]), 1, true);
    assert_eq!(unchanged_one, LeafGens::Uniform(99));

    let mut unchanged_empty = LeafGens::Uniform(99);
    unchanged_empty.append_from(0, LeafGens::Mixed(vec![]), 0, true);
    assert_eq!(unchanged_empty, LeafGens::Uniform(99));

    // Guard against mismatched callers passing `v.len() <= 1` while `other_len > 1`.
    let mut short_empty = LeafGens::Uniform(99);
    short_empty.append_from(0, LeafGens::Mixed(vec![]), 2, true);
    assert_eq!(short_empty, LeafGens::Mixed(vec![]));

    let mut short_one = LeafGens::Uniform(99);
    short_one.append_from(0, LeafGens::Mixed(vec![5]), 2, true);
    assert_eq!(short_one, LeafGens::Mixed(vec![]));

    let mut keep_uniform = LeafGens::Uniform(0);
    keep_uniform.append_from(0, LeafGens::Mixed(vec![4, 4, 4]), 3, false);
    assert_eq!(keep_uniform, LeafGens::Uniform(4));

    let mut keep_mixed = LeafGens::Uniform(0);
    keep_mixed.append_from(0, LeafGens::Mixed(vec![4, 5]), 2, false);
    assert_eq!(keep_mixed, LeafGens::Mixed(vec![4, 5]));
}
