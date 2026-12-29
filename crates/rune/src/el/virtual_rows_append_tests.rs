use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;

use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, memo, text};

thread_local! {
    static KEY_CALLS: Cell<usize> = const { Cell::new(0) };
}

fn count_append_key_calls(initial: usize, added: usize, append_only: bool, stick_bottom: bool) -> (usize, Option<Range<usize>>) {
    struct S {
        keys: Vec<String>,
        append_only: bool,
        stick_bottom: bool,
        visible: Option<Range<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col().key("rows").w_full().growth(GrowthSpec::default())
            .virtual_rows(
                s.keys.len(),
                20.0,
                |s: &S, i| {
                    KEY_CALLS.set(KEY_CALLS.get() + 1);
                    Cow::Borrowed(s.keys[i].as_str())
                },
                |s: &S, i| text(s.keys[i].clone()).h(20.0),
            )
            .virtual_rows_version(0u32)
            .on_visible_rows(|s: &mut S, r| {
                s.visible = Some(r);
                false
            });
        if s.append_only {
            list = list.virtual_rows_append_only();
        }
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: s.stick_bottom }).child(list)
    }
    let keys = (0..initial).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(S { keys, append_only, stick_bottom, visible: None }, view, (300.0, 400.0), Env::default());
    rt.frame(0.0);
    // Let overscan fill settle before measuring an append commit.
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    KEY_CALLS.set(0);
    rt.update(|s, _| {
        let start = s.keys.len();
        for i in start..start + added {
            s.keys.push(format!("r{i}"));
        }
    });
    rt.frame(1.0 / 60.0);
    let calls = KEY_CALLS.get();
    if stick_bottom {
        let last = format!("r{}", initial + added - 1);
        assert!(rt.find(&last).is_some(), "appended tail row {last} must mount when pinned");
    }
    (calls, rt.state.visible.clone())
}

#[test]
fn append_only_reads_only_new_keys_while_default_reads_all() {
    let (default_calls, default_vis) = count_append_key_calls(10_000, 1, false, true);
    assert_eq!(default_calls, 10_001, "without opt-in, appending reads every key");

    let (fast_10k, fast_vis) = count_append_key_calls(10_000, 1, true, true);
    let (fast_50k, _) = count_append_key_calls(50_000, 1, true, true);
    assert_eq!(fast_vis, default_vis, "on_visible_rows reports the same range on append");
    assert!(
        fast_10k < 200,
        "with virtual_rows_append_only, appending 1 row to 10,000 must not scan the list (got {fast_10k} calls)"
    );
    assert_eq!(
        fast_10k, fast_50k,
        "append key calls must be independent of list length (10k={fast_10k}, 50k={fast_50k})"
    );
    #[cfg(not(debug_assertions))]
    assert_eq!(fast_10k, 4, "release builds check start, midpoint, end and the 1 new key");
}

#[test]
fn append_only_works_without_virtual_rows_version() {
    struct S { keys: Vec<String> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(
            col().key("rows").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| {
                        KEY_CALLS.set(KEY_CALLS.get() + 1);
                        Cow::Borrowed(s.keys[i].as_str())
                    },
                    |s: &S, i| text(s.keys[i].clone()).h(20.0),
                )
                .virtual_rows_append_only(),
        )
    }
    let keys = (0..10_000).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(S { keys }, view, (300.0, 400.0), Env::default());
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    KEY_CALLS.set(0);
    rt.update(|s, _| {
        for i in 10_000..10_005 {
            s.keys.push(format!("r{i}"));
        }
    });
    rt.frame(1.0 / 60.0);
    let calls = KEY_CALLS.get();
    assert!(calls < 200, "append_only without version still skips scanning all keys (got {calls})");
    assert!(rt.find("r10004").is_some());
}

#[test]
fn append_only_preserves_anchor_and_measured_heights_when_scrolled() {
    struct S {
        keys: Vec<String>,
        estimate: f32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    s.estimate,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |_: &S, _| el().w_full().h(36.0),
                )
                .virtual_rows_version(0u32)
                .virtual_rows_append_only(),
        )
    }
    let keys = (0..2_000).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(S { keys, estimate: 20.0 }, view, (300.0, 400.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 10_000.0));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let anchor_row = rt.elements().into_iter()
        .find(|e| e.path.starts_with("scroll/rows/r") && e.visible[3] > 0.0)
        .expect("a visible row");
    let anchor_key = anchor_row.path.rsplit('/').next().unwrap().to_owned();
    let anchor_top = anchor_row.rect[1];
    let before_max = rt.commit.virtuals()["scroll/rows"].max_offset();

    rt.update(|s, _| {
        for i in 2_000..2_020 {
            s.keys.push(format!("r{i}"));
        }
    });
    rt.frame(1.0 / 60.0);

    let after = rt.elements().into_iter()
        .find(|e| e.path == anchor_row.path)
        .expect("anchor row stays mounted");
    assert_eq!(after.rect[1], anchor_top, "appending at the end must not move the visible anchor");
    let v = &rt.commit.virtuals()["scroll/rows"];
    assert_eq!(v.height(&anchor_key), 36.0, "measured height persists across append");
    assert!((v.max_offset() - (before_max + 20.0 * 20.0)).abs() < 0.01, "extent grows by 20 estimated rows");

    // Changing the estimate in the same commit as an append still compensates unmeasured rows above.
    rt.update(|s, tx| {
        s.estimate = 25.0;
        s.keys.push("r2020".into());
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let after_est = rt.elements().into_iter()
        .find(|e| e.path == anchor_row.path)
        .expect("anchor row stays mounted after estimate change");
    assert!(
        (after_est.rect[1] - anchor_top).abs() < 0.5,
        "anchor row stays at same viewport y when estimate grows on append (was {anchor_top}, now {})",
        after_est.rect[1],
    );
}

#[test]
fn append_only_with_version_bump_or_shrink_takes_full_path_without_warning() {
    #[cfg(debug_assertions)]
    crate::tooling::perf_warn::take_log();

    struct S { version: u32, keys: Vec<String> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows-versioned").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, i| text(s.keys[i].clone()).h(20.0),
                )
                .virtual_rows_version(s.version)
                .virtual_rows_append_only(),
        )
    }
    let keys = (0..500).map(|i| format!("a{i}")).collect();
    let mut rt = Runtime::new(S { version: 0, keys }, view, (300.0, 400.0), Env::default());
    rt.frame(0.0);

    // Replacing with a longer list (e.g. clearing a filter) + version bump takes the full path cleanly.
    rt.update(|s, _| {
        s.version = 1;
        s.keys = (0..1_000).map(|i| format!("b{i}")).collect();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("b0").is_some() && rt.find("a0").is_none());

    // Shrinking the list without a version bump also takes the full path cleanly.
    rt.update(|s, _| {
        s.keys = (0..100).map(|i| format!("c{i}")).collect();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("c0").is_some() && rt.find("b0").is_none());

    #[cfg(debug_assertions)]
    {
        let log: Vec<_> = crate::tooling::perf_warn::take_log()
            .into_iter()
            .filter(|m| m.contains("append-only"))
            .collect();
        assert!(log.is_empty(), "expected no append-only warning on version bump or shrink: {log:?}");
    }
}

#[test]
fn append_only_duplicate_new_key_falls_back_safely() {
    struct S { keys: Vec<String> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(
            col().key("rows-dup").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, i| text(s.keys[i].clone()).h(20.0),
                )
                .virtual_rows_version(0u32)
                .virtual_rows_append_only(),
        )
    }
    let keys = (0..100).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(S { keys }, view, (300.0, 200.0), Env::default());
    rt.frame(0.0);

    // Appending an already-existing key falls back to full rekey and renames the duplicate.
    rt.update(|s, _| s.keys.push("r5".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.virtuals()["scroll/rows-dup"].keys.len(), 101);
    assert!(rt.find("r5#dup1").is_some());

    // Appending two identical brand-new keys also falls back cleanly without panicking.
    rt.update(|s, _| {
        s.keys.push("dup".into());
        s.keys.push("dup".into());
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.virtuals()["scroll/rows-dup"].keys.len(), 103);
    assert!(rt.find("dup").is_some() && rt.find("dup#dup1").is_some());
}

#[test]
fn append_only_broken_promise_middle_row_warns_once_and_stays_safe() {
    #[cfg(debug_assertions)]
    crate::tooling::perf_warn::take_log();

    struct S { keys: Vec<String> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows-broken-mid").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, i| text(s.keys[i].clone()).h(20.0),
                )
                .virtual_rows_version(0u32)
                .virtual_rows_append_only(),
        )
    }
    let keys = (0..1_000).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(S { keys }, view, (300.0, 200.0), Env::default());
    rt.frame(0.0);

    // Break the promise at the midpoint while appending.
    rt.update(|s, _| {
        s.keys[500] = "changed-500".into();
        s.keys.push("r1000".into());
    });
    rt.frame(1.0 / 60.0);
    let v = &rt.commit.virtuals()["scroll/rows-broken-mid"];
    assert_eq!(v.keys.len(), 1_001);
    assert_eq!(v.index_of("changed-500"), Some(500), "fallback refreshes the changed middle key");
    assert_eq!(v.index_of("r1000"), Some(1_000));

    #[cfg(debug_assertions)]
    {
        let log: Vec<_> = crate::tooling::perf_warn::take_log()
            .into_iter()
            .filter(|m| m.contains("append-only"))
            .collect();
        assert_eq!(log.len(), 1, "expected one debug warning: {log:?}");
        assert!(
            log[0].contains("rows-broken-mid")
                && log[0].contains("row 500")
                && log[0].contains("r500")
                && log[0].contains("changed-500")
                && log[0].contains("virtual_rows_append_only"),
            "{}",
            log[0]
        );
    }

    // Breaking the promise a second time on the same list still recovers safely and does not spam.
    rt.update(|s, _| {
        s.keys[500] = "changed-again".into();
        s.keys.push("r1001".into());
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.virtuals()["scroll/rows-broken-mid"].index_of("changed-again"), Some(500));

    #[cfg(debug_assertions)]
    {
        let log: Vec<_> = crate::tooling::perf_warn::take_log()
            .into_iter()
            .filter(|m| m.contains("append-only"))
            .collect();
        assert!(log.is_empty(), "same list must warn only once: {log:?}");
    }
}

#[test]
fn append_only_broken_unmounted_middle_row_is_safe_and_warns_when_scrolled_into_view() {
    #[cfg(debug_assertions)]
    crate::tooling::perf_warn::take_log();

    struct S { keys: Vec<String> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows-broken-offscreen").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, i| text(s.keys[i].clone()).h(20.0),
                )
                .virtual_rows_version(0u32)
                .virtual_rows_append_only(),
        )
    }
    let keys = (0..1_000).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(S { keys }, view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }

    // Perform one valid append first so demand-driven prefix bootstrap (#10230) hydrates row 333.
    rt.update(|s, _| s.keys.push("r1000".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.virtuals()["scroll/rows-broken-offscreen"].keys.len(), 1_001);

    // Mutate an unmounted non-probe middle row (index 333) alongside a subsequent append.
    rt.update(|s, _| {
        s.keys[333] = "changed-333".into();
        s.keys.push("r1001".into());
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.commit.virtuals()["scroll/rows-broken-offscreen"].keys.len(), 1_002);

    // Scrolling to row 333 remains safe and (in debug builds) warns once when row 333 mounts.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 333.0 * 20.0));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    #[cfg(debug_assertions)]
    {
        let log: Vec<_> = crate::tooling::perf_warn::take_log()
            .into_iter()
            .filter(|m| m.contains("append-only"))
            .collect();
        assert_eq!(log.len(), 1, "expected one debug warning when stale row mounts: {log:?}");
        assert!(
            log[0].contains("rows-broken-offscreen")
                && log[0].contains("row 333")
                && log[0].contains("r333")
                && log[0].contains("changed-333"),
            "{}",
            log[0]
        );
    }
}

#[test]
fn append_only_inside_memo_region_expands_and_mounts_new_rows() {
    struct S { keys: crate::Tracked<Vec<String>> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(
            crate::memo::region("list-region", || {
                let len = s.keys.len();
                col().key("rows").w_full().growth(GrowthSpec::default())
                    .virtual_rows(
                        len,
                        20.0,
                        |s: &S, i| Cow::Borrowed(crate::Tracked::untracked(&s.keys)[i].as_str()),
                        |s: &S, i| {
                            let k = crate::Tracked::untracked(&s.keys)[i].clone();
                            memo(k.clone(), 0u32, || text(k).h(20.0))
                        },
                    )
                    .virtual_rows_version(0u32)
                    .virtual_rows_append_only()
            }),
        )
    }
    let keys = crate::Tracked::new((0..1_000).map(|i| format!("r{i}")).collect());
    let mut rt = Runtime::new(S { keys }, view, (300.0, 400.0), Env::default());
    rt.frame(0.0);
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("r999").is_some());

    rt.update(|s, _| s.keys.push("r1000".into()));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("r1000").is_some(), "appended row inside a memo region must mount");
}
#[test]
fn append_only_prefix_version_stays_incremental_and_unverified_version_bump_fails_closed() {
    thread_local! {
        static HEIGHT_CALLS: Cell<usize> = const { Cell::new(0) };
    }
    struct S {
        keys: Vec<String>,
        heights: Vec<f32>,
        rows_ver: u64,
        prefix_ver: Option<u64>,
        heights_ver: u64,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.keys.len(),
                24.0,
                |s: &S, i| {
                    KEY_CALLS.set(KEY_CALLS.get() + 1);
                    Cow::Borrowed(s.keys[i].as_str())
                },
                |s: &S, i| text(s.keys[i].clone()).h(s.heights[i]),
            )
            .virtual_row_heights(|s: &S, i| {
                HEIGHT_CALLS.set(HEIGHT_CALLS.get() + 1);
                s.heights[i]
            })
            .virtual_rows_version(s.rows_ver)
            .virtual_row_heights_version(s.heights_ver)
            .virtual_rows_append_only();
        if let Some(pv) = s.prefix_ver {
            list = list.virtual_rows_prefix_version(pv);
        }
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
    }

    const INITIAL: usize = 2_000;
    let keys = (0..INITIAL).map(|i| format!("r{i}")).collect();
    let heights = (0..INITIAL).map(|i| 20.0 + (i % 4) as f32 * 4.0).collect();
    let mut rt = Runtime::new(
        S { keys, heights, rows_ver: 0, prefix_ver: Some(0), heights_ver: 0 },
        view,
        (300.0, 400.0),
        Env::default(),
    );
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }

    // 1. Explicit unchanged `virtual_rows_prefix_version` with bumped `virtual_rows_version` and
    //    unchanged `virtual_row_heights_version`: O(appended) keys and O(appended) suffix heights.
    KEY_CALLS.set(0);
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| {
        s.rows_ver += 1;
        for i in INITIAL..INITIAL + 2 {
            s.keys.push(format!("r{i}"));
            s.heights.push(32.0);
        }
    });
    rt.frame(1.0 / 60.0);
    let key_calls = KEY_CALLS.get();
    let height_calls = HEIGHT_CALLS.get();
    assert!(
        key_calls < 200,
        "explicit prefix_version on append must stay O(appended), got {key_calls} key calls",
    );
    assert_eq!(
        height_calls, 2,
        "unchanged heights version on prefix-preserving append must query only appended suffix",
    );
    assert!(rt.find("r2001").is_some(), "appended tail row must mount");

    // 2. Bumping `virtual_row_heights_version` on append (mutating an offscreen prefix row's height)
    //    must fail closed to full height reconciliation so prefix heights never stay stale.
    KEY_CALLS.set(0);
    HEIGHT_CALLS.set(0);
    rt.update(|s, _| {
        s.rows_ver += 1;
        s.heights_ver += 1;
        s.heights[333] = 96.0;
        s.keys.push(format!("r{}", INITIAL + 2));
        s.heights.push(28.0);
    });
    rt.frame(1.0 / 60.0);
    assert!(KEY_CALLS.get() < 200, "prefix_version still holds so keys stay O(appended)");
    assert_eq!(
        HEIGHT_CALLS.get(),
        INITIAL + 3,
        "bumped heights version on append must fail closed to full height reconciliation",
    );
    assert_eq!(rt.commit.virtuals()["scroll/rows"].height("r333"), 96.0);

    // 3. Bumping `virtual_rows_version` WITHOUT an unchanged `virtual_rows_prefix_version` (even
    //    when mutating an unprobed offscreen row 333 alongside an append) must fail closed to full
    //    rekey so offscreen prefix key mutations are never silently missed.
    rt.update(|s, _| {
        s.prefix_ver = None;
    });
    rt.frame(1.0 / 60.0);
    KEY_CALLS.set(0);
    rt.update(|s, _| {
        s.rows_ver += 1;
        s.keys[333] = "mutated-333".into();
        s.keys.push(format!("r{}", INITIAL + 3));
        s.heights.push(28.0);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        KEY_CALLS.get(),
        INITIAL + 4,
        "bumped virtual_rows_version without prefix_version must fail closed to full rekey",
    );
    assert_eq!(
        rt.commit.virtuals()["scroll/rows"].index_of("mutated-333"),
        Some(333),
        "mutated offscreen prefix key must be observed on unverified version bump",
    );
}

#[test]
fn frame0_prefix_bootstrap_versioned_update_skips_full_key_scan_until_version_or_count_changes() {
    struct S {
        tick: u32,
        version: u32,
        prefix: &'static str,
        count: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows-prefix-ver").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.count,
                    20.0,
                    |s: &S, i| {
                        KEY_CALLS.set(KEY_CALLS.get() + 1);
                        Cow::Owned(format!("{}{i}", s.prefix))
                    },
                    |s: &S, i| text(format!("{} {i}", s.tick)).h(20.0),
                )
                .virtual_rows_version(s.version),
        )
    }

    let mut rt = Runtime::new(
        S { tick: 0, version: 0, prefix: "a", count: 10_000 },
        view,
        (300.0, 400.0),
        Env::default(),
    );
    rt.frame(0.0);
    let v0 = &rt.commit.virtuals()["scroll/rows-prefix-ver"];
    assert!(v0.has_unhydrated_prefix() && v0.keys.len() < 64);

    // Same version + same count on a state update lazily extends only the needed window slice.
    KEY_CALLS.set(0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(
        KEY_CALLS.get() < 200,
        "same-version update on prefix-bootstrapped list must skip full key scan (got {})",
        KEY_CALLS.get(),
    );
    assert!(rt.find("a0").is_some());
    assert!(rt.commit.virtuals()["scroll/rows-prefix-ver"].has_unhydrated_prefix());

    // A second same-version update once overscan keys are hydrated makes zero key calls.
    KEY_CALLS.set(0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(KEY_CALLS.get(), 0, "covered prefix window should make zero key calls");

    // Bumping version with unchanged row count and keys (e.g. a theme swap) re-checks only the
    // hydrated prefix instead of enumerating all 10,000 keys.
    KEY_CALLS.set(0);
    rt.update(|s, _| {
        s.tick += 1;
        s.version += 1;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        KEY_CALLS.get() < 200,
        "same-key version bump on prefix-bootstrapped list must stay O(prefix) (got {})",
        KEY_CALLS.get(),
    );
    assert!(rt.commit.virtuals()["scroll/rows-prefix-ver"].has_unhydrated_prefix());

    // Bumping version when prefix keys actually change hydrates and refreshes all keys cleanly.
    rt.update(|s, _| {
        s.prefix = "b";
        s.version += 1;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("b0").is_some() && rt.find("a0").is_none());
    assert!(!rt.commit.virtuals()["scroll/rows-prefix-ver"].has_unhydrated_prefix());
    assert_eq!(rt.commit.virtuals()["scroll/rows-prefix-ver"].keys.len(), 10_000);

    // Count change without a version bump also refreshes keys cleanly.
    rt.update(|s, _| {
        s.prefix = "c";
        s.count = 10_001;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("c0").is_some() && rt.find("b0").is_none());
    assert_eq!(rt.commit.virtuals()["scroll/rows-prefix-ver"].keys.len(), 10_001);

    // Shrinking logical count to equal the hydrated Frame-0 prefix length without bumping version
    // must refresh keys instead of hitting the same-version shortcut on stale keys.
    let mut rt_shrink = Runtime::new(
        S { tick: 0, version: 0, prefix: "a", count: 10_000 },
        view,
        (300.0, 400.0),
        Env::default(),
    );
    rt_shrink.frame(0.0);
    let hydrated_len = rt_shrink.commit.virtuals()["scroll/rows-prefix-ver"].keys.len();
    assert!(
        rt_shrink.commit.virtuals()["scroll/rows-prefix-ver"].has_unhydrated_prefix()
            && hydrated_len < 64
    );
    rt_shrink.update(|s, _| {
        s.prefix = "s";
        s.count = hydrated_len;
    });
    rt_shrink.frame(1.0 / 60.0);
    assert!(
        rt_shrink.find("s0").is_some() && rt_shrink.find("a0").is_none(),
        "shrinking logical count to hydrated prefix length must refresh keys without a version bump",
    );
    let v_shrunk = &rt_shrink.commit.virtuals()["scroll/rows-prefix-ver"];
    assert!(!v_shrunk.has_unhydrated_prefix());
    assert_eq!(v_shrunk.keys.len(), hydrated_len);
}

#[test]
fn frame0_prefix_bootstrap_append_only_hydrates_cleanly_and_detects_middle_row_mutation() {
    #[cfg(debug_assertions)]
    crate::tooling::perf_warn::take_log();

    struct S {
        tick: u32,
        list_key: &'static str,
        keys: Vec<String>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
            col().key(s.list_key).w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, i| text(format!("{} {}", s.tick, s.keys[i])).h(20.0),
                )
                .virtual_rows_version(0u32)
                .virtual_rows_append_only(),
        )
    }

    // 1. Clean Frame-1 append directly after Frame-0 prefix bootstrap hydrates 0..1000 and appends 1000.
    let keys = (0..1_000).map(|i| format!("r{i}")).collect();
    let mut ok_rt = Runtime::new(
        S { tick: 0, list_key: "rows-prefix-append-ok", keys },
        view,
        (300.0, 200.0),
        Env::default(),
    );
    ok_rt.frame(0.0);
    assert!(ok_rt.commit.virtuals()["scroll/rows-prefix-append-ok"].has_unhydrated_prefix());
    ok_rt.update(|s, _| s.keys.push("r1000".into()));
    ok_rt.frame(1.0 / 60.0);
    let v_ok = &ok_rt.commit.virtuals()["scroll/rows-prefix-append-ok"];
    assert!(!v_ok.has_unhydrated_prefix());
    assert_eq!(v_ok.keys.len(), 1_001);
    assert_eq!(v_ok.index_of("r500"), Some(500));
    assert_eq!(v_ok.index_of("r1000"), Some(1_000));
    #[cfg(debug_assertions)]
    {
        let log: Vec<_> = crate::tooling::perf_warn::take_log()
            .into_iter()
            .filter(|m| m.contains("rows-prefix-append-ok"))
            .collect();
        assert!(log.is_empty(), "valid append after prefix bootstrap must not warn: {log:?}");
    }

    // 2. Same-version tick while prefix-bootstrapped followed by middle-row mutation + append still warns.
    let keys = (0..1_000).map(|i| format!("r{i}")).collect();
    let mut broken_rt = Runtime::new(
        S { tick: 0, list_key: "rows-prefix-append-broken", keys },
        view,
        (300.0, 200.0),
        Env::default(),
    );
    broken_rt.frame(0.0);
    broken_rt.update(|s, _| s.tick += 1);
    broken_rt.frame(1.0 / 60.0);
    assert!(broken_rt.commit.virtuals()["scroll/rows-prefix-append-broken"].has_unhydrated_prefix());

    broken_rt.update(|s, _| {
        s.keys[500] = "broken-500".into();
        s.keys.push("r1000".into());
    });
    broken_rt.frame(1.0 / 60.0);
    let v_broken = &broken_rt.commit.virtuals()["scroll/rows-prefix-append-broken"];
    assert_eq!(v_broken.keys.len(), 1_001);
    assert_eq!(v_broken.index_of("broken-500"), Some(500));
    assert_eq!(v_broken.index_of("r1000"), Some(1_000));
    #[cfg(debug_assertions)]
    {
        let log: Vec<_> = crate::tooling::perf_warn::take_log()
            .into_iter()
            .filter(|m| m.contains("rows-prefix-append-broken"))
            .collect();
        assert_eq!(log.len(), 1, "expected one debug warning: {log:?}");
        assert!(
            log[0].contains("row 500")
                && log[0].contains("r500")
                && log[0].contains("broken-500"),
            "{}",
            log[0],
        );
    }
}

#[test]
fn evict_append_shifts_capped_list_in_sublinear_key_calls_and_fails_closed() {
    use std::collections::VecDeque;

    struct S {
        list_key: &'static str,
        keys: VecDeque<String>,
        stream_id: u64,
        evicted: u64,
        version: u64,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: true }).child(
            col().key(s.list_key).w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &S, i| {
                        KEY_CALLS.set(KEY_CALLS.get() + 1);
                        Cow::Borrowed(s.keys[i].as_str())
                    },
                    |s: &S, i| text(s.keys[i].clone()).h(20.0),
                )
                .virtual_rows_version(s.version)
                .virtual_rows_append_only()
                .virtual_rows_evicted(s.stream_id, s.evicted),
        )
    }

    // 1. 65,536-line capped list: 1-line and multi-line evicting appends stay O(1) in release
    //    (and O(mounted) in debug) instead of revisiting every surviving key.
    const CAP: usize = 65_536;
    const MULTI: usize = 4;
    let keys = (0..CAP).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(
        S { list_key: "rows-evict-64k", keys, stream_id: 1, evicted: 0, version: 0 },
        view,
        (300.0, 400.0),
        Env::default(),
    );
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }

    #[cfg(debug_assertions)]
    let mounted = rt.commit.virtuals()["scroll/rows-evict-64k"].range.len();
    KEY_CALLS.set(0);
    rt.update(|s, _| {
        s.keys.pop_front();
        s.keys.push_back(format!("r{CAP}"));
        s.evicted += 1;
        s.version += 1;
    });
    rt.frame(1.0 / 60.0);
    let calls_1 = KEY_CALLS.get();
    #[cfg(not(debug_assertions))]
    assert!(calls_1 <= 8, "1-line evict-append must stay <= 8 key calls in release, got {calls_1}");
    #[cfg(debug_assertions)]
    assert!(
        calls_1 <= mounted + 8,
        "1-line evict-append must stay <= mounted ({mounted}) + 8 key calls in debug, got {calls_1}",
    );
    let v1 = &rt.commit.virtuals()["scroll/rows-evict-64k"];
    assert_eq!(v1.keys.len(), CAP);
    assert_eq!(v1.keys_evicted, Some((1, 1)));
    assert_eq!(v1.index_of("r0"), None);
    assert_eq!(v1.index_of("r1"), Some(0));
    assert_eq!(v1.index_of(&format!("r{CAP}")), Some(CAP - 1));
    assert!(rt.find(&format!("r{CAP}")).is_some());

    #[cfg(debug_assertions)]
    let mounted = rt.commit.virtuals()["scroll/rows-evict-64k"].range.len();
    KEY_CALLS.set(0);
    rt.update(|s, _| {
        for k in 0..MULTI {
            s.keys.pop_front();
            s.keys.push_back(format!("r{}", CAP + 1 + k));
        }
        s.evicted += MULTI as u64;
        s.version += 1;
    });
    rt.frame(1.0 / 60.0);
    let calls_multi = KEY_CALLS.get();
    #[cfg(not(debug_assertions))]
    assert!(
        calls_multi <= 8,
        "{MULTI}-line evict-append must stay <= 8 key calls in release, got {calls_multi}",
    );
    #[cfg(debug_assertions)]
    assert!(
        calls_multi <= mounted + 8,
        "{MULTI}-line evict-append must stay <= mounted ({mounted}) + 8 key calls in debug, got {calls_multi}",
    );
    let vm = &rt.commit.virtuals()["scroll/rows-evict-64k"];
    assert_eq!(vm.keys.len(), CAP);
    assert_eq!(vm.keys_evicted, Some((1, 1 + MULTI as u64)));
    assert_eq!(vm.index_of(&format!("r{}", 1 + MULTI)), Some(0));
    assert_eq!(vm.index_of(&format!("r{}", CAP + MULTI)), Some(CAP - 1));
    assert!(rt.find(&format!("r{}", CAP + MULTI)).is_some());

    // 2. Fail-closed paths on a smaller list: stream_id change with identical evicted count,
    //    probe mismatch, duplicate tail key, and drop_front >= logical_len.
    #[cfg(debug_assertions)]
    crate::tooling::perf_warn::take_log();
    const N: usize = 128;
    let small_keys = (0..N).map(|i| format!("a{i}")).collect();
    let mut small = Runtime::new(
        S { list_key: "rows-evict-fail", keys: small_keys, stream_id: 1, evicted: 1, version: 0 },
        view,
        (300.0, 200.0),
        Env::default(),
    );
    small.frame(0.0);
    for _ in 0..4 {
        small.frame(1.0 / 60.0);
    }

    // 2a. Changing stream_id while keeping evicted equal fails closed to full rekey.
    KEY_CALLS.set(0);
    small.update(|s, _| {
        s.stream_id = 2;
        s.version += 1;
        s.keys = (0..N).map(|i| format!("b{i}")).collect();
    });
    small.frame(1.0 / 60.0);
    assert!(KEY_CALLS.get() >= N, "stream_id change must trigger full rekey, got {}", KEY_CALLS.get());
    assert_eq!(small.commit.virtuals()["scroll/rows-evict-fail"].index_of("b0"), Some(0));
    assert_eq!(small.commit.virtuals()["scroll/rows-evict-fail"].keys_evicted, Some((2, 1)));

    // 2b. Probe mismatch on a supposedly evicted append fails closed to full rekey.
    KEY_CALLS.set(0);
    small.update(|s, _| {
        s.keys.pop_front();
        s.keys.push_back(format!("b{N}"));
        s.keys[0] = "corrupt-0".into();
        s.evicted += 1;
        s.version += 1;
    });
    small.frame(1.0 / 60.0);
    assert!(KEY_CALLS.get() >= N, "probe mismatch must fail closed to full rekey, got {}", KEY_CALLS.get());
    assert_eq!(small.commit.virtuals()["scroll/rows-evict-fail"].index_of("corrupt-0"), Some(0));
    #[cfg(debug_assertions)]
    let _ = crate::tooling::perf_warn::take_log();

    // 2c. Duplicate tail key fails closed so #dupN renaming runs cleanly.
    KEY_CALLS.set(0);
    small.update(|s, _| {
        s.keys.pop_front();
        let dup = s.keys[10].clone();
        s.keys.push_back(dup);
        s.evicted += 1;
        s.version += 1;
    });
    small.frame(1.0 / 60.0);
    assert!(KEY_CALLS.get() >= N, "duplicate tail key must fail closed to full rekey, got {}", KEY_CALLS.get());
    let vd = &small.commit.virtuals()["scroll/rows-evict-fail"];
    assert_eq!(vd.keys.len(), N);
    assert!(vd.keys.back().is_some_and(|k| k.as_str().ends_with("#dup1")));

    // 2d. drop_front >= logical_len fails closed to full rekey.
    KEY_CALLS.set(0);
    small.update(|s, _| {
        s.keys = (0..N).map(|i| format!("z{i}")).collect();
        s.evicted += N as u64;
        s.version += 1;
    });
    small.frame(1.0 / 60.0);
    assert!(KEY_CALLS.get() >= N, "full eviction must fail closed to full rekey, got {}", KEY_CALLS.get());
    assert_eq!(small.commit.virtuals()["scroll/rows-evict-fail"].index_of("z0"), Some(0));

    // 2e. Rotating/reusing a just-evicted key in the tail fails closed to full rekey and preserves
    //     existing measured height and birth commit (even when the rotated row lands offscreen).
    struct Rot { keys: VecDeque<String>, evicted: u64, version: u64 }
    fn rot_view(s: &Rot, _: &mut Cx<Rot>) -> El {
        col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows-evict-rot").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    20.0,
                    |s: &Rot, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &Rot, i| el().w_full().h(if s.keys[i] == "r0" { 37.0 } else { 20.0 }),
                )
                .virtual_rows_version(s.version)
                .virtual_rows_append_only()
                .virtual_rows_evicted(7, s.evicted),
        )
    }
    const ROT_N: usize = 60;
    let mut rot = Runtime::new(
        Rot { keys: (0..ROT_N).map(|i| format!("r{i}")).collect(), evicted: 0, version: 0 },
        rot_view,
        (300.0, 200.0),
        Env::default(),
    );
    rot.frame(0.0);
    for _ in 0..4 { rot.frame(1.0 / 60.0); }
    let born0 = rot.commit.virtuals()["scroll/rows-evict-rot"].born[0];
    assert_eq!(rot.commit.virtuals()["scroll/rows-evict-rot"].height("r0"), 37.0);
    rot.update(|s, _| s.keys.push_back(format!("r{ROT_N}")));
    rot.frame(1.0 / 60.0);
    #[cfg(debug_assertions)]
    assert!(rot.commit.virtuals()["scroll/rows-evict-rot"].append_only_fast);
    rot.update(|s, _| {
        let front = s.keys.pop_front().unwrap();
        s.keys.push_back(front);
        s.evicted += 1;
        s.version += 1;
    });
    rot.frame(1.0 / 60.0);
    let vr = &rot.commit.virtuals()["scroll/rows-evict-rot"];
    #[cfg(debug_assertions)]
    assert!(!vr.append_only_fast, "reusing an evicted key must fail closed to full rekey");
    assert_eq!(vr.index_of("r0"), Some(ROT_N));
    assert!(!vr.is_mounted(ROT_N));
    assert_eq!(vr.born[ROT_N], born0, "reused evicted key must preserve birth commit");
    assert_eq!(vr.height("r0"), 37.0, "reused evicted key must preserve measured height");
}
