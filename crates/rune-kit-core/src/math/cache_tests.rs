use super::cache::{Finished, Rows};
use super::*;

fn key(src: &str) -> MathKey {
    MathKey::new(src, 14.0, Color::WHITE, 2.0)
}

#[test]
fn touching_moves_an_entry_to_the_back_of_the_lru_and_removing_drops_it() {
    let mut c = MathCache::default();
    for s in ["a", "b", "c"] {
        c.insert(key(s), CacheEntry::Failed);
    }
    c.touch(&key("a"));
    assert_eq!(c.lru_keys(), [key("b"), key("c"), key("a")]);
    c.remove_entry(&key("b"));
    assert_eq!(c.lru_keys(), [key("c"), key("a")]);
    c.insert(key("c"), CacheEntry::Pending);
    assert_eq!(c.lru_keys(), [key("a"), key("c")]);
    c.touch(&key("missing"));
    assert_eq!(c.lru_keys().len(), c.entries.len());
}

#[test]
fn a_full_cache_evicts_the_least_recently_used_entry_it_may() {
    let mut c = MathCache::default();
    for i in 0..256 {
        c.insert(key(&format!("s{i}")), CacheEntry::Failed);
    }
    c.insert(key("pending"), CacheEntry::Pending);
    c.commit = 100;
    c.touch(&key("s0"));
    c.insert(key("new"), CacheEntry::Failed);
    assert_eq!(c.entries.len(), 256);
    assert!(c.entries.contains_key(&key("s0")), "a touched entry stays");
    assert!(!c.entries.contains_key(&key("s1")), "the least recently used goes first");
    assert!(c.entries.contains_key(&key("pending")) && c.entries.contains_key(&key("new")));
    assert_eq!(c.lru_keys().len(), c.entries.len());
}

fn src_key(src: &str, display: bool) -> MathSrcKey {
    MathSrcKey::new(src, display)
}

#[test]
fn finished_sources_stay_within_their_entry_and_byte_bounds() {
    let mut f = Finished::default();
    for i in 0..5000 {
        f.record(MathSrcKey::new(format!("x^{i}"), true));
    }
    assert_eq!(f.len(), 4096);
    assert_eq!(f.get("x^4999", true), 5000);
    assert_eq!(f.get("x^904", true), 905);
    assert_eq!(f.get("x^903", true), 904, "a dropped source reads as the newest dropped count");

    let mut f = Finished::with_limits(1000, 3 * (100 + 64));
    for i in 0..10 {
        f.record(MathSrcKey::new(format!("{i:0>100}"), true));
    }
    assert_eq!(f.len(), 3);
    assert!(f.bytes() <= 3 * (100 + 64));
    let big: Arc<str> = Arc::from("y".repeat(10_000));
    f.record(MathSrcKey { src: big.clone(), display: true });
    assert_eq!(f.len(), 1, "the newest stays even alone over the bound");
    assert_eq!(f.get(&big, true), 11);
}

#[test]
fn a_row_still_sees_a_finish_whose_record_was_dropped_and_moves_once() {
    let mut f = Finished::with_limits(2, usize::MAX);
    let s = src_key("s", true);
    let mut waiting = vec![(s.clone(), f.get(&s.src, s.display))];
    f.record(s);
    f.record(src_key("t", true));
    f.record(src_key("u", true));
    assert_eq!(f.len(), 2);
    assert!(f.advance(&mut waiting), "the finish of s moves the row though s was dropped");
    assert!(!f.advance(&mut waiting), "and only once");
    // Re-recording a source drops no other.
    f.record(src_key("u", true));
    assert_eq!(f.len(), 2);
    // Dropping sources when every window rests moves rows waiting on them too.
    let t = src_key("t", true);
    let mut on_t = vec![(t, 0)];
    f.retain(|sk| &*sk.src != "t");
    assert_eq!(f.len(), 1);
    assert!(f.advance(&mut on_t));
}

#[test]
fn rows_drop_only_the_least_recently_built_past_their_bound() {
    let mut r = Rows::with_limit(3);
    for k in ["a", "b", "c", "d"] {
        r.set_waiting(1, k, Vec::new());
    }
    assert_eq!(r.len(), 3);
    assert!(!r.contains(1, "a") && r.contains(1, "b") && r.contains(1, "d"));
    r.set_waiting(1, "b", Vec::new());
    r.set_waiting(1, "e", Vec::new());
    assert!(!r.contains(1, "c") && r.contains(1, "b"), "building again counts as use");
}

#[test]
fn rows_evict_empty_runtime_buckets() {
    let mut r = Rows::with_limit(2);
    r.set_waiting(10, "same", Vec::new());
    r.set_waiting(20, "same", Vec::new());
    assert_eq!(r.len(), 2);
    assert_eq!(r.runtime_buckets(), 2);
    r.set_waiting(20, "other", Vec::new());
    assert_eq!(r.len(), 2);
    assert!(!r.contains(10, "same") && r.contains(20, "same") && r.contains(20, "other"));
    assert_eq!(r.runtime_buckets(), 1);
}

#[test]
fn a_row_waiting_on_math_counts_as_used_when_its_version_is_read() {
    let mut r = Rows::with_limit(3);
    r.set_waiting(1, "w", vec![(src_key("s", true), 0)]);
    r.set_waiting(1, "a", Vec::new());
    r.set_waiting(1, "b", Vec::new());
    assert_eq!(r.version(1, "w", |w| {
        w[0].1 = 7;
        true
    }), 1);
    assert_eq!(r.version(1, "a", |_| unreachable!("a row with nothing waiting reads no finishes")), 0);
    r.set_waiting(1, "c", Vec::new());
    assert!(r.contains(1, "w") && !r.contains(1, "a"));
    assert_eq!(r.version(1, "w", |_| false), 1);
    assert_eq!(r.version(1, "gone", |_| true), 0);
}

#[test]
fn collect_keeps_the_newest_rows_instead_of_starting_over() {
    for i in 0..5000 {
        collect(&format!("row{i}"), || ());
    }
    let rows = rows_slot();
    let rows = rows.borrow();
    assert_eq!(rows.len(), 4096);
    assert!(rows.contains(0, "row4999") && rows.contains(0, "row904") && !rows.contains(0, "row903"));
}

#[test]
fn rows_isolate_same_key_across_runtimes_on_one_thread() {
    use std::cell::Cell;
    use std::rc::Rc;

    const SRC_A: &str = "__test_4029_rt_iso_a__";
    const SRC_B: &str = "__test_4029_rt_iso_b__";

    struct State {
        pending: Option<&'static str>,
        rt_id: Rc<Cell<u64>>,
        ver: Rc<Cell<u64>>,
    }

    fn view(s: &State, _: &mut rune::Cx<State>) -> El {
        s.rt_id.set(rune::current_runtime_id());
        if let Some(src) = s.pending {
            let seen = cache().lock().unwrap().finished.get(src, true);
            collect("shared-row", || {
                COLLECTING.with_borrow_mut(|stack| {
                    stack.last_mut().unwrap().push((src_key(src, true), seen));
                });
            });
        }
        s.ver.set(version("shared-row"));
        el()
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let id_a = Rc::new(Cell::new(0));
    let id_b = Rc::new(Cell::new(0));
    let ver_a = Rc::new(Cell::new(u64::MAX));
    let ver_b = Rc::new(Cell::new(u64::MAX));

    let mut rt_a = rune::Runtime::new(
        State { pending: Some(SRC_A), rt_id: id_a.clone(), ver: ver_a.clone() },
        view,
        (200.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    let mut rt_b = rune::Runtime::new(
        State { pending: Some(SRC_B), rt_id: id_b.clone(), ver: ver_b.clone() },
        view,
        (200.0, 100.0),
        rune::Env::new(true, 1.0),
    );

    rt_a.frame(0.0);
    rt_b.frame(0.0);
    assert_ne!(id_a.get(), 0);
    assert_ne!(id_b.get(), 0);
    assert_ne!(id_a.get(), id_b.get());
    assert_eq!((ver_a.get(), ver_b.get()), (0, 0));

    // Only SRC_A finishes: rt_a's row advances while rt_b's same-keyed row stays at 0.
    cache().lock().unwrap().finished.record(src_key(SRC_A, true));
    rt_a.update(|s, _| s.pending = None);
    rt_b.update(|s, _| s.pending = None);
    rt_b.frame(0.0);
    assert_eq!(ver_b.get(), 0, "rt_b must not advance when only rt_a's math finishes");
    rt_a.frame(0.0);
    assert_eq!(ver_a.get(), 1, "rt_a must advance when its math finishes");

    // Now SRC_B finishes: rt_b advances while rt_a stays at 1.
    cache().lock().unwrap().finished.record(src_key(SRC_B, true));
    rt_a.update(|s, _| s.pending = None);
    rt_b.update(|s, _| s.pending = None);
    rt_a.frame(0.0);
    rt_b.frame(0.0);
    assert_eq!((ver_a.get(), ver_b.get()), (1, 1));
}

#[test]
fn collect_pops_frame_when_closure_unwinds() {
    const SRC_TOP_PANIC: &str = "__test_4029_panic_top__";
    const SRC_AFTER: &str = "__test_4029_after_panic__";
    const SRC_INNER_PANIC: &str = "__test_4029_panic_inner__";
    const SRC_OUTER_OK: &str = "__test_4029_outer_ok__";

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let seen_top = cache().lock().unwrap().finished.get(SRC_TOP_PANIC, true);
    let top_res = std::panic::catch_unwind(|| {
        collect("panic-top-4029", || {
            COLLECTING.with_borrow_mut(|stack| {
                stack.last_mut().unwrap().push((src_key(SRC_TOP_PANIC, true), seen_top));
            });
            panic!("intentional unwind in collect");
        });
    });
    assert!(top_res.is_err());
    assert!(COLLECTING.with_borrow(Vec::is_empty), "unwind must pop COLLECTING frame");
    assert!(!rows_slot().borrow().contains(0, "panic-top-4029"));

    let seen_after = cache().lock().unwrap().finished.get(SRC_AFTER, true);
    collect("after-panic-4029", || {
        COLLECTING.with_borrow_mut(|stack| {
            stack.last_mut().unwrap().push((src_key(SRC_AFTER, true), seen_after));
        });
    });
    assert!(COLLECTING.with_borrow(Vec::is_empty));
    cache().lock().unwrap().finished.record(src_key(SRC_TOP_PANIC, true));
    assert_eq!(version("after-panic-4029"), 0, "stale panicked pending math must not leak");
    cache().lock().unwrap().finished.record(src_key(SRC_AFTER, true));
    assert_eq!(version("after-panic-4029"), 1);

    // Nested unwind inside an outer collect must leave outer's frame intact at the top.
    let seen_inner = cache().lock().unwrap().finished.get(SRC_INNER_PANIC, true);
    let seen_outer = cache().lock().unwrap().finished.get(SRC_OUTER_OK, true);
    collect("outer-4029", || {
        let inner_res = std::panic::catch_unwind(|| {
            collect("inner-4029", || {
                COLLECTING.with_borrow_mut(|stack| {
                    stack.last_mut().unwrap().push((src_key(SRC_INNER_PANIC, true), seen_inner));
                });
                panic!("intentional inner unwind");
            });
        });
        assert!(inner_res.is_err());
        COLLECTING.with_borrow_mut(|stack| {
            assert_eq!(stack.len(), 1);
            stack.last_mut().unwrap().push((src_key(SRC_OUTER_OK, true), seen_outer));
        });
    });
    assert!(COLLECTING.with_borrow(Vec::is_empty));
    cache().lock().unwrap().finished.record(src_key(SRC_INNER_PANIC, true));
    assert_eq!(version("outer-4029"), 0, "unwound inner frame must not contaminate outer");
    cache().lock().unwrap().finished.record(src_key(SRC_OUTER_OK, true));
    assert_eq!(version("outer-4029"), 1);
}

#[test]
fn math_gauge_tracks_ready_bitmap_bytes_across_insert_remove_and_clear() {
    let mk_ready = |id: u64, byte_len: usize| {
        CacheEntry::Ready(RenderedMath {
            id,
            pixels: Pixels::new(),
            width_pt: 10.0,
            height_pt: 10.0,
            baseline_pt: 8.0,
            margin_pt: 1.0,
            byte_len,
        })
    };
    let mut c = MathCache::default();
    c.commit = 1;
    c.insert(key("first"), mk_ready(1, 4_096));
    c.insert(key("pending"), CacheEntry::Pending);
    c.insert(key("second"), mk_ready(2, 2_048));
    assert_eq!(c.gauge_bytes(), 6_144);
    if procwatch::gauges_enabled() {
        assert!(super::cache::MATH_GAUGE.get() >= 6_144);
    }

    c.remove_entry(&key("first"));
    assert_eq!(c.gauge_bytes(), 2_048);

    c.clear_bitmaps();
    assert_eq!(c.gauge_bytes(), 0);
    assert!(c.entries.contains_key(&key("pending")), "pending render preserved");
}

#[test]
fn clear_failed_drops_only_failed_entries_and_keeps_lru_consistent() {
    let mut c = MathCache::default();
    c.insert(
        key("ready"),
        CacheEntry::Ready(RenderedMath {
            id: 1,
            pixels: Pixels::new(),
            width_pt: 10.0,
            height_pt: 10.0,
            baseline_pt: 8.0,
            margin_pt: 1.0,
            byte_len: 512,
        }),
    );
    c.insert(key("pending"), CacheEntry::Pending);
    c.insert(key("failed-1"), CacheEntry::Failed);
    c.insert(key("failed-2"), CacheEntry::Failed);
    c.insert(key("timed-out"), CacheEntry::TimedOut);

    assert!(c.clear_failed());
    assert!(!c.clear_failed());
    assert!(c.entries.contains_key(&key("ready")));
    assert!(c.entries.contains_key(&key("pending")));
    assert!(!c.entries.contains_key(&key("failed-1")));
    assert!(!c.entries.contains_key(&key("failed-2")));
    assert!(!c.entries.contains_key(&key("timed-out")));
    assert_eq!(c.lru_keys().len(), c.entries.len());
}

#[test]
fn take_bitmaps_drops_ready_and_timed_out_while_retaining_pending_and_failed() {
    let mut c = MathCache::default();
    c.insert(
        key("ready"),
        CacheEntry::Ready(RenderedMath {
            id: 1,
            pixels: Pixels::new(),
            width_pt: 10.0,
            height_pt: 10.0,
            baseline_pt: 8.0,
            margin_pt: 1.0,
            byte_len: 512,
        }),
    );
    c.insert(key("pending"), CacheEntry::Pending);
    c.insert(key("failed"), CacheEntry::Failed);
    c.insert(key("timed-out"), CacheEntry::TimedOut);

    let (dropped, cleared_timed_out) = c.take_bitmaps();
    assert_eq!(dropped.len(), 1);
    assert!(cleared_timed_out);
    assert!(!c.entries.contains_key(&key("ready")));
    assert!(!c.entries.contains_key(&key("timed-out")));
    assert!(c.entries.contains_key(&key("pending")));
    assert!(c.entries.contains_key(&key("failed")));
    assert_eq!(c.lru_keys().len(), c.entries.len());

    let (dropped2, cleared_timed_out2) = c.take_bitmaps();
    assert!(dropped2.is_empty());
    assert!(!cleared_timed_out2);
}

#[test]
fn base_url_epoch_invalidates_memoized_fallback_and_unseen_rows() {
    const SRC_RECOVER: &str = "__test_base_url_epoch_recover__";

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Row built while assets were failed: no pending math recorded (`waiting` is empty).
    collect("fallback-row-epoch", || ());
    let v0 = version_with_epoch("fallback-row-epoch", 0);
    assert_eq!(v0, 0);

    // Bumping the base-URL epoch moves the row's version even though `waiting` is empty.
    let v1 = version_with_epoch("fallback-row-epoch", 1);
    let v2 = version_with_epoch("fallback-row-epoch", 2);
    assert_ne!(v1, v0);
    assert_ne!(v2, v1);

    // Rows never collected yet still observe epoch transitions.
    assert_eq!(version_with_epoch("unseen-row-epoch", 0), 0);
    assert_ne!(version_with_epoch("unseen-row-epoch", 1), 0);

    // After recovery rebuilds and records a pending render, completion advances the version again.
    let seen = cache().lock().unwrap().finished.get(SRC_RECOVER, true);
    collect("fallback-row-epoch", || {
        COLLECTING.with_borrow_mut(|stack| {
            stack.last_mut().unwrap().push((src_key(SRC_RECOVER, true), seen));
        });
    });
    assert_eq!(version_with_epoch("fallback-row-epoch", 1), v1);
    cache().lock().unwrap().finished.record(src_key(SRC_RECOVER, true));
    let v_done = version_with_epoch("fallback-row-epoch", 1);
    assert_ne!(v_done, v1);
    assert_ne!(v_done, v0);
    assert_ne!(v_done, v2);
}

#[test]
fn math_key_separates_inline_and_display_without_prefix_alloc() {
    let mut c = MathCache::default();
    let inline = BorrowedMathKey::new("x^2", false, 14.0, Color::WHITE, 2.0).expect("valid key");
    let display = BorrowedMathKey::new("x^2", true, 14.0, Color::WHITE, 2.0).expect("valid key");
    let inline_owned = inline.to_owned_key();
    let display_owned = display.to_owned_key();
    assert_ne!(inline_owned, display_owned);
    assert_eq!(inline_owned.ratex_tex().as_ref(), "\\textstyle x^2");
    assert_eq!(display_owned.ratex_tex().as_ref(), "x^2");

    let mk = |id| RenderedMath {
        id,
        pixels: Pixels::new(),
        width_pt: 12.0,
        height_pt: 12.0,
        baseline_pt: 9.0,
        margin_pt: 2.0,
        byte_len: 64,
    };
    c.insert(inline_owned, CacheEntry::Ready(mk(1)));
    assert!(matches!(c.hit_borrowed(&inline, 1), Some(MathStatus::Ready(r)) if r.id == 1));
    assert!(c.hit_borrowed(&display, 1).is_none());

    c.insert(display_owned, CacheEntry::Ready(mk(2)));
    assert!(matches!(c.hit_borrowed(&display, 1), Some(MathStatus::Ready(r)) if r.id == 2));
}

#[test]
fn ready_inline_math_does_not_mark_display_ready_or_hide_from_find() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mk = |id| RenderedMath {
        id,
        pixels: Pixels::new(),
        width_pt: 12.0,
        height_pt: 12.0,
        baseline_pt: 9.0,
        margin_pt: 2.0,
        byte_len: 64,
    };

    // Unit MathCache: inline readiness is independent of display readiness, including eviction.
    let mut c = MathCache::default();
    let inline_key = BorrowedMathKey::new("x^2", false, 14.0, Color::WHITE, 2.0).expect("valid key").to_owned_key();
    let display_key = BorrowedMathKey::new("x^2", true, 14.0, Color::WHITE, 2.0).expect("valid key").to_owned_key();
    c.insert(inline_key.clone(), CacheEntry::Ready(mk(1)));
    assert!(c.is_rendered_styled("x^2", false));
    assert!(!c.is_rendered_styled("x^2", true), "ready inline $x^2$ must not mark display $$x^2$$ ready");

    c.insert(display_key.clone(), CacheEntry::Ready(mk(2)));
    assert!(c.is_rendered_styled("x^2", false));
    assert!(c.is_rendered_styled("x^2", true));

    // Evicting/removing inline keeps display ready; removing display clears display readiness.
    c.remove_entry(&inline_key);
    assert!(!c.is_rendered_styled("x^2", false));
    assert!(c.is_rendered_styled("x^2", true));
    c.remove_entry(&display_key);
    assert!(!c.is_rendered_styled("x^2", true));

    // Global cache + Markdown::find integration: ready inline `$x$` does NOT hide a pending/failed
    // fenced `math` block with the same TeX source from conversation search.
    const UNIQUE_TEX: &str = "alpha_inline_vs_display_8078";
    let g_inline = BorrowedMathKey::new(UNIQUE_TEX, false, 14.0, Color::WHITE, 2.0).expect("valid key").to_owned_key();
    let g_display = BorrowedMathKey::new(UNIQUE_TEX, true, 14.0, Color::WHITE, 2.0).expect("valid key").to_owned_key();
    cache().lock().unwrap().insert(g_inline.clone(), CacheEntry::Ready(mk(10)));
    assert!(is_rendered_inline(UNIQUE_TEX));
    assert!(!is_rendered(UNIQUE_TEX), "display is_rendered must stay false when only inline is ready");

    #[cfg(feature = "markdown")]
    {
        let doc = format!("```math\n{UNIQUE_TEX}\n```\n");
        let hits = crate::Markdown::find(&doc, UNIQUE_TEX, crate::markdown::Case::Insensitive);
        assert_eq!(hits.len(), 1, "unrendered display fence must remain searchable when only inline is ready");

        cache().lock().unwrap().insert(g_display.clone(), CacheEntry::Ready(mk(11)));
        assert!(is_rendered(UNIQUE_TEX));
        let hits_after = crate::Markdown::find(&doc, UNIQUE_TEX, crate::markdown::Case::Insensitive);
        assert!(hits_after.is_empty(), "rendered display fence should be skipped by Markdown::find");
        cache().lock().unwrap().remove_entry(&g_display);
    }
    cache().lock().unwrap().remove_entry(&g_inline);
}

#[test]
fn finished_and_row_tracking_separate_inline_and_display_styles() {
    const SRC: &str = "__test_8078_style_dep_isolation__";
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let seen_display = cache().lock().unwrap().finished.get(SRC, true);
    let seen_inline = cache().lock().unwrap().finished.get(SRC, false);

    collect("row-display-8078", || {
        COLLECTING.with_borrow_mut(|stack| {
            stack.last_mut().unwrap().push((src_key(SRC, true), seen_display));
        });
    });
    collect("row-inline-8078", || {
        COLLECTING.with_borrow_mut(|stack| {
            stack.last_mut().unwrap().push((src_key(SRC, false), seen_inline));
        });
    });
    assert_eq!(version("row-display-8078"), 0);
    assert_eq!(version("row-inline-8078"), 0);

    // Inline completion must advance ONLY the inline row, not the display row.
    cache().lock().unwrap().finished.record(src_key(SRC, false));
    assert_eq!(version("row-inline-8078"), 1);
    assert_eq!(version("row-display-8078"), 0, "inline completion must not invalidate display row");

    // Display completion must advance ONLY the display row, not re-advance the inline row.
    cache().lock().unwrap().finished.record(src_key(SRC, true));
    assert_eq!(version("row-display-8078"), 1);
    assert_eq!(version("row-inline-8078"), 1, "display completion must not invalidate inline row");
}

#[test]
fn extend_waiting_caps_per_row_entries_and_bytes_and_invalidates_conservatively() {
    use super::collect::{MAX_WAITING_BYTES_PER_ROW, MAX_WAITING_PER_ROW};

    let mut rows = Rows::with_limit(8);

    // Deduplication retains the earliest finish count without duplicating entries.
    rows.extend_waiting(1, "dedup", vec![(src_key("a", false), 5), (src_key("c", false), 2)], 10);
    rows.extend_waiting(1, "dedup", vec![(src_key("a", false), 9), (src_key("b", false), 4)], 10);
    rows.extend_waiting(1, "dedup", vec![(src_key("a", false), 1)], 10);
    assert_eq!(rows.waiting_len(1, "dedup"), 3);
    assert!(!rows.is_overflowed(1, "dedup"));
    assert_eq!(
        rows.version_with_gen(1, "dedup", 10, |w| {
            assert_eq!(
                w.iter().map(|(k, s)| (k.src.as_ref(), *s)).collect::<Vec<_>>(),
                vec![("a", 1), ("b", 4), ("c", 2)],
            );
            false
        }),
        0,
    );

    // Count cap: up to MAX_WAITING_PER_ROW stays exact; one more triggers overflow without growing.
    let exact: Vec<_> = (0..MAX_WAITING_PER_ROW).map(|i| (src_key(&format!("e{i:04}"), false), 0)).collect();
    rows.extend_waiting(1, "cap", exact, 10);
    assert_eq!(rows.waiting_len(1, "cap"), MAX_WAITING_PER_ROW);
    assert!(!rows.is_overflowed(1, "cap"));

    rows.extend_waiting(1, "cap", vec![(src_key("overflow-item", false), 0)], 10);
    assert_eq!(rows.waiting_len(1, "cap"), MAX_WAITING_PER_ROW);
    assert!(rows.is_overflowed(1, "cap"));
    assert_eq!(rows.version_with_gen(1, "cap", 10, |_| false), 0);
    assert_eq!(rows.version_with_gen(1, "cap", 11, |_| false), 1, "completion past cap advances conservatively");
    assert_eq!(rows.version_with_gen(1, "cap", 11, |_| false), 1, "same generation does not re-advance");

    // Eager set_waiting clears overflow back to exact tracking.
    rows.set_waiting(1, "cap", Vec::new());
    assert!(!rows.is_overflowed(1, "cap"));
    assert_eq!(rows.version_with_gen(1, "cap", 12, |_| unreachable!("empty exact row skips advance")), 1);

    // Mid-build completion (start_gen < cur_gen at overflow time) still triggers invalidation.
    let batch: Vec<_> = (0..MAX_WAITING_PER_ROW + 2).map(|i| (src_key(&format!("m{i:04}"), false), 0)).collect();
    rows.extend_waiting(1, "race", batch, 20);
    assert!(rows.is_overflowed(1, "race"));
    assert_eq!(rows.waiting_len(1, "race"), MAX_WAITING_PER_ROW);
    assert_eq!(rows.version_with_gen(1, "race", 21, |_| false), 1);

    // Byte cap: triggers overflow before exceeding MAX_WAITING_BYTES_PER_ROW.
    let chunk = "x".repeat(MAX_WAITING_BYTES_PER_ROW / 4 + 1);
    for i in 0..5 {
        let s = format!("{i}{chunk}");
        rows.extend_waiting(1, "bytes", vec![(src_key(&s, false), 0)], 30);
    }
    assert!(rows.is_overflowed(1, "bytes"));
    assert!(rows.waiting_len(1, "bytes") < 5);
    assert_eq!(rows.version_with_gen(1, "bytes", 31, |_| false), 1);
}

#[test]
fn overflow_transition_preserves_earliest_pending_generation() {
    use super::collect::MAX_WAITING_PER_ROW;

    let mut rows = Rows::with_limit(8);
    let fill = |prefix: &str, count: usize| -> Vec<_> {
        (0..count).map(|i| (src_key(&format!("{prefix}{i:04}"), false), 0)).collect()
    };

    // 1. Sibling 1 records A at gen=10, A finishes (gen=11), sibling 2 overflows at start_gen=11:
    //    version_with_gen must advance immediately at gen=11 without waiting for gen=12.
    rows.set_waiting_at(1, "sib", Vec::new(), 10);
    rows.extend_waiting(1, "sib", vec![(src_key("a_first", false), 0)], 10);
    rows.extend_waiting(1, "sib", fill("s", MAX_WAITING_PER_ROW), 11);
    assert!(rows.is_overflowed(1, "sib"));
    assert_eq!(rows.waiting_len(1, "sib"), MAX_WAITING_PER_ROW);
    assert_eq!(rows.version_with_gen(1, "sib", 11, |_| false), 1);
    assert_eq!(rows.version_with_gen(1, "sib", 11, |_| false), 1);

    // 2. Eager collect records E at gen=9, E finishes (gen=10), deferred sibling overflows at gen=10.
    rows.set_waiting_at(1, "eager", vec![(src_key("e_first", false), 0)], 9);
    rows.extend_waiting(1, "eager", fill("e", MAX_WAITING_PER_ROW), 10);
    assert!(rows.is_overflowed(1, "eager"));
    assert_eq!(rows.version_with_gen(1, "eager", 10, |_| false), 1);

    // 3. An empty eager collect at gen=9 does not pin waiting_gen when overflow happens at gen=100.
    rows.set_waiting_at(1, "fresh", Vec::new(), 9);
    rows.extend_waiting(1, "fresh", fill("f", MAX_WAITING_PER_ROW + 1), 100);
    assert!(rows.is_overflowed(1, "fresh"));
    assert_eq!(rows.version_with_gen(1, "fresh", 100, |_| false), 0);
    assert_eq!(rows.version_with_gen(1, "fresh", 101, |_| false), 1);
}
