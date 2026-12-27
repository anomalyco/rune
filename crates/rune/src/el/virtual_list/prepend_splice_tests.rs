//! Regression tests for pure-prepend bounded splicing and incremental/lazy extent sync on
//! `VirtualList` (including `El::virtual_rows_append_only` with bumped `virtual_rows_version`).

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::el::virtual_rows::RowHeights;
use crate::states::StatesRef;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

const INITIAL: usize = 500;
const PREPEND: usize = 25;

fn make_key(width: f32, version: Option<u64>) -> KnownHeightsKey {
    let wb = norm_f32_bits(width);
    KnownHeightsKey {
        version,
        whole_rows: false,
        scale_bits: norm_f32_bits(1.0),
        zoom_bits: norm_f32_bits(1.0),
        text_scale_bits: norm_f32_bits(1.0),
        languages_gen: 0,
        icon_swap: 0,
        text_epoch: 0,
        bound_bits: (wb, wb, wb),
        committed_cross_bits: Some(wb),
    }
}

fn eval_h(width: f32, prepended: usize, row: usize) -> f32 {
    if row < prepended {
        60.0 + (row % 5) as f32 * 8.0
    } else {
        let base = row - prepended;
        let lines = 1 + (base % 7);
        let wrap = (800.0 / width.max(200.0)).clamp(0.5, 4.0);
        ((20.0 + (lines as f32) * 14.0) * wrap).round()
    }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..24 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

#[derive(Clone)]
struct ListState {
    keys: Vec<String>,
    heights: Vec<f32>,
    estimates: Vec<f32>,
    version: u64,
    heights_version: u64,
    est_version: u64,
    append_only: bool,
    with_estimates: bool,
    height_calls: Cell<usize>,
    est_calls: Cell<usize>,
}

impl ListState {
    fn base(append_only: bool, with_estimates: bool) -> Self {
        Self {
            keys: (0..INITIAL).map(|i| format!("r{i}")).collect(),
            heights: (0..INITIAL).map(|i| 28.0 + (i % 7) as f32 * 9.0).collect(),
            estimates: (0..INITIAL).map(|i| 24.0 + (i % 5) as f32 * 6.0).collect(),
            version: 0,
            heights_version: 1,
            est_version: 1,
            append_only,
            with_estimates,
            height_calls: Cell::new(0),
            est_calls: Cell::new(0),
        }
    }

    fn prepend_batch(&mut self, prefix: &str, count: usize) {
        let new_keys = (0..count).map(|i| format!("{prefix}{i}"));
        let new_heights = (0..count).map(|i| 52.0 + (i % 4) as f32 * 13.0);
        let new_estimates = (0..count).map(|i| 40.0 + (i % 3) as f32 * 11.0);
        self.keys.splice(0..0, new_keys);
        self.heights.splice(0..0, new_heights);
        self.estimates.splice(0..0, new_estimates);
        self.version += 1;
    }
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let mut list = col()
        .key("rows")
        .w_full()
        .gap(4.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.keys.len(),
            40.0,
            |s: &ListState, i| Cow::Borrowed(s.keys[i].as_str()),
            |s: &ListState, i| el().w_full().h(s.heights[i]),
        )
        .virtual_rows_version(s.version)
        .virtual_row_heights(|s: &ListState, i| {
            s.height_calls.set(s.height_calls.get() + 1);
            s.heights[i]
        })
        .virtual_row_heights_version(s.heights_version);
    if s.with_estimates {
        list = list
            .virtual_row_estimates(|s: &ListState, i| {
                s.est_calls.set(s.est_calls.get() + 1);
                s.estimates[i]
            })
            .virtual_row_estimates_version(s.est_version);
    }
    if s.append_only {
        list = list.virtual_rows_append_only();
    }
    col()
        .key("scroll")
        .size(360.0, 400.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list)
}

#[test]
fn append_only_prepend_hits_splice_syncs_only_prefix_and_matches_fresh_runtime() {
    let mut rt_append = Runtime::new(
        ListState::base(true, true),
        list_view,
        (360.0, 400.0),
        Env::new(true, 1.0),
    );
    let mut rt_plain = Runtime::new(
        ListState::base(false, true),
        list_view,
        (360.0, 400.0),
        Env::new(true, 1.0),
    );
    for rt in [&mut rt_append, &mut rt_plain] {
        settle(rt);
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 600.0));
        settle(rt);
        assert_eq!(
            rt.commit.virtuals()["scroll/rows"]
                .splice_scratch
                .estimated_bytes(),
            0
        );
        rt.state.height_calls.set(0);
        rt.state.est_calls.set(0);
    }

    // Mutate former rows 0 and 1 (shifted to PREPEND and PREPEND + 1) without bumping
    // heights_version or est_version to verify the leading seam 0..(by + 2) is refreshed.
    for rt in [&mut rt_append, &mut rt_plain] {
        rt.update(|s, _| {
            s.heights[0] = 92.0;
            s.heights[1] = 108.0;
            s.prepend_batch("p", PREPEND);
        });
        rt.frame(1.0 / 60.0);
    }

    let mut fresh_state = ListState::base(false, true);
    fresh_state.heights[0] = 92.0;
    fresh_state.heights[1] = 108.0;
    fresh_state.prepend_batch("p", PREPEND);
    let mut rt_fresh = Runtime::new(fresh_state, list_view, (360.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt_fresh);

    let v_app = &rt_append.commit.virtuals()["scroll/rows"];
    let v_plain = &rt_plain.commit.virtuals()["scroll/rows"];
    let v_fresh = &rt_fresh.commit.virtuals()["scroll/rows"];

    assert!(
        v_app.splice_scratch.estimated_bytes() > 0,
        "append_only pure prepend with bumped version must hit try_splice_rekey_with_buf"
    );
    assert_eq!(
        rt_append.state.height_calls.get(),
        PREPEND + 2,
        "unchanged heights_version must query only 0..(PREPEND + 2)"
    );
    assert_eq!(
        rt_append.state.est_calls.get(),
        PREPEND + 2,
        "unchanged est_version must query only 0..(PREPEND + 2)"
    );
    assert!((v_app.item_extent(PREPEND) - 92.0).abs() < 1e-4);
    assert!((v_app.item_extent(PREPEND + 1) - 108.0).abs() < 1e-4);
    assert!(!v_app.has_stale_extents());
    v_app.extent_index().assert_invariants();

    assert_eq!(v_app.keys, v_fresh.keys);
    assert_eq!(v_app.range, v_plain.range);
    let off_app = rt_append
        .scroll_offset_f64("scroll")
        .expect("append scroll")
        .1;
    let off_plain = rt_plain
        .scroll_offset_f64("scroll")
        .expect("plain scroll")
        .1;
    assert!(
        (off_app - off_plain).abs() < 1e-3,
        "scroll offset {off_app} vs {off_plain}"
    );
    assert!((v_app.extent() - v_fresh.extent()).abs() < 1e-3);
    for (i, key) in v_fresh.keys.iter().enumerate() {
        assert_eq!(v_app.index_of(key.as_str()), Some(i));
        assert!(
            (v_app.item_extent(i) - v_fresh.item_extent(i)).abs() < 1e-4,
            "row {i} extent"
        );
        assert!(
            (v_app.prefix(i) - v_fresh.prefix(i)).abs() < 1e-3,
            "row {i} prefix"
        );
    }
}

#[test]
fn append_only_prepend_with_bumped_height_version_stays_lazy_and_matches_fresh_runtime() {
    let mut rt = Runtime::new(
        ListState::base(true, false),
        list_view,
        (360.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 200.0));
    settle(&mut rt);

    let anchor = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.starts_with("scroll/rows/r") && e.visible[3] > 0.0)
        .expect("visible row");
    let anchor_y0 = anchor.rect[1];

    rt.state.height_calls.set(0);
    rt.update(|s, _| {
        s.prepend_batch("p", PREPEND);
        s.heights_version += 1;
    });
    rt.frame(1.0 / 60.0);

    let mut fresh_state = ListState::base(false, false);
    fresh_state.prepend_batch("p", PREPEND);
    fresh_state.heights_version += 1;
    let mut rt_fresh = Runtime::new(fresh_state, list_view, (360.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt_fresh);

    let total = INITIAL + PREPEND;
    let v = &rt.commit.virtuals()["scroll/rows"];
    let v_fresh = &rt_fresh.commit.virtuals()["scroll/rows"];
    assert!(v.splice_scratch.estimated_bytes() > 0);
    assert!(
        v.has_stale_extents(),
        "bumped heights_version on >256-row prepend must stay lazy"
    );
    assert!(
        v.is_prefix_exact(PREPEND),
        "prepended prefix 0..PREPEND must reconcile immediately"
    );
    assert!(
        v.extent_index().is_row_stale(total - 1),
        "far-offscreen suffix must stay lazy"
    );
    assert!(
        rt.state.height_calls.get() < 200,
        "lazy prepend must avoid scanning all {total} rows (got {})",
        rt.state.height_calls.get()
    );
    v.extent_index().assert_invariants();
    assert!((v.extent() - v_fresh.extent()).abs() < 1e-3);
    for i in 0..total {
        assert!(
            (v.item_extent(i) - v_fresh.item_extent(i)).abs() < 1e-4,
            "row {i}"
        );
        assert!((v.prefix(i) - v_fresh.prefix(i)).abs() < 1e-3, "row {i}");
    }
    let anchor_after = rt
        .elements()
        .into_iter()
        .find(|e| e.path == anchor.path)
        .expect("anchor row stays mounted");
    assert!((anchor_after.rect[1] - anchor_y0).abs() < 0.5);

    // Mutating a far-offscreen row alongside another prepend stays lazy until exact navigation.
    rt.update(|s, _| {
        s.prepend_batch("q", 10);
        s.heights[PREPEND + 10 + 400] = 180.0;
        s.heights_version += 1;
    });
    rt.frame(1.0 / 60.0);
    let r400_idx = PREPEND + 10 + 400;
    {
        let v = &rt.commit.virtuals()["scroll/rows"];
        assert_eq!(v.index_of("r400"), Some(r400_idx));
        assert!(v.extent_index().is_row_stale(r400_idx));
    }
    rt.update(|_, tx| tx.scroll_key_to("r400", 0.0));
    rt.frame(1.0 / 60.0);
    let v = &rt.commit.virtuals()["scroll/rows"];
    assert!(
        (v.height("r400") - 180.0).abs() < 1e-3,
        "r400 height={}",
        v.height("r400")
    );
}

#[test]
fn pure_prepend_while_pending_preserves_lazy_generation_and_shifts_range() {
    let unit = ();
    let state = StatesRef::one(&unit);
    let width = Rc::new(Cell::new(800.0_f32));
    let prep = Rc::new(Cell::new(0usize));
    let seam_bump = Rc::new(Cell::new(0.0_f32));
    let calls = Rc::new(Cell::new(0usize));
    let (w_cb, p_cb, sb_cb, c_cb) = (
        Rc::clone(&width),
        Rc::clone(&prep),
        Rc::clone(&seam_bump),
        Rc::clone(&calls),
    );
    let heights = RowHeights::new(move |_: &(), i| {
        c_cb.set(c_cb.get() + 1);
        let p = p_cb.get();
        let extra = if p > 0 && (i == p || i == p + 1) {
            sb_cb.get()
        } else {
            0.0
        };
        Some(eval_h(w_cb.get(), p, i) + extra)
    });

    let mut v = VirtualList {
        viewport: 400.0,
        indexed: true,
        ..Default::default()
    };
    v.set_estimate(40.0);
    v.set_gap(4.0);
    v.set_overscan(Some((0.5, 0.25)));
    v.set_keys((0..INITIAL).map(|i| format!("r{i}")).collect(), 1, None);

    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(800.0, Some(1)),
        None,
        make_key(800.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    v.select(0.0, false, None);
    v.commit_mounted();
    assert!(!v.has_stale_extents());

    width.set(500.0);
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(500.0, Some(1)),
        None,
        make_key(500.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    v.select(0.0, false, None);
    v.commit_mounted();
    let old_range = v.range.clone();
    let gen_before = v.extent_index().generation();
    assert!(!old_range.is_empty());
    assert!(v.has_stale_extents());
    assert!(v.extent_index().is_row_stale(INITIAL - 1));

    let mut new_keys: Vec<RowKey> = (0..PREPEND)
        .map(|i| RowKey::from(format!("p{i}")))
        .collect();
    assert!(
        v.try_splice_rekey_with_buf(0..0, &mut new_keys, 2, Some(0.0), false, |_| {})
            .is_some()
    );
    assert!(
        v.has_stale_extents(),
        "pure prepend must not materialize pending reconciliation"
    );
    assert_eq!(v.extent_index().generation(), gen_before);
    assert_eq!(
        v.range,
        (old_range.start + PREPEND)..(old_range.end + PREPEND)
    );
    assert!(v.extent_index().is_row_stale(0));
    assert!(v.extent_index().is_row_stale(INITIAL + PREPEND - 1));

    // Also bump already-fresh shifted seam rows (PREPEND and PREPEND + 1) without bumping version.
    prep.set(PREPEND);
    seam_bump.set(15.0);
    calls.set(0);
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(500.0, Some(1)),
        None,
        make_key(500.0, None),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: Some("r0"),
            same_keys: false,
            appended_from: None,
            prepended: PREPEND,
            allow_unchanged_skip: false,
            force_eager: false,
            allow_offscreen_step: true,
            exact_need: ExactNeed::None,
        },
    );
    assert_eq!(v.extent_index().generation(), gen_before);
    assert!(v.is_prefix_exact(PREPEND + 2));
    assert!((v.item_extent(PREPEND) - (eval_h(500.0, PREPEND, PREPEND) + 15.0)).abs() < 1e-4);
    assert!(
        (v.item_extent(PREPEND + 1) - (eval_h(500.0, PREPEND, PREPEND + 1) + 15.0)).abs() < 1e-4
    );
    assert!(v.has_stale_extents());
    assert!(v.extent_index().is_row_stale(INITIAL + PREPEND - 1));
    assert_eq!(v.last_reconcile_stats().offscreen_visited, 0);
    assert!(
        calls.get() >= PREPEND + 2 && calls.get() < PREPEND + 22,
        "calls={}",
        calls.get()
    );
    assert!(!v.viewport_uncovered(v.prefix(PREPEND), false));
    v.extent_index().assert_invariants();

    let _ = v.resolve_all_stale(state);
    assert!(!v.has_stale_extents());
    let mut oracle = VirtualList {
        viewport: 400.0,
        indexed: true,
        ..Default::default()
    };
    oracle.set_estimate(40.0);
    oracle.set_gap(4.0);
    let mut all_keys: Vec<String> = (0..PREPEND).map(|i| format!("p{i}")).collect();
    all_keys.extend((0..INITIAL).map(|i| format!("r{i}")));
    oracle.set_keys(all_keys, 2, None);
    oracle.set_known_heights(false, |i| {
        let extra = if i == PREPEND || i == PREPEND + 1 {
            15.0
        } else {
            0.0
        };
        Some(eval_h(500.0, PREPEND, i) + extra)
    });
    assert!((v.extent() - oracle.extent()).abs() < 1e-3);
}

#[test]
fn append_only_prepend_with_duplicate_or_offscreen_mutation_falls_back_safely() {
    // Duplicate key in prepended batch falls back to full deduping without mutating via splice.
    let mut rt_dup = Runtime::new(
        ListState::base(true, false),
        list_view,
        (360.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_dup);
    rt_dup.update(|s, _| {
        s.prepend_batch("p", 10);
        s.keys[0] = "r100".to_owned();
    });
    rt_dup.frame(1.0 / 60.0);
    let v_dup = &rt_dup.commit.virtuals()["scroll/rows"];
    assert_eq!(v_dup.keys.len(), INITIAL + 10);
    assert!(v_dup.index_of("r100").is_some());
    assert!(v_dup.index_of("r100#dup1").is_some());

    // Offscreen suffix mutation with an intact tail key is observed rather than skipped.
    let mut rt_mut = Runtime::new(
        ListState::base(true, false),
        list_view,
        (360.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt_mut);
    rt_mut.update(|s, _| {
        s.keys[300] = "mutated-300".to_owned();
        s.prepend_batch("p", 10);
    });
    rt_mut.frame(1.0 / 60.0);
    let v_mut = &rt_mut.commit.virtuals()["scroll/rows"];
    assert_eq!(v_mut.keys.len(), INITIAL + 10);
    assert_eq!(v_mut.index_of("mutated-300"), Some(310));
    assert_eq!(v_mut.index_of("r300"), None);
}

#[test]
fn vertical_virtual_rows_without_growth_mounts_and_splices_heights_incrementally() {
    struct DocState {
        keys: Vec<String>,
        heights: Vec<f32>,
        height_calls: Cell<usize>,
        heights_version: u64,
    }
    fn view(s: &DocState, _: &mut Cx<DocState>) -> El {
        col()
            .key("scroll")
            .size(360.0, 400.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .virtual_rows(
                        s.keys.len(),
                        32.0,
                        |s: &DocState, i| Cow::Borrowed(s.keys[i].as_str()),
                        |s: &DocState, i| el().w_full().h(s.heights[i]),
                    )
                    .virtual_row_heights(|s: &DocState, i| {
                        s.height_calls.set(s.height_calls.get() + 1);
                        Some(s.heights[i])
                    })
                    .virtual_row_heights_version(s.heights_version),
            )
    }

    let state = DocState {
        keys: (0..INITIAL).map(|i| format!("b{i}")).collect(),
        heights: (0..INITIAL).map(|i| 28.0 + (i % 4) as f32 * 6.0).collect(),
        height_calls: Cell::new(0),
        heights_version: 1,
    };
    let mut rt = Runtime::new(state, view, (360.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);

    assert!(rt.core().motion.stacks.is_empty(), "plain vertical virtual_rows must not allocate a GrowthStack");
    let v0 = &rt.commit.virtuals()["scroll/rows"];
    assert_eq!(v0.keys.len(), INITIAL);
    assert!(v0.range.len() < INITIAL);

    // Mid-list insert of 2 rows at index 50 with unchanged heights_version queries only the
    // spliced span plus its 1-row neighbor seam (49..53 = 4 rows), not all 502 rows.
    rt.state.height_calls.set(0);
    rt.update(|s, _| {
        s.keys.splice(50..50, ["ins0".to_owned(), "ins1".to_owned()]);
        s.heights.splice(50..50, [64.0, 72.0]);
    });
    rt.frame(1.0 / 60.0);
    let calls_ins = rt.state.height_calls.get();
    assert!(calls_ins <= 4, "expected bounded mid-list insert height calls, got {calls_ins}");
    let v1 = &rt.commit.virtuals()["scroll/rows"];
    assert_eq!(v1.keys.len(), INITIAL + 2);
    assert_eq!(v1.known_height(50), Some(64.0));
    assert_eq!(v1.known_height(51), Some(72.0));
    assert_eq!(v1.known_height(52), Some(28.0 + (50 % 4) as f32 * 6.0));

    // Mid-list delete of 1 row at index 50 likewise stays bounded.
    rt.state.height_calls.set(0);
    rt.update(|s, _| {
        s.keys.remove(50);
        s.heights.remove(50);
    });
    rt.frame(1.0 / 60.0);
    let calls_del = rt.state.height_calls.get();
    assert!(calls_del <= 2, "expected bounded mid-list delete height calls, got {calls_del}");
    let v2 = &rt.commit.virtuals()["scroll/rows"];
    assert_eq!(v2.keys.len(), INITIAL + 1);
    assert_eq!(v2.known_height(50), Some(72.0));
}
