use std::rc::Rc;

use super::cold_wheel_tests::{assert_cache_parity, commit_rebuild, commit_retained};
use super::derived_tests::scope;
use super::retention::COLD_GRACE_COMMITS;
use super::*;
use crate::runtime::ViewportMetrics;
use crate::runtime::layout_read::LayoutRects;
use crate::{Env, SystemAccent, col, el};

const SHARED_LAYOUT_KEY: &str = "shared-layout-key-longer-than-inline-to-shift-rc-share";

fn scope_with_layout(cache: MemoCache, layout: LayoutRects) -> Guard {
    enter(
        cache,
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
        layout,
    )
}

fn commit_with_layout(
    mut cache: MemoCache,
    layout: LayoutRects,
    now_s: f64,
    f: impl FnOnce(),
) -> (MemoCache, bool) {
    let since = cache.next_pass();
    let g = scope_with_layout(cache, layout);
    f();
    cache = g.finish().0;
    let dropped = cache.keep_since(since, now_s);
    (cache, dropped)
}

fn commit_both_rebuild(
    cand: MemoCache,
    mut oracle: MemoCache,
    now_s: f64,
    label: &str,
    f: impl Fn(),
) -> (MemoCache, MemoCache, bool) {
    let (c, cd) = commit_rebuild(cand, now_s, &f);
    oracle.retention.invalidate();
    let (o, od) = commit_rebuild(oracle, now_s, &f);
    assert_eq!(cd, od, "{label}: dropped mismatch");
    assert_cache_parity(label, &c, &o);
    (c, o, cd)
}

fn commit_both_retained(
    cand: MemoCache,
    mut oracle: MemoCache,
    dirty: &[u64],
    now_s: f64,
    label: &str,
    f: impl Fn(),
) -> (MemoCache, MemoCache, bool) {
    let (c, cd) = commit_retained(cand, dirty, now_s, &f);
    oracle.retention.invalidate();
    let (o, od) = commit_retained(oracle, dirty, now_s, &f);
    assert_eq!(cd, od, "{label}: dropped mismatch");
    assert_cache_parity(label, &c, &o);
    (c, o, cd)
}

fn build_nested_layout_memo(ver: u32) {
    drop(memo("outer", ver, || {
        col().child(memo("inner", ver, || {
            let _ = layout(SHARED_LAYOUT_KEY);
            el()
        }))
    }));
}

#[test]
fn cold_parent_replaced_while_cold_child_keeps_shared_layout_rc() {
    let (cand, oracle, _) = commit_both_rebuild(
        MemoCache::default(),
        MemoCache::default(),
        1.0,
        "mount",
        || {
            drop(memo("live", 0u32, el));
            build_nested_layout_memo(0);
        },
    );
    let (cand, oracle, _) = commit_both_rebuild(cand, oracle, 2.0, "park-cold", || {
        drop(memo("live", 0u32, el));
    });
    assert!(cand.retention.counters_exact);
    assert_eq!(cand.cold_view_len(), 2);
    let scans = cand.retention.full_retain_scans;

    // Replace cold `outer` with v1 (no layout read) while `outer/inner` remains cold; the shared
    // `Rc<str>` strong_count drops from 2 to 1 during `insert_entry`, reconciled on fast path.
    let (cand, oracle, dropped) = commit_both_rebuild(cand, oracle, 3.0, "replace-parent", || {
        drop(memo("live", 0u32, el));
        drop(memo("outer", 1u32, el));
    });
    assert!(!dropped);
    assert_eq!(cand.retention.full_retain_scans, scans);
    assert_eq!(cand.cold_view_len(), 1);
    assert_eq!(cand.live_len(), 2);
    let _ = (cand, oracle);
}

#[test]
fn wheel_expiry_of_nested_peers_sharing_layout_rc_keeps_exact_bytes() {
    let (cand, oracle, _) = commit_both_rebuild(
        MemoCache::default(),
        MemoCache::default(),
        1.0,
        "mount",
        || {
            drop(memo("live", 0u32, el));
            build_nested_layout_memo(0);
            drop(memo("outer2", 0u32, || {
                col().child(memo("inner2", 0u32, || {
                    let _ = layout(SHARED_LAYOUT_KEY);
                    el()
                }))
            }));
        },
    );
    let (mut cand, mut oracle, _) = commit_both_rebuild(cand, oracle, 2.0, "park-all", || {
        drop(memo("live", 0u32, el));
    });
    let scans = cand.retention.full_retain_scans;

    // Revive `outer2/inner2` directly so `outer2` later expires while `outer2/inner2` stays live,
    // and both `outer` and `outer/inner` expire together in the same wheel bucket.
    let (c, o, dropped) = commit_both_rebuild(cand, oracle, 3.0, "revive-child", || {
        drop(memo("live", 0u32, el));
        drop(memo("outer2/inner2", 0u32, el));
    });
    cand = c;
    oracle = o;
    assert!(!dropped);
    assert_eq!(cand.retention.full_retain_scans, scans);

    for step in 2..=COLD_GRACE_COMMITS {
        let label = format!("tick-{step}");
        let (c, o, d) = commit_both_rebuild(cand, oracle, 3.0 + step as f64, &label, || {
            drop(memo("live", 0u32, el));
            drop(memo("outer2/inner2", 0u32, el));
        });
        cand = c;
        oracle = o;
        assert_eq!(cand.retention.full_retain_scans, scans);
        assert_eq!(d, step == COLD_GRACE_COMMITS);
    }
    assert_eq!(cand.cold_view_len(), 0);
    assert_eq!(cand.cold_bytes(), 0);
    assert_eq!(cand.gauges.cold_bytes(), 0);
    assert!(cand.entries.contains_key("outer2/inner2"));
}

#[test]
fn retained_unmount_after_replacing_parent_with_shared_layout_rc() {
    let (cand, oracle, _) = commit_both_rebuild(
        MemoCache::default(),
        MemoCache::default(),
        1.0,
        "mount",
        || {
            drop(memo("ext", 0u32, el));
            in_retained_region(7, || {
                build_nested_layout_memo(0);
                drop(memo("sibling", 0u32, el));
            });
        },
    );
    let scans = cand.retention.full_retain_scans;

    // Replace `outer` with v1 (drops shared `Rc<str>`), leaving `outer/inner` and `sibling`
    // unmounted inside region 7 so both park on the fast retained-unmount path.
    let (cand, oracle, dropped) =
        commit_both_retained(cand, oracle, &[7], 2.0, "retained-replace", || {
            in_retained_region(7, || {
                drop(memo("outer", 1u32, el));
            });
        });
    assert!(!dropped);
    assert_eq!(cand.retention.full_retain_scans, scans);
    assert_eq!(cand.cold_view_len(), 2);

    let (cand, oracle, dropped) = commit_both_rebuild(cand, oracle, 3.0, "steady", || {
        drop(memo("ext", 0u32, el));
        in_retained_region(7, || {
            drop(memo("outer", 1u32, el));
        });
    });
    assert!(!dropped);
    assert_eq!(cand.retention.full_retain_scans, scans);
    let _ = (cand, oracle);
}

#[test]
fn external_selection_rc_drop_between_commits_stays_exact() {
    let rects = [[1.0f32, 2.0, 3.0, 4.0]; 16];
    let boxes_c: Rc<[[f32; 4]]> = Rc::from(rects);
    let boxes_o: Rc<[[f32; 4]]> = Rc::from(rects);

    let mk_layout = |b: &Rc<[[f32; 4]]>| LayoutRects {
        selection: Rc::clone(b),
        ..LayoutRects::default()
    };

    let (cand, _) = commit_with_layout(MemoCache::default(), mk_layout(&boxes_c), 1.0, || {
        drop(memo("live-sel", 0u32, || {
            read_selection(&boxes_c);
            el()
        }));
        drop(memo("cold-sel", 0u32, || {
            read_selection(&boxes_c);
            el()
        }));
    });
    let (mut oracle, _) =
        commit_with_layout(MemoCache::default(), mk_layout(&boxes_o), 1.0, || {
            drop(memo("live-sel", 0u32, || {
                read_selection(&boxes_o);
                el()
            }));
            drop(memo("cold-sel", 0u32, || {
                read_selection(&boxes_o);
                el()
            }));
        });
    assert_cache_parity("mount-sel", &cand, &oracle);

    let (cand, _) = commit_with_layout(cand, mk_layout(&boxes_c), 2.0, || {
        drop(memo("live-sel", 0u32, el));
    });
    oracle.retention.invalidate();
    let (mut oracle, _) = commit_with_layout(oracle, mk_layout(&boxes_o), 2.0, || {
        drop(memo("live-sel", 0u32, el));
    });
    assert_cache_parity("park-sel", &cand, &oracle);
    assert_eq!(Rc::strong_count(&boxes_c), 3);
    assert_eq!(Rc::strong_count(&boxes_o), 3);
    let scans = cand.retention.full_retain_scans;

    // Drop the external `Rc<[[f32; 4]]>` handles outside MemoCache (strong_count 3 -> 2), then pass
    // distinct `Rc` allocations holding identical rects so `live-sel` reuses on the fast path.
    drop(boxes_c);
    drop(boxes_o);
    let fresh_c = LayoutRects {
        selection: Rc::from(rects),
        ..LayoutRects::default()
    };
    let fresh_o = LayoutRects {
        selection: Rc::from(rects),
        ..LayoutRects::default()
    };

    let (mut cand, d_c) = commit_with_layout(cand, fresh_c.clone(), 3.0, || {
        drop(memo("live-sel", 0u32, el));
    });
    oracle.retention.invalidate();
    let (mut oracle, d_o) = commit_with_layout(oracle, fresh_o.clone(), 3.0, || {
        drop(memo("live-sel", 0u32, el));
    });
    assert_eq!(d_c, d_o);
    assert_eq!(cand.retention.full_retain_scans, scans);
    assert_cache_parity("after-ext-drop", &cand, &oracle);

    // Advance until `cold-sel` expires (strong_count 2 -> 1) on the fast path.
    for step in 2..=COLD_GRACE_COMMITS {
        let label = format!("sel-tick-{step}");
        let (c, dc) = commit_with_layout(cand, fresh_c.clone(), 3.0 + step as f64, || {
            drop(memo("live-sel", 0u32, el));
        });
        oracle.retention.invalidate();
        let (o, do_) = commit_with_layout(oracle, fresh_o.clone(), 3.0 + step as f64, || {
            drop(memo("live-sel", 0u32, el));
        });
        cand = c;
        oracle = o;
        assert_eq!(dc, do_, "{label}");
        assert_eq!(dc, step == COLD_GRACE_COMMITS, "{label}");
        assert_eq!(cand.retention.full_retain_scans, scans, "{label}");
        assert_cache_parity(&label, &cand, &oracle);
    }
}

#[test]
fn retained_recool_skips_stale_wheel_slot_with_zero_full_scans() {
    let (cand, oracle, _) = commit_both_rebuild(
        MemoCache::default(),
        MemoCache::default(),
        1.0,
        "mount",
        || {
            drop(memo("ext", 0u32, el));
            in_retained_region(11, || {
                drop(memo("keep", 0u32, el));
                drop(memo("toggle", 0u32, el));
            });
        },
    );
    let scans = cand.retention.full_retain_scans;

    // Park `toggle` at e1 via retained unmount (0 full scans).
    let (mut cand, mut oracle, _) =
        commit_both_retained(cand, oracle, &[11], 2.0, "park-1", || {
            in_retained_region(11, || {
                drop(memo("keep", 0u32, el));
            });
        });
    let e1 = cand.keep_epoch;
    assert_eq!(cand.retention.full_retain_scans, scans);

    // Advance halfway through grace, revive `toggle` (0-unmount retained), then re-cool at e2.
    for step in 1..(COLD_GRACE_COMMITS / 2) {
        let label = format!("mid-{step}");
        let (c, o, d) = commit_both_rebuild(cand, oracle, 2.0 + step as f64, &label, || {
            drop(memo("ext", 0u32, el));
            in_retained_region(11, || drop(memo("keep", 0u32, el)));
        });
        cand = c;
        oracle = o;
        assert!(!d);
    }
    let (c, o, d) = commit_both_retained(cand, oracle, &[11], 50.0, "revive", || {
        in_retained_region(11, || {
            drop(memo("keep", 0u32, el));
            drop(memo("toggle", 0u32, el));
        });
    });
    assert!(!d);
    assert_eq!(c.keep_epoch, e1 + COLD_GRACE_COMMITS / 2 - 1);
    let (mut cand, mut oracle, d) = commit_both_retained(c, o, &[11], 51.0, "recool", || {
        in_retained_region(11, || {
            drop(memo("keep", 0u32, el));
        });
    });
    assert!(!d);
    let e2 = cand.keep_epoch;
    assert_eq!(cand.retention.full_retain_scans, scans);

    // Crossing e1 + COLD_GRACE_COMMITS lazily skips the stale slot; e2 + COLD_GRACE_COMMITS drops.
    while cand.keep_epoch < e2 + COLD_GRACE_COMMITS {
        let next_epoch = cand.keep_epoch + 1;
        let label = format!("wait-{next_epoch}");
        let (c, o, dropped) =
            commit_both_rebuild(cand, oracle, 60.0 + next_epoch as f64, &label, || {
                drop(memo("ext", 0u32, el));
                in_retained_region(11, || drop(memo("keep", 0u32, el)));
            });
        cand = c;
        oracle = o;
        assert_eq!(cand.retention.full_retain_scans, scans, "{label}");
        assert_eq!(dropped, next_epoch == e2 + COLD_GRACE_COMMITS, "{label}");
    }
    assert!(!cand.entries.contains_key("\0r11/toggle"));
}

#[test]
fn shared_rc_cap_overflow_and_stale_pass_insert_fail_closed() {
    let mut cache = MemoCache::default();
    let (c, _) = commit_rebuild(cache, 1.0, || {
        drop(memo("live", 0u32, el));
        for i in 0..257usize {
            drop(memo(format!("rc/{i}"), 0u32, || {
                let _ = layout("cap-key");
                el()
            }));
        }
    });
    cache = c;
    let (c, _) = commit_rebuild(cache, 2.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert!(
        !cache.retention.counters_exact,
        "257 cold shared-Rc entries must overflow cap"
    );
    assert!(cache.retention.cold_wheel.is_none());

    assert!(cache.evict_prefix("rc/"));
    let (c, _) = commit_rebuild(cache, 3.0, || drop(memo("live", 0u32, el)));
    cache = c;
    assert!(cache.retention.counters_exact);

    // Inserting an entry with `pass < last_since` must invalidate counters_exact.
    let (built, key) = Built::new(el(), 1.0, false, None);
    let stale_id = EntryKey::Named(Rc::from("stale-pass"));
    cache.insert_entry(
        stale_id.clone(),
        Entry {
            id: stale_id,
            version: 0,
            built,
            key,
            reads: crate::cold::Cold::NONE,
            cold: crate::cold::Cold::NONE,
            pass: 0,
            virtual_row: 0,
            depth: 0,
            promoted: false,
            commit: 0,
        },
    );
    assert!(!cache.retention.counters_exact);
}
