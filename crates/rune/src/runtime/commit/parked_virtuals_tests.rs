use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use super::RECENT_VIRTUALS_CAP;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Tracked, col, el, region_with, text};

thread_local! {
    static KEY_CALLS: Cell<usize> = const { Cell::new(0) };
    static HEIGHT_CALLS: Cell<usize> = const { Cell::new(0) };
}

fn instant_update<S>(rt: &mut Runtime<S>, f: impl FnOnce(&mut S)) {
    rt.update(|s, tx| {
        tx.instant();
        f(s);
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn virtual_list_retained_across_tab_switch_and_flushed_on_rest_and_clear_memo() {
    struct App {
        tab: u8,
        version: u64,
        count_a: usize,
        tick: u32,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let _ = s.tick;
        let body = if s.tab == 0 {
            col().key("scroll-a").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows-a").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        s.count_a,
                        40.0,
                        |_: &App, i| {
                            KEY_CALLS.set(KEY_CALLS.get() + 1);
                            Cow::Owned(format!("a-{i}"))
                        },
                        |_: &App, i| el().w_full().h(if i == 0 { 96.0 } else { 40.0 }),
                    )
                    .virtual_rows_version(s.version),
            )
        } else {
            col().key("scroll-b").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows-b").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        40,
                        32.0,
                        |_: &App, i| Cow::Owned(format!("b-{i}")),
                        |_: &App, _| el().w_full().h(32.0),
                    )
                    .virtual_rows_version(0u64),
            )
        };
        col().key("root").w_full().h_full().child(body)
    }

    KEY_CALLS.set(0);
    let mut rt = Runtime::new(
        App { tab: 0, version: 1, count_a: 120, tick: 0 },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-0"), 96.0);
    assert_eq!(KEY_CALLS.get(), 120);

    // Switch A -> B: A leaves live `virtuals` and moves into `recent_virtuals`.
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(!rt.commit.virtuals.contains_key("root/scroll-a/rows-a"));
    assert!(rt.commit.recent_virtuals.contains_key("root/scroll-a/rows-a"));

    // Switch B -> A: A is restored with zero key re-collection and preserves measured height!
    KEY_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(KEY_CALLS.get(), 0, "warm return with matching version must skip 0..count key scan");
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-0"), 96.0);
    assert!(rt.commit.recent_virtuals.contains_key("root/scroll-b/rows-b"));

    // Viewport width resize while on B invalidates stale measured heights on return, while still keeping keys.
    instant_update(&mut rt, |s| s.tab = 1);
    rt.set_viewport((520.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    KEY_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(KEY_CALLS.get(), 0, "keys remain reused even when measured heights invalidate on resize");
    // Row 0 is mounted so it immediately re-measures to 96.0; unmounted rows were cleared cleanly.
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-0"), 96.0);

    // Row count change while unmounted cleanly re-keys without crashing or stale length.
    instant_update(&mut rt, |s| s.tab = 1);
    instant_update(&mut rt, |s| {
        s.count_a = 80;
        s.tab = 0;
    });
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].keys.len(), 80);

    // rest() flushes all parked virtual tables.
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(rt.commit.recent_virtuals.len() >= 1);
    rt.rest();
    assert_eq!(rt.commit.recent_virtuals.len(), 0, "rest() flushes recent_virtuals");

    // clear_memo() (hot reload / font change) also flushes parked virtual tables.
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(rt.commit.recent_virtuals.len(), 1);
    rt.commit.clear_memo();
    assert_eq!(rt.commit.recent_virtuals.len(), 0, "clear_memo() flushes recent_virtuals");
}

#[test]
fn recent_virtuals_lru_caps_at_16_and_releases_stored_row_resources_on_park() {
    struct App {
        tab: usize,
        held: Rc<()>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let held = s.held.clone();
        let rows = (0..25).map(move |i| {
            let r = el().key(format!("r{i}")).w_full().h(30.0);
            if i == 24 {
                let held = held.clone();
                r.on_press(move |_: &mut App| { let _ = &held; })
            } else {
                r
            }
        });
        col().key("root").size(200.0, 120.0).child(
            col().key(format!("s-{}", s.tab)).size(200.0, 120.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("list").w_full().growth(GrowthSpec::default()).virtualize(30.0).children(rows),
            ),
        )
    }

    let mut rt = Runtime::new(App { tab: 0, held: Rc::new(()) }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(Rc::strong_count(&rt.state.held), 2, "live tab stores offscreen row holding Rc");

    for t in 1..=(RECENT_VIRTUALS_CAP + 4) {
        instant_update(&mut rt, |s| s.tab = t);
        // Only the currently live tab (not any parked tab!) may hold `s.held`.
        assert_eq!(
            Rc::strong_count(&rt.state.held),
            2,
            "parked virtual lists must drop selection.stored immediately (tab {t})"
        );
    }
    assert_eq!(rt.commit.recent_virtuals.len(), RECENT_VIRTUALS_CAP);
    assert!(!rt.commit.recent_virtuals.contains_key("root/s-0/list"), "oldest tab evicted");
    assert!(!rt.commit.recent_virtuals.contains_key("root/s-3/list"), "4th oldest evicted");
    assert!(rt.commit.recent_virtuals.contains_key("root/s-4/list"), "5th oldest retained");
}

#[test]
fn sync_known_heights_skips_when_unchanged_and_invalidates_on_version_tracked_width_and_append() {
    struct App {
        tab: u8,
        rows: usize,
        h_ver: u64,
        k_ver: u64,
        base_h: f32,
        extra: Tracked<f32>,
        unrelated: u32,
        use_version: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("scroll").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                region_with("list-reg", (s.rows, s.h_ver, s.k_ver, s.use_version), || {
                    let mut list = col().w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            s.rows,
                            40.0,
                            |_: &App, i| Cow::Owned(format!("r{i}")),
                            |s: &App, _| el().w_full().h(s.base_h + *s.extra),
                        )
                        .virtual_rows_version(s.k_ver)
                        .virtual_rows_append_only()
                        .virtual_row_heights(|s: &App, _| {
                            HEIGHT_CALLS.set(HEIGHT_CALLS.get() + 1);
                            s.base_h + *s.extra
                        });
                    if s.use_version {
                        list = list.virtual_row_heights_version(s.h_ver);
                    }
                    list
                }),
            )
        } else {
            col().key("other").size(400.0, 200.0).child(text("other"))
        };
        col().key("root").w_full().h_full().children([
            text(format!("u {}", s.unrelated)).key("u"),
            body,
        ])
    }

    HEIGHT_CALLS.set(0);
    let mut rt = Runtime::new(
        App { tab: 0, rows: 100, h_ver: 1, k_ver: 1, base_h: 50.0, extra: Tracked::new(0.0), unrelated: 0, use_version: true },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(HEIGHT_CALLS.get(), 100, "initial commit scans all 100 rows");

    // 1. Unrelated state mutation (perf-only tick) with matching heights_version -> 0 scans!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 0, "unchanged virtual_row_heights_version must skip 0..rows scan");

    // 2. Warm tab switch A -> B -> A with unchanged version & viewport -> 0 scans on return!
    instant_update(&mut rt, |s| s.tab = 1);
    HEIGHT_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(HEIGHT_CALLS.get(), 0, "warm tab return with parked VirtualList and same heights_version skips scan");

    // 3. Append-only growth of 5 rows with unchanged heights_version -> queries ONLY the 5 new rows!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| s.rows = 105);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 5, "append-only growth with unchanged heights_version scans only suffix");

    // 4. Bumping heights_version re-scans all 105 rows and updates heights!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| {
        s.base_h = 60.0;
        s.h_ver = 2;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "bumping virtual_row_heights_version re-scans all rows");
    assert_eq!(rt.commit.virtuals["root/scroll/list-reg"].height("r104"), 60.0);

    // 5. Mutating a Tracked value read inside virtual_row_heights invalidates even without version bump!
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| *s.extra = 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "Tracked read mutation invalidates cached known heights");
    assert_eq!(rt.commit.virtuals["root/scroll/list-reg"].height("r104"), 70.0);

    // 6. Viewport width change invalidates even with unchanged heights_version!
    HEIGHT_CALLS.set(0);
    rt.set_viewport((500.0, 200.0), 1.0);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "viewport width change re-scans known heights");

    // 7. Display scale change invalidates!
    HEIGHT_CALLS.set(0);
    rt.set_viewport((500.0, 200.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 105, "display scale change re-scans known heights");

    // 8. Without explicit heights_version, state_unchanged scroll commit STILL skips scan!
    rt.update(|s, _| s.use_version = false);
    rt.frame(1.0 / 60.0);
    HEIGHT_CALLS.set(0);
    rt.update_if(|_, tx| {
        tx.scroll_to("scroll", 0.0, 120.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(HEIGHT_CALLS.get(), 0, "state_unchanged scroll commit skips scan even without explicit version");
}

#[test]
fn restored_virtual_list_does_not_trust_state_unchanged_for_keys_or_heights() {
    struct App {
        tab: u8,
        keys: Vec<String>,
        heights: Vec<f32>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("scroll-a").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                region_with("rows-a", s.keys.len(), || {
                    col().w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            s.keys.len(),
                            40.0,
                            |s: &App, i| {
                                KEY_CALLS.set(KEY_CALLS.get() + 1);
                                Cow::Borrowed(s.keys[i].as_str())
                            },
                            |s: &App, i| el().w_full().h(s.heights[i]),
                        )
                        .virtual_row_heights(|s: &App, i| {
                            HEIGHT_CALLS.set(HEIGHT_CALLS.get() + 1);
                            s.heights[i]
                        })
                }),
            )
        } else {
            col().key("other").w_full().h(200.0).child(text("b"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let keys: Vec<String> = (0..50).map(|i| format!("r{i}")).collect();
    let heights = vec![50.0; 50];
    let mut rt = Runtime::new(App { tab: 0, keys, heights }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    instant_update(&mut rt, |s| s.tab = 1);
    assert!(rt.commit.recent_virtuals.contains_key("root/scroll-a/rows-a"));

    // Same-count reorder + offscreen height edit while parked, then restore with state_unchanged = true.
    rt.state.keys.swap(0, 1);
    rt.state.heights[0] = 77.0;
    rt.state.heights[49] = 93.0;
    rt.state.tab = 0;
    KEY_CALLS.set(0);
    HEIGHT_CALLS.set(0);
    rt.commit.set_state_unchanged(true);
    let mut tx = crate::Tx::default();
    tx.instant();
    rt.commit(&tx);

    let v = &rt.commit.virtuals["root/scroll-a/rows-a"];
    assert!(KEY_CALLS.get() > 0, "restored list must re-check keys even when state_unchanged is true");
    assert_eq!(HEIGHT_CALLS.get(), 50, "restored list must re-scan heights even when state_unchanged is true");
    assert_eq!(v.keys[0], "r1");
    assert_eq!(v.keys[1], "r0");
    assert_eq!(v.height("r1"), 77.0);
    assert_eq!(v.height("r49"), 93.0);

    // Same keys (same_keys == true) + same RowHeights::id() via cold region_with hit,
    // only an offscreen height changed while parked -> must STILL re-scan heights under state_unchanged.
    instant_update(&mut rt, |s| s.tab = 1);
    rt.state.heights[49] = 111.0;
    rt.state.tab = 0;
    HEIGHT_CALLS.set(0);
    rt.commit.set_state_unchanged(true);
    rt.commit(&tx);
    assert_eq!(HEIGHT_CALLS.get(), 50, "restored list must re-scan heights even when keys match and state_unchanged is true");
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("r49"), 111.0);
}

#[test]
fn non_committing_content_height_probe_leaves_recent_virtuals_untouched() {
    struct App {
        tab: u8,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("scroll-a").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows-a").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        40,
                        40.0,
                        |_: &App, i| {
                            KEY_CALLS.set(KEY_CALLS.get() + 1);
                            Cow::Owned(format!("a-{i}"))
                        },
                        |_: &App, i| el().w_full().h(if i == 0 { 88.0 } else { 40.0 }),
                    )
                    .virtual_rows_version(1u64),
            )
        } else {
            col().key("other").size(400.0, 200.0).child(text("b"))
        };
        col().key("root").w_full().h(200.0).child(body)
    }

    let mut rt = Runtime::new(App { tab: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(rt.commit.recent_virtuals.contains_key("root/scroll-a/rows-a"));

    // Flip state without committing and run a non-committing probe (`measure_pass(..., false)`).
    rt.state.tab = 0;
    let _h = rt.content_height();
    assert!(
        rt.commit.recent_virtuals.contains_key("root/scroll-a/rows-a"),
        "non-committing probe must not pop from recent_virtuals"
    );
    assert!(
        !rt.commit.virtuals.contains_key("root/scroll-a/rows-a"),
        "non-committing probe must not strand a temporary entry in commit.virtuals"
    );

    // Subsequent real commit still gets the warm parked hit with zero key scans!
    KEY_CALLS.set(0);
    let mut tx = crate::Tx::default();
    tx.instant();
    rt.commit(&tx);
    assert_eq!(KEY_CALLS.get(), 0, "warm commit after probe still reuses parked keys");
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-0"), 88.0);
}

#[test]
fn multi_pass_discard_measured_preserves_restored_cross_width_invalidation() {
    struct App {
        tab: u8,
        expand_on_probe: bool,
    }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            let side_w = if s.expand_on_probe && cx.layout_size("tab-a-probe").is_some() { 120.0 } else { 0.0 };
            crate::row().key("split").w_full().h(200.0).children([
                el().key("side").w(side_w).h(200.0),
                col().key("scroll-a").grow(1.0).min_w(0.0).h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("rows-a").w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            80,
                            40.0,
                            |_: &App, i| Cow::Owned(format!("a-{i}")),
                            |_: &App, i| el().w_full().h(if i == 70 { 120.0 } else { 40.0 }),
                        )
                        .virtual_rows_version(1u64),
                ),
                el().key("tab-a-probe").absolute(0.0, 0.0).size(1.0, 1.0),
            ])
        } else {
            col().key("other").w_full().h(200.0).child(text("b"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt = Runtime::new(App { tab: 0, expand_on_probe: false }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Visit row 70 so it records measured height 120.0 at cross-width 400.0, then scroll back to top.
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_key_to("a-70", 0.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.virtuals["root/split/scroll-a/rows-a"].height("a-70"), 120.0);
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to("scroll-a", 0.0, 0.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.commit.virtuals["root/split/scroll-a/rows-a"].range.contains(&70));
    assert_eq!(rt.commit.virtuals["root/split/scroll-a/rows-a"].height("a-70"), 120.0);

    // Park tab A (measured at 400.0pt wide).
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(rt.commit.recent_virtuals.contains_key("root/split/scroll-a/rows-a"));

    // Return with expand_on_probe = true:
    // Pass 1 sees layout_size("tab-a-probe") == None -> measures at 400.0 (matches parked 400.0!).
    // settle_layout_reads discards Pass 1 and runs Pass 2 with side_w = 120.0 -> measures at 280.0!
    instant_update(&mut rt, |s| {
        s.expand_on_probe = true;
        s.tab = 0;
    });
    let v = &rt.commit.virtuals["root/split/scroll-a/rows-a"];
    assert!(!v.range.contains(&70), "row 70 stays offscreen at top");
    assert_eq!(
        v.height("a-70"),
        40.0,
        "restored_check_cross stayed armed across discard_measured and invalidated offscreen height when Pass 2 narrowed to 280pt"
    );
}

#[test]
fn unmount_during_scale_change_parks_with_prior_measured_env_and_invalidates_on_return() {
    struct App {
        tab: u8,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("scroll-a").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows-a").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        80,
                        40.0,
                        |_: &App, i| Cow::Owned(format!("a-{i}")),
                        |_: &App, i| el().w_full().h(if i == 70 { 120.0 } else { 40.0 }),
                    )
                    .virtual_rows_version(1u64),
            )
        } else {
            col().key("other").size(400.0, 200.0).child(text("b"))
        };
        col().key("root").w_full().h_full().child(body)
    }

    let mut rt = Runtime::new(App { tab: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Measure row 70 at scale 1.0, then scroll back to top so row 70 is offscreen.
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_key_to("a-70", 0.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.virtuals["root/scroll-a/rows-a"].height("a-70"), 120.0);
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to("scroll-a", 0.0, 0.0);
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.commit.virtuals["root/scroll-a/rows-a"].range.contains(&70));

    // Change scale to 2.0 AND unmount tab A on the same frame: must park with measured_env (scale 1.0), not unmount env (2.0).
    rt.set_viewport((400.0, 200.0), 2.0);
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(rt.commit.recent_virtuals.contains_key("root/scroll-a/rows-a"));

    // Return to tab A at scale 2.0: stale scale 1.0 offscreen height must be invalidated back to estimate 40.0.
    instant_update(&mut rt, |s| s.tab = 0);
    let v = &rt.commit.virtuals["root/scroll-a/rows-a"];
    assert!(!v.range.contains(&70));
    assert_eq!(v.height("a-70"), 40.0, "stale scale-1.0 measured height invalidated when returning at scale 2.0");
}

#[test]
fn note_measured_cross_populates_none_stamp_and_clears_on_width_change() {
    use crate::el::virtual_list::{KnownHeightsKey, VirtualList, norm_f32_bits};
    use crate::el::virtual_rows::RowHeights;

    let mut v = VirtualList::default();
    v.set_keys_deduping(vec!["a".into(), "b".into()], 1, None, false);
    let heights = RowHeights::new(|_: &(), _| Some(50.0f32));
    let unit = ();
    let state = crate::states::StatesRef::one(&unit);
    let key = KnownHeightsKey {
        version: Some(1),
        whole_rows: false,
        scale_bits: norm_f32_bits(1.0),
        zoom_bits: norm_f32_bits(1.0),
        text_scale_bits: norm_f32_bits(1.0),
        languages_gen: 0,
        icon_swap: 0,
        text_epoch: 0,
        bound_bits: (u32::MAX, norm_f32_bits(400.0), norm_f32_bits(400.0)),
        committed_cross_bits: None,
    };
    v.sync_known_heights_checked(Some(&heights), state, key, false, None, false);
    assert!(v.has_heights_stamp(), "stamp created with committed_cross_bits = None");

    v.note_measured_cross(400.0);
    assert!(v.has_heights_stamp(), "first layout populates committed_cross_bits without clearing stamp");

    v.note_measured_cross(320.0);
    assert!(!v.has_heights_stamp(), "second layout at different width clears stamp even when initial committed_cross_bits was None");

    // An explicit version mismatch must never skip even when allow_unchanged_skip is true and
    // callback identity (`RowHeights::id`) is unchanged.
    let calls = Cell::new(0usize);
    let tracked_h = RowHeights::new(move |_: &(), _| {
        calls.set(calls.get() + 1);
        Some(if calls.get() <= 2 { 50.0f32 } else { 75.0f32 })
    });
    v.sync_known_heights_checked(Some(&tracked_h), state, key, true, None, true);
    let bumped = KnownHeightsKey { version: Some(2), ..key };
    assert!(
        v.sync_known_heights_checked(Some(&tracked_h), state, bumped, true, None, true),
        "explicit version bump must rescan even with allow_unchanged_skip = true and same callback id"
    );
    assert_eq!(v.height("a"), 75.0);
}

thread_local! {
    static EST_CALLS: Cell<usize> = const { Cell::new(0) };
}

#[test]
fn virtual_row_estimates_reduce_cold_frame1_mounts_and_skip_unchanged_version() {
    struct App {
        tab: u8,
        rows: usize,
        est_ver: u64,
        k_ver: u64,
        use_estimates: bool,
        est_scale: Tracked<f32>,
        unrelated: u32,
        built: Cell<usize>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("scroll").w_full().h(400.0).scroll(ScrollSpec { stick_bottom: false }).child(
                region_with("list-reg", (s.rows, s.est_ver, s.k_ver, s.use_estimates), || {
                    let mut list = col().w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            s.rows,
                            80.0,
                            |_: &App, i| Cow::Owned(format!("m{i}")),
                            |s: &App, _| {
                                s.built.set(s.built.get() + 1);
                                el().w_full().h(360.0)
                            },
                        )
                        .virtual_rows_version(s.k_ver)
                        .virtual_rows_append_only()
                        .virtual_overscan(0.5, 0.25);
                    if s.use_estimates {
                        list = list
                            .virtual_row_estimates(|s: &App, _| {
                                EST_CALLS.set(EST_CALLS.get() + 1);
                                Some(320.0 * *s.est_scale)
                            })
                            .virtual_row_estimates_version(s.est_ver);
                    }
                    list
                }),
            )
        } else {
            col().key("other").size(400.0, 400.0).child(text("other"))
        };
        col().key("root").w_full().h_full().children([
            text(format!("u {}", s.unrelated)).key("u"),
            body,
        ])
    }

    // Without estimates: uniform 80pt over 400pt viewport + 0.5x overscan (600pt) mounts ~8 rows.
    let mut rt_uniform = Runtime::new(
        App { tab: 0, rows: 60, est_ver: 1, k_ver: 1, use_estimates: false, est_scale: Tracked::new(1.0), unrelated: 0, built: Cell::new(0) },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt_uniform.frame(0.0);
    let uniform_built = rt_uniform.state.built.get();

    // With conservative 320pt estimates (actual 360pt): mounts only ~2-3 rows on frame 1!
    EST_CALLS.set(0);
    let mut rt = Runtime::new(
        App { tab: 0, rows: 60, est_ver: 1, k_ver: 1, use_estimates: true, est_scale: Tracked::new(1.0), unrelated: 0, built: Cell::new(0) },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let est_built = rt.state.built.get();
    assert!(
        est_built < uniform_built,
        "conservative per-row estimates must mount fewer cold rows on frame 1 ({est_built} vs {uniform_built})"
    );
    assert_eq!(EST_CALLS.get(), 60, "initial commit queries unmeasured estimates once");

    // 1. Unrelated state tick with unchanged version -> 0 callback calls.
    EST_CALLS.set(0);
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(EST_CALLS.get(), 0, "unchanged virtual_row_estimates_version skips 0..rows scan");

    // 2. Warm parked tab return with unchanged version & viewport -> 0 callback calls.
    instant_update(&mut rt, |s| s.tab = 1);
    EST_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(EST_CALLS.get(), 0, "warm tab return with same virtual_row_estimates_version skips scan");

    // 3. Append-only growth of 4 rows with unchanged version -> queries ONLY the 4 appended rows.
    EST_CALLS.set(0);
    rt.update(|s, _| s.rows = 64);
    rt.frame(1.0 / 60.0);
    assert_eq!(EST_CALLS.get(), 4, "append-only growth with unchanged version queries only suffix");

    // 4. Bumping estimates_version skips already-measured rows (only queries unmeasured rows!).
    let mounted_count = rt.commit.virtuals["root/scroll/list-reg"].range.len();
    EST_CALLS.set(0);
    rt.update(|s, _| s.est_ver = 2);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        EST_CALLS.get(),
        64 - mounted_count,
        "bumping version skips already-measured rows"
    );

    // 5. Tracked read inside virtual_row_estimates invalidates even without version bump.
    EST_CALLS.set(0);
    rt.update(|s, _| *s.est_scale = 0.75);
    rt.frame(1.0 / 60.0);
    assert!(EST_CALLS.get() > 0, "Tracked read inside virtual_row_estimates triggers rescan");
    assert_eq!(rt.commit.virtuals["root/scroll/list-reg"].height("m63"), 240.0);
    assert_eq!(
        rt.commit.virtuals["root/scroll/list-reg"].height("m0"),
        360.0,
        "already-measured row keeps exact 360pt layout height after estimate scale change"
    );

    // 6. Disabling virtual_row_estimates reverts unmeasured rows to uniform default (80pt)
    //    while preserving already-measured rows (360pt).
    instant_update(&mut rt, |s| s.use_estimates = false);
    assert_eq!(rt.commit.virtuals["root/scroll/list-reg"].height("m63"), 80.0);
    assert_eq!(rt.commit.virtuals["root/scroll/list-reg"].height("m0"), 360.0);
}

#[test]
fn scrolled_up_reader_has_zero_scroll_jump_when_estimates_change_or_known_evicts() {
    struct App {
        actual: Vec<f32>,
        known: Vec<Option<f32>>,
        estimates: Vec<Option<f32>>,
        h_ver: u64,
        est_ver: u64,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().key("root").size(400.0, 300.0).child(
            col().key("scroll").size(400.0, 300.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        s.actual.len(),
                        80.0,
                        |_: &App, i| Cow::Owned(format!("m{i}")),
                        |s: &App, i| el().w_full().h(s.actual[i]),
                    )
                    .virtual_rows_version(1u64)
                    .virtual_overscan(0.5, 0.25)
                    .virtual_row_heights(|s: &App, i| s.known[i])
                    .virtual_row_heights_version(s.h_ver)
                    .virtual_row_estimates(|s: &App, i| s.estimates[i])
                    .virtual_row_estimates_version(s.est_ver),
            ),
        )
    }

    let n = 40usize;
    let actual = vec![300.0; n];
    let mut known = vec![None; n];
    known[5] = Some(300.0);
    let estimates = vec![None; n];

    let mut rt = Runtime::new(
        App { actual, known, estimates, h_ver: 1, est_ver: 1 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Walk through rows 0..16 so rows above our reading position are measured at exact 300pt.
    for target in [0, 2, 4, 6, 8, 10, 12] {
        rt.update_if(|_, tx| {
            tx.instant();
            tx.scroll_key_to(format!("m{target}"), 0.0);
            false
        });
        rt.frame(1.0 / 60.0);
    }

    let scroll_id = rt.tree.path_ids["root/scroll"];
    let offset_before = rt.scroll.scrolls[&scroll_id].offset;
    for r in 0..=12 {
        assert_eq!(
            rt.commit.virtuals["root/scroll/rows"].measured_height(r),
            Some(300.0),
            "row {r} should be measured before estimate mutations"
        );
    }

    // 1. Streaming reply settles: None -> Some(110.0) for all measured rows above viewport.
    instant_update(&mut rt, |s| {
        for e in &mut s.estimates[0..=12] {
            *e = Some(110.0);
        }
        s.est_ver += 1;
    });
    assert_eq!(rt.scroll.scrolls[&scroll_id].offset, offset_before, "None -> Some(est) must not jump scroll");
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].measured_height(4), Some(300.0));

    // 2. Estimate drifts: Some(110.0) -> Some(195.0).
    instant_update(&mut rt, |s| {
        for e in &mut s.estimates[0..=12] {
            *e = Some(195.0);
        }
        s.est_ver += 1;
    });
    assert_eq!(rt.scroll.scrolls[&scroll_id].offset, offset_before, "Some(a) -> Some(b) must not jump scroll");
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].measured_height(4), Some(300.0));

    // 3. Authoritative LRU cache evicts measured row 5 (Some(300.0) -> None) while estimate is Some(195.0).
    instant_update(&mut rt, |s| {
        s.known[5] = None;
        s.h_ver += 1;
    });
    assert_eq!(rt.scroll.scrolls[&scroll_id].offset, offset_before, "known eviction on measured row must not jump scroll");
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].measured_height(5), Some(300.0));
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].height("m5"), 300.0);

    // 4. Estimate cleared: Some(195.0) -> None.
    instant_update(&mut rt, |s| {
        for e in &mut s.estimates[0..=12] {
            *e = None;
        }
        s.est_ver += 1;
    });
    assert_eq!(rt.scroll.scrolls[&scroll_id].offset, offset_before, "Some(est) -> None must not jump scroll");
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].measured_height(4), Some(300.0));

    // 5. Three-step sequence on offscreen row 2: known override clears measured[2], then evicting
    //    known[2] while estimates[2] is still None clears estimates stamp and repopulates row 2.
    instant_update(&mut rt, |s| {
        s.known[2] = Some(280.0); // authoritative change clears measured[2] (offscreen)
        s.h_ver += 1;
    });
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].measured_height(2), None);
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].height("m2"), 280.0);
    instant_update(&mut rt, |s| {
        s.estimates[2] = Some(165.0);
        // Deliberately do NOT bump est_ver: evicting known[2] when measured[2] and estimates[2]
        // are both None must clear estimates stamp and re-populate row 2's estimate immediately.
        s.known[2] = None;
        s.h_ver += 1;
    });
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].height("m2"), 165.0);

    // 6. Modifying an unmeasured row's estimate above the scrolled viewport shifts scroll.offset
    //    by the exact delta so the visible anchor row stays pinned at the same viewport position.
    let anchor_screen_y_before =
        rt.commit.virtuals["root/scroll/rows"].prefix(12) - rt.scroll.scrolls[&scroll_id].offset;
    let scroll_before_unmeasured = rt.scroll.scrolls[&scroll_id].offset;
    instant_update(&mut rt, |s| {
        s.estimates[2] = Some(265.0); // +100.0 above viewport on unmeasured row 2
        s.est_ver += 1;
    });
    assert_eq!(rt.commit.virtuals["root/scroll/rows"].height("m2"), 265.0);
    assert_eq!(rt.scroll.scrolls[&scroll_id].offset, scroll_before_unmeasured + 100.0);
    let anchor_screen_y_after =
        rt.commit.virtuals["root/scroll/rows"].prefix(12) - rt.scroll.scrolls[&scroll_id].offset;
    assert_eq!(anchor_screen_y_after, anchor_screen_y_before, "visible row stays pinned visually");
}

#[test]
fn virtual_row_estimates_erased_and_bad_values_behave_identically() {
    struct App {
        est: Vec<Option<f32>>,
        ver: u64,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().key("root").size(400.0, 200.0).child(
            col().key("scroll").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows").w_full().growth(GrowthSpec::default())
                    .virtual_rows_erased(
                        s.est.len(),
                        80.0,
                        |_, i| Cow::Owned(format!("r{i}")),
                        |_, _| el().w_full().h(80.0),
                    )
                    .virtual_overscan(0.0, 0.0)
                    .virtual_row_estimates_erased(|state, i| {
                        state.cast::<App>().and_then(|a| a.est[i])
                    })
                    .virtual_row_estimates_version(s.ver),
            ),
        )
    }

    let est = vec![
        Some(120.0), // mounted & measured at 80
        Some(120.0), // mounted & measured at 80
        Some(120.0), // mounted & measured at 80
        Some(240.0), // offscreen valid
        Some(f32::NAN),
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
        Some(0.0),
        Some(-5.0),
        None,
    ];
    let mut rt = Runtime::new(App { est, ver: 1 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let v = &rt.commit.virtuals["root/scroll/rows"];
    assert_eq!(v.height("r0"), 80.0, "mounted row uses measured layout height");
    assert_eq!(v.height("r3"), 240.0, "offscreen row uses erased estimate");
    for idx in 4..10 {
        assert_eq!(v.height(&format!("r{idx}")), 80.0, "invalid/None estimate r{idx} falls back to default");
    }
}

#[test]
fn virtuals_and_scene_gauges_track_active_parked_and_rest_bytes() {
    struct App {
        tab: usize,
        rows: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        if s.tab == 0 {
            col().key("root").size(400.0, 300.0).child(
                col().key("scroll").size(400.0, 300.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                        s.rows,
                        24.0,
                        |_: &App, i| Cow::Owned(format!("row-key-payload-{i:05}")),
                        |_: &App, i| el().w_full().h(if i % 2 == 0 { 32.0 } else { 24.0 }).child(text(format!("Item {i}"))),
                    ).virtual_sticky_headers((0..64).map(|i| i * 8)),
                ),
            )
        } else {
            col().key("root").size(400.0, 300.0).child(text("Other tab"))
        }
    }

    let mut rt = Runtime::new(App { tab: 0, rows: 512 }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.commit.sync_virtuals_gauge();
    let live_virtuals = super::virtuals_estimated_bytes(
        &rt.commit.virtuals,
        &rt.commit.recent_virtuals,
        rt.commit.virtual_culled(),
        &rt.commit.virtual_inputs,
    );
    let live_scene = rt.scene.estimated_bytes();
    assert!(live_virtuals > 512 * size_of::<String>(), "live virtuals estimate: {live_virtuals}");
    assert!(live_scene > 0, "live scene estimate: {live_scene}");
    // Shared sticky_headers (Rc::strong_count > 1) is omitted; sole ownership charges it once.
    let v = rt.commit.virtuals.get("root/scroll/rows").expect("live virtual list");
    assert_eq!(Rc::strong_count(v.sticky_headers.as_ref().expect("sticky headers")), 1);
    let unshared_bytes = v.estimated_bytes();
    let shared_hold = v.sticky_headers.clone();
    assert_eq!(v.estimated_bytes() + 64 * size_of::<usize>(), unshared_bytes, "shared sticky_headers omitted");
    drop(shared_hold);
    assert_eq!(v.estimated_bytes(), unshared_bytes, "unshared sticky_headers counted once");
    if procwatch::gauges_enabled() {
        assert_eq!(rt.commit.virtuals_gauge_bytes(), live_virtuals);
        assert_eq!(rt.commit.scene_gauge_bytes(), live_scene);
    }

    // Switching tabs parks the virtual table in `recent_virtuals`; explicit sync updates this runtime's leases.
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(rt.commit.recent_virtuals.estimated_bytes() > 0, "parked table reports positive bytes");
    rt.commit.sync_virtuals_gauge();
    rt.commit.sync_scene_gauge(&rt.scene);
    let parked_virtuals = super::virtuals_estimated_bytes(
        &rt.commit.virtuals,
        &rt.commit.recent_virtuals,
        rt.commit.virtual_culled(),
        &rt.commit.virtual_inputs,
    );
    if procwatch::gauges_enabled() {
        assert_eq!(rt.commit.virtuals_gauge_bytes(), parked_virtuals);
        assert_eq!(rt.commit.scene_gauge_bytes(), rt.scene.estimated_bytes());
    }

    // `rest()` flushes parked tables, shrinks scene, and syncs both leases immediately.
    rt.rest();
    assert_eq!(rt.commit.recent_virtuals.estimated_bytes(), 0, "rest clears parked virtual tables");
    let rested_virtuals = super::virtuals_estimated_bytes(
        &rt.commit.virtuals,
        &rt.commit.recent_virtuals,
        rt.commit.virtual_culled(),
        &rt.commit.virtual_inputs,
    );
    let rested_scene = rt.scene.estimated_bytes();
    assert!(rested_virtuals < live_virtuals, "rest must drop virtuals estimate");
    assert!(rested_scene <= live_scene, "rest trims or preserves scene bytes");
    if procwatch::gauges_enabled() {
        assert_eq!(rt.commit.virtuals_gauge_bytes(), rested_virtuals);
        assert_eq!(rt.commit.scene_gauge_bytes(), rested_scene);
    }
}
