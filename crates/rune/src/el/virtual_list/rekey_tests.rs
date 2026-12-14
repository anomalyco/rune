use std::borrow::Cow;

use super::*;
use crate::input::key_diagnostics::rename_duplicates;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, text};

fn assert_places_matches_rename_duplicates(input: &[&str]) {
    let mut expected: Vec<String> = input.iter().map(|s| (*s).to_owned()).collect();
    let expected_renamed = rename_duplicates(expected.iter_mut());

    let mut actual: Vec<RowKey> = input.iter().map(|s| RowKey::from(*s)).collect();
    let (places, actual_renamed) = Places::from_keys_deduping(&mut actual);

    assert_eq!(actual, expected, "renamed keys differ for {input:?}");
    assert_eq!(actual_renamed, expected_renamed, "renamed list differs for {input:?}");
    for (i, key) in actual.iter().enumerate() {
        assert_eq!(places.get(&actual, key), Some(i), "places.get({key:?}) for {input:?}");
    }
    assert_eq!(places.get(&actual, "__absent__"), None);
}

#[test]
fn places_from_keys_deduping_matches_rename_duplicates_across_edge_cases() {
    assert_places_matches_rename_duplicates(&[]);
    assert_places_matches_rename_duplicates(&["only"]);
    assert_places_matches_rename_duplicates(&["a", "b", "c", "d"]);
    assert_places_matches_rename_duplicates(&["a", "b", "a", "a"]);
    assert_places_matches_rename_duplicates(&["a", "a#dup1", "a", "a"]);
    assert_places_matches_rename_duplicates(&["a", "a", "a#dup1"]);
    assert_places_matches_rename_duplicates(&["a", "a#dup1", "a", "a#dup1", "a"]);
    assert_places_matches_rename_duplicates(&["a#dup1", "a", "a", "a#dup1"]);
    assert_places_matches_rename_duplicates(&["a", "a", "a#dup2", "a"]);
    assert_places_matches_rename_duplicates(&["", "", ""]);
    assert_places_matches_rename_duplicates(&["row:R-94", "row:R-94#dup1", "row:R-94", "row:R-94"]);
}

#[test]
fn places_from_keys_deduping_handles_hash_collisions_and_duplicate_collided_keys() {
    let input = ["alpha", "beta", "alpha", "beta", "alpha#dup1", "gamma", "alpha"];
    let mut expected: Vec<String> = input.iter().map(|s| (*s).to_owned()).collect();
    let expected_renamed = rename_duplicates(expected.iter_mut());

    let mut actual: Vec<RowKey> = input.iter().map(|s| RowKey::from(*s)).collect();
    // Force every key (including generated #dupN names) onto the same hash bucket.
    let (places, actual_renamed) = Places::from_keys_deduping_with(&mut actual, |_| 0xDEAD_BEEF);

    assert_eq!(actual, expected);
    assert_eq!(actual_renamed, expected_renamed);
    for (i, key) in actual.iter().enumerate() {
        assert_eq!(places.get_hashed(&actual, key, 0xDEAD_BEEF), Some(i), "key {key:?}");
    }
    assert_eq!(places.get_hashed(&actual, "missing", 0xDEAD_BEEF), None);
    assert_eq!(places.get_hashed(&actual, "alpha", 0x1234), None);
}

#[test]
fn unique_places_and_set_keys_avoid_duplicate_set_allocations() {
    let mut keys: Vec<RowKey> = (0..10_000).map(|i| RowKey::from(format!("row-{i}"))).collect();
    let before = crate::tooling::test_alloc::allocs();
    let (places, renamed) = Places::from_keys_deduping(&mut keys);
    let places_allocs = crate::tooling::test_alloc::allocs() - before;
    assert!(renamed.is_empty());
    // Single HashMap allocation for by_hash: no Vec<&mut RowKey>, no HashSet<&str>, no collided map.
    assert_eq!(places_allocs, 1, "unique Places::from_keys_deduping must make 1 allocation");
    assert_eq!(places.get(&keys, "row-0"), Some(0));
    assert_eq!(places.get(&keys, "row-9999"), Some(9_999));

    // Empty -> N initial load: by_hash + born + measured = 3 allocations (uniform RowExtentIndex allocates zero).
    let mut v = VirtualList { viewport: 600.0, ..Default::default() };
    v.set_estimate(24.0);
    let init_keys: Vec<RowKey> = (0..10_000).map(|i| RowKey::from(format!("a-{i}"))).collect();
    let before = crate::tooling::test_alloc::allocs();
    let (anchor, renamed) = v.set_keys_deduping(init_keys, 1, Some(0.0), false);
    let init_allocs = crate::tooling::test_alloc::allocs() - before;
    assert_eq!(anchor, None);
    assert!(renamed.is_empty());
    assert_eq!(init_allocs, 3, "initial load must allocate only by_hash, born and measured (uniform RowExtentIndex is inline)");
    assert!(v.replaced_view());

    // Empty -> empty does zero allocations and leaves keys_fresh false.
    let mut empty = VirtualList::default();
    let before = crate::tooling::test_alloc::allocs();
    let (anchor, renamed) = empty.set_keys_deduping(Vec::new(), 1, Some(0.0), false);
    assert_eq!(crate::tooling::test_alloc::allocs() - before, 0);
    assert_eq!(anchor, None);
    assert!(renamed.is_empty());
    assert!(!empty.replaced_view());

    // Disjoint rekey (column-count change): 3 allocations (no duplicate set, uniform RowExtentIndex is inline).
    let next_keys: Vec<RowKey> = (0..10_000).map(|i| RowKey::from(format!("b-{i}"))).collect();
    let before = crate::tooling::test_alloc::allocs();
    let (anchor, renamed) = v.set_keys_deduping(next_keys, 2, Some(0.0), true);
    let rekey_allocs = crate::tooling::test_alloc::allocs() - before;
    assert_eq!(anchor, None);
    assert!(renamed.is_empty());
    assert_eq!(rekey_allocs, 3, "disjoint rekey must allocate only by_hash, born and measured (uniform RowExtentIndex is inline)");
    assert!(v.replaced_view());
}

#[test]
fn set_keys_deduping_preserves_heights_birth_anchor_and_reorder_semantics() {
    let mut v = VirtualList { viewport: 100.0, ..Default::default() };
    v.set_estimate(20.0);
    let (anchor, renamed) = v.set_keys_deduping((0..50).map(|i| RowKey::from(format!("r{i}"))).collect(), 1, Some(0.0), false);
    assert_eq!(anchor, None);
    assert!(renamed.is_empty());
    v.set_height("r10", 42.0);
    v.set_height("r11", 31.0);
    v.frame_begins();

    // Identical keys leave keys_fresh false.
    let (anchor, renamed) = v.set_keys_deduping((0..50).map(|i| RowKey::from(format!("r{i}"))).collect(), 2, Some(200.0), false);
    assert_eq!(anchor, Some(("r10".into(), 200.0)));
    assert!(renamed.is_empty());
    assert!(!v.replaced_view());
    assert_eq!(v.height("r10"), 42.0);
    assert!(v.mounts_quietly(10, 2), "surviving row keeps birth commit 1");

    // Prepending 3 rows preserves measured heights and anchors to the first visible surviving row.
    let mut prepended: Vec<RowKey> = vec!["p0".into(), "p1".into(), "p2".into()];
    prepended.extend((0..50).map(|i| RowKey::from(format!("r{i}"))));
    let (anchor, _) = v.set_keys_deduping(prepended, 3, Some(200.0), true);
    assert_eq!(anchor, Some(("r10".into(), 200.0)));
    assert!(!v.replaced_view(), "visible row survived so view was not replaced");
    assert_eq!(v.height("r10"), 42.0);
    assert_eq!(v.height("r11"), 31.0);
    assert!(!v.mounts_quietly(0, 3), "newly inserted row born at commit 3");

    // Animated reorder (skip_anchor_on_reorder = true) suppresses anchor but keeps held = true.
    let mut reordered: Vec<RowKey> = v.keys.iter().cloned().collect();
    reordered.swap(0, 1);
    let (anchor, _) = v.set_keys_deduping(reordered.clone(), 4, Some(200.0), true);
    assert_eq!(anchor, None);
    assert!(!v.replaced_view(), "reorder keeps rows held even without an anchor");

    // Non-animated reorder (skip_anchor_on_reorder = false) keeps the visible anchor.
    reordered.swap(0, 1);
    let (anchor, _) = v.set_keys_deduping(reordered, 5, Some(260.0), false);
    assert!(anchor.is_some());

    // Partial filter where only rows far below the viewport survive yields anchor = None and replaced_view = true.
    let (anchor, _) = v.set_keys_deduping(vec!["r49".into()], 6, Some(0.0), false);
    assert_eq!(anchor, None);
    assert!(v.replaced_view());

    // Clearing a non-empty list marks replaced_view and returns anchor = None.
    let (anchor, _) = v.set_keys_deduping(Vec::new(), 7, Some(0.0), false);
    assert_eq!(anchor, None);
    assert!(v.replaced_view());
}

#[test]
fn set_keys_deduping_preserves_measured_height_for_persisting_dup_key() {
    let mut v = VirtualList { viewport: 200.0, ..Default::default() };
    v.set_estimate(20.0);
    let (_, renamed) = v.set_keys_deduping(vec!["a".into(), "a".into(), "b".into()], 1, None, false);
    assert_eq!(renamed, vec![(1, "a".into())]);
    assert_eq!(v.keys, ["a", "a#dup1", "b"]);
    v.set_height("a#dup1", 55.0);

    // Re-submitting the same duplicate keys renames index 1 to "a#dup1" and retains its measured height.
    let (_, renamed) = v.set_keys_deduping(vec!["a".into(), "a".into(), "c".into()], 2, None, false);
    assert_eq!(renamed, vec![(1, "a".into())]);
    assert_eq!(v.keys, ["a", "a#dup1", "c"]);
    assert_eq!(v.height("a#dup1"), 55.0);
}

#[test]
fn runtime_virtual_rows_and_virtualize_report_identical_duplicate_warnings() {
    struct S {
        indexed: bool,
        keys: Vec<String>,
        version: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let stack = col().key("rows").w_full().growth(GrowthSpec::default());
        let stack = if s.indexed {
            stack
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, i| text(s.keys[i].clone()).h(20.0),
                )
                .virtual_rows_version(s.version)
        } else {
            stack.virtualize(20.0).children(
                s.keys.iter().map(|k| text(k.clone()).key(k.clone()).h(20.0)),
            )
        };
        col().key("scroll").w_full().h_full().scroll(ScrollSpec::default()).child(stack)
    }

    for indexed in [true, false] {
        let keys = vec!["a".into(), "a".into(), "a#dup1".into(), "b".into()];
        let mut rt = Runtime::new(S { indexed, keys, version: 0 }, view, (300.0, 200.0), Env::default());
        rt.commit.enable_key_warnings();
        rt.frame(0.0);
        let v = &rt.commit.virtuals()["scroll/rows"];
        assert_eq!(v.keys, ["a", "a#dup2", "a#dup1", "b"], "indexed={indexed}");
        assert!(rt.find("a#dup2").is_some(), "indexed={indexed}");
        assert!(rt.find("a#dup1").is_some(), "indexed={indexed}");
        let warnings = rt.commit.key_warnings().unwrap();
        assert!(
            warnings.iter().any(|w| w.contains("duplicate virtual row key \"a\" under \"scroll/rows\"")),
            "indexed={indexed}: {warnings:?}"
        );
    }
}

#[test]
fn runtime_virtual_rows_rekey_preserves_anchor_and_measured_heights_on_version_bump() {
    struct S {
        keys: Vec<String>,
        version: u32,
        height: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec::default()).child(
            col().key("rows").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, _| el().w_full().h(s.height),
                )
                .virtual_rows_version(s.version),
        )
    }
    let keys = (0..500).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(S { keys, version: 0, height: 32.0 }, view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 2_000.0));
    for _ in 0..8 { rt.frame(1.0 / 60.0); }

    let visible = rt.elements().into_iter()
        .find(|e| e.path.starts_with("scroll/rows/r") && e.visible[3] > 0.0)
        .expect("visible row");
    let visible_key = visible.path.rsplit('/').next().unwrap().to_owned();
    let visible_top = visible.rect[1];

    // Prepend 10 rows with a version bump: anchor stays put and measured height is retained.
    rt.update(|s, _| {
        let mut next: Vec<String> = (0..10).map(|i| format!("pre{i}")).collect();
        next.extend(s.keys.iter().cloned());
        s.keys = next;
        s.version = 1;
    });
    rt.frame(1.0 / 60.0);
    let after = rt.elements().into_iter()
        .find(|e| e.path == visible.path)
        .expect("anchor row stays mounted");
    assert!((after.rect[1] - visible_top).abs() < 0.5, "anchor shifted from {visible_top} to {}", after.rect[1]);
    assert_eq!(rt.commit.virtuals()["scroll/rows"].height(&visible_key), 32.0);
}

#[test]
fn mounts_quietly_gates_existing_unmounted_rows_on_replaced_view() {
    let mut v = VirtualList { viewport: 400.0, ..Default::default() };
    v.set_estimate(60.0);
    v.set_keys_deduping((0..60).map(|i| RowKey::from(format!("r{i}"))).collect(), 1, None, false);
    v.select(0.0, true, None);
    assert_eq!(v.range, 40..60);
    v.shown = v.range.clone().map(|i| v.keys[i].clone()).collect();
    v.frame_begins();

    // Shrinking a pinned list shifts older existing rows (r30..r39) out of pad_top into the
    // mounted window without replacing the view: they must mount quietly at full height.
    v.set_keys_deduping((0..50).map(|i| RowKey::from(format!("r{i}"))).collect(), 2, None, false);
    assert!(!v.replaced_view(), "shrinking kept rows in the list");
    v.select(0.0, true, None);
    assert_eq!(v.range, 30..50);
    assert!(v.mounts_quietly(30, 2), "existing row shifted out of pad_top must mount quietly");
    assert!(v.entering.is_empty(), "quiet mount must not queue entering");

    // Replacing every visible row (a filter from a scrolled viewport) still lets newly revealed
    // existing rows fade in.
    v.shown = v.range.clone().map(|i| v.keys[i].clone()).collect();
    v.frame_begins();
    v.set_keys_deduping(vec!["r0".into(), "r1".into()], 3, Some(2600.0), false);
    assert!(v.replaced_view(), "filtering out all visible rows replaces the view");
    v.select(0.0, false, None);
    assert!(!v.mounts_quietly(0, 3), "view-replacing filter still fades in newly revealed existing rows");
    assert!(v.entering.contains("r0"));

    // Newly born rows still enter animated when the view is not replaced.
    v.shown = v.range.clone().map(|i| v.keys[i].clone()).collect();
    v.entering.clear();
    v.frame_begins();
    v.set_keys_deduping(vec!["r0".into(), "r1".into(), "r_new".into()], 4, None, false);
    assert!(!v.replaced_view());
    assert!(!v.mounts_quietly(2, 4), "newly born row still enters animated");
}

#[test]
fn try_splice_rekey_matches_full_set_keys_deduping_across_prepend_mid_insert_delete_and_reorder() {
    fn assert_parity(actual: &VirtualList, expected: &VirtualList, step: &str) {
        assert_eq!(actual.keys, expected.keys, "{step}: keys");
        assert_eq!(actual.born, expected.born, "{step}: born");
        assert_eq!(actual.measured, expected.measured, "{step}: measured");
        assert_eq!(actual.known, expected.known, "{step}: known");
        assert_eq!(actual.estimates, expected.estimates, "{step}: estimates");
        assert_eq!(actual.row_no_anchor, expected.row_no_anchor, "{step}: row_no_anchor");
        assert_eq!(actual.keys_fresh, expected.keys_fresh, "{step}: keys_fresh");
        assert_eq!(actual.held, expected.held, "{step}: held");
        assert_eq!(actual.extents.len(), expected.extents.len(), "{step}: extents.len");
        assert!(
            (actual.extents.total_extent() - expected.extents.total_extent()).abs() < 1e-6,
            "{step}: total_extent {} vs {}",
            actual.extents.total_extent(),
            expected.extents.total_extent(),
        );
        let expected_heap: usize = actual.keys.iter().map(RowKey::heap_bytes).sum();
        assert_eq!(actual.places.keys_heap_bytes(), expected_heap, "{step}: keys_heap_bytes");
        for (i, k) in actual.keys.iter().enumerate() {
            assert_eq!(actual.index_of(k), Some(i), "{step}: index_of({k:?})");
            assert_eq!(actual.item_extent(i), expected.item_extent(i), "{step}: item_extent({i})");
            assert!(
                (actual.prefix(i) - expected.prefix(i)).abs() < 1e-6,
                "{step}: prefix({i})",
            );
        }
        assert_eq!(actual.index_of("__never_present__"), None, "{step}: absent key");
    }

    let make_key = |tag: &str, i: usize| -> RowKey {
        if i % 3 == 0 {
            RowKey::from(format!("{tag}-spilled-long-virtual-key-{i:04}"))
        } else {
            RowKey::from(format!("{tag}-{i}"))
        }
    };

    let init: Vec<RowKey> = (0..120).map(|i| make_key("r", i)).collect();
    let mut spliced = VirtualList { viewport: 300.0, ..Default::default() };
    let mut oracle = VirtualList { viewport: 300.0, ..Default::default() };
    for v in [&mut spliced, &mut oracle] {
        v.set_estimate(24.0);
        v.set_gap(4.0);
        v.set_keys_deduping(init.clone(), 1, None, false);
        v.set_known_heights(false, |i| (i % 5 == 0).then_some(40.0 + (i % 7) as f32));
        v.set_row_estimates(false, |i| (i % 7 == 0).then_some(30.0));
        v.row_no_anchor = (0..init.len()).map(|i| i % 11 == 0).collect();
        for i in (0..init.len()).step_by(4) {
            let k = v.keys[i].as_str().to_owned();
            v.set_height(&k, 28.0 + (i % 9) as f32 * 3.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_step(
        spliced: &mut VirtualList,
        oracle: &mut VirtualList,
        step: &str,
        old_range: std::ops::Range<usize>,
        mid: Vec<RowKey>,
        commit: u64,
        offset: Option<f64>,
        skip_reorder: bool,
        expected_dropped: &[&str],
    ) {
        let mut full_keys: Vec<RowKey> = oracle.keys.iter().cloned().collect();
        full_keys.splice(old_range.clone(), mid.clone());
        let (exp_anchor, renamed) =
            oracle.set_keys_deduping(full_keys, commit, offset, skip_reorder);
        assert!(renamed.is_empty(), "{step}: oracle had unexpected duplicates");
        let mut dropped = Vec::new();
        let got_anchor = spliced
            .try_splice_rekey(old_range, mid, commit, offset, skip_reorder, |k| {
                dropped.push(k.to_owned());
            })
            .expect("unique splice must succeed");
        assert_eq!(got_anchor, exp_anchor, "{step}: anchor");
        let expected_dropped: Vec<String> =
            expected_dropped.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(dropped, expected_dropped, "{step}: on_dropped");
        for k in &dropped {
            assert_eq!(spliced.index_of(k), None, "{step}: dropped key {k:?} still indexed");
        }
        assert_parity(spliced, oracle, step);
    }

    // 1. Prepend 5 rows at 0..0 (O(1) head_offset shift).
    apply_step(
        &mut spliced,
        &mut oracle,
        "prepend",
        0..0,
        (0..5).map(|i| make_key("pre", i)).collect(),
        2,
        Some(400.0),
        false,
        &[],
    );
    // 2. Pop-front 3 rows at 0..3 (O(1) negative head_offset shift).
    let pop_keys: Vec<String> = (0..3).map(|i| oracle.keys[i].as_str().to_owned()).collect();
    let pop_refs: Vec<&str> = pop_keys.iter().map(String::as_str).collect();
    apply_step(&mut spliced, &mut oracle, "pop-front", 0..3, Vec::new(), 3, Some(400.0), false, &pop_refs);
    // 3. Deep mid-list insert (linear values_mut shift sweep).
    apply_step(
        &mut spliced,
        &mut oracle,
        "mid-insert",
        60..60,
        (0..4).map(|i| make_key("mid", i)).collect(),
        4,
        Some(1_800.0),
        false,
        &[],
    );
    // 4. Near-front insert (small prefix adjust_live_index + head_offset).
    apply_step(
        &mut spliced,
        &mut oracle,
        "near-front-insert",
        3..3,
        vec![RowKey::from("nf-0"), RowKey::from("nf-1")],
        5,
        Some(900.0),
        false,
        &[],
    );
    // 5. Near-tail delete (small suffix adjust_live_index).
    let len = oracle.keys.len();
    let tail_del: Vec<String> = (len - 5..len - 2)
        .map(|i| oracle.keys[i].as_str().to_owned())
        .collect();
    let tail_refs: Vec<&str> = tail_del.iter().map(String::as_str).collect();
    apply_step(
        &mut spliced,
        &mut oracle,
        "near-tail-delete",
        len - 5..len - 2,
        Vec::new(),
        6,
        Some(2_000.0),
        false,
        &tail_refs,
    );
    // 6. Small window reorder (reverse 6 rows, keeping born/measured/known/estimates/no_anchor).
    let reordered: Vec<RowKey> = (40..46).rev().map(|i| oracle.keys[i].clone()).collect();
    apply_step(&mut spliced, &mut oracle, "window-reorder", 40..46, reordered, 7, Some(1_100.0), true, &[]);
    // 7. Mixed replacement: keep 2 keys from old_range + add 3 new keys, drop the other 2.
    let kept_a = oracle.keys[50].clone();
    let kept_b = oracle.keys[52].clone();
    let drop_a = oracle.keys[51].as_str().to_owned();
    let drop_b = oracle.keys[53].as_str().to_owned();
    apply_step(
        &mut spliced,
        &mut oracle,
        "mixed-replace",
        50..54,
        vec![kept_b, RowKey::from("mix-0"), kept_a, RowKey::from("mix-1"), RowKey::from("mix-2")],
        8,
        Some(1_500.0),
        false,
        &[&drop_a, &drop_b],
    );

    // 8. Duplicate key against surviving prefix/suffix returns None without mutating `spliced`.
    let dup_existing = spliced.keys[0].clone();
    let before_keys = spliced.keys.clone();
    let before_gen = spliced.keys_gen();
    let res = spliced.try_splice_rekey(20..22, vec![dup_existing], 9, Some(500.0), false, |_| {
        panic!("rejected duplicate splice must not report dropped keys");
    });
    assert!(res.is_none(), "duplicate key outside old_range must fall back to full rekey");
    assert_eq!(spliced.keys, before_keys);
    assert_eq!(spliced.keys_gen(), before_gen);
}

#[test]
fn inline_row_key_drawn_shown_and_entering_allocate_zero_heap_for_short_keys() {
    let mut v = VirtualList { viewport: 300.0, indexed: true, ..Default::default() };
    v.set_estimate(30.0);
    v.set_keys_deduping((0..64).map(|i| RowKey::from(format!("row-{i}"))).collect(), 1, None, false);
    v.range = 0..20;
    v.commit_mounted();
    assert_eq!(v.shown.len(), 20);
    assert!(v.shown.iter().all(RowKey::is_inline));

    // Pre-size drawn and entering tables, then populate inline keys and verify zero heap allocs.
    v.drawn.reserve(20);
    v.entering.reserve(20);
    let before_drawn = crate::tooling::test_alloc::allocs();
    v.drawn.clear();
    for i in 0..20 {
        v.drawn.push(RowKey::new(v.keys[i].as_str()));
    }
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before_drawn,
        0,
        "refilling drawn with <= 22-byte keys must perform zero heap allocations",
    );
    assert!(v.drawn.iter().all(RowKey::is_inline));

    let before_enter = crate::tooling::test_alloc::allocs();
    for i in 0..10 {
        let quiet = v.mounts_quietly(i, 1);
        assert!(!quiet);
    }
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before_enter,
        0,
        "queueing inline keys in entering must perform zero heap allocations",
    );
    assert_eq!(v.entering.len(), 10);
    assert!(v.entering.iter().all(RowKey::is_inline));
    assert!(v.estimated_bytes() > 0);
}

#[test]
fn places_splice_range_handles_forward_and_backward_shifts_across_hash_collisions() {
    let hash_fn = |k: &str| -> u32 {
        if k.starts_with("col-tail-") {
            0xCAFE_0001
        } else if k.starts_with("col-head-") {
            0xCAFE_0002
        } else {
            Places::hash(k)
        }
    };

    let assert_all_indexed = |places: &Places, keys: &std::collections::VecDeque<RowKey>, step: &str| {
        for (i, k) in keys.iter().enumerate() {
            assert_eq!(
                places.get_hashed(keys, k, hash_fn(k)),
                Some(i),
                "{step}: key {k:?} must resolve to index {i}",
            );
        }
        let expected_heap: usize = keys.iter().map(RowKey::heap_bytes).sum();
        assert_eq!(places.keys_heap_bytes(), expected_heap, "{step}: keys_heap_bytes");
    };

    // 64 keys so `small_side_limit = by_hash.len() / 8 >= 7`, guaranteeing small-prefix and
    // small-suffix shift branches run on the 3-key colliding clusters at both ends.
    let mut init_keys: Vec<RowKey> = Vec::with_capacity(64);
    for i in 0..3 {
        init_keys.push(RowKey::from(format!("col-head-{i}")));
    }
    for i in 3..61 {
        init_keys.push(RowKey::from(format!("mid-{i}")));
    }
    for i in 0..3 {
        init_keys.push(RowKey::from(format!("col-tail-{i}")));
    }
    let (mut places, renamed) = Places::from_keys_deduping_with(&mut init_keys, hash_fn);
    assert!(renamed.is_empty());
    assert_eq!(places.collided_len(), 4, "2 collided keys per 3-key colliding cluster");
    let mut keys = std::collections::VecDeque::from(init_keys);
    assert_all_indexed(&places, &keys, "initial");

    // 1. Near-tail forward shift (+1, then +2) directly before adjacent hash-colliding keys.
    let tail_start = keys.len() - 3;
    places.splice_range_with(
        &mut keys,
        tail_start..tail_start,
        [RowKey::from("ins-t0")].into_iter(),
        hash_fn,
    );
    assert_all_indexed(&places, &keys, "near-tail-insert-1");

    let tail_start = keys.len() - 3;
    places.splice_range_with(
        &mut keys,
        tail_start..tail_start,
        [RowKey::from("ins-t1"), RowKey::from("ins-t2")].into_iter(),
        hash_fn,
    );
    assert_all_indexed(&places, &keys, "near-tail-insert-2");

    // 2. Near-tail backward shift (-2) right before the colliding tail cluster.
    let tail_start = keys.len() - 3;
    places.splice_range_with(&mut keys, tail_start - 2..tail_start, std::iter::empty(), hash_fn);
    assert_all_indexed(&places, &keys, "near-tail-delete-2");

    // 3. Near-front delete (-2, so prefix raw indices shift forward by +2) right after the
    //    colliding head cluster.
    places.splice_range_with(&mut keys, 3..5, std::iter::empty(), hash_fn);
    assert_all_indexed(&places, &keys, "near-front-delete-2");

    // 4. Near-front insert (+2, so prefix raw indices shift backward by -2) right after the
    //    colliding head cluster.
    places.splice_range_with(
        &mut keys,
        3..3,
        [RowKey::from("ins-h0"), RowKey::from("ins-h1")].into_iter(),
        hash_fn,
    );
    assert_all_indexed(&places, &keys, "near-front-insert-2");

    // 5. Removing the primary occupant of a colliding bucket promotes a surviving secondary key.
    let tail_start = keys.len() - 3;
    places.splice_range_with(&mut keys, tail_start..tail_start + 1, std::iter::empty(), hash_fn);
    assert_all_indexed(&places, &keys, "remove-colliding-primary");
    assert_eq!(places.get_hashed(&keys, "col-tail-0", hash_fn("col-tail-0")), None);
}

#[test]
fn vecdeque_splice_churn_duplicate_rollback_and_undo_match_oracle_bit_for_bit() {
    let make_key = |prefix: &str, i: usize| -> RowKey {
        if i % 3 == 0 {
            RowKey::from(format!("{prefix}-spilled-long-row-key-{i:04}"))
        } else {
            RowKey::from(format!("{prefix}-{i}"))
        }
    };
    let mut spliced = VirtualList { viewport: 320.0, ..Default::default() };
    spliced.set_estimate(24.0);
    spliced.set_gap(2.0);
    let init: Vec<RowKey> = (0..200).map(|i| make_key("r", i)).collect();
    spliced.set_keys_deduping(init, 1, None, false);
    for i in (0..200).step_by(5) {
        let k = spliced.keys[i].as_str().to_owned();
        spliced.set_height(&k, 28.0 + (i % 7) as f32 * 4.0);
    }
    let mut oracle = spliced.clone();

    let assert_exact = |a: &VirtualList, b: &VirtualList, step: &str| {
        assert_eq!(a.keys, b.keys, "{step}: keys");
        assert_eq!(a.born, b.born, "{step}: born");
        assert_eq!(a.measured, b.measured, "{step}: measured");
        assert_eq!(a.extent(), b.extent(), "{step}: extent");
        assert_eq!(a.keys_fresh, b.keys_fresh, "{step}: keys_fresh");
        assert_eq!(a.held, b.held, "{step}: held");
        for (i, k) in a.keys.iter().enumerate() {
            assert_eq!(a.index_of(k), Some(i), "{step}: index_of({k:?})");
        }
    };

    // 1. Prepend 16 rows at `0..0` first so `VecDeque::push_front` wraps `head` into the tail of
    //    the ring buffer (making both `as_slices()` halves non-empty), then run sustained
    //    front/near-front churn (`remove(3)` + `insert(1)` + 12-item reorder) across the wrapped
    //    ring while reusing `SpliceScratch`.
    let mut mid_buf = Vec::new();
    {
        let pre: Vec<RowKey> = (0..16).map(|i| make_key("pre", i)).collect();
        let mut full: Vec<RowKey> = oracle.keys.iter().cloned().collect();
        full.splice(0..0, pre.clone());
        let (exp_a, _) = oracle.set_keys_deduping(full, 2, Some(480.0), false);
        mid_buf.extend(pre);
        let got_a = spliced
            .try_splice_rekey_with_buf(0..0, &mut mid_buf, 2, Some(480.0), false, |_| {})
            .expect("prepend-16");
        assert_eq!(got_a, exp_a);
        assert_exact(&spliced, &oracle, "prepend-16-wrap");
        assert!(
            !spliced.keys.as_slices().0.is_empty() && !spliced.keys.as_slices().1.is_empty(),
            "prepend must wrap VecDeque across both ring slices"
        );
    }
    for step in 0..40usize {
        let commit = (step + 3) as u64;
        // Remove near front (index 3)
        {
            let mut full: Vec<RowKey> = oracle.keys.iter().cloned().collect();
            full.splice(3..4, std::iter::empty());
            let (exp_a, _) = oracle.set_keys_deduping(full, commit, Some(480.0), false);
            mid_buf.clear();
            let got_a = spliced
                .try_splice_rekey_with_buf(3..4, &mut mid_buf, commit, Some(480.0), false, |_| {})
                .expect("delete(3)");
            assert_eq!(got_a, exp_a);
            assert_exact(&spliced, &oracle, "churn-del-3");
        }
        // Insert near front (index 1)
        {
            let k = make_key("ins", step);
            let mut full: Vec<RowKey> = oracle.keys.iter().cloned().collect();
            full.splice(1..1, [k.clone()]);
            let (exp_a, _) = oracle.set_keys_deduping(full, commit, Some(480.0), false);
            mid_buf.clear();
            mid_buf.push(k);
            let got_a = spliced
                .try_splice_rekey_with_buf(1..1, &mut mid_buf, commit, Some(480.0), false, |_| {})
                .expect("insert(1)");
            assert_eq!(got_a, exp_a);
            assert_exact(&spliced, &oracle, "churn-ins-1");
        }
        // Larger 12-item reorder near front (> 8 exercises pooled `seen_by_hash`)
        if step % 10 == 5 {
            let rev: Vec<RowKey> = (2..14).rev().map(|i| oracle.keys[i].clone()).collect();
            let mut full: Vec<RowKey> = oracle.keys.iter().cloned().collect();
            full.splice(2..14, rev.clone());
            let (exp_a, _) = oracle.set_keys_deduping(full, commit, Some(480.0), true);
            mid_buf.clear();
            mid_buf.extend(rev);
            let got_a = spliced
                .try_splice_rekey_with_buf(2..14, &mut mid_buf, commit, Some(480.0), true, |_| {})
                .expect("reorder-12");
            assert_eq!(got_a, exp_a);
            assert_exact(&spliced, &oracle, "churn-reorder-12");
        }
    }
    assert!(
        !spliced.keys.as_slices().1.is_empty(),
        "repeated front edits must wrap VecDeque into both ring slices"
    );

    // 2. Duplicate pre-validation fails closed without mutating `spliced` (for <=8 and >8 batches).
    let snap_keys = spliced.keys.clone();
    let snap_born = spliced.born.clone();
    let snap_measured = spliced.measured.clone();
    let snap_gen = spliced.keys_gen();
    // 2a. Internal duplicate in small batch (<= 8)
    let small_dup = vec![RowKey::from("dup-small"), RowKey::from("u1"), RowKey::from("dup-small")];
    assert!(spliced.try_splice_rekey(10..12, small_dup, 99, Some(400.0), false, |_| {
        panic!("rejected small duplicate must not emit dropped keys");
    }).is_none());
    // 2b. Internal duplicate in large batch (> 8, exercises `seen_by_hash`)
    let mut big_dup: Vec<RowKey> = (0..12).map(|i| RowKey::from(format!("bd-{i}"))).collect();
    big_dup[10] = big_dup[3].clone();
    assert!(spliced.try_splice_rekey(10..12, big_dup, 99, Some(400.0), false, |_| {
        panic!("rejected large duplicate must not emit dropped keys");
    }).is_none());
    // 2c. Collision against surviving suffix key in large batch (> 8)
    let mut ext_dup: Vec<RowKey> = (0..12).map(|i| RowKey::from(format!("ed-{i}"))).collect();
    ext_dup[9] = spliced.keys[spliced.keys.len() - 1].clone();
    assert!(spliced.try_splice_rekey(10..12, ext_dup, 99, Some(400.0), false, |_| {
        panic!("rejected external duplicate must not emit dropped keys");
    }).is_none());
    assert_eq!(spliced.keys, snap_keys);
    assert_eq!(spliced.born, snap_born);
    assert_eq!(spliced.measured, snap_measured);
    assert_eq!(spliced.keys_gen(), snap_gen);

    // 3. `SpliceScratch` bytes are accounted in `estimated_bytes()` and released on `rest()`.
    let bytes_before_rest = spliced.estimated_bytes();
    assert!(spliced.splice_scratch.estimated_bytes() > 0);
    spliced.rest();
    assert_eq!(spliced.splice_scratch.estimated_bytes(), 0);
    assert!(spliced.estimated_bytes() < bytes_before_rest);

    // 4. `VirtualListUndo` delta + promoted full rollback restores exact pre-splice VecDeque state.
    let mut undo = VirtualListUndo::capture(&spliced);
    undo.promote_full(&spliced);
    assert!(
        spliced
            .try_splice_rekey(
                0..2,
                vec![RowKey::from("undo-a"), RowKey::from("undo-b"), RowKey::from("undo-c")],
                100,
                Some(400.0),
                false,
                |_| {},
            )
            .is_some()
    );
    assert_ne!(spliced.keys, snap_keys);
    undo.restore(&mut spliced);
    assert_exact(&spliced, &oracle, "undo-restore");
}