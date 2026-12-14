//! Native active `TrimUnused` age expiry and slack shrinking for [`RecentVirtuals`].

use std::borrow::Cow;
use std::cell::Cell;

use super::{RECENT_VIRTUALS_CAP, RecentVirtuals, virtuals_estimated_bytes};
use crate::el::virtual_list::{RowKey, VirtualList};
use crate::memo::MemoCache;
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

thread_local! {
    static TAB_A_KEY_CALLS: Cell<usize> = const { Cell::new(0) };
}

fn list_with_keys(prefix: &str, count: usize) -> VirtualList {
    let mut list = VirtualList::default();
    list.keys = (0..count)
        .map(|i| RowKey::new(&format!("{prefix}-{i}")))
        .collect();
    list
}

fn instant_update<S>(rt: &mut Runtime<S>, f: impl FnOnce(&mut S)) {
    rt.update(|s, tx| {
        tx.instant();
        f(s);
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn recent_virtuals_trim_unused_keeps_fresh_evicts_aged_and_shrinks_empty_slack() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(MemoCache::COLD_MAX_AGE_SECS, 120.0);
    #[cfg(any(target_os = "ios", target_os = "android"))]
    assert_eq!(MemoCache::COLD_MAX_AGE_SECS, 15.0);

    let mut recent = RecentVirtuals::default();
    recent.park("tab-a".into(), list_with_keys("a", 64));
    recent.stamp_pending(10.0);
    assert_eq!(recent.parked_at_s("tab-a"), Some(10.0));
    assert_eq!(recent.total_keys(), 64);

    // Subsequent commits never restamp an already-stamped entry.
    recent.stamp_pending(20.0);
    assert_eq!(recent.parked_at_s("tab-a"), Some(10.0));

    // Just below COLD_MAX_AGE_SECS (10.0 + 14.999): kept warm.
    recent.trim_unused(10.0 + MemoCache::COLD_MAX_AGE_SECS - 0.001);
    assert!(
        recent.contains_key("tab-a"),
        "entry younger than 15 s stays warm"
    );
    assert_eq!(recent.total_keys(), 64);

    // At COLD_MAX_AGE_SECS (10.0 + 15.0): evicted and VecDeque capacity released.
    recent.trim_unused(10.0 + MemoCache::COLD_MAX_AGE_SECS);
    assert!(
        !recent.contains_key("tab-a"),
        "entry aged >= 15 s expires on trim_unused"
    );
    assert_eq!(recent.len(), 0);
    assert_eq!(recent.total_keys(), 0);
    assert_eq!(
        recent.capacity(),
        0,
        "empty VecDeque slack released on trim_unused"
    );
    assert_eq!(
        recent.estimated_bytes(),
        0,
        "empty RecentVirtuals reports zero bytes"
    );
}

#[test]
fn recent_virtuals_trim_unused_handles_nonfinite_backward_clock_and_pending_entries() {
    let mut recent = RecentVirtuals::default();
    recent.park("stamped".into(), list_with_keys("s", 32));
    recent.stamp_pending(20.0);

    // Non-finite and backward clock readings must never evict parked virtuals.
    for now in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        19.999,
        34.999,
    ] {
        recent.trim_unused(now);
        assert!(
            recent.contains_key("stamped"),
            "clock reading {now} must not expire a parked virtual list"
        );
        assert_eq!(recent.total_keys(), 32);
    }

    // Explicitly non-finite stamp leaves an entry unstamped (never expires by age, still cleared).
    recent.park("unstamped".into(), list_with_keys("u", 16));
    recent.stamp_pending(f64::NAN);
    assert!(recent.parked_at_s("unstamped").unwrap().is_nan());
    recent.trim_unused(1.0e9);
    assert!(
        !recent.contains_key("stamped"),
        "stamped entry expires at 1e9"
    );
    assert!(
        recent.contains_key("unstamped"),
        "unstamped entry never expires by age"
    );
    assert_eq!(recent.total_keys(), 16);
    recent.clear();
    assert_eq!(recent.len(), 0);
    assert_eq!(recent.total_keys(), 0);

    // Entry left `Pending` (e.g. parked by `prune_exited` outside `commit()`) is stamped on its
    // first finite sweep so it gets one grace window, then expires once aged >= 15 s.
    recent.park("exited".into(), list_with_keys("e", 24));
    recent.trim_unused(f64::NAN);
    assert!(recent.contains_key("exited"));
    assert!(recent.parked_at_s("exited").unwrap().is_nan());

    recent.trim_unused(30.0);
    assert!(
        recent.contains_key("exited"),
        "first finite sweep stamps pending entry and keeps it"
    );
    assert_eq!(recent.parked_at_s("exited"), Some(30.0));
    assert_eq!(recent.total_keys(), 24);

    recent.trim_unused(30.0 + MemoCache::COLD_MAX_AGE_SECS - 0.001);
    assert!(
        recent.contains_key("exited"),
        "still within COLD_MAX_AGE_SECS after first sweep stamp"
    );

    recent.trim_unused(30.0 + MemoCache::COLD_MAX_AGE_SECS);
    assert!(
        !recent.contains_key("exited"),
        "expires at COLD_MAX_AGE_SECS after first sweep stamp"
    );
    assert_eq!(recent.total_keys(), 0);
    assert_eq!(recent.capacity(), 0);
}

#[test]
fn recent_virtuals_trim_unused_shrinks_deque_slack_partially_and_when_empty() {
    let mut recent = RecentVirtuals::default();
    for i in 0..RECENT_VIRTUALS_CAP {
        recent.park(format!("tab-{i}"), list_with_keys("k", 10));
        let t = if i < RECENT_VIRTUALS_CAP - 2 {
            0.0
        } else {
            10.0
        };
        recent.stamp_pending(t);
    }
    let peak_cap = recent.capacity();
    assert!(peak_cap >= RECENT_VIRTUALS_CAP);
    assert_eq!(recent.total_keys(), RECENT_VIRTUALS_CAP * 10);

    // At COLD_MAX_AGE_SECS: oldest 14 tabs expire, newest 2 stay warm, deque slack shrinks below peak.
    recent.trim_unused(MemoCache::COLD_MAX_AGE_SECS);
    assert_eq!(recent.len(), 2);
    assert_eq!(recent.total_keys(), 20);
    assert!(recent.contains_key(&format!("tab-{}", RECENT_VIRTUALS_CAP - 2)));
    assert!(recent.contains_key(&format!("tab-{}", RECENT_VIRTUALS_CAP - 1)));
    assert!(
        recent.capacity() < peak_cap,
        "partial expiry must shrink VecDeque slack: cap={} peak={peak_cap}",
        recent.capacity()
    );

    // At 10.0 + COLD_MAX_AGE_SECS: final 2 tabs expire and capacity drops to 0.
    recent.trim_unused(10.0 + MemoCache::COLD_MAX_AGE_SECS);
    assert_eq!(recent.len(), 0);
    assert_eq!(recent.total_keys(), 0);
    assert_eq!(recent.capacity(), 0);
    assert_eq!(recent.estimated_bytes(), 0);
}

#[test]
fn runtime_trim_unused_expires_aged_parked_virtuals_preserves_mounted_and_updates_gauge() {
    struct App {
        tab: u8,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col()
                .key("scroll-a")
                .size(400.0, 200.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .key("rows-a")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            120,
                            40.0,
                            |_: &App, i| {
                                TAB_A_KEY_CALLS.set(TAB_A_KEY_CALLS.get() + 1);
                                Cow::Owned(format!("a-row-payload-{i:04}"))
                            },
                            |_: &App, i| el().w_full().h(if i == 0 { 96.0 } else { 40.0 }),
                        )
                        .virtual_rows_version(1u64),
                )
        } else {
            col().key("tab-b").size(400.0, 200.0).children([
                el().key("spinner")
                    .size(16.0, 16.0)
                    .fill(crate::Color::WHITE)
                    .looping(crate::LoopSpec::rotation(1.0)),
                col()
                    .key("scroll-b")
                    .size(400.0, 184.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col()
                            .key("rows-b")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                100,
                                32.0,
                                |_: &App, i| Cow::Owned(format!("b-row-payload-{i:04}")),
                                |_: &App, i| el().w_full().h(if i == 0 { 64.0 } else { 32.0 }),
                            )
                            .virtual_rows_version(1u64),
                    ),
            ])
        };
        col().key("root").w_full().h_full().child(body)
    }

    TAB_A_KEY_CALLS.set(0);
    let mut rt = Runtime::new(App { tab: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);
    assert_eq!(TAB_A_KEY_CALLS.get(), 120);
    assert_eq!(
        rt.commit.virtuals["root/scroll-a/rows-a"].height("a-row-payload-0000"),
        96.0
    );

    // Switch A -> B at t = 0.0: A parks with stamp 0.0, B mounts.
    instant_update(&mut rt, |s| s.tab = 1);
    assert!(
        rt.commit
            .recent_virtuals
            .contains_key("root/scroll-a/rows-a")
    );
    assert_eq!(
        rt.commit
            .recent_virtuals
            .parked_at_s("root/scroll-a/rows-a"),
        Some(0.0)
    );
    assert!(
        rt.commit
            .virtuals
            .contains_key("root/tab-b/scroll-b/rows-b")
    );

    // Scroll mounted tab B to a non-zero offset so we can prove active trim leaves it untouched.
    rt.wheel(200.0, 100.0, -160.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    let scroll_b_before = rt
        .scroll_offset_f64("scroll-b")
        .expect("mounted scroll-b offset");
    assert!(
        scroll_b_before.1 > 0.0,
        "tab B scrolled down before trim: {scroll_b_before:?}"
    );

    // At t = 14.0 (< 15.0 s): trim_unused keeps tab A warm for instant tab-switch back.
    rt.frame.test_clock_mut().unwrap().seek(14.0);
    rt.core_mut().trim_unused();
    assert!(
        rt.commit
            .recent_virtuals
            .contains_key("root/scroll-a/rows-a")
    );
    TAB_A_KEY_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(
        TAB_A_KEY_CALLS.get(),
        0,
        "fresh parked virtual list skips key re-collection"
    );
    assert_eq!(
        rt.commit.virtuals["root/scroll-a/rows-a"].height("a-row-payload-0000"),
        96.0
    );

    // Switch back to tab B at t = 14.0: tab A re-parks with fresh stamp 14.0.
    instant_update(&mut rt, |s| s.tab = 1);
    assert_eq!(
        rt.commit
            .recent_virtuals
            .parked_at_s("root/scroll-a/rows-a"),
        Some(14.0)
    );
    rt.wheel(200.0, 100.0, -160.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    // Sustained loop-only frames until just below COLD_MAX_AGE_SECS since 14.0: still kept warm.
    rt.frame
        .test_clock_mut()
        .unwrap()
        .seek(14.0 + MemoCache::COLD_MAX_AGE_SECS - 0.001);
    assert!(rt.frame(1.0 / 60.0), "spinner keeps window animating");
    rt.core_mut().trim_unused();
    assert!(
        rt.commit
            .recent_virtuals
            .contains_key("root/scroll-a/rows-a")
    );

    // Snapshot mounted tab B state, commit count, and virtuals bytes right before expiry.
    let scroll_b_active = rt
        .scroll_offset_f64("scroll-b")
        .expect("active scroll-b offset");
    assert!(
        scroll_b_active.1 > 0.0,
        "tab B stayed scrolled down before expiry"
    );
    let b_keys_before = rt.commit.virtuals["root/tab-b/scroll-b/rows-b"].keys.len();
    let b_h0_before = rt.commit.virtuals["root/tab-b/scroll-b/rows-b"].height("b-row-payload-0000");
    let bytes_before = virtuals_estimated_bytes(
        &rt.commit.virtuals,
        &rt.commit.recent_virtuals,
        rt.commit.virtual_culled(),
        &rt.commit.virtual_inputs,
    );
    let commits_before = rt.stats.commits;

    // At 14.0 + COLD_MAX_AGE_SECS: aged parked tab A expires while mounted tab B stays intact.
    rt.frame
        .test_clock_mut()
        .unwrap()
        .seek(14.0 + MemoCache::COLD_MAX_AGE_SECS);
    rt.core_mut().trim_unused();
    assert!(
        !rt.core().commit.dirty,
        "trim_unused must not mark the view dirty"
    );
    assert_eq!(
        rt.stats.commits, commits_before,
        "trim_unused must not trigger a commit"
    );
    assert_eq!(
        rt.commit.recent_virtuals.len(),
        0,
        "aged parked virtual list expired"
    );
    assert_eq!(
        rt.commit.recent_virtuals.capacity(),
        0,
        "empty parked deque shrunk"
    );
    assert_eq!(rt.commit.recent_virtuals.estimated_bytes(), 0);

    // Mounted tab B stays completely intact (keys, measured height, scroll position).
    let live_b = rt
        .commit
        .virtuals
        .get("root/tab-b/scroll-b/rows-b")
        .expect("mounted tab B kept");
    assert_eq!(live_b.keys.len(), b_keys_before);
    assert_eq!(live_b.height("b-row-payload-0000"), b_h0_before);
    assert_eq!(rt.scroll_offset_f64("scroll-b"), Some(scroll_b_active));

    // Virtuals gauge updated accurately to reflect evicted parked bytes.
    let bytes_after = virtuals_estimated_bytes(
        &rt.commit.virtuals,
        &rt.commit.recent_virtuals,
        rt.commit.virtual_culled(),
        &rt.commit.virtual_inputs,
    );
    assert!(
        bytes_after < bytes_before,
        "eviction reduced virtuals bytes: {bytes_after} < {bytes_before}"
    );
    if procwatch::gauges_enabled() {
        assert_eq!(rt.commit.virtuals_gauge_bytes(), bytes_after);
    }

    // Switching back to tab A after expiry cleanly rebuilds its keys.
    TAB_A_KEY_CALLS.set(0);
    instant_update(&mut rt, |s| s.tab = 0);
    assert_eq!(
        TAB_A_KEY_CALLS.get(),
        120,
        "expired tab A cleanly re-collects keys on return"
    );
    assert_eq!(
        rt.commit.virtuals["root/scroll-a/rows-a"].height("a-row-payload-0000"),
        96.0
    );
}
