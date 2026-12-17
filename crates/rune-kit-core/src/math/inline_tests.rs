use super::*;

#[test]
fn inline_delimiters_pick_text_or_display_style() {
    assert_eq!(inline_tex("$e^x$"), Some(("e^x", false)));
    assert_eq!(inline_tex("\\( z_i \\)"), Some(("z_i", false)));
    assert_eq!(inline_tex("$$\\frac{a}{b}$$"), Some(("\\frac{a}{b}", true)));
    assert_eq!(inline_tex("\\[ E = mc^2 \\]"), Some(("E = mc^2", true)));
    assert_eq!(inline_tex("\\[E = mc^2\\]"), Some(("E = mc^2", true)));
    assert_eq!(inline_tex("\\[ \\]"), None);
    assert_eq!(inline_tex("\\[\\]"), None);
    assert_eq!(inline_tex("$ $"), None);
    assert_eq!(inline_tex("e^x"), None);
}

#[test]
fn documents_with_any_delimiter_may_have_math() {
    assert!(may_have_math("costs $e^x$"));
    assert!(may_have_math("a \\(x\\) b"));
    assert!(may_have_math("\\[x\\]"));
    assert!(may_have_math("~~~math\nx\n~~~"));
    assert!(!may_have_math("plain text, no math"));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn raster(tex: &str) -> raster::Rasterized {
    let bytes = eval_wire_for_proof(tex).expect("renders");
    let dl = wire::decode(&bytes).expect("decodes");
    raster::rasterize(&dl, 14.0, Color::WHITE, 2.0).expect("rasterizes")
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn inline_math_stands_on_a_baseline_inside_its_bitmap_and_text_style_is_shorter() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for tex in ["\\textstyle e^x", "\\textstyle z_i", "\\textstyle \\frac{e^{z_i}}{\\sum_j e^{z_j}}"] {
        let r = raster(tex);
        assert!(r.baseline_pt > r.margin_pt && r.baseline_pt < r.height_pt - r.margin_pt, "{tex}: {} in {}", r.baseline_pt, r.height_pt);
    }
    // A subscript hangs below the baseline; a superscript doesn't.
    let sub = raster("\\textstyle z_i");
    let sup = raster("\\textstyle e^x");
    assert!(sub.height_pt - sub.baseline_pt > sup.height_pt - sup.baseline_pt);
    let text = raster("\\textstyle \\frac{a}{b}");
    let display = raster("\\frac{a}{b}");
    assert!(text.height_pt < display.height_pt, "{} vs {}", text.height_pt, display.height_pt);
}

#[test]
fn cache_key_matches_katex_em_clamp_domain_without_small_size_collision() {
    let owned = |body_pt: f32, scale: f32| {
        BorrowedMathKey::new("x^2", true, body_pt, Color::WHITE, scale).expect("valid key").to_owned_key()
    };
    let bits = |body_pt: f32, ink: Color, scale: f32| {
        raster::resolve_params(body_pt, ink, scale).map(|(em, rgba, s)| (em.to_bits(), rgba, s.to_bits()))
    };

    // 6.7 * 1.21 = 8.107 and 8.0 * 1.21 = 9.68 both lie inside [8.0, 72.0] and must not collide.
    assert_ne!(owned(6.7, 1.0), owned(8.0, 1.0));
    assert_eq!(bits(6.7, Color::WHITE, 1.0), Some(((6.7_f32 * 1.21).to_bits(), [255, 255, 255, 255], 1.0_f32.to_bits())));

    // Sizes whose scaled KaTeX `1.21em` sits at or below 8.0 share the lower clamp key.
    assert_eq!(owned(4.0, 1.0), owned(6.0, 1.0));

    // Sizes whose scaled KaTeX `1.21em` reaches or exceeds 72.0 share the upper clamp key.
    assert_eq!(owned(60.0, 1.0), owned(72.0, 1.0));
    assert_eq!(owned(72.0, 1.0), owned(f32::MAX, 1.0));
    assert_ne!(owned(59.0, 1.0), owned(60.0, 1.0));

    // Scale clamps to [0.5, 3.0] and finite out-of-range ink channels clamp to [0, 255].
    assert_eq!(owned(14.0, 0.25), owned(14.0, 0.5));
    assert_eq!(owned(14.0, 3.0), owned(14.0, 6.0));
    assert_ne!(owned(14.0, 1.0), owned(14.0, 2.0));
    let clamped_ink = Color { r: -0.5, g: 1.5, b: 0.5, a: 2.0 };
    assert_eq!(
        bits(14.0, clamped_ink, 0.1),
        Some(((14.0_f32 * 1.21).to_bits(), [0, 255, 128, 255], 0.5_f32.to_bits())),
    );
}

#[test]
fn non_finite_or_non_positive_params_fail_synchronously_without_spawning_worker() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    hibernate_worker_for_test();

    const BAD_TEX: &str = "__test_invalid_math_params_never_enqueued__";
    const BAD_INLINE: &str = "$__test_invalid_math_params_never_enqueued__$";
    let bad_floats = [0.0_f32, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    let bad_channels = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];

    let check = |body_pt: f32, ink: Color, scale: f32| {
        assert!(raster::resolve_params(body_pt, ink, scale).is_none());
        assert!(BorrowedMathKey::new(BAD_TEX, true, body_pt, ink, scale).is_none());
        assert!(matches!(poll_or_enqueue(BAD_TEX, body_pt, ink, scale), MathStatus::Failed));
        assert!(matches!(poll_inline(BAD_INLINE, body_pt, ink, scale), MathStatus::Failed));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        warm_inline_for_test(BAD_INLINE, body_pt, ink, scale);
    };

    for v in bad_floats {
        check(v, Color::WHITE, 1.0);
        check(14.0, Color::WHITE, v);
    }
    for c in bad_channels {
        check(14.0, Color { r: c, g: 1.0, b: 1.0, a: 1.0 }, 1.0);
        check(14.0, Color { r: 1.0, g: c, b: 1.0, a: 1.0 }, 1.0);
        check(14.0, Color { r: 1.0, g: 1.0, b: c, a: 1.0 }, 1.0);
        check(14.0, Color { r: 1.0, g: 1.0, b: 1.0, a: c }, 1.0);
    }

    if let Some(c) = CACHE.get() {
        let guard = c.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!guard.entries.keys().any(|k| k.src.as_ref() == BAD_TEX));
        assert!(!guard.waiting.iter().any(|w| w.key.src.as_ref() == BAD_TEX));
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert_eq!(raster::font_store_bytes(), 0);
}

#[test]
fn dropping_last_active_client_releases_cached_bitmaps_while_active_sibling_retains_them() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    const DROP_TEX: &str = "__test_client_drop_releases_bitmap__";
    let key = MathKey::new(DROP_TEX, 14.0, Color::WHITE, 2.0);
    let mk = || RenderedMath {
        id: 1,
        pixels: Pixels::new(),
        width_pt: 12.0,
        height_pt: 12.0,
        baseline_pt: 9.0,
        margin_pt: 2.0,
        byte_len: 64,
    };

    if let Ok(mut list) = CLIENTS.lock() {
        list.retain(|c| c.strong_count() > 0);
    }

    let c1 = Client::default();
    let c2 = Client::default();
    let waker_probe = Arc::new(AtomicU64::new(0));
    let probe_clone = Arc::clone(&waker_probe);
    c1.set_waker(Arc::new(move || {
        probe_clone.fetch_add(1, Ordering::Relaxed);
    }));
    // Hold a temporary `Arc<ClientState>` as `notify_clients` does while dropping `c1`.
    let state1 = Arc::clone(&c1.0);
    assert_eq!(Arc::strong_count(&waker_probe), 2);

    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), CacheEntry::Ready(mk()));
    assert!(is_rendered(DROP_TEX));

    drop(c1);
    assert_eq!(Arc::strong_count(&waker_probe), 1, "dropping Client must clear its waker even while state is upgraded");
    assert!(state1.resting.load(Ordering::Relaxed));
    assert!(is_rendered(DROP_TEX), "active sibling must retain cached bitmaps");
    drop(state1);

    drop(c2);
    assert!(!is_rendered(DROP_TEX), "dropping last active Client must release cached bitmaps");
    assert!(!cache().lock().unwrap_or_else(|e| e.into_inner()).entries.contains_key(&key));
    assert_eq!(
        CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).len(),
        1,
        "dead Weak ref from c1 must be pruned during c2's drop-triggered rest",
    );

    // Dropping the sole active client when another sibling is already resting also releases bitmaps.
    let resting = Client::default();
    let active = Client::default();
    resting.rest();
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key, CacheEntry::Ready(mk()));
    assert!(is_rendered(DROP_TEX));
    drop(active);
    assert!(!is_rendered(DROP_TEX), "dropping active Client with only resting siblings must release bitmaps");
    drop(resting);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert_eq!(raster::font_store_bytes(), 0);
}

#[test]
fn late_finish_job_after_last_client_drops_does_not_repopulate_cache() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    const LATE_TEX: &str = "__test_late_finish_after_drop__";
    let key = MathKey::new(LATE_TEX, 14.0, Color::WHITE, 2.0);
    let mk_raster = || raster::Rasterized {
        pixels: Pixels::new(),
        width_pt: 12.0,
        height_pt: 12.0,
        baseline_pt: 9.0,
        margin_pt: 2.0,
        byte_len: 64,
    };

    let client = Client::default();
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), CacheEntry::Pending);
    drop(client);

    finish_job(key.clone(), Some(mk_raster()));
    assert!(!is_rendered(LATE_TEX), "late finish_job after last Client drops must not store a Ready bitmap");
    assert!(
        !cache().lock().unwrap_or_else(|e| e.into_inner()).entries.contains_key(&key),
        "discarded late finish_job must not leave a stale Pending entry behind",
    );

    let resting = Client::default();
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), CacheEntry::Pending);
    resting.rest();
    finish_job(key.clone(), Some(mk_raster()));
    assert!(!is_rendered(LATE_TEX), "late finish_job while all Clients rest must not store a Ready bitmap");

    resting.hold();
    finish_job(key, Some(mk_raster()));
    assert!(is_rendered(LATE_TEX), "finish_job must populate the cache once a Client resumes");
    drop(resting);
    assert!(!is_rendered(LATE_TEX));
}

#[test]
fn polling_while_resting_does_not_let_late_finish_job_repopulate_cache() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    const PENDING_TEX: &str = "__test_late_pending_after_rest_poll__";
    const FAILED_TEX: &str = "__test_cached_fail_after_rest_poll__";
    const UNRELATED_TEX: &str = "__test_unrelated_miss_after_rest_poll__";
    let pending_key = MathKey::new(PENDING_TEX, 14.0, Color::WHITE, 2.0);
    let failed_key = MathKey::new(FAILED_TEX, 14.0, Color::WHITE, 2.0);
    let unrelated_key = MathKey::new(UNRELATED_TEX, 14.0, Color::WHITE, 2.0);
    let mk_raster = || raster::Rasterized {
        pixels: Pixels::new(),
        width_pt: 12.0,
        height_pt: 12.0,
        baseline_pt: 9.0,
        margin_pt: 2.0,
        byte_len: 64,
    };

    let client = Client::default();
    {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(pending_key.clone(), CacheEntry::Pending);
        guard.insert(failed_key.clone(), CacheEntry::Failed);
    }
    drop(client);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    hibernate_worker_for_test();

    // Polling a cached failure, the pending key, or an unrelated formula must keep resting intact.
    assert!(matches!(poll_or_enqueue(FAILED_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Failed));
    assert!(matches!(poll_or_enqueue(PENDING_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Pending));
    assert!(matches!(poll_or_enqueue(UNRELATED_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Pending));

    finish_job(pending_key.clone(), Some(mk_raster()));
    assert!(!is_rendered(PENDING_TEX), "polling after last Client drops must not let late finish_job repopulate CACHE");
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(!guard.entries.contains_key(&pending_key), "discarded pending entry must be removed");
        assert!(!guard.entries.contains_key(&unrelated_key), "resting miss must not insert a Pending entry");
        assert!(!guard.waiting.iter().any(|w| w.key == unrelated_key), "resting miss must not queue Waiting work");
    }

    let resting = Client::default();
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(pending_key.clone(), CacheEntry::Pending);
    resting.rest();
    assert!(matches!(poll_or_enqueue(FAILED_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Failed));
    finish_job(pending_key, Some(mk_raster()));
    assert!(!is_rendered(PENDING_TEX), "polling a cached failure while resting must not let late finish_job repopulate CACHE");

    cache().lock().unwrap_or_else(|e| e.into_inner()).remove_entry(&failed_key);
    drop(resting);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert_eq!(raster::font_store_bytes(), 0);
}

#[test]
fn resuming_from_rest_advances_pending_row_version_and_schedules_miss() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    const ROW_HOLD: &str = "__test_rest_resume_hold_row__";
    const ROW_SETTLED: &str = "__test_rest_resume_settled_row__";
    const ROW_DEFAULT: &str = "__test_rest_resume_default_row__";
    const HOLD_TEX: &str = "m_1 + 19";
    const DEFAULT_TEX: &str = "m_2 + 23";
    let hold_key = MathKey::new(HOLD_TEX, 14.0, Color::WHITE, 2.0);
    let default_key = MathKey::new(DEFAULT_TEX, 14.0, Color::WHITE, 2.0);
    let prior_fail_key = MathKey::new(HOLD_TEX, 14.0, Color::WHITE, 1.0);

    // Retain a `Failed` sibling in `finished.by_src` across `rest()` so resume must invalidate
    // sources whose `seen` count came from `by_src`, not only from `floor`.
    let client = Client::default();
    let wakes = Arc::new(AtomicU64::new(0));
    let wakes_cb = Arc::clone(&wakes);
    client.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    let _ = client.changed();
    {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.remove_entry(&hold_key);
        guard.remove_entry(&default_key);
        guard.insert(prior_fail_key.clone(), CacheEntry::Failed);
        guard.finished.record(prior_fail_key.src_key());
    }
    client.rest();
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    hibernate_worker_for_test();
    let wakes_before = wakes.load(Ordering::Relaxed);

    collect(ROW_SETTLED, || ());
    let settled_v0 = version(ROW_SETTLED);
    assert!(matches!(
        collect(ROW_HOLD, || poll_or_enqueue(HOLD_TEX, 14.0, Color::WHITE, 2.0)),
        MathStatus::Pending,
    ));
    let hold_v0 = version(ROW_HOLD);
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(!guard.entries.contains_key(&hold_key), "resting miss must not insert a Pending entry");
        assert!(!guard.waiting.iter().any(|w| w.key == hold_key), "resting miss must not queue work");
    }

    client.hold();
    assert!(wakes.load(Ordering::Relaxed) > wakes_before, "hold() must wake client on resume");
    assert!(client.changed(), "hold() must report changed() once on resume");
    assert!(!client.changed());
    client.hold();
    assert!(!client.changed(), "hold() while already active must not spuriously notify");
    let hold_v1 = version(ROW_HOLD);
    assert_ne!(hold_v1, hold_v0, "hold() must advance version for rows awaiting a resting miss");
    assert_eq!(version(ROW_HOLD), hold_v1, "version must advance only once until another event");
    assert_eq!(version(ROW_SETTLED), settled_v0, "hold() must not invalidate settled rows");

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        assert!(matches!(
            collect(ROW_HOLD, || poll_or_enqueue(HOLD_TEX, 14.0, Color::WHITE, 2.0)),
            MathStatus::Pending,
        ));
        assert!(
            cache().lock().unwrap_or_else(|e| e.into_inner()).entries.contains_key(&hold_key),
            "re-poll after hold() must schedule the entry",
        );
        let deadline = rune::time::now() + std::time::Duration::from_secs(5);
        while !is_rendered(HOLD_TEX) && rune::time::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(is_rendered(HOLD_TEX), "re-poll after hold() must resolve to a Ready bitmap");
        assert_ne!(version(ROW_HOLD), hold_v1, "finishing the scheduled render must advance version");
        assert!(matches!(poll_or_enqueue(HOLD_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Ready(_)));
        hibernate_worker_for_test();
    }

    drop(client);
    assert!(matches!(
        collect(ROW_DEFAULT, || poll_or_enqueue(DEFAULT_TEX, 14.0, Color::WHITE, 2.0)),
        MathStatus::Pending,
    ));
    let def_v0 = version(ROW_DEFAULT);
    assert!(!cache().lock().unwrap_or_else(|e| e.into_inner()).entries.contains_key(&default_key));
    let next = Client::default();
    assert!(next.changed(), "Client::default() resuming from rest must report changed() once");
    assert!(!next.changed());
    assert_ne!(version(ROW_DEFAULT), def_v0, "Client::default() must advance pending row version");

    cache().lock().unwrap_or_else(|e| e.into_inner()).remove_entry(&prior_fail_key);
    drop(next);
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert_eq!(raster::font_store_bytes(), 0);
}
