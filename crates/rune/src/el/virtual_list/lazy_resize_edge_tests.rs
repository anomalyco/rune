//! Edge-case and state-machine regression tests for viewport-first lazy resize invalidation:
//! - Canonical `materialize_pending()` exit transition and `has_stale() == is_pending()` bijection
//!   across rekey (`set_keys_deduping`), `rebuild_extents`, `append_keys`, and `!use_lazy` fallback.
//! - Scroll-only updates (`update_if(..., false)` with zero app state mutation) for `scroll_key_to`,
//!   `scroll_to_bottom_instant`, `scroll_into_view`, `reveal_selected`, and AccessKit scroll actions.
//! - Callback removal while `Pending` and `force_eager` under `reconcile_measured_only`.
//! - `invalidate_offscreen_measured` (`ClearOlderThan`) preserving freshly measured mounted rows
//!   across `clear_stamp()` + subsequent resync, plus `clear_heights_stamp()` invalidating `Pending`.
//! - Ancestor RTL inheritance and dynamic `Ltr -> Rtl` flip, `nested_heights_hold` while `Pending`,
//!   `whole_rows` fallback when `known` clears `Some -> None`, and true `u32::MAX` wraparound.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use rune_a11y::{Action as Ak, ActionData, Point};

use super::reconcile::{LAZY_RECONCILE_THRESHOLD, OFFSCREEN_RECONCILE_BUDGET, StaleApprox};
use super::*;
use crate::el::virtual_rows::RowHeights;
use crate::states::StatesRef;
use crate::{Cx, Direction, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

fn make_key(width: f32, version: Option<u64>, whole_rows: bool) -> KnownHeightsKey {
    let wb = norm_f32_bits(width);
    KnownHeightsKey {
        version,
        whole_rows,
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

fn mixed_h(width: f32, row: usize) -> f32 {
    let lines = 1 + (row % 7);
    let wrap = (800.0 / width.max(200.0)).clamp(0.5, 4.0);
    ((20.0 + (lines as f32) * 14.0) * wrap).round()
}

fn build_list(n: usize, viewport: f32) -> VirtualList {
    let mut v = VirtualList {
        viewport,
        indexed: true,
        ..Default::default()
    };
    v.set_estimate(48.0);
    v.set_gap(4.0);
    v.set_overscan(Some((0.5, 0.25)));
    v.set_keys((0..n).map(|i| format!("r{i}")).collect(), 1, None);
    v
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn materialize_pending_preserves_bijection_across_rekey_rebuild_append_and_eager_fallback() {
    const N: usize = 600;
    let unit = ();
    let state = StatesRef::one(&unit);

    // 1. Rekey (`set_keys_deduping`) while Pending with ClearOlderThan must clear stale offscreen
    //    `measured[r]` BEFORE `carry_row` copies them into the new list.
    let mut v = build_list(N, 400.0);
    v.set_height("r5", 110.0);
    v.set_height("r500", 220.0);
    v.select(0.0, false, None);
    assert!(v.range.contains(&5) && !v.range.contains(&500));

    // Arm restored cross-width check and trigger `invalidate_offscreen_measured`: r5 stays at cutoff,
    // r500 stays strictly older than cutoff.
    let env = VirtualParkEnv::new(1.0, 1.0, 1.0, 0, 0, 0, (800.0, 400.0));
    v.note_measured_layout(800.0, env);
    v.mark_restored(false, env);
    v.note_measured_cross(500.0);
    assert!(v.has_stale_extents());

    // Rekey keeping all keys: `materialize_pending()` clears stale offscreen r500 BEFORE carry_row
    // while keeping freshly measured mounted r5!
    let keys: Vec<String> = (0..N).map(|i| format!("r{i}")).collect();
    let _ = v.set_keys(keys, 2, None);
    assert!(!v.has_stale_extents());
    assert_eq!(
        v.measured_height(5),
        Some(110.0),
        "fresh mounted row survives rekey"
    );
    assert_eq!(
        v.measured_height(500),
        None,
        "stale offscreen measured row cleared before carry_row"
    );
    assert_eq!(v.height("r500"), 48.0);

    // 2. `rebuild_extents` while Pending clears stale offscreen `measured[r]` and leaves Clean.
    let mut v2 = build_list(N, 400.0);
    v2.set_height("r500", 250.0);
    v2.select(0.0, false, None);
    v2.invalidate_measured(false);
    assert!(v2.has_stale_extents());
    v2.rebuild_extents();
    assert!(!v2.has_stale_extents());
    assert_eq!(v2.measured_height(500), None);
    assert_eq!(v2.height("r500"), 48.0);

    // 3. `append_keys` while Pending followed by `!use_lazy` eager fallback maintains bijection and
    //    matches eager oracle exactly.
    let width_cell = Rc::new(Cell::new(800.0f32));
    let w_cb = width_cell.clone();
    let heights = RowHeights::new(move |_: &(), i| Some(mixed_h(w_cb.get(), i)));
    let mut v3 = build_list(N, 400.0);
    let _ = v3.sync_extents_checked(
        Some(&heights),
        make_key(800.0, Some(1), false),
        None,
        make_key(800.0, None, false),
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
    width_cell.set(500.0);
    let _ = v3.sync_extents_checked(
        Some(&heights),
        make_key(500.0, Some(1), false),
        None,
        make_key(500.0, None, false),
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
    assert!(v3.has_stale_extents());

    // Append 10 rows while Pending, then flip `force_eager: true` (triggers `!use_lazy`).
    assert!(
        v3.append_keys((N..N + 10).map(|i| format!("r{i}")).collect(), 2, None)
            .is_some()
    );
    assert!(v3.has_stale_extents());
    let _ = v3.sync_extents_checked(
        Some(&heights),
        make_key(500.0, Some(1), false),
        None,
        make_key(500.0, None, false),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: Some(N),
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: true,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert!(!v3.has_stale_extents());
    let mut oracle = build_list(N + 10, 400.0);
    oracle.set_known_heights(false, |i| Some(mixed_h(500.0, i)));
    assert_eq!(v3.extent(), oracle.extent());
    v3.extent_index().assert_invariants();
}

#[test]
fn scroll_only_update_if_false_bottom_pages_and_a11y_actions_resolve_pending() {
    const N: usize = 4_000;
    const TARGET: usize = 3_200;

    fn view(_: &(), cx: &mut Cx<()>) -> El {
        let w = cx.window_size().0;
        col().key("root").w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .gap(4.0)
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            N,
                            48.0,
                            |_: &(), i| Cow::Owned(format!("r{i}")),
                            move |_: &(), i| el().w_full().h(mixed_h(w, i)),
                        )
                        .virtual_rows_version(1u64)
                        .virtual_overscan(0.5, 0.25)
                        .virtual_row_heights(move |_: &(), i| mixed_h(w, i))
                        .virtual_row_heights_version(1u64),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (800.0, 500.0), Env::new(true, 1.0));
    settle(&mut rt);

    // 1. Resize 800 -> 460 (Pending), then scroll-only `update_if(..., false)` with ZERO state
    //    mutation using `scroll_key_to("r3200", 0.0)`!
    rt.set_viewport((460.0, 500.0), 1.0);
    settle(&mut rt);
    assert!(rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());

    let mut oracle_460 = build_list(N, 500.0);
    oracle_460.set_known_heights(false, |i| Some(mixed_h(460.0, i)));

    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_key_to(format!("r{TARGET}"), 0.0);
        false
    });
    settle(&mut rt);
    let off_460 = rt.scroll_offset_f64("scroll").expect("offset").1;
    assert!(
        (off_460 - oracle_460.prefix(TARGET)).abs() < 1.0,
        "scroll-only update_if(false) scroll_key_to landed at {off_460}, expected {}",
        oracle_460.prefix(TARGET)
    );
    assert!(
        rt.commit.virtuals()["root/scroll/rows"]
            .range
            .contains(&TARGET)
    );

    // 2. Resize 460 -> 380 (Pending), then scroll-only `update_if(..., false)` `scroll_to_bottom_instant`!
    rt.set_viewport((380.0, 500.0), 1.0);
    settle(&mut rt);
    assert!(rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());

    let mut oracle_380 = build_list(N, 500.0);
    oracle_380.set_known_heights(false, |i| Some(mixed_h(380.0, i)));

    rt.update_if(|_, tx| {
        tx.scroll_to_bottom_instant("scroll");
        false
    });
    settle(&mut rt);
    let bot_380 = rt.scroll_offset_f64("scroll").expect("bottom").1;
    assert!(!rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());
    assert!(
        (bot_380 - oracle_380.max_offset()).abs() < 1.0,
        "scroll-only scroll_to_bottom_instant landed at {bot_380}, expected {}",
        oracle_380.max_offset()
    );

    // 3. Resize 380 -> 540 (Pending), then scroll-only `scroll_into_view` (same path as A11yAct::ScrollIntoView)
    //    and AccessKit `SetScrollOffset`!
    rt.set_viewport((540.0, 500.0), 1.0);
    settle(&mut rt);
    assert!(rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());

    let mut oracle_540 = build_list(N, 500.0);
    oracle_540.set_known_heights(false, |i| Some(mixed_h(540.0, i)));

    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_into_view("root/scroll/rows/r1500");
        false
    });
    settle(&mut rt);
    assert!(
        rt.commit.virtuals()["root/scroll/rows"]
            .range
            .contains(&1_500)
    );
    assert_eq!(
        rt.commit.virtuals()["root/scroll/rows"].prefix(1_500),
        oracle_540.prefix(1_500)
    );

    // Re-enter Pending at 620pt and exercise AccessKit SetScrollOffset directly!
    rt.set_viewport((620.0, 500.0), 1.0);
    settle(&mut rt);
    assert!(rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());
    let mut oracle_620 = build_list(N, 500.0);
    oracle_620.set_known_heights(false, |i| Some(mixed_h(620.0, i)));
    let a11y_y = oracle_620.prefix(2_400);
    assert!(rt.accessibility_action(
        "scroll",
        Ak::SetScrollOffset,
        Some(ActionData::SetScrollOffset(Point { x: 0.0, y: a11y_y })),
    ));
    settle(&mut rt);
    assert!(!rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());
    assert!((rt.scroll_offset_f64("scroll").unwrap().1 - a11y_y).abs() < 1.0);
}

#[test]
fn callback_removal_while_pending_and_force_eager_measured_only() {
    const N: usize = 600;
    let unit = ();
    let state = StatesRef::one(&unit);
    let known_calls = Rc::new(Cell::new(0usize));
    let est_calls = Rc::new(Cell::new(0usize));
    let k_c = known_calls.clone();
    let e_c = est_calls.clone();
    let heights = RowHeights::new(move |_: &(), i| {
        k_c.set(k_c.get() + 1);
        Some(mixed_h(500.0, i))
    });
    let estimates = RowHeights::new(move |_: &(), i| {
        e_c.set(e_c.get() + 1);
        Some(mixed_h(500.0, i) + 6.0)
    });

    // Populate with both callbacks, resize to enter Pending, then remove `heights` while Pending!
    let mut v = build_list(N, 400.0);
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(800.0, Some(1), false),
        Some(&estimates),
        make_key(800.0, Some(1), false),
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
    let _ = v.sync_extents_checked(
        Some(&heights),
        make_key(500.0, Some(1), false),
        Some(&estimates),
        make_key(500.0, Some(1), false),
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
    assert!(v.has_stale_extents());

    // Remove `heights` while keeping `estimates`: removed `heights` callback must NEVER run again!
    known_calls.set(0);
    let _ = v.sync_extents_checked(
        None,
        make_key(500.0, None, false),
        Some(&estimates),
        make_key(500.0, Some(1), false),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: true,
            force_eager: false,
            allow_offscreen_step: true,
            exact_need: ExactNeed::None,
        },
    );
    v.resolve_all_stale(state);
    assert_eq!(
        known_calls.get(),
        0,
        "removed known callback must never be invoked again"
    );
    assert!(!v.has_known_heights());
    assert!(!v.has_stale_extents());

    // `reconcile_measured_only` with `force_eager: true` resolves all stale rows immediately.
    let mut vm = build_list(N, 400.0);
    vm.set_height("r500", 190.0);
    vm.select(0.0, false, None);
    vm.invalidate_measured(false);
    assert!(vm.has_stale_extents());
    let _ = vm.sync_extents_checked(
        None,
        make_key(500.0, None, false),
        None,
        make_key(500.0, None, false),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: true,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert!(
        !vm.has_stale_extents(),
        "force_eager measured-only sync must resolve eagerly"
    );
    assert_eq!(vm.measured_height(500), None);
    assert_eq!(vm.height("r500"), 48.0);
}

#[test]
fn invalidate_offscreen_measured_preserves_mounted_across_sync_and_clear_stamp_invalidates_pending()
{
    const N: usize = 600;
    let unit = ();
    let state = StatesRef::one(&unit);
    let est_calls = Rc::new(Cell::new(0usize));
    let e_c = est_calls.clone();
    let estimates = RowHeights::new(move |_: &(), i| {
        e_c.set(e_c.get() + 1);
        Some(mixed_h(500.0, i))
    });

    // 1. Mounted row r5 freshly measured at 133pt; offscreen row r500 stale at 240pt; estimates active.
    let mut v = build_list(N, 400.0);
    let _ = v.sync_extents_checked(
        None,
        make_key(800.0, None, false),
        Some(&estimates),
        make_key(800.0, Some(1), false),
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
    v.set_height("r5", 133.0);
    v.set_height("r500", 240.0);
    v.select(0.0, false, None);
    assert!(v.range.contains(&5) && !v.range.contains(&500));

    let env = VirtualParkEnv::new(1.0, 1.0, 1.0, 0, 0, 0, (800.0, 400.0));
    v.note_measured_layout(800.0, env);
    v.mark_restored(false, env);
    // Triggers `invalidate_offscreen_measured()` (`clear_stamp` + `invalidate_measured_lazy(true)`).
    v.note_measured_cross(500.0);
    assert!(v.has_stale_extents());

    // Next commit runs `sync_extents_checked` with `estimates` (which bumps generation for estimates):
    // mounted r5 MUST keep its preserved 133pt measurement, while offscreen r500 clears on resolve!
    let _ = v.sync_extents_checked(
        None,
        make_key(500.0, None, false),
        Some(&estimates),
        make_key(500.0, Some(1), false),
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
    assert_eq!(
        v.measured_height(5),
        Some(133.0),
        "mounted row's fresh measurement must survive subsequent estimate resync"
    );
    assert_eq!(v.height("r5"), 133.0);
    v.resolve_all_stale(state);
    assert_eq!(v.measured_height(5), Some(133.0));
    assert_eq!(
        v.measured_height(500),
        None,
        "stale offscreen measurement cleared on reconcile"
    );
    assert_eq!(v.height("r500"), mixed_h(500.0, 500));

    // 2. `invalidate_measured_lazy(true)` while `known_mode == Deferred` must still run `known_cb`
    //    on mounted rows on the next commit while keeping mounted `measured` when `known_cb` is None.
    let known_val = Rc::new(Cell::new(Some(95.0f32)));
    let kv = known_val.clone();
    let known_cb = RowHeights::new(move |_: &(), i| if i == 4 { kv.get() } else { None });
    let mut vk = build_list(N, 400.0);
    let _ = vk.sync_extents_checked(
        Some(&known_cb),
        make_key(800.0, Some(1), false),
        None,
        make_key(800.0, None, false),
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
    vk.select(0.0, false, None);
    vk.set_height("r5", 141.0);
    vk.set_height("r500", 260.0);
    // Enter Pending with `known_mode == Deferred`.
    let _ = vk.sync_extents_checked(
        Some(&known_cb),
        make_key(500.0, Some(1), false),
        None,
        make_key(500.0, None, false),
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
    // Now update `known_val` and trigger `invalidate_measured_lazy(true)` while Pending!
    known_val.set(Some(111.0));
    vk.invalidate_measured_lazy(true);
    // Next sync with same key must still reconcile mounted row r4 against `known_cb` (111.0)
    // while preserving mounted r5's fresh measurement (141.0)!
    let _ = vk.sync_extents_checked(
        Some(&known_cb),
        make_key(500.0, Some(1), false),
        None,
        make_key(500.0, None, false),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: true,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert_eq!(
        vk.height("r4"),
        111.0,
        "mounted row still reconciled against Deferred known_cb"
    );
    assert_eq!(
        vk.measured_height(5),
        Some(141.0),
        "mounted row measurement preserved"
    );

    // 3. `clear_heights_stamp()` (from CommitState::clear_memo) invalidates Pending keys so the
    //    next sync bumps generation and re-queries instead of reusing the pre-clear Pending key.
    let gen_before = vk.extent_index().generation();
    vk.clear_heights_stamp();
    known_val.set(Some(123.0));
    let _ = vk.sync_extents_checked(
        Some(&known_cb),
        make_key(500.0, Some(1), false),
        None,
        make_key(500.0, None, false),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: true,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    assert!(vk.extent_index().generation() > gen_before);
    assert_eq!(vk.height("r4"), 123.0);
}

#[test]
fn rtl_ancestor_dynamic_flip_nested_heights_hold_whole_rows_and_true_u32_max_wraparound() {
    // 1. Ancestor `.dir(Direction::Rtl)` above scroll + dynamic `Ltr -> Rtl` flip on frame N.
    struct RtlApp {
        rtl: bool,
        calls: Rc<Cell<usize>>,
    }
    fn rtl_view(s: &RtlApp, cx: &mut Cx<RtlApp>) -> El {
        let w = cx.window_size().0;
        let c = s.calls.clone();
        let mut root = col().key("root").w_full().h_full();
        if s.rtl {
            root = root.dir(Direction::Rtl);
        }
        root.child(
            // Scroll and list do NOT set `.dir(...)` themselves: they inherit from `root`!
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            500,
                            40.0,
                            |_: &RtlApp, i| Cow::Owned(format!("r{i}")),
                            move |_: &RtlApp, i| el().w_full().h(mixed_h(w, i)),
                        )
                        .virtual_rows_version(1u64)
                        .virtual_row_heights(move |_: &RtlApp, i| {
                            c.set(c.get() + 1);
                            mixed_h(w, i)
                        })
                        .virtual_row_heights_version(1u64),
                ),
        )
    }

    let calls = Rc::new(Cell::new(0usize));
    let mut rt = Runtime::new(
        RtlApp {
            rtl: false,
            calls: calls.clone(),
        },
        rtl_view,
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Resize while LTR -> lazy (< 200 rows visited, Pending).
    calls.set(0);
    rt.set_viewport((500.0, 400.0), 1.0);
    settle(&mut rt);
    assert!(calls.get() < 200);
    assert!(rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());

    // Dynamically flip ancestor `root` to `Direction::Rtl` + resize -> immediate eager fallback!
    calls.set(0);
    rt.update(|s, _| s.rtl = true);
    rt.set_viewport((440.0, 400.0), 1.0);
    settle(&mut rt);
    assert_eq!(
        calls.get(),
        500,
        "dynamic ancestor Ltr->Rtl flip must use eager fallback"
    );
    assert!(!rt.commit.virtuals()["root/scroll/rows"].has_stale_extents());

    // 2. `nested_heights_hold` returns false while Pending and true once Clean.
    let unit = ();
    let state = StatesRef::one(&unit);
    let h = RowHeights::new(|_: &(), i| Some(mixed_h(500.0, i)));
    let mut vn = build_list(500, 400.0);
    let _ = vn.sync_extents_checked(
        Some(&h),
        make_key(800.0, Some(1), false),
        None,
        make_key(800.0, None, false),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: true,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    let env_800 = VirtualParkEnv::new(1.0, 1.0, 1.0, 0, 0, 0, (800.0, 400.0));
    assert!(vn.nested_heights_hold(env_800, Some(800.0), Some(800.0), true));
    let _ = vn.sync_extents_checked(
        Some(&h),
        make_key(500.0, Some(1), false),
        None,
        make_key(500.0, None, false),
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
    let env_500 = VirtualParkEnv::new(1.0, 1.0, 1.0, 0, 0, 0, (500.0, 400.0));
    assert!(!vn.nested_heights_hold(env_500, Some(500.0), Some(500.0), true));
    vn.resolve_all_stale(state);
    assert!(vn.nested_heights_hold(env_500, Some(500.0), Some(500.0), true));

    // 3. `whole_rows` fallback when `known_mode == Deferred` clears `Some -> None` and
    //    `estimates_mode == UpToDate` supplies a fractional estimate.
    let drop_known = Rc::new(Cell::new(false));
    let dk = drop_known.clone();
    let kh = RowHeights::new(move |_: &(), i| (!dk.get() && i == 2).then_some(100.0));
    let eh = RowHeights::new(|_: &(), i| (i == 2).then_some(73.6));
    let mut vw = build_list(500, 400.0);
    let _ = vw.sync_extents_checked(
        Some(&kh),
        make_key(800.0, Some(1), true),
        Some(&eh),
        make_key(800.0, Some(1), true),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: false,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: false,
            force_eager: true,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    // Clear known[2] to None while estimates_version stays unchanged (estimates_mode == UpToDate).
    drop_known.set(true);
    let _ = vw.sync_extents_checked(
        Some(&kh),
        make_key(800.0, Some(2), true),
        Some(&eh),
        make_key(800.0, Some(1), true),
        state,
        SyncContext {
            offset: 0.0,
            pinned: false,
            anchor_key: None,
            same_keys: true,
            appended_from: None,
            prepended: 0,
            allow_unchanged_skip: true,
            force_eager: false,
            allow_offscreen_step: false,
            exact_need: ExactNeed::None,
        },
    );
    // Fractional 73.6 must round to whole row 74.0!
    assert_eq!(
        vw.height("r2"),
        74.0,
        "whole_rows rounding preserved on cleared-known estimate fallback"
    );

    // 4. True `u32::MAX` wraparound executing `normalize_generations_in_node` on a multi-leaf tree.
    let mut wrap = RowExtentIndex::with_gap(10_000, 32.0, 2.0);
    for i in (0..10_000).step_by(5) {
        wrap.set_extent(i, 40.0 + (i % 4) as f64 * 6.0);
    }
    let total_before = wrap.total_extent();
    wrap.set_generation_for_test(u32::MAX);
    // Mark rows 500..520 at `u32::MAX` while all others remain at `0`.
    for i in 500..520 {
        wrap.set_extent(i, 55.0);
    }
    let total_mid = wrap.total_extent();
    assert!(wrap.has_stale());
    let wrapped_gen = wrap.invalidate_generation();
    assert_eq!(
        wrapped_gen, 2,
        "u32::MAX rollover normalizes and lands at generation 2"
    );
    assert!(wrap.has_stale());
    assert_eq!(wrap.total_extent(), total_mid);
    assert!(total_mid != total_before);
    // Every run normalized cleanly to 0 or 1 (< 2), and B-tree invariants hold!
    assert!(wrap.is_row_stale(0));
    assert!(wrap.is_row_stale(505));
    wrap.set_extent(505, 60.0);
    assert!(!wrap.is_row_stale(505));
    wrap.assert_invariants();
}

#[test]
fn initial_mount_reconciles_lazily_and_converges_for_unpinned_pinned_and_prefix_need() {
    const N: usize = 1_000;
    const _: () = assert!(N > LAZY_RECONCILE_THRESHOLD);
    let unit = ();
    let state = StatesRef::one(&unit);
    let known_calls = Rc::new(Cell::new(0usize));
    let est_calls = Rc::new(Cell::new(0usize));
    let (kc, ec) = (Rc::clone(&known_calls), Rc::clone(&est_calls));
    let heights = RowHeights::new(move |_: &(), i| {
        kc.set(kc.get() + 1);
        (i % 3 != 0).then(|| mixed_h(800.0, i))
    });
    let estimates = RowHeights::new(move |_: &(), i| {
        ec.set(ec.get() + 1);
        Some(30.0 + (i % 5) as f32 * 10.0)
    });
    let key = make_key(800.0, Some(1), false);
    let sync = |list: &mut VirtualList, offset, pinned, same_keys, force_eager, exact_need| {
        let _ = list.sync_extents_checked(
            Some(&heights),
            key,
            Some(&estimates),
            key,
            state,
            SyncContext {
                offset,
                pinned,
                anchor_key: None,
                same_keys,
                appended_from: None,
                prepended: 0,
                allow_unchanged_skip: same_keys,
                force_eager,
                allow_offscreen_step: true,
                exact_need,
            },
        );
    };

    // Eager oracle with `force_eager: true` populates all N rows immediately.
    let mut oracle = build_list(N, 400.0);
    sync(&mut oracle, 0.0, false, false, true, ExactNeed::None);
    assert_eq!((known_calls.get(), est_calls.get()), (N, N));
    assert!(!oracle.has_stale_extents());

    // 1. Unpinned initial mount queries only the leading priority window, keeps offscreen rows at
    //    default `estimate` (48pt), and drains incrementally to bit-exact parity.
    let mut v = build_list(N, 400.0);
    assert_eq!(v.extent_index().generation(), 0);
    assert!(!v.has_stale_extents());
    known_calls.set(0);
    est_calls.set(0);
    sync(&mut v, 0.0, false, false, false, ExactNeed::None);
    assert_eq!(v.extent_index().generation(), 1);
    assert!(known_calls.get() > 0 && known_calls.get() < 100, "known={}", known_calls.get());
    assert_eq!(est_calls.get(), known_calls.get());
    assert_eq!(v.last_reconcile_stats().offscreen_visited, 0);
    assert!(v.has_stale_extents() && v.heights_cache.is_pending());
    assert_eq!(v.stale_approx(), Some(StaleApprox::PriorExtent));
    assert!(!v.extent_index().is_row_stale(0) && v.extent_index().is_row_stale(N - 1));
    assert_eq!(v.height("r999"), 48.0);
    for _ in 0..64 {
        if !v.has_stale_extents() {
            break;
        }
        known_calls.set(0);
        est_calls.set(0);
        sync(&mut v, 0.0, false, true, false, ExactNeed::None);
        assert_eq!(v.extent_index().generation(), 1);
        assert!(v.last_reconcile_stats().offscreen_visited <= OFFSCREEN_RECONCILE_BUDGET);
        assert!(known_calls.get() <= OFFSCREEN_RECONCILE_BUDGET);
        assert!(est_calls.get() <= OFFSCREEN_RECONCILE_BUDGET);
    }
    assert!(!v.has_stale_extents() && !v.heights_cache.is_pending());
    assert_eq!(v.extent(), oracle.extent());
    v.extent_index().assert_invariants();
    known_calls.set(0);
    est_calls.set(0);
    sync(&mut v, 0.0, false, true, false, ExactNeed::None);
    assert_eq!((known_calls.get(), est_calls.get()), (0, 0));

    // 2. Bottom-pinned initial mount reconciles the trailing window and drains to exact parity.
    let mut vp = build_list(N, 400.0);
    known_calls.set(0);
    est_calls.set(0);
    let max_off = vp.max_offset();
    sync(&mut vp, max_off, true, false, false, ExactNeed::None);
    assert!(known_calls.get() > 0 && known_calls.get() < 100, "pinned={}", known_calls.get());
    assert_eq!(est_calls.get(), known_calls.get());
    assert!(vp.has_stale_extents() && vp.heights_cache.is_pending());
    assert!(!vp.extent_index().is_row_stale(N - 1) && vp.extent_index().is_row_stale(0));
    for _ in 0..64 {
        if !vp.has_stale_extents() {
            break;
        }
        let max_off = vp.max_offset();
        sync(&mut vp, max_off, true, true, false, ExactNeed::None);
        assert!(vp.last_reconcile_stats().offscreen_visited <= OFFSCREEN_RECONCILE_BUDGET);
    }
    assert!(!vp.has_stale_extents() && !vp.heights_cache.is_pending());
    assert_eq!(vp.extent(), oracle.extent());
    vp.extent_index().assert_invariants();

    // 3. Initial mount with `ExactNeed::PrefixThrough(target)` resolves 0..=target immediately.
    let mut vt = build_list(N, 400.0);
    known_calls.set(0);
    est_calls.set(0);
    sync(&mut vt, 0.0, false, false, false, ExactNeed::PrefixThrough(400));
    assert_eq!((known_calls.get(), est_calls.get()), (401, 401));
    assert!(vt.is_prefix_exact(401));
    assert!(vt.has_stale_extents() && vt.extent_index().is_row_stale(401));
    assert_eq!(vt.prefix(400), oracle.prefix(400));
    vt.extent_index().assert_invariants();
}
