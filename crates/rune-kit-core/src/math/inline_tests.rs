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

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn gpu_only_math_releases_cpu_bytes_and_reloads_on_invalidate_second_atlas_and_resume() {
    use rune::image::pixels::{Backing, ImageAtlas};

    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let client = Client::default();
    let tex = r"\int_0^\infty e^{-x^2}\,dx";
    warm_inline_for_test(&format!("$${tex}$$"), 14.0, Color::WHITE, 2.0);

    let MathStatus::Ready(rendered) = poll_or_enqueue(tex, 14.0, Color::WHITE, 2.0) else {
        panic!("warmed math formula must be Ready");
    };
    let (w, h, orig_rgba) = rendered.pixels.to_rgba().expect("CPU bytes resident before GPU upload");
    let orig_sig = rendered.pixels.signature();
    assert_eq!(rendered.pixels.size(), (w, h));
    assert_eq!(orig_rgba.len(), rendered.byte_len);

    let wait_resident = |px: &Pixels| {
        let deadline = rune::time::now() + std::time::Duration::from_secs(5);
        while px.with_rgba(|_, _, _| ()).is_none() && rune::time::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(px.with_rgba(|_, _, _| ()).is_some(), "timed out waiting for math GPU-only reload");
    };

    // 1. Initial GPU upload drops CPU RGBA8 bytes while preserving dimensions.
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&rendered.pixels, [w as f32, h as f32]).expect("places math bitmap");
    let mut uploaded = None;
    atlas.drain_page_uploads(placed.page, false, |_, _, uw, uh, bytes| uploaded = Some((uw, uh, bytes.len())));
    assert_eq!(uploaded, Some((w, h, orig_rgba.len())));
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none(), "GPU upload must release CPU bytes");
    assert_eq!(rendered.pixels.size(), (w, h));
    assert!(!rendered.pixels.needs_reload());
    atlas.end_frame();

    // 2. Atlas invalidation (device loss) triggers async lazy reload with identical RGBA8 bytes
    //    and preserves generation so unaffected atlases stay valid.
    atlas.invalidate();
    wait_resident(&rendered.pixels);
    assert_eq!(rendered.pixels.to_rgba(), Some((w, h, orig_rgba.clone())));
    assert_eq!(rendered.pixels.signature(), orig_sig, "restore_gpu_only must preserve generation");
    assert!(!rendered.pixels.needs_reload());
    atlas.drain_page_uploads(placed.page, true, |_, _, _, _, _| {});
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none(), "re-upload must release CPU bytes again");

    // 3. Second window atlas cache miss reloads cleanly without bumping generation; after atlas2
    //    releases CPU bytes, revisiting atlas1 hits its existing slot with zero extra reloads.
    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    assert!(atlas2.place(&rendered.pixels, [w as f32, h as f32]).is_none());
    wait_resident(&rendered.pixels);
    assert_eq!(rendered.pixels.to_rgba(), Some((w, h, orig_rgba.clone())));
    assert_eq!(rendered.pixels.signature(), orig_sig);
    assert!(atlas.all_shown_current(), "atlas1 slot must remain valid across atlas2 reload");
    let placed2 = atlas2.place(&rendered.pixels, [w as f32, h as f32]).expect("places reloaded bitmap");
    atlas2.drain_page_uploads(placed2.page, false, |_, _, _, _, _| {});
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none());

    hibernate_worker_for_test();
    assert_eq!(raster::font_store_bytes(), 0);
    let placed_again = atlas.place(&rendered.pixels, [w as f32, h as f32]).expect("atlas1 hits existing slot");
    assert_eq!(placed_again, placed);
    assert!(!rendered.pixels.needs_reload(), "atlas1 revisit must not trigger a reload");
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none());
    assert_eq!(raster::font_store_bytes(), 0, "atlas1 revisit must not wake worker or inflate fonts");

    // 4. Eviction while all clients rest defers without waking the worker or inflating fonts, then
    //    reloads once a client resumes via `hold()`.
    client.rest();
    hibernate_worker_for_test();
    assert_eq!(raster::font_store_bytes(), 0);
    atlas2.invalidate();
    assert!(rendered.pixels.needs_reload());
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none());
    assert_eq!(raster::font_store_bytes(), 0, "reload while resting must not inflate fonts");
    assert!(
        cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiting_reloads
            .iter()
            .any(|job| Arc::ptr_eq(&job.target.source, &rendered.pixels.source)),
        "evicted live handle while resting must queue in waiting_reloads",
    );

    client.hold();
    wait_resident(&rendered.pixels);
    assert_eq!(rendered.pixels.to_rgba(), Some((w, h, orig_rgba)));
    assert!(cache().lock().unwrap_or_else(|e| e.into_inner()).waiting_reloads.is_empty());

    drop(rendered);
    drop(client);
    hibernate_worker_for_test();
    assert_eq!(raster::font_store_bytes(), 0);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn gpu_only_math_skips_when_reload_key_meets_or_exceeds_bitmap_bytes() {
    use rune::image::pixels::{Backing, ImageAtlas};

    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let long_src = "x".repeat(128);
    let key = MathKey::new(&long_src, 8.0, Color::WHITE, 0.5);
    let tiny_dl = wire::DisplayList { width: 0.1, height: 0.1, depth: 0.0, items: Vec::new() };
    let tiny = raster::rasterize_with_reload(&tiny_dl, 8.0, Color::WHITE, 0.5, &key).expect("tiny raster");
    assert!(raster::reload_retained_bytes(&key) >= tiny.byte_len);

    let (w, h) = tiny.pixels.size();
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&tiny.pixels, [w as f32, h as f32]).expect("places tiny bitmap");
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert!(
        tiny.pixels.with_rgba(|_, _, _| ()).is_some(),
        "tiny bitmap smaller than reload key must retain CPU RGBA8 backing",
    );
    assert!(!tiny.pixels.needs_reload());

    let wide_key = MathKey::new("x", 14.0, Color::WHITE, 2.0);
    let wide_dl = wire::DisplayList { width: 10.0, height: 2.0, depth: 0.0, items: Vec::new() };
    let wide = raster::rasterize_with_reload(&wide_dl, 14.0, Color::WHITE, 2.0, &wide_key).expect("wide raster");
    assert!(raster::reload_retained_bytes(&wide_key) < wide.byte_len);
    let (ww, wh) = wide.pixels.size();
    let placed_wide = atlas.place(&wide.pixels, [ww as f32, wh as f32]).expect("places wide bitmap");
    atlas.drain_page_uploads(placed_wide.page, false, |_, _, _, _, _| {});
    assert!(
        wide.pixels.with_rgba(|_, _, _| ()).is_none(),
        "bitmap larger than reload key must release CPU RGBA8 backing after GPU upload",
    );

    drop(wide);
    drop(tiny);
    drop(atlas);
    raster::clear_font_store();
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn gpu_only_math_reload_queue_overflow_rearms_live_handle_instead_of_wedging() {
    use rune::image::pixels::{Backing, ImageAtlas};

    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let client = Client::default();
    let tex = "x^2 + y^2 = r^2";
    warm_inline_for_test(&format!("$${tex}$$"), 14.0, Color::WHITE, 2.0);
    let MathStatus::Ready(rendered) = poll_or_enqueue(tex, 14.0, Color::WHITE, 2.0) else {
        panic!("warmed math formula must be Ready");
    };
    let (w, h, orig_rgba) = rendered.pixels.to_rgba().expect("resident before upload");

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&rendered.pixels, [w as f32, h as f32]).expect("places");
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none());

    // Enter rest and saturate `waiting_reloads` with `MAX_WAITING` live unpopulated handles.
    client.rest();
    hibernate_worker_for_test();
    let dummy_key = MathKey::new("d", 14.0, Color::WHITE, 1.0);
    let mut dummies = Vec::with_capacity(MAX_WAITING);
    {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.waiting_reloads.clear();
        for _ in 0..MAX_WAITING {
            let px = Pixels::new();
            guard.waiting_reloads.push_back(cache::WaitingReload {
                key: dummy_key.clone(),
                target: px.clone(),
                retries: 0,
            });
            dummies.push(px);
        }
    }

    // Overflowing the 1,025th live reload must re-arm the handle instead of leaving it wedged.
    atlas.invalidate();
    assert!(!rendered.pixels.needs_reload(), "overflowed handle must be re-armed");
    assert!(
        !cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .waiting_reloads
            .iter()
            .any(|job| Arc::ptr_eq(&job.target.source, &rendered.pixels.source)),
        "overflowed handle must not exceed MAX_WAITING",
    );

    // Dropping the saturated dummy owners lets the next placement prune them and enqueue cleanly.
    drop(dummies);
    assert!(atlas.place(&rendered.pixels, [w as f32, h as f32]).is_none());
    assert!(rendered.pixels.needs_reload(), "re-armed handle must fire on_reload on next place");
    assert_eq!(cache().lock().unwrap_or_else(|e| e.into_inner()).waiting_reloads.len(), 1);

    client.hold();
    let deadline = rune::time::now() + std::time::Duration::from_secs(5);
    while rendered.pixels.with_rgba(|_, _, _| ()).is_none() && rune::time::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rendered.pixels.to_rgba(), Some((w, h, orig_rgba)));
    assert!(cache().lock().unwrap_or_else(|e| e.into_inner()).waiting_reloads.is_empty());

    drop(rendered);
    drop(client);
    hibernate_worker_for_test();
    assert_eq!(raster::font_store_bytes(), 0);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn gpu_only_math_transient_reload_failure_retries_then_evicts_matching_entry_when_exhausted() {
    use rune::image::pixels::{Backing, ImageAtlas};

    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let client = Client::default();
    let tex = "a^2 + b^2 = c^2";
    let key = MathKey::new(tex, 14.0, Color::WHITE, 2.0);
    warm_inline_for_test(&format!("$${tex}$$"), 14.0, Color::WHITE, 2.0);
    let _ = client.changed();
    let MathStatus::Ready(rendered) = poll_or_enqueue(tex, 14.0, Color::WHITE, 2.0) else {
        panic!("warmed math formula must be Ready");
    };
    let (w, h, orig_rgba) = rendered.pixels.to_rgba().expect("resident before upload");

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&rendered.pixels, [w as f32, h as f32]).expect("places");
    atlas.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none());

    // 1. Transient failure queues one bounded retry (retries = 1) without tight-spinning immediately.
    cache::finish_reload(key.clone(), rendered.pixels.clone(), None, 0);
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none());
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        let queued = guard
            .waiting_reloads
            .iter()
            .find(|job| Arc::ptr_eq(&job.target.source, &rendered.pixels.source))
            .expect("transient failure must queue retry");
        assert_eq!(queued.retries, 1);
    }

    // Next `changed()` pumps the retry and recovers the exact RGBA8 bytes.
    assert!(client.changed(), "transient failure retry must wake clients");
    let deadline = rune::time::now() + std::time::Duration::from_secs(5);
    while rendered.pixels.with_rgba(|_, _, _| ()).is_none() && rune::time::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rendered.pixels.to_rgba(), Some((w, h, orig_rgba)));

    // 2. Exhausted retries do not re-queue, and evict only the matching stale `Ready` entry.
    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    let placed2 = atlas2.place(&rendered.pixels, [w as f32, h as f32]).expect("re-places");
    atlas2.drain_page_uploads(placed2.page, false, |_, _, _, _, _| {});
    assert!(rendered.pixels.with_rgba(|_, _, _| ()).is_none());

    cache::finish_reload(key.clone(), rendered.pixels.clone(), None, cache::MAX_RELOAD_RETRIES);
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(!guard.waiting_reloads.iter().any(|job| Arc::ptr_eq(&job.target.source, &rendered.pixels.source)));
        assert!(!guard.entries.contains_key(&key), "exhausted retry must evict matching stale Ready entry");
    }

    // Exhaustion on an older live handle must not evict a newer replacement `Ready` entry.
    let _keep_old = rendered.pixels.clone();
    warm_inline_for_test(&format!("$${tex}$$"), 14.0, Color::WHITE, 2.0);
    let MathStatus::Ready(replacement) = poll_or_enqueue(tex, 14.0, Color::WHITE, 2.0) else {
        panic!("replacement math formula must be Ready");
    };
    assert!(!Arc::ptr_eq(&replacement.pixels.source, &rendered.pixels.source));
    cache::finish_reload(key.clone(), rendered.pixels.clone(), None, cache::MAX_RELOAD_RETRIES);
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(
            guard.entries.get(&key).map(|c| &c.entry),
            Some(CacheEntry::Ready(r)) if Arc::ptr_eq(&r.pixels.source, &replacement.pixels.source)
        ));
    }

    drop(_keep_old);
    drop(replacement);
    drop(rendered);
    drop(client);
    hibernate_worker_for_test();
    assert_eq!(raster::font_store_bytes(), 0);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn deadline_timeout_retries_with_bounded_cap_and_clears_on_rest() {
    let _font_guard = raster::FONT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let client = Client::default();
    let _ = client.changed();

    // 1. Transient deadline timeout keeps entry Pending, queues retry (retries = 1), and wakes
    //    clients; next `changed()` pumps the retry and resolves to Ready.
    const RETRY_TEX: &str = "t_1^2 + 7";
    const ROW_RETRY: &str = "__test_timeout_retry_row__";
    let retry_key = MathKey::new(RETRY_TEX, 14.0, Color::WHITE, 2.0);
    {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.remove_entry(&retry_key);
        guard.insert(retry_key.clone(), CacheEntry::Pending);
    }
    assert!(matches!(
        collect(ROW_RETRY, || poll_or_enqueue(RETRY_TEX, 14.0, Color::WHITE, 2.0)),
        MathStatus::Pending,
    ));
    let retry_v0 = version(ROW_RETRY);

    finish_job_outcome(retry_key.clone(), 14.0, Color::WHITE, 2.0, RenderOutcome::TimedOut, 0);
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            matches!(guard.entries.get(&retry_key).map(|c| &c.entry), Some(CacheEntry::Pending)),
            "timed-out render below retry cap must stay Pending instead of caching Failed",
        );
        let queued = guard
            .waiting
            .iter()
            .find(|w| w.key == retry_key)
            .expect("timed-out render must queue retry in waiting");
        assert_eq!(queued.retries, 1);
    }
    assert_eq!(version(ROW_RETRY), retry_v0, "queuing a retry must not spuriously advance memo row version");
    assert!(client.changed(), "queuing a retry must wake clients so changed() pumps it");
    let deadline = rune::time::now() + std::time::Duration::from_secs(5);
    while !is_rendered(RETRY_TEX) && rune::time::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(is_rendered(RETRY_TEX), "pumped timeout retry must render valid formula");
    assert_ne!(version(ROW_RETRY), retry_v0, "completed retry must advance row version");
    assert!(matches!(poll_or_enqueue(RETRY_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Ready(_)));

    // 2. Exhausting MAX_TIMEOUT_RETRIES caches TimedOut (returns Failed while active without
    //    spinning), clears on Client::rest() (advancing settled memo rows), while deterministic
    //    CacheEntry::Failed stays cached across rest().
    const EXHAUST_TEX: &str = "t_2^2 + 11";
    const DET_FAIL_TEX: &str = r"\notacommand{rest_sticky}";
    const ROW_EXHAUST: &str = "__test_timeout_exhaust_row__";
    let exhaust_key = MathKey::new(EXHAUST_TEX, 14.0, Color::WHITE, 2.0);
    let det_fail_key = MathKey::new(DET_FAIL_TEX, 14.0, Color::WHITE, 2.0);
    {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.remove_entry(&exhaust_key);
        guard.insert(exhaust_key.clone(), CacheEntry::Pending);
        guard.insert(det_fail_key.clone(), CacheEntry::Failed);
    }
    finish_job_outcome(
        exhaust_key.clone(),
        14.0,
        Color::WHITE,
        2.0,
        RenderOutcome::TimedOut,
        cache::MAX_TIMEOUT_RETRIES,
    );
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(matches!(guard.entries.get(&exhaust_key).map(|c| &c.entry), Some(CacheEntry::TimedOut)));
        assert!(!guard.waiting.iter().any(|w| w.key == exhaust_key), "exhausted retry must not re-queue");
    }
    assert!(matches!(
        collect(ROW_EXHAUST, || poll_or_enqueue(EXHAUST_TEX, 14.0, Color::WHITE, 2.0)),
        MathStatus::Failed,
    ));
    let exhaust_v0 = version(ROW_EXHAUST);

    client.rest();
    hibernate_worker_for_test();
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(!guard.entries.contains_key(&exhaust_key), "Client::rest() must clear CacheEntry::TimedOut");
        assert!(
            matches!(guard.entries.get(&det_fail_key).map(|c| &c.entry), Some(CacheEntry::Failed)),
            "Client::rest() must retain deterministic CacheEntry::Failed",
        );
    }
    assert_ne!(
        version(ROW_EXHAUST),
        exhaust_v0,
        "clearing TimedOut on rest() must invalidate settled fallback row so resume retries",
    );

    // 3. A TimedOut finish arriving while resting removes Pending without caching or queueing.
    const REST_TO_TEX: &str = "t_3^2 + 13";
    let rest_to_key = MathKey::new(REST_TO_TEX, 14.0, Color::WHITE, 2.0);
    cache().lock().unwrap_or_else(|e| e.into_inner()).insert(rest_to_key.clone(), CacheEntry::Pending);
    finish_job_outcome(rest_to_key.clone(), 14.0, Color::WHITE, 2.0, RenderOutcome::TimedOut, 0);
    {
        let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        assert!(!guard.entries.contains_key(&rest_to_key), "timeout while resting must not stay cached");
        assert!(!guard.waiting.iter().any(|w| w.key == rest_to_key), "timeout while resting must not queue work");
    }

    // Resume via hold(): previously exhausted formula now renders cleanly!
    client.hold();
    assert!(matches!(poll_or_enqueue(EXHAUST_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Pending));
    let deadline = rune::time::now() + std::time::Duration::from_secs(5);
    while !is_rendered(EXHAUST_TEX) && rune::time::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(is_rendered(EXHAUST_TEX), "previously timed-out formula must typeset after rest() + hold()");
    assert!(matches!(poll_or_enqueue(DET_FAIL_TEX, 14.0, Color::WHITE, 2.0), MathStatus::Failed));

    cache().lock().unwrap_or_else(|e| e.into_inner()).remove_entry(&det_fail_key);
    drop(client);
    hibernate_worker_for_test();
    assert_eq!(raster::font_store_bytes(), 0);
}
