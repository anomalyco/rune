//! Native age expiry of proven-cold memo entries on `RestEffect::TrimUnused` (`cold_age`).

use std::cell::Cell;

use super::cold_age::COLD_MAX_AGE_SECS;
use super::retention::{MEMO_COLD_GAUGE, MEMO_LIVE_GAUGE};
use super::*;
use crate::{Cx, Env, Runtime, col, el, text};

thread_local! {
    static TAB_A_BUILDS: Cell<usize> = const { Cell::new(0) };
}

fn count_real_build() {
    if !SCOPES.with_borrow(|s| s.last().is_some_and(|scope| scope.verifying)) {
        TAB_A_BUILDS.set(TAB_A_BUILDS.get() + 1);
    }
}

fn enter_cache(cache: MemoCache) -> Guard {
    enter(
        cache,
        Env::new(true, 1.0),
        crate::SystemAccent::DEFAULT,
        false,
        false,
        false,
        0,
        true,
        [0; 6],
        (200.0, 200.0),
        crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)),
        false,
        None,
        LayoutRects::default(),
    )
}

/// One applied commit at clock `now_s` whose view builds `view`.
fn commit_at(cache: MemoCache, now_s: f64, view: impl FnOnce()) -> MemoCache {
    let since = cache.next_pass();
    let g = enter_cache(cache);
    view();
    let mut cache = g.finish().0;
    cache.keep_since(since, now_s);
    cache
}

fn stamp(cache: &MemoCache, id: &str) -> f64 {
    cache.entries[id].cold.cold_at_s
}

/// Gauge leases match a full recount when gauges are on, and stay zero when they're off.
fn assert_leases(cache: &MemoCache, live_before: usize) {
    if procwatch::gauges_enabled() {
        assert_eq!(
            cache.gauges.cold_bytes(),
            cache.cold_bytes() as usize,
            "cold lease recounted after expiry"
        );
        assert_eq!(
            cache.gauges.live_bytes(),
            live_before,
            "live lease untouched by cold expiry"
        );
        assert!(MEMO_LIVE_GAUGE.get() >= live_before as i64);
        assert!(MEMO_COLD_GAUGE.get() >= cache.gauges.cold_bytes() as i64);
    } else {
        assert_eq!(
            cache.gauges.live_bytes(),
            0,
            "disabled gauges keep the zero-overhead path"
        );
        assert_eq!(
            cache.gauges.cold_bytes(),
            0,
            "disabled gauges keep the zero-overhead path"
        );
    }
}

#[test]
fn cold_stamp_is_set_once_at_zero_and_expires_exactly_at_the_threshold() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(COLD_MAX_AGE_SECS, 120.0);
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert_eq!(COLD_MAX_AGE_SECS, 15.0);

    // `0.0` is a real clock reading, not "unset".
    let mut cache = commit_at(MemoCache::default(), 0.0, || drop(memo("a", 0u32, el)));
    assert!(
        stamp(&cache, "a").is_nan(),
        "a live entry carries no cold stamp"
    );
    cache = commit_at(cache, 0.0, || drop(memo("b", 0u32, el)));
    assert_eq!(
        stamp(&cache, "a"),
        0.0,
        "first live -> cold transition stamps the sampled clock"
    );
    assert!(stamp(&cache, "b").is_nan());

    // Later commits while still cold never restamp it.
    cache = commit_at(cache, 10.0, || drop(memo("b", 0u32, el)));
    assert_eq!(
        stamp(&cache, "a"),
        0.0,
        "a still-cold entry keeps its first stamp"
    );

    cache.trim_unused(COLD_MAX_AGE_SECS - 0.001);
    assert!(
        cache.entries.contains_key("a"),
        "just below COLD_MAX_AGE_SECS stays cached"
    );
    cache.trim_unused(COLD_MAX_AGE_SECS);
    assert!(
        !cache.entries.contains_key("a"),
        "COLD_MAX_AGE_SECS cold expires on the sweep"
    );
    assert!(cache.entries.contains_key("b"), "live entry kept");

    // Same boundary away from zero.
    let mut cache = commit_at(MemoCache::default(), 100.0, || drop(memo("a", 0u32, el)));
    cache = commit_at(cache, 100.0, || drop(memo("b", 0u32, el)));
    cache.trim_unused(100.0 + COLD_MAX_AGE_SECS - 0.001);
    assert!(cache.entries.contains_key("a"));
    cache.trim_unused(100.0 + COLD_MAX_AGE_SECS);
    assert!(!cache.entries.contains_key("a"));
    assert_eq!(cache.live_len(), 1);
}

#[test]
fn nonfinite_unstamped_and_backward_clock_readings_never_expire() {
    let mut cache = commit_at(MemoCache::default(), 20.0, || drop(memo("a", 0u32, el)));
    cache = commit_at(cache, 20.0, || drop(memo("b", 0u32, el)));
    assert_eq!(stamp(&cache, "a"), 20.0);

    for now in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 5.0, 19.0] {
        cache.trim_unused(now);
        assert!(
            cache.entries.contains_key("a"),
            "a {now} clock reading must not expire cold entries"
        );
    }

    // A non-finite sample at the transition leaves the entry unstamped: caps, the commit grace
    // window and rest still bound it, the age sweep never touches it.
    let mut cache = commit_at(MemoCache::default(), f64::NAN, || drop(memo("a", 0u32, el)));
    cache = commit_at(cache, f64::INFINITY, || drop(memo("b", 0u32, el)));
    assert!(stamp(&cache, "a").is_nan());
    cache.trim_unused(1.0e9);
    assert!(
        cache.entries.contains_key("a"),
        "unstamped cold entry is never age-expired"
    );
    cache.rest();
    assert!(!cache.entries.contains_key("a"), "rest still flushes it");
}

#[test]
fn multi_level_revival_clears_stamps_and_restamps_on_the_next_transition() {
    let tab = || {
        drop(memo("tab", 0u32, || {
            col().child(memo("row", 0u32, || {
                col().child(memo("leaf", 0u32, || text("leaf")))
            }))
        }))
    };
    let ids = ["tab", "tab/row", "tab/row/leaf"];

    let mut cache = commit_at(MemoCache::default(), 0.0, tab);
    cache = commit_at(cache, 1.0, || drop(memo("other", 0u32, el)));
    for id in ids {
        assert_eq!(
            stamp(&cache, id),
            1.0,
            "{id} stamped when the tab went cold"
        );
    }

    // A warm hit on the outer memo revives every nested level and clears their stamps.
    let builds = cache.builds;
    cache = commit_at(cache, 5.0, tab);
    assert_eq!(
        cache.builds, builds,
        "tab reused from the cold window without rebuilding"
    );
    for id in ids {
        assert!(stamp(&cache, id).is_nan(), "{id} stamp cleared on revival");
        assert_eq!(cache.entries[id].cold.cold_since, 0);
    }

    // Going cold again restamps from the new transition, not the old one.
    cache = commit_at(cache, 6.0, || drop(memo("other", 0u32, el)));
    for id in ids {
        assert_eq!(stamp(&cache, id), 6.0);
    }
    cache.trim_unused(6.0 + COLD_MAX_AGE_SECS - 1.0);
    assert!(
        ids.iter().all(|id| cache.entries.contains_key(*id)),
        "1 s below COLD_MAX_AGE_SECS since the second transition: kept"
    );
    cache.trim_unused(6.0 + COLD_MAX_AGE_SECS);
    assert!(
        ids.iter().all(|id| !cache.entries.contains_key(*id)),
        "COLD_MAX_AGE_SECS since the second transition: expired"
    );
    assert!(cache.entries.contains_key("other"));
}

#[test]
fn aged_child_cascades_through_younger_cold_parents_but_never_a_live_root() {
    let tree = || {
        drop(memo("g", 0u32, || {
            col().child(memo("p", 0u32, || {
                col().child(memo("c", 0u32, || text("x".repeat(512))))
            }))
        }))
    };
    let mut cache = commit_at(MemoCache::default(), 0.0, || {
        tree();
        drop(memo("live", 0u32, || {
            col().child(memo("kid", 0u32, || text("kid")))
        }));
    });
    cache = commit_at(cache, 0.0, || {
        drop(memo("live", 0u32, || {
            col().child(memo("kid", 0u32, || text("kid")))
        }))
    });
    let child_weak = std::rc::Rc::downgrade(&cache.entries["g/p/c"].built.0);

    // A rebuilt cold parent can be younger than its dependency: only the child is aged.
    cache.entries.get_mut("g").unwrap().cold.cold_at_s = 12.0;
    cache.entries.get_mut("g/p").unwrap().cold.cold_at_s = 10.0;
    // Defensive: a live root's nested memo that somehow reads as cold and aged stays.
    let kid = cache.entries.get_mut("live/kid").unwrap();
    kid.cold.cold_since = 1;
    kid.pass = 0;
    kid.cold.cold_at_s = 0.0;

    let live_before = cache.gauges.live_bytes();
    let dropped = cache.expire_aged_cold(COLD_MAX_AGE_SECS + 1.0, COLD_MAX_AGE_SECS);
    assert_eq!(dropped, 3, "aged child plus both younger cold parents");
    for id in ["g", "g/p", "g/p/c"] {
        assert!(
            !cache.entries.contains_key(id),
            "{id} dropped by the cold-parent closure"
        );
    }
    assert!(
        child_weak.upgrade().is_none(),
        "the aged child's Built is actually released"
    );
    assert!(cache.entries.contains_key("live"), "live root kept");
    assert!(
        cache.entries.contains_key("live/kid"),
        "live-reachable nested memo never expires"
    );
    let ids: crate::runtime::HashSet<u64> = cache.entries.values().map(|e| e.built.id).collect();
    assert!(
        cache.flattened.keys().all(|id| ids.contains(id)),
        "no orphaned flattened span"
    );
    if procwatch::gauges_enabled() {
        // The recount moves the forced `live/kid` (which allocated EntryCold when forced cold)
        // from live to cold; nothing else survives cold.
        let entry_cold_alloc = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<EntryCold>();
        assert_eq!(cache.gauges.cold_bytes(), cache.cold_bytes() as usize);
        assert_eq!(
            cache.gauges.live_bytes() + cache.gauges.cold_bytes(),
            live_before + entry_cold_alloc
        );
    } else {
        assert_eq!(cache.gauges.live_bytes(), 0);
        assert_eq!(cache.gauges.cold_bytes(), 0);
    }
}

#[test]
fn expiry_reconciles_gauge_leases_and_keeps_younger_cold_entries() {
    let mut cache = commit_at(MemoCache::default(), 0.0, || {
        drop(memo("old", 0u32, || text("x".repeat(1024))));
    });
    cache = commit_at(cache, 0.0, || {
        drop(memo("mid", 0u32, || text("y".repeat(1024))))
    });
    cache = commit_at(cache, 8.0, || drop(memo("live", 0u32, || text("live"))));
    assert_eq!(stamp(&cache, "old"), 0.0);
    assert_eq!(stamp(&cache, "mid"), 8.0);
    let live_before = cache.gauges.live_bytes();
    let cold_before = cache.gauges.cold_bytes();

    // No candidate: nothing changes.
    assert_eq!(cache.expire_aged_cold(10.0, COLD_MAX_AGE_SECS), 0);
    assert_eq!(cache.gauges.cold_bytes(), cold_before);

    cache.trim_unused(COLD_MAX_AGE_SECS + 1.0);
    assert!(!cache.entries.contains_key("old"));
    assert!(
        cache.entries.contains_key("mid"),
        "younger cold entry stays warm"
    );
    assert!(cache.entries.contains_key("live"));
    assert_leases(&cache, live_before);
    if procwatch::gauges_enabled() {
        assert!(
            cache.gauges.cold_bytes() < cold_before,
            "cold lease shrank by the expired entry"
        );
    }

    cache.trim_unused(8.0 + COLD_MAX_AGE_SECS);
    assert!(!cache.entries.contains_key("mid"));
    assert_eq!(cache.cold_bytes(), 0);
    assert_leases(&cache, live_before);
}

#[test]
fn sustained_trim_sweeps_expire_a_cold_tab_without_rebuilding_the_live_view() {
    struct App {
        tab: u8,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let body = if s.tab == 0 {
            col().key("tab-a").children([
                memo("a-memo", 0u32, || {
                    count_real_build();
                    col().child(memo("a-inner", 0u32, || text("a inner")))
                }),
                memo("a-row", 0u32, || {
                    count_real_build();
                    text("a row")
                }),
            ])
        } else {
            col().key("tab-b").children([
                memo("b-memo", 0u32, || text("b")),
                el().key("spinner")
                    .size(16.0, 16.0)
                    .fill(crate::Color::WHITE)
                    .looping(crate::LoopSpec::rotation(1.0)),
            ])
        };
        col().size(200.0, 200.0).child(body)
    }
    let switch = |rt: &mut Runtime<App>, tab: u8| {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = tab;
        });
        rt.frame(1.0 / 60.0);
    };

    TAB_A_BUILDS.set(0);
    let mut rt = Runtime::new(App { tab: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);
    assert_eq!(TAB_A_BUILDS.get(), 2);

    // A quick return within the age threshold stays warm, even across a sweep.
    switch(&mut rt, 1);
    assert_eq!(
        rt.commit.memo_len(),
        4,
        "tab A's 3 memos cold beside tab B's live memo"
    );
    rt.frame.test_clock_mut().unwrap().seek(14.0);
    rt.core_mut().trim_unused();
    assert_eq!(rt.commit.memo_len(), 4, "14 s cold: kept by the sweep");
    switch(&mut rt, 0);
    assert_eq!(
        TAB_A_BUILDS.get(),
        2,
        "tab A returns warm with zero rebuilds"
    );

    // Leave tab A again, then sustain loop-only frames past COLD_MAX_AGE_SECS: no commit advances the epoch.
    switch(&mut rt, 1);
    let commits = rt.stats.commits;
    let steps = (COLD_MAX_AGE_SECS / 10.0).ceil() as u32 + 2;
    for step in 1..=steps {
        rt.frame
            .test_clock_mut()
            .unwrap()
            .seek(14.0 + f64::from(step) * 10.0);
        rt.frame(1.0 / 60.0);
        rt.core_mut().trim_unused();
    }
    assert_eq!(
        rt.stats.commits, commits,
        "sustained sweeps never rebuild the root view"
    );
    assert!(
        !rt.core().commit.dirty,
        "trim_unused never marks the view dirty"
    );
    assert_eq!(
        rt.commit.memo_len(),
        1,
        "aged cold tab A memos expired; live tab B memo kept"
    );
    assert_eq!(rt.commit.memo_live_len(), 1);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("spinner")),
        "live animated content intact"
    );

    switch(&mut rt, 0);
    assert_eq!(
        TAB_A_BUILDS.get(),
        4,
        "expired tab A builds again on return"
    );
}
