use std::cell::Cell;
use std::rc::Rc;

use rune_core::HashSet;

use super::derived_tests::scope;
use super::retention::{
    COLD_GRACE_COMMITS, COLD_MAX_BYTES, COLD_MAX_ENTRIES, VIRTUAL_ROW_COLD_MAX_BYTES,
    VIRTUAL_ROW_COLD_MAX_ENTRIES, entry_cold_bytes,
};
use super::*;
use crate::runtime::ViewportMetrics;
use crate::runtime::layout_read::LayoutRects;
use crate::{Env, Pixels, SystemAccent, col, el, text};

fn scope_retained(cache: MemoCache, dirty: &HashSet<u64>) -> Guard {
    enter_retained(
        cache,
        dirty,
        Env::default(),
        SystemAccent::DEFAULT,
        false,
        false,
        false,
        0,
        true,
        [0; 6],
        (200.0, 200.0),
        ViewportMetrics::from_window_size((200.0, 200.0)),
        false,
        false,
        None,
        LayoutRects::default(),
    )
}

fn scope_partial(cache: MemoCache, kept: &HashSet<u64>) -> Guard {
    enter_partial(
        cache,
        kept,
        Env::default(),
        SystemAccent::DEFAULT,
        false,
        false,
        false,
        0,
        true,
        [0; 6],
        (200.0, 200.0),
        ViewportMetrics::from_window_size((200.0, 200.0)),
        false,
        false,
        None,
        LayoutRects::default(),
    )
}

fn commit_rebuild(mut cache: MemoCache, now_s: f64, f: impl FnOnce()) -> (MemoCache, bool) {
    let since = cache.next_pass();
    let g = scope(cache);
    f();
    cache = g.finish().0;
    let dropped = cache.keep_since(since, now_s);
    (cache, dropped)
}

fn commit_retained(
    mut cache: MemoCache,
    dirty: &[u64],
    now_s: f64,
    f: impl FnOnce(),
) -> (MemoCache, bool) {
    let set: HashSet<u64> = dirty.iter().copied().collect();
    let since = cache.next_pass();
    let g = scope_retained(cache, &set);
    f();
    cache = g.finish().0;
    let dropped = cache.keep_since(since, now_s);
    (cache, dropped)
}

fn entry_fingerprint(e: &Entry) -> (u64, u64, u64, u64, bool, u16, u64) {
    (
        e.pass,
        e.cold.cold_since,
        e.cold.cold_at_s.to_bits(),
        e.virtual_row,
        e.promoted,
        e.depth,
        e.cold.retained_region,
    )
}

fn assert_cache_parity(step: &str, cand: &MemoCache, oracle: &MemoCache) {
    assert_eq!(cand.pass, oracle.pass, "{step}: pass mismatch");
    assert_eq!(
        cand.last_since, oracle.last_since,
        "{step}: last_since mismatch"
    );
    assert_eq!(
        cand.keep_epoch, oracle.keep_epoch,
        "{step}: keep_epoch mismatch"
    );
    assert_eq!(
        cand.entries.len(),
        oracle.entries.len(),
        "{step}: entries.len mismatch"
    );
    for (k, oe) in &oracle.entries {
        let ce = cand
            .entries
            .get(k)
            .unwrap_or_else(|| panic!("{step}: missing named key {k:?}"));
        assert_eq!(
            entry_fingerprint(ce),
            entry_fingerprint(oe),
            "{step}: named entry {k:?} diverged"
        );
    }
    assert_eq!(
        cand.digest_entries.len(),
        oracle.digest_entries.len(),
        "{step}: digest_entries.len mismatch"
    );
    for (k, oe) in &oracle.digest_entries {
        let ce = cand
            .digest_entries
            .get(k)
            .unwrap_or_else(|| panic!("{step}: missing digest key {k:?}"));
        assert_eq!(
            entry_fingerprint(ce),
            entry_fingerprint(oe),
            "{step}: digest entry {k:?} diverged"
        );
    }
    assert_eq!(
        cand.retained_index, oracle.retained_index,
        "{step}: retained_index mismatch"
    );
    assert_eq!(
        cand.ghost.len(),
        oracle.ghost.len(),
        "{step}: ghost.len mismatch"
    );
    if procwatch::gauges_enabled() {
        assert_eq!(
            cand.gauges.live_bytes(),
            oracle.gauges.live_bytes(),
            "{step}: live_bytes mismatch"
        );
        assert_eq!(
            cand.gauges.cold_bytes(),
            oracle.gauges.cold_bytes(),
            "{step}: cold_bytes mismatch"
        );
        assert_eq!(
            cand.gauges.live_closure_bytes(),
            oracle.gauges.live_closure_bytes(),
            "{step}: live_closure_bytes mismatch"
        );
        assert_eq!(
            cand.gauges.cold_closure_bytes(),
            oracle.gauges.cold_closure_bytes(),
            "{step}: cold_closure_bytes mismatch"
        );
    }
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[test]
fn rebuild_all_live_skips_full_retain_with_8000_cold_entries_and_expires_at_grace() {
    assert!(COLD_GRACE_COMMITS.is_power_of_two());
    let mut cache = MemoCache::default();
    let (c, _) = commit_rebuild(cache, 0.0, || drop(memo("probe-0000", 0u32, el)));
    cache = c;
    let (c, _) = commit_rebuild(cache, 0.0, || drop(memo("live-root", 0u32, el)));
    cache = c;
    let sample_bytes = entry_cold_bytes(&cache.entries["probe-0000"]) as usize;
    cache.clear();
    assert!(!cache.retention.counters_exact);
    assert!(cache.retention.cold_wheel.is_none());

    let n_cold = ((COLD_MAX_BYTES as usize) / sample_bytes.saturating_add(16))
        .min(COLD_MAX_ENTRIES)
        .min(8000);
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert_eq!(
        n_cold, 8000,
        "desktop budget must retain 8,000 cold leaf memos (sample={sample_bytes})"
    );
    assert!(n_cold >= 64);

    // Mount n_cold + 2 live memos, then drop n_cold into the cold wheel in one commit.
    let (c, dropped) = commit_rebuild(cache, 1.0, || {
        drop(memo("live-a", 0u32, el));
        drop(memo("live-b", 0u32, el));
        for i in 0..n_cold {
            drop(memo(format!("c-{i:04}"), 0u32, el));
        }
    });
    cache = c;
    assert!(!dropped);
    let (c, dropped) = commit_rebuild(cache, 2.0, || {
        drop(memo("live-a", 0u32, el));
        drop(memo("live-b", 0u32, el));
    });
    cache = c;
    assert!(!dropped);
    assert_eq!(cache.cold_view_len(), n_cold);
    assert_eq!(cache.live_len(), 2);
    assert!(cache.retention.counters_exact);
    let cold_epoch = cache.keep_epoch;
    let scans_before = cache.retention.full_retain_scans;

    // For COLD_GRACE_COMMITS - 1 steady rebuilds, all n_cold entries stay cold with 0 full scans.
    for step in 1..COLD_GRACE_COMMITS {
        let (c, dropped) = commit_rebuild(cache, 2.0 + step as f64, || {
            drop(memo("live-a", 0u32, el));
            drop(memo("live-b", 0u32, el));
        });
        cache = c;
        assert!(!dropped, "step {step} expired before grace");
        assert_eq!(cache.retention.full_retain_scans, scans_before);
        assert_eq!(cache.cold_view_len(), n_cold);
    }
    assert_eq!(cache.keep_epoch, cold_epoch + COLD_GRACE_COMMITS - 1);

    // On commit cold_epoch + COLD_GRACE_COMMITS, the wheel drops all n_cold entries with 0 scans.
    let (c, dropped) = commit_rebuild(cache, 200.0, || {
        drop(memo("live-a", 0u32, el));
        drop(memo("live-b", 0u32, el));
    });
    cache = c;
    assert!(dropped);
    assert_eq!(cache.retention.full_retain_scans, scans_before);
    assert_eq!(cache.cold_view_len(), 0);
    assert_eq!(cache.live_len(), 2);

    // An oversized drained bucket shrinks back to 0 capacity instead of pinning burst memory.
    let max_bucket_cap = cache
        .retention
        .cold_wheel
        .as_ref()
        .map_or(0, |w| w.iter().map(Vec::capacity).max().unwrap_or(0));
    assert!(
        max_bucket_cap <= 64,
        "drained wheel bucket retained cap {max_bucket_cap}"
    );
}

#[test]
fn retry_passes_and_as_next_build_do_not_double_count_touched_live() {
    let mut cache = MemoCache::default();
    let (c, _) = commit_rebuild(cache, 1.0, || {
        drop(memo("a", 0u32, el));
        drop(memo("b", 0u32, el));
        drop(memo("c", 0u32, el));
    });
    cache = c;
    assert!(cache.retention.counters_exact);
    let scans_before = cache.retention.full_retain_scans;

    // Two enter() passes + as_next_build touching "a" repeatedly must not fake-cover omitted "c".
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("a", 0u32, el));
    as_next_build(|| drop(memo("a", 0u32, el)));
    cache = g.finish().0;

    let g = scope(cache);
    drop(memo("a", 0u32, el));
    drop(memo("b", 0u32, el));
    cache = g.finish().0;

    let dropped = cache.keep_since(since, 2.0);
    assert!(!dropped);
    assert_eq!(
        cache.retention.full_retain_scans,
        scans_before + 1,
        "omitting live memo 'c' must trigger full retain even after hitting 'a' three times"
    );
    assert_ne!(cache.entries["c"].cold.cold_since, 0);
    assert_eq!(cache.live_len(), 2);

    // Retry pass that DOES touch all live memos ("a" in pass 1, "b" in pass 2) stays on fast path.
    let scans_before = cache.retention.full_retain_scans;
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("a", 0u32, el));
    cache = g.finish().0;

    let g = scope(cache);
    drop(memo("a", 0u32, el));
    drop(memo("b", 0u32, el));
    cache = g.finish().0;

    let dropped = cache.keep_since(since, 3.0);
    assert!(!dropped);
    assert_eq!(cache.retention.full_retain_scans, scans_before);
    assert_eq!(cache.live_len(), 2);
}

#[test]
fn retained_unmount_moves_only_unmounted_keys_and_drops_secure_and_pixels_immediately() {
    let mut cache = MemoCache::default();
    let px = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    let d_keep = digest("ret-keep");
    let d_drop = digest("ret-drop");
    let payload = [9u8; 256];

    let (c, _) = commit_rebuild(cache, 1.0, || {
        drop(memo("ext-live", 0u32, el));
        in_retained_region(7, || {
            drop(memo("keep", 0u32, el));
            drop(memo("drop-me", 0u32, move || {
                el().on_press(move |_: &mut ()| {
                    std::hint::black_box(payload);
                })
            }));
            drop(memo("secret", 0u32, || text("pw").secure()));
            drop(memo("pic", 0u32, || el().pixels(&px)));
            drop(cached(d_keep, el));
            drop(cached(d_drop, el));
        });
        in_retained_region(9, || {
            drop(memo("other-reg", 0u32, el));
        });
    });
    cache = c;
    assert_eq!(cache.live_len(), 8);
    let scans_before = cache.retention.full_retain_scans;
    let since_before = cache.last_since;
    let epoch_before = cache.keep_epoch;

    // 0-unmount retained splice preserves last_since and keep_epoch without scanning.
    let (c, dropped) = commit_retained(cache, &[7], 2.0, || {
        in_retained_region(7, || {
            drop(memo("keep", 0u32, el));
            drop(memo("drop-me", 0u32, el));
            drop(memo("secret", 0u32, || text("pw").secure()));
            drop(memo("pic", 0u32, || el().pixels(&px)));
            drop(cached(d_keep, el));
            drop(cached(d_drop, el));
        });
    });
    cache = c;
    assert!(!dropped);
    assert_eq!(cache.last_since, since_before);
    assert_eq!(cache.keep_epoch, epoch_before);
    assert_eq!(cache.retention.full_retain_scans, scans_before);

    // Unmount "drop-me", "secret", "pic", and d_drop in region 7 only.
    let (c, dropped) = commit_retained(cache, &[7], 3.0, || {
        in_retained_region(7, || {
            drop(memo("keep", 0u32, el));
            drop(memo("added", 0u32, el));
            drop(cached(d_keep, el));
        });
    });
    cache = c;
    assert!(dropped, "secret and pic must drop immediately");
    assert_eq!(cache.retention.full_retain_scans, scans_before);
    assert_eq!(cache.last_since, since_before);
    assert_eq!(cache.keep_epoch, epoch_before + 1);
    assert_eq!(cache.entries["ext-live"].cold.cold_since, 0);
    assert_eq!(cache.entries["\0r9/other-reg"].cold.cold_since, 0);
    assert_eq!(cache.entries["\0r7/keep"].cold.cold_since, 0);
    assert_eq!(cache.entries["\0r7/added"].cold.cold_since, 0);
    assert_eq!(
        cache.entries["\0r7/drop-me"].cold.cold_since,
        cache.keep_epoch
    );
    assert!(!cache.entries.contains_key("\0r7/secret"));
    assert!(!cache.entries.contains_key("\0r7/pic"));
    assert_eq!(cache.digest_entries.len(), 2);
    assert_eq!(
        cache
            .digest_entries
            .values()
            .filter(|e| e.cold.cold_since != 0)
            .count(),
        1
    );
    assert_eq!(cache.live_len(), 5);
    assert_eq!(cache.cold_view_len(), 2);

    // Steady rebuilds for COLD_GRACE_COMMITS commits expire both cold entries with 0 full scans.
    for step in 1..=COLD_GRACE_COMMITS {
        let (c, dropped) = commit_rebuild(cache, 3.0 + step as f64, || {
            drop(memo("ext-live", 0u32, el));
            in_retained_region(7, || {
                drop(memo("keep", 0u32, el));
                drop(memo("added", 0u32, el));
                drop(cached(d_keep, el));
            });
            in_retained_region(9, || {
                drop(memo("other-reg", 0u32, el));
            });
        });
        cache = c;
        assert_eq!(cache.retention.full_retain_scans, scans_before);
        assert_eq!(dropped, step == COLD_GRACE_COMMITS);
    }
    assert_eq!(cache.cold_view_len(), 0);
    assert!(!cache.entries.contains_key("\0r7/drop-me"));
    assert_eq!(cache.digest_entries.len(), 1);
}

#[test]
fn revived_entry_before_grace_is_skipped_lazily_on_wheel_pop_including_recool() {
    let mut cache = MemoCache::default();
    let builds = Cell::new(0usize);

    let (c, _) = commit_rebuild(cache, 1.0, || {
        drop(memo("stay", 0u32, el));
        drop(memo("revive-live", 0u32, || {
            builds.set(builds.get() + 1);
            el()
        }));
        drop(memo("revive-recool", 0u32, el));
        drop(memo("expire-me", 0u32, el));
    });
    cache = c;

    // Move three memos cold at epoch = 2.
    let (c, _) = commit_rebuild(cache, 2.0, || drop(memo("stay", 0u32, el)));
    cache = c;
    let first_cold_epoch = cache.keep_epoch;
    let scans_after_cold = cache.retention.full_retain_scans;

    // Halfway through grace, revive revive-live (stays live) and revive-recool (one commit).
    let half = COLD_GRACE_COMMITS / 2;
    for step in 1..half {
        let (c, dropped) = commit_rebuild(cache, 2.0 + step as f64, || {
            drop(memo("stay", 0u32, el));
        });
        cache = c;
        assert!(!dropped);
    }
    let (c, dropped) = commit_rebuild(cache, 50.0, || {
        drop(memo("stay", 0u32, el));
        drop(memo("revive-live", 0u32, || {
            builds.set(builds.get() + 1);
            el()
        }));
        drop(memo("revive-recool", 0u32, el));
    });
    cache = c;
    assert!(!dropped);
    assert_eq!(builds.get(), 1, "revived before grace without rebuild");
    assert_eq!(cache.retention.full_retain_scans, scans_after_cold);

    // Drop revive-recool back to cold (1 full scan since Rebuild dropped a live entry).
    let (c, dropped) = commit_rebuild(cache, 51.0, || {
        drop(memo("stay", 0u32, el));
        drop(memo("revive-live", 0u32, el));
    });
    cache = c;
    assert!(!dropped);
    let recool_epoch = cache.keep_epoch;
    assert_eq!(cache.entries["revive-recool"].cold.cold_since, recool_epoch);
    let scans_after_recool = cache.retention.full_retain_scans;

    // Advance to first_cold_epoch + COLD_GRACE_COMMITS: only expire-me drops.
    while cache.keep_epoch + 1 < first_cold_epoch + COLD_GRACE_COMMITS {
        let (c, dropped) = commit_rebuild(cache, 60.0, || {
            drop(memo("stay", 0u32, el));
            drop(memo("revive-live", 0u32, el));
        });
        cache = c;
        assert!(!dropped);
    }
    let (c, dropped) = commit_rebuild(cache, 70.0, || {
        drop(memo("stay", 0u32, el));
        drop(memo("revive-live", 0u32, el));
    });
    cache = c;
    assert!(dropped);
    assert_eq!(cache.retention.full_retain_scans, scans_after_recool);
    assert!(!cache.entries.contains_key("expire-me"));
    assert_eq!(cache.entries["revive-live"].cold.cold_since, 0);
    assert_eq!(cache.entries["revive-recool"].cold.cold_since, recool_epoch);

    // Advance to recool_epoch + COLD_GRACE_COMMITS: revive-recool drops, revive-live stays.
    while cache.keep_epoch + 1 < recool_epoch + COLD_GRACE_COMMITS {
        let (c, dropped) = commit_rebuild(cache, 80.0, || {
            drop(memo("stay", 0u32, el));
            drop(memo("revive-live", 0u32, el));
        });
        cache = c;
        assert!(!dropped);
    }
    let (c, dropped) = commit_rebuild(cache, 90.0, || {
        drop(memo("stay", 0u32, el));
        drop(memo("revive-live", 0u32, el));
    });
    cache = c;
    assert!(dropped);
    assert_eq!(cache.retention.full_retain_scans, scans_after_recool);
    assert!(!cache.entries.contains_key("revive-recool"));
    assert_eq!(cache.entries["revive-live"].cold.cold_since, 0);
}

#[test]
fn counters_exact_resyncs_and_wheel_frees_on_edge_paths() {
    let mut cache = MemoCache::default();
    let tag_a = virtual_row_tag("list", "a");
    let tag_b = virtual_row_tag("list", "b");

    let (c, _) = commit_rebuild(cache, 1.0, || {
        drop(memo("live", 0u32, el));
        drop(memo("pref/x", 0u32, el));
        drop(memo("cold-1", 0u32, el));
        drop(in_virtual_row(tag_a, || memo("ra", 0u32, el)));
        drop(in_virtual_row(tag_b, || memo("rb", 0u32, el)));
    });
    cache = c;
    let (c, _) = commit_rebuild(cache, 2.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert!(cache.retention.counters_exact);
    assert!(cache.retention.cold_wheel.is_some());
    assert!(cache.retention.heap_bytes() > 0);
    if procwatch::gauges_enabled() {
        assert!(cache.gauges.table_bytes() >= cache.retention.heap_bytes());
    }

    // 1. Custom budget invalidates counters_exact and frees cold_wheel; next default call resyncs.
    let since = cache.next_pass();
    let g = scope(cache);
    drop(memo("live", 0u32, el));
    cache = g.finish().0;
    cache.keep_since_with_budget(since, COLD_GRACE_COMMITS * 2, COLD_MAX_ENTRIES);
    assert!(!cache.retention.counters_exact);
    assert!(cache.retention.cold_wheel.is_none());

    let scans = cache.retention.full_retain_scans;
    let (c, _) = commit_rebuild(cache, 3.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert_eq!(cache.retention.full_retain_scans, scans + 1);
    assert!(cache.retention.counters_exact);
    let (c, _) = commit_rebuild(cache, 4.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert_eq!(cache.retention.full_retain_scans, scans + 1);

    // 2. evict_prefix invalidates and resyncs.
    assert!(cache.evict_prefix("pref/"));
    assert!(!cache.retention.counters_exact);
    let (c, _) = commit_rebuild(cache, 5.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert!(cache.retention.counters_exact);
    assert_eq!(cache.retention.view_cold_count, 1);

    // 3. set_virtual_row_cold_budget shrink invalidates and resyncs.
    assert!(cache.set_virtual_row_cold_budget(VIRTUAL_ROW_COLD_MAX_BYTES, 1));
    assert!(!cache.retention.counters_exact);
    let (c, _) = commit_rebuild(cache, 6.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert!(cache.retention.counters_exact);
    assert_eq!(cache.retention.vrow_cold_count, 1);
    cache.set_virtual_row_cold_budget(VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES);

    // 4. Stray enter() without keep_since followed by next_pass() + keep_since() falls back safely.
    let g = scope(cache);
    drop(memo("cold-1", 0u32, el));
    cache = g.finish().0;
    let scans = cache.retention.full_retain_scans;
    let (c, _) = commit_rebuild(cache, 7.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert_eq!(cache.retention.full_retain_scans, scans + 1);
    assert!(cache.retention.counters_exact);
    assert_ne!(cache.entries["cold-1"].cold.cold_since, 0);

    // 5. remove_entry invalidates and resyncs.
    assert!(
        cache
            .remove_entry(&EntryKey::Named(Rc::from("cold-1")))
            .is_some()
    );
    assert!(!cache.retention.counters_exact);
    let (c, _) = commit_rebuild(cache, 8.0, || {
        drop(memo("live", 0u32, el));
        drop(memo("cold-2", 0u32, el));
    });
    cache = c;
    let (c, _) = commit_rebuild(cache, 9.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert!(cache.retention.cold_wheel.is_some());

    // 6. rest() frees cold_wheel and drops cold entries; clear() zeroes table_bytes.
    assert!(cache.rest());
    assert!(cache.retention.cold_wheel.is_none());
    assert_eq!(cache.retention.heap_bytes(), 0);
    assert!(!cache.retention.counters_exact);

    let (c, _) = commit_rebuild(cache, 10.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert!(cache.retention.counters_exact);
    cache.clear();
    assert!(!cache.retention.counters_exact);
    assert!(cache.retention.cold_wheel.is_none());
    assert_eq!(cache.retention.heap_bytes(), 0);
    assert_eq!(cache.gauges.table_bytes(), 0);
}

#[test]
fn epoch_skip_and_wraparound_match_full_scan_oracle() {
    let cand = MemoCache::default();
    let oracle = MemoCache::default();

    let step_both = |cand: MemoCache, oracle: MemoCache, now_s: f64, f: fn()| {
        let (c, cd) = commit_rebuild(cand, now_s, f);
        let mut o = oracle;
        o.retention.invalidate();
        let (o, od) = commit_rebuild(o, now_s, f);
        assert_eq!(cd, od);
        assert_cache_parity("epoch-step", &c, &o);
        (c, o)
    };

    // Place entries at distinct epochs around a slot boundary.
    let (c, o) = step_both(cand, oracle, 1.0, || {
        drop(memo("live", 0u32, el));
        drop(memo("a", 0u32, el));
        drop(memo("b", 0u32, el));
        drop(memo("c", 0u32, el));
    });
    let (c, o) = step_both(c, o, 2.0, || {
        drop(memo("live", 0u32, el));
        drop(memo("b", 0u32, el));
        drop(memo("c", 0u32, el));
    });
    let (c, o) = step_both(c, o, 3.0, || {
        drop(memo("live", 0u32, el));
        drop(memo("c", 0u32, el));
    });
    let (mut c, mut o) = step_both(c, o, 4.0, || {
        drop(memo("live", 0u32, el));
    });
    assert!(c.retention.counters_exact);

    // Jump epoch forward by gap < grace (expires a and b, keeps c) on the fast path.
    let c_cold = c.entries["c"].cold.cold_since;
    let target_prev = c_cold + COLD_GRACE_COMMITS - 2;
    c.keep_epoch = target_prev;
    o.keep_epoch = target_prev;
    let scans = c.retention.full_retain_scans;
    let (mut c, mut o) = step_both(c, o, 5.0, || drop(memo("live", 0u32, el)));
    assert_eq!(
        c.retention.full_retain_scans, scans,
        "forward gap stays on fast path"
    );
    assert!(!c.entries.contains_key("a"));
    assert!(!c.entries.contains_key("b"));
    assert!(c.entries.contains_key("c"));

    // Jump epoch forward by gap >= grace (drains all buckets) on the fast path.
    let jump = COLD_GRACE_COMMITS + 7;
    c.keep_epoch += jump;
    o.keep_epoch += jump;
    let scans = c.retention.full_retain_scans;
    let (c, o) = step_both(c, o, 6.0, || {
        drop(memo("live", 0u32, el));
        drop(memo("wrap-cold", 0u32, el));
    });
    assert_eq!(c.retention.full_retain_scans, scans);
    assert!(!c.entries.contains_key("c"));

    // Test u64::MAX -> 1 wraparound with an entry parked at u64::MAX: falls back cleanly,
    // stays conservative while cold_since > epoch, and preserves exact oracle parity.
    let (mut c, mut o) = step_both(c, o, 7.0, || {
        drop(memo("live", 0u32, el));
        drop(memo("wrap-cold", 0u32, el));
    });
    c.keep_epoch = u64::MAX - 1;
    o.keep_epoch = u64::MAX - 1;
    let (c, o) = step_both(c, o, 8.0, || drop(memo("live", 0u32, el)));
    assert_eq!(c.keep_epoch, u64::MAX);
    assert_eq!(c.entries["wrap-cold"].cold.cold_since, u64::MAX);
    let scans = c.retention.full_retain_scans;
    let (c, o) = step_both(c, o, 9.0, || drop(memo("live", 0u32, el)));
    assert_eq!(c.keep_epoch, 1);
    assert_eq!(
        c.retention.full_retain_scans,
        scans + 1,
        "wraparound must fall back"
    );
    assert!(
        !c.retention.counters_exact,
        "future cold_since keeps counters_exact false"
    );
    let (c, o) = step_both(c, o, 10.0, || drop(memo("live", 0u32, el)));
    assert!(c.entries.contains_key("wrap-cold"));
    let _ = (c, o);
}

#[test]
fn randomized_lockstep_parity_against_full_scan_oracle() {
    let mut cand = MemoCache::default();
    let mut oracle = MemoCache::default();
    let mut rng = 0x517c_c1b7_2722_0a95u64;
    let mut now_s = 1.0f64;

    const N_EXT: usize = 6;
    const N_REG: usize = 6;
    const N_VROW: usize = 4;

    let mut ext_live = [true; N_EXT];
    let mut reg_live = [true; N_REG];
    let mut vrow_live = [true; N_VROW];
    let mut ext_ver = [0u32; N_EXT];
    let mut reg_ver = [0u32; N_REG];
    let mut reg_digest_live = true;
    let mut reg_secure_live = false;
    let mut vrow_budget_tight = false;

    let render_ext = |ext_live: &[bool; N_EXT], ext_ver: &[u32; N_EXT]| {
        for i in 0..N_EXT {
            if ext_live[i] {
                let id = format!("ext-{i}");
                let v = ext_ver[i];
                if i == 0 {
                    drop(memo(id, v, || col().child(memo("nested", v, el))));
                } else {
                    drop(memo(id, v, el));
                }
            }
        }
    };
    let render_reg =
        |reg_live: &[bool; N_REG], reg_ver: &[u32; N_REG], digest_on: bool, secure_on: bool| {
            in_retained_region(42, || {
                for i in 0..N_REG {
                    if reg_live[i] {
                        let id = format!("reg-{i}");
                        let v = reg_ver[i];
                        let pad = [i as u8; 128];
                        drop(memo(id, v, move || {
                            el().on_press(move |_: &mut ()| {
                                std::hint::black_box(pad);
                            })
                        }));
                    }
                }
                if digest_on {
                    drop(cached(digest("reg-d0"), el));
                }
                if secure_on {
                    drop(memo("reg-sec", 0u32, || text("secret").secure()));
                }
            });
        };
    let render_vrows = |vrow_live: &[bool; N_VROW]| {
        for i in 0..N_VROW {
            if vrow_live[i] {
                let tag = (i as u64) + 1;
                drop(in_virtual_row(tag, || memo(format!("vr-{i}"), 0u32, el)));
            }
        }
    };

    let mut retained_unmount_fast_hits = 0u64;
    let mut rebuild_fast_hits = 0u64;

    for step in 0..220usize {
        now_s += 0.5;
        let label = format!("step-{step}");
        let op = next_u64(&mut rng) % 100;

        if step == 0 || op < 30 {
            // Steady Rebuild (all live touched, possibly updating a version).
            if op < 8 {
                let idx = (next_u64(&mut rng) as usize) % N_EXT;
                ext_ver[idx] = ext_ver[idx].wrapping_add(1);
            }
            let was_exact = cand.retention.counters_exact;
            let scans_before = cand.retention.full_retain_scans;
            let (c, cd) = commit_rebuild(cand, now_s, || {
                render_ext(&ext_live, &ext_ver);
                render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                render_vrows(&vrow_live);
            });
            oracle.retention.invalidate();
            let (o, od) = commit_rebuild(oracle, now_s, || {
                render_ext(&ext_live, &ext_ver);
                render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                render_vrows(&vrow_live);
            });
            cand = c;
            oracle = o;
            assert_eq!(cd, od, "{label}");
            if was_exact && cand.retention.full_retain_scans == scans_before {
                rebuild_fast_hits += 1;
            }
        } else if op < 55 {
            // Retained splice (toggle 0..2 entries inside region 42).
            let prev_reg = reg_live;
            let prev_digest = reg_digest_live;
            let prev_secure = reg_secure_live;
            let flips = (next_u64(&mut rng) as usize) % 3;
            for _ in 0..flips {
                let idx = (next_u64(&mut rng) as usize) % (N_REG + 2);
                if idx < N_REG {
                    reg_live[idx] = !reg_live[idx];
                } else if idx == N_REG {
                    reg_digest_live = !reg_digest_live;
                } else {
                    reg_secure_live = !reg_secure_live;
                }
            }
            let unmounted_any = prev_reg.iter().zip(&reg_live).any(|(&a, &b)| a && !b)
                || (prev_digest && !reg_digest_live)
                || (prev_secure && !reg_secure_live);
            let was_exact = cand.retention.counters_exact;
            let scans_before = cand.retention.full_retain_scans;
            let (c, cd) = commit_retained(cand, &[42], now_s, || {
                render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
            });
            oracle.retention.invalidate();
            let (o, od) = commit_retained(oracle, &[42], now_s, || {
                render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
            });
            cand = c;
            oracle = o;
            assert_eq!(cd, od, "{label}");
            if was_exact && unmounted_any && cand.retention.full_retain_scans == scans_before {
                retained_unmount_fast_hits += 1;
            }
        } else if op < 75 {
            // Rebuild with structural flips (drops/revives/new entries).
            let ei = (next_u64(&mut rng) as usize) % N_EXT;
            ext_live[ei] = !ext_live[ei];
            let vi = (next_u64(&mut rng) as usize) % N_VROW;
            vrow_live[vi] = !vrow_live[vi];
            if op < 60 {
                let ri = (next_u64(&mut rng) as usize) % N_REG;
                reg_ver[ri] = reg_ver[ri].wrapping_add(1);
            }
            let (c, cd) = commit_rebuild(cand, now_s, || {
                render_ext(&ext_live, &ext_ver);
                render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                render_vrows(&vrow_live);
            });
            oracle.retention.invalidate();
            let (o, od) = commit_rebuild(oracle, now_s, || {
                render_ext(&ext_live, &ext_ver);
                render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                render_vrows(&vrow_live);
            });
            cand = c;
            oracle = o;
            assert_eq!(cd, od, "{label}");
        } else if op < 83 {
            // Partial scroll remount via enter_partial.
            let kept: HashSet<u64> = (0..N_VROW)
                .filter(|&i| vrow_live[i])
                .map(|i| (i as u64) + 1)
                .collect();
            let flip = (next_u64(&mut rng) as usize) % N_VROW;
            vrow_live[flip] = true;
            let run_partial = |mut cache: MemoCache, invalidate: bool| {
                let since = cache.next_pass();
                let g = scope_partial(cache, &kept);
                let tag = (flip as u64) + 1;
                drop(in_virtual_row(tag, || memo(format!("vr-{flip}"), 0u32, el)));
                cache = g.finish().0;
                if invalidate {
                    cache.retention.invalidate();
                }
                let d = cache.keep_since(since, now_s);
                (cache, d)
            };
            let (c, cd) = run_partial(cand, false);
            let (o, od) = run_partial(oracle, true);
            cand = c;
            oracle = o;
            assert_eq!(cd, od, "{label}");
        } else if op < 89 {
            // Two-pass retry Rebuild with optional dropped virtual row tag.
            let drop_tag = (op == 84).then(|| ((next_u64(&mut rng) % (N_VROW as u64)) + 1));
            let run_retry = |mut cache: MemoCache, invalidate: bool| {
                let since = cache.next_pass();
                let g = scope(cache);
                render_ext(&ext_live, &ext_ver);
                cache = g.finish().0;
                let g = scope(cache);
                render_ext(&ext_live, &ext_ver);
                render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                render_vrows(&vrow_live);
                cache = g.finish().0;
                if let Some(tag) = drop_tag {
                    cache.note_dropped_virtual_row(tag);
                }
                if invalidate {
                    cache.retention.invalidate();
                }
                let d = cache.keep_since(since, now_s);
                (cache, d)
            };
            let (c, cd) = run_retry(cand, false);
            let (o, od) = run_retry(oracle, true);
            cand = c;
            oracle = o;
            assert_eq!(cd, od, "{label}");
        } else {
            // Occasional maintenance / budget / epoch-skip edge operations.
            match op % 6 {
                0 => {
                    let cd = cand.evict_prefix("ext-");
                    let od = oracle.evict_prefix("ext-");
                    assert_eq!(cd, od, "{label}: evict_prefix");
                }
                1 => {
                    vrow_budget_tight = !vrow_budget_tight;
                    let max_e = if vrow_budget_tight {
                        1
                    } else {
                        VIRTUAL_ROW_COLD_MAX_ENTRIES
                    };
                    let cd = cand.set_virtual_row_cold_budget(VIRTUAL_ROW_COLD_MAX_BYTES, max_e);
                    let od = oracle.set_virtual_row_cold_budget(VIRTUAL_ROW_COLD_MAX_BYTES, max_e);
                    assert_eq!(cd, od, "{label}: vrow budget");
                }
                2 => {
                    let cd = cand.rest();
                    let od = oracle.rest();
                    assert_eq!(cd, od, "{label}: rest");
                }
                3 => {
                    let since_c = cand.next_pass();
                    let gc = scope(cand);
                    render_ext(&ext_live, &ext_ver);
                    render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                    render_vrows(&vrow_live);
                    cand = gc.finish().0;
                    cand.keep_since_with_budget(since_c, 4, 8);

                    let since_o = oracle.next_pass();
                    let go = scope(oracle);
                    render_ext(&ext_live, &ext_ver);
                    render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                    render_vrows(&vrow_live);
                    oracle = go.finish().0;
                    oracle.keep_since_with_budget(since_o, 4, 8);
                }
                4 => {
                    let jump = (next_u64(&mut rng) % (COLD_GRACE_COMMITS / 2 + 2)) + 1;
                    if cand.keep_epoch <= u64::MAX - jump - 4 {
                        cand.keep_epoch += jump;
                        oracle.keep_epoch += jump;
                    }
                    let (c, cd) = commit_rebuild(cand, now_s, || {
                        render_ext(&ext_live, &ext_ver);
                        render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                        render_vrows(&vrow_live);
                    });
                    oracle.retention.invalidate();
                    let (o, od) = commit_rebuild(oracle, now_s, || {
                        render_ext(&ext_live, &ext_ver);
                        render_reg(&reg_live, &reg_ver, reg_digest_live, reg_secure_live);
                        render_vrows(&vrow_live);
                    });
                    cand = c;
                    oracle = o;
                    assert_eq!(cd, od, "{label}: jump");
                }
                _ => {
                    now_s += MemoCache::COLD_MAX_AGE_SECS;
                    let cd = cand.trim_unused(now_s);
                    let od = oracle.trim_unused(now_s);
                    assert_eq!(cd, od, "{label}: trim_unused");
                }
            }
        }
        assert_cache_parity(&label, &cand, &oracle);
    }

    assert!(
        rebuild_fast_hits > 10,
        "expected rebuild fast hits, got {rebuild_fast_hits}"
    );
    assert!(
        retained_unmount_fast_hits > 5,
        "expected retained unmount fast hits, got {retained_unmount_fast_hits}"
    );
    assert!(
        cand.retention.full_retain_scans < oracle.retention.full_retain_scans,
        "candidate scans {} must be fewer than oracle {}",
        cand.retention.full_retain_scans,
        oracle.retention.full_retain_scans
    );
}
