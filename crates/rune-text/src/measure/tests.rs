use super::*;

#[test]
fn measures_text_and_wraps() {
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(14.0, 400.0);
    let (w, h) = measure("Hello world", &[], style, None);
    assert!(w > 50.0 && h >= 17.0, "{w} {h}");
    let (min, tall) = measure("Hello world", &[], style, Some(0.0));
    assert!(min < w && tall > h, "min-content breaks at every opportunity: {min} {tall}");
    let mut bold = Span::new(0, 5);
    bold.weight = Some(700.0);
    assert!(measure("Hello world", &[bold], style, None).0 > w);
}

#[test]
fn content_widths_matches_cached_layouts_and_caches_nothing() {
    let style = TextStyle::new(14.0, 400.0);
    let mut mono = Span::new(0, 10);
    mono.mono = true;
    let mut bold = Span::new(11, 16);
    bold.weight = Some(700.0);
    let cases: &[(&str, &[Span])] = &[
        ("", &[]),
        ("Key", &[]),
        ("Verified invariant for row 42 in section 7", &[]),
        ("key_12_3   Title with spaces", &[mono, bold]),
        ("unbreakable_super_long_identifier_token", &[]),
        ("a\tb\tc", &[]),
    ];

    let mut text = TextSystem::default();
    let mut ref_text = TextSystem::default();
    for &(s, spans) in cases {
        let shaped0 = text.shaped;
        let got = lend(&mut text, || content_widths(s, spans, style));
        let want_min = ref_text.layout_rich_with(s, spans, style, 1.0, Some(0.0), RichLayoutOptions::default()).width();
        let want_max = ref_text.layout_rich_with(s, spans, style, 1.0, None, RichLayoutOptions::default()).width();
        assert_eq!(got.0.to_bits(), want_min.to_bits(), "min-content width mismatch for {s:?}: {got:?} vs ({want_min}, {want_max})");
        assert_eq!(got.1.to_bits(), want_max.to_bits(), "max-content width mismatch for {s:?}: {got:?} vs ({want_min}, {want_max})");
        assert_eq!(text.cached_layout_count(), 0, "content_widths must not insert into TextSystem::layouts for {s:?}");
        assert_eq!(text.shaped - shaped0, 1, "content_widths must shape once for {s:?}");
    }
}

#[test]
fn wrap_anywhere_measures_a_long_token_onto_more_lines() {
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(14.0, 400.0);
    let link = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let (plain_w, plain_h) = measure(link, &[], style, Some(120.0));
    let (w, h) = measure_with(link, &[], style, Some(120.0), RichLayoutOptions::new().wrap_anywhere());
    assert!(plain_w > 120.0, "without wrap_anywhere the token runs past the width: {plain_w}");
    assert!(w <= 120.0 && h > plain_h * 2.0, "{w} {h} vs {plain_w} {plain_h}");
    assert_eq!(measure(link, &[], style, Some(120.0)), measure_with(link, &[], style, Some(120.0), RichLayoutOptions::new()));
}

#[test]
fn lend_uses_lent_text_system_and_restores_on_return_and_panic() {
    let style = TextStyle::new(14.0, 400.0);
    let mut text = TextSystem::default();
    assert_eq!(text.shaped, 0);

    let (w, h) = lend(&mut text, || measure("Lend normal return", &[], style, None));
    assert!(w > 50.0 && h >= 17.0, "{w} {h}");
    assert!(text.shaped > 0, "measure inside lend should shape on the lent TextSystem");
    let after_normal = text.shaped;

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lend(&mut text, || {
            let _ = measure("Lend panic unwind", &[], style, None);
            panic!("boom");
        });
    }));
    assert!(panicked.is_err());
    assert!(text.shaped > after_normal, "lent TextSystem must be restored intact after panic unwind");
    assert!(LENT.with_borrow(Option::is_none), "LENT slot must be cleared after unwind");
    // Subsequent measure and lend still work cleanly.
    let after_panic = text.shaped;
    let _ = lend(&mut text, || measure("Lend after panic", &[], style, None));
    assert!(text.shaped > after_panic);
}

#[test]
fn lend_nests_and_restores_outer_on_return_and_panic() {
    let style = TextStyle::new(14.0, 400.0);
    let mut outer = TextSystem::default();
    let mut inner = TextSystem::default();

    lend(&mut outer, || {
        let _ = measure("Outer before", &[], style, None);
        lend(&mut inner, || {
            let _ = measure("Inner normal", &[], style, None);
        });
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lend(&mut inner, || {
                let _ = measure("Inner panic", &[], style, None);
                panic!("inner boom");
            });
        }));
        assert!(caught.is_err());
        let _ = measure("Outer after", &[], style, None);
    });

    assert!(outer.shaped >= 2, "outer should receive both outer measures: {}", outer.shaped);
    assert!(inner.shaped >= 2, "inner should receive both inner measures: {}", inner.shaped);
    assert!(LENT.with_borrow(Option::is_none));
}

#[test]
fn with_text_reentrancy_and_override_bypass_lent() {
    let style = TextStyle::new(14.0, 400.0);
    let mut text = TextSystem::default();
    let mut saw_nested = false;

    lend(&mut text, || {
        with_text(|outer| {
            let before = outer.shaped;
            // Re-entrant call sees active RefCell borrow and falls back to MEASURER without panicking.
            let (w, _) = measure("Reentrant fallback", &[], style, None);
            assert!(w > 50.0);
            assert_eq!(outer.shaped, before, "re-entrant measure must not touch actively borrowed lent system");
            saw_nested = true;
        });
        // A `with_families` override bypasses LENT without disturbing it.
        let _guard = with_families("Inter", "IBM Plex Mono");
        let (w, _) = measure("Override bypass", &[], style, None);
        assert!(w > 50.0);
    });

    assert!(saw_nested);
    assert_eq!(text.shaped, 0, "neither re-entrant nor overridden measure should shape on lent text");
    assert!(LENT.with_borrow(Option::is_none));
}

#[test]
fn with_text_does_not_tag_measurer_with_newer_fonts_generation() {
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let base = crate::fonts::default_fonts::DEFAULT_FONTS;
    let with_plex = [base[0], base[1], base[2], PLEX];
    let mono_style = TextStyle::new(14.0, 400.0).mono();
    let expected_plex = TextSystem::new(&with_plex, ("Inter", "IBM Plex Mono"))
        .layout_rich("iiiiiiiiii", &[], mono_style, 1.0, None)
        .full_width();

    // Race a thread building its measurer from default fonts against another thread registering
    // a new font set. The measurer must never be tagged with the newer fonts_generation while
    // still holding the older fonts.
    for round in 0..24 {
        note_fonts(&[], ("Inter", "Inter"));
        let start = std::sync::Arc::new(std::sync::Barrier::new(2));
        let done = std::sync::Arc::new(std::sync::Barrier::new(2));
        let writer_start = start.clone();
        let writer_done = done.clone();
        let writer = std::thread::spawn(move || {
            writer_start.wait();
            // Spin-wait (Windows sleep has coarse ~1-15ms granularity) so the update lands
            // right inside TextSystem construction across rounds.
            let delay = std::time::Duration::from_micros((round % 16) * 40);
            let t0 = rune_core::time::now();
            while t0.elapsed() < delay {
                std::hint::spin_loop();
            }
            note_fonts(&with_plex, ("Inter", "IBM Plex Mono"));
            let fg = with_global(|f| f.as_ref().map(|f| f.fonts_generation)).unwrap_or(0);
            let ep = combine_face_epoch(
                GLOBAL_EPOCH.load(Ordering::Acquire),
                crate::fonts::full_faces::count() as u64,
            );
            writer_done.wait();
            (fg, ep)
        });

        let reader = std::thread::spawn(move || {
            start.wait();
            with_text(|_| {});
            done.wait();
            let snapshot = MEASURER.with_borrow_mut(|m| {
                let m = m.as_mut().expect("measurer set");
                (m.generation, m.fonts_generation, m.text.font_state.fonts.family_id("IBM Plex Mono").is_some())
            });
            let _guard = with_families("Inter", "IBM Plex Mono");
            let override_has_plex = with_state(|f| f.as_ref().is_some_and(|f| f.fonts == with_plex));
            let adv = advance("iiiiiiiiii", mono_style);
            let after_has_plex = with_text(|t| t.font_state.fonts.family_id("IBM Plex Mono").is_some());
            (snapshot, override_has_plex, adv, after_has_plex)
        });

        let (plex_fg, plex_epoch) = writer.join().unwrap();
        let ((m_gen, m_fg, before_has_plex), override_has_plex, adv, after_has_plex) = reader.join().unwrap();
        if !before_has_plex {
            assert_ne!(
                m_fg, plex_fg,
                "round {round}: measurer loaded older fonts but was tagged with newer fonts_generation {plex_fg}",
            );
            assert_ne!(
                m_gen, plex_epoch,
                "round {round}: measurer loaded older fonts but was tagged with newer epoch {plex_epoch}",
            );
        }
        if override_has_plex {
            assert!(after_has_plex, "round {round}: measurer kept stale fonts after with_families");
            assert_eq!(adv, expected_plex, "round {round}: advance measured stale fonts");
        }
    }
    note_fonts(&[], ("Inter", "ui-monospace"));
}

#[test]
fn scoped_fonts_generations_do_not_collide_across_guards() {
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let base = crate::fonts::default_fonts::DEFAULT_FONTS;
    let with_plex = [base[0], base[1], base[2], PLEX];

    {
        let _g1 = with_families("Inter", "Inter");
        note_fonts(&with_plex, ("Inter", "IBM Plex Mono"));
        let has_plex = with_text(|t| t.font_state.fonts.family_id("IBM Plex Mono").is_some());
        assert!(has_plex);
    }
    {
        let _g2 = with_families("Inter", "Inter");
        note_fonts(&[base[0]], ("Inter", "Inter"));
        let has_plex = with_text(|t| t.font_state.fonts.family_id("IBM Plex Mono").is_some());
        assert!(!has_plex, "second guard loaded different fonts and must not reuse the first guard's measurer");
    }
}

#[test]
fn thread_keeps_its_own_text_system_fonts_across_other_threads() {
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let style = TextStyle::new(14.0, 400.0);
    let ready = std::sync::Arc::new(std::sync::Barrier::new(2));
    let done = std::sync::Arc::new(std::sync::Barrier::new(2));

    let r1 = ready.clone();
    let d1 = done.clone();
    let plex_thread = std::thread::spawn(move || {
        let _mine = TextSystem::new(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
        let before = measure("Last 12 weeks", &[], style, None).0;
        let epoch_before = font_epoch();
        r1.wait();
        d1.wait();
        let after = measure("Last 12 weeks", &[], style, None).0;
        let epoch_after = font_epoch();
        (before, after, epoch_before, epoch_after)
    });

    let inter_thread = std::thread::spawn(move || {
        ready.wait();
        let mut other = TextSystem::default();
        let inter_w = measure("Last 12 weeks", &[], style, None).0;
        let other_epoch = font_epoch();
        other.set_families("Inter", "Inter");
        let after_switch = measure("Last 12 weeks", &[], style, None).0;
        let switched_epoch = font_epoch();
        done.wait();
        (inter_w, after_switch, other_epoch, switched_epoch)
    });

    let (before, after, epoch_before, epoch_after) = plex_thread.join().unwrap();
    let (inter_w, after_switch, other_epoch, switched_epoch) = inter_thread.join().unwrap();
    assert_ne!(before, inter_w, "custom font and default Inter must measure differently");
    assert_eq!(before, after, "another thread's TextSystem changed this thread's measure");
    assert_eq!(epoch_before, epoch_after, "another thread's TextSystem changed this thread's font_epoch");
    assert_eq!(inter_w, after_switch, "other thread kept measuring in Inter");
    assert_ne!(other_epoch, switched_epoch, "other thread's set_families moved its own font_epoch");
}

#[test]
fn thread_fonts_preserve_scope_and_seed_with_families() {
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let base = crate::fonts::default_fonts::DEFAULT_FONTS;
    let with_plex = [base[0], base[1], base[2], PLEX];
    let mono_style = TextStyle::new(14.0, 400.0).mono();

    std::thread::spawn(move || {
        let _ts1 = TextSystem::new(&with_plex, ("Inter", "Inter"));
        let inter_w = measure("iiiiiiiiii", &[], mono_style, None).0;
        let (scope1, fg1) = THREAD_FONTS.with_borrow(|t| {
            let f = t.as_ref().expect("THREAD_FONTS set");
            (f.scope, f.fonts_generation)
        });
        assert_ne!(scope1, 0, "THREAD_FONTS must get a non-zero scope");

        // Another thread overwrites process-wide FONTS with defaults (no IBM Plex Mono).
        std::thread::spawn(|| drop(TextSystem::default())).join().unwrap();

        // Re-noting the same font slices with new families preserves scope and fonts_generation
        // so MEASURER updates families without rebuilding its TextSystem.
        let _ts2 = TextSystem::new(&with_plex, ("Inter", "IBM Plex Mono"));
        let (scope2, fg2) = THREAD_FONTS.with_borrow(|t| {
            let f = t.as_ref().expect("THREAD_FONTS set");
            (f.scope, f.fonts_generation)
        });
        assert_eq!(scope1, scope2, "THREAD_FONTS keeps its scope across rebuilds");
        assert_eq!(fg1, fg2, "matching font slices reuse fonts_generation");
        let plex_w = measure("iiiiiiiiii", &[], mono_style, None).0;
        assert_ne!(plex_w, inter_w, "same thread's new families took effect");

        // with_families seeds from this thread's THREAD_FONTS (still containing PLEX), not global FONTS.
        let _fam = with_families("Inter", "IBM Plex Mono");
        let has_plex = with_text(|t| t.font_state.fonts.family_id("IBM Plex Mono").is_some());
        assert!(has_plex, "with_families must preserve this thread's fonts");
        assert_eq!(measure("iiiiiiiiii", &[], mono_style, None).0, plex_w);
    })
    .join()
    .unwrap();
}

#[test]
fn with_fonts_isolates_nests_traps_and_restores() {
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let base = crate::fonts::default_fonts::DEFAULT_FONTS;
    let with_plex = [base[0], base[1], base[2], PLEX];
    let style = TextStyle::new(14.0, 400.0);
    let mono_style = style.mono();

    let ready = std::sync::Arc::new(std::sync::Barrier::new(2));
    let done = std::sync::Arc::new(std::sync::Barrier::new(2));
    let r1 = ready.clone();
    let d1 = done.clone();

    // Thread that never built a TextSystem: with_fonts isolates it from another thread's
    // TextSystem::new + set_families, nests with with_families in both orders, traps notes,
    // and restores on drop and panic unwind.
    let scoped = std::thread::spawn(move || {
        let g_plex = with_fonts(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
        let plex_w = measure("Last 12 weeks", &[], style, None).0;
        let plex_epoch = font_epoch();
        let plex_fg = OVERRIDE.with_borrow(|o| o.as_ref().unwrap().fonts_generation);

        r1.wait();
        d1.wait();
        assert_eq!(measure("Last 12 weeks", &[], style, None).0, plex_w, "with_fonts isolated from concurrent TextSystem::new");
        assert_eq!(font_epoch(), plex_epoch, "with_fonts epoch isolated from concurrent TextSystem::new");
        assert!(THREAD_FONTS.with_borrow(Option::is_none), "with_fonts must not populate THREAD_FONTS");

        // Same font slices reuse fonts_generation.
        {
            let _same = with_fonts(&[PLEX], ("IBM Plex Mono", "IBM Plex Mono"));
            let same_fg = OVERRIDE.with_borrow(|o| o.as_ref().unwrap().fonts_generation);
            assert_eq!(same_fg, plex_fg, "identical font slices reuse fonts_generation");
            assert_ne!(font_epoch(), plex_epoch, "nested with_fonts gets its own scope epoch");
        }
        assert_eq!(font_epoch(), plex_epoch);

        // Order 1: with_fonts outer, with_families inner.
        {
            let _outer = with_fonts(&with_plex, ("Inter", "Inter"));
            let inter_mono = measure("iiiiiiiiii", &[], mono_style, None).0;
            let outer_epoch = font_epoch();
            {
                let _inner = with_families("Inter", "IBM Plex Mono");
                let plex_mono = measure("iiiiiiiiii", &[], mono_style, None).0;
                assert_ne!(plex_mono, inter_mono, "inner with_families uses outer with_fonts' fonts");
                assert_ne!(font_epoch(), outer_epoch);
            }
            assert_eq!(measure("iiiiiiiiii", &[], mono_style, None).0, inter_mono);
            assert_eq!(font_epoch(), outer_epoch);
        }

        // Order 2: with_families outer, with_fonts inner.
        {
            let _outer = with_families("IBM Plex Mono", "IBM Plex Mono");
            let outer_epoch = font_epoch();
            {
                let _inner = with_fonts(&[], ("Inter", "Inter"));
                let inter_w = measure("Last 12 weeks", &[], style, None).0;
                assert_ne!(inter_w, plex_w, "inner with_fonts replaces outer's fonts");
                assert_ne!(font_epoch(), outer_epoch);
            }
            assert_eq!(measure("Last 12 weeks", &[], style, None).0, plex_w);
            assert_eq!(font_epoch(), outer_epoch);
        }

        // Traps note_fonts and note_families while live, restoring on drop and panic unwind.
        {
            let _trap = with_fonts(&with_plex, ("Inter", "Inter"));
            let trapped_before = measure("iiiiiiiiii", &[], mono_style, None).0;
            let mut ts = TextSystem::new(&with_plex, ("Inter", "Inter"));
            ts.set_families("Inter", "IBM Plex Mono");
            assert_ne!(measure("iiiiiiiiii", &[], mono_style, None).0, trapped_before);
            assert!(THREAD_FONTS.with_borrow(Option::is_none), "trapped note_fonts must not touch THREAD_FONTS");
        }
        assert_eq!(measure("Last 12 weeks", &[], style, None).0, plex_w);
        assert_eq!(font_epoch(), plex_epoch);

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _panic_guard = with_fonts(&[], ("Inter", "Inter"));
            assert_ne!(measure("Last 12 weeks", &[], style, None).0, plex_w);
            panic!("unwind restores with_fonts");
        }));
        assert!(panicked.is_err());
        assert_eq!(measure("Last 12 weeks", &[], style, None).0, plex_w);
        assert_eq!(font_epoch(), plex_epoch);

        drop(g_plex);
        assert!(OVERRIDE.with_borrow(Option::is_none));
    });

    let concurrent = std::thread::spawn(move || {
        ready.wait();
        let mut ts = TextSystem::default();
        ts.set_families("Inter", "Inter");
        done.wait();
    });

    scoped.join().unwrap();
    concurrent.join().unwrap();
}

#[test]
fn default_measure_and_with_fonts_load_no_system_fonts() {
    let sans = TextStyle::new(13.0, 400.0);

    std::thread::spawn(move || {
        let _ts = TextSystem::default();
        let _ = measure("Hello world 0123", &[], sans, None);
        MEASURER.with_borrow(|m| {
            let m = m.as_ref().expect("measurer built");
            assert!(m.text.font_state.system_mono.is_none(), "sans-only measure must not load system monospace fonts");
            assert!(m.text.font_state.font_files.is_empty(), "sans-only measure must not open system font files");
            assert!(m.text.font_state.installed.is_empty(), "sans-only measure must not query installed fonts");
        });
    })
    .join()
    .unwrap();

    std::thread::spawn(move || {
        let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
        assert!(MEASURER.with_borrow(Option::is_none), "with_fonts itself must not build a TextSystem");
        let _ = measure("Hello world 0123", &[], sans, None);
        MEASURER.with_borrow(|m| {
            let m = m.as_ref().expect("measurer built");
            assert!(m.text.font_state.system_mono.is_none(), "with_fonts default mono must stay lazy on sans-only measure");
            assert!(m.text.font_state.font_files.is_empty(), "with_fonts default mono must not open system font files");
            assert!(m.text.font_state.installed.is_empty(), "with_fonts default mono must not query installed fonts");
        });
    })
    .join()
    .unwrap();
}

#[test]
fn dropping_override_guards_at_thread_exit_after_override_destroyed_does_not_abort() {
    thread_local! {
        static HELD_FAMILIES: RefCell<Option<FamiliesGuard>> = const { RefCell::new(None) };
        static HELD_FONTS: RefCell<Option<FontsGuard>> = const { RefCell::new(None) };
    }

    std::thread::spawn(|| {
        HELD_FAMILIES.with(|slot| assert!(slot.borrow().is_none()));
        let guard = with_families("Inter", "ui-monospace");
        HELD_FAMILIES.with(|slot| *slot.borrow_mut() = Some(guard));
    })
    .join()
    .expect("thread with TLS FamiliesGuard exited cleanly");

    std::thread::spawn(|| {
        HELD_FONTS.with(|slot| assert!(slot.borrow().is_none()));
        let guard = with_fonts(&[], ("Inter", "ui-monospace"));
        HELD_FONTS.with(|slot| *slot.borrow_mut() = Some(guard));
    })
    .join()
    .expect("thread with TLS FontsGuard exited cleanly");
}

#[test]
fn rest_drops_fallback_measurer_and_rebuilds_cleanly() {
    assert_eq!(EVICT_EVERY, 64);
    let style = TextStyle::new(14.0, 400.0);

    std::thread::spawn(move || {
        let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
        assert!(MEASURER.with_borrow(Option::is_none));
        let before = measure("Fallback measurer rest drop check", &[], style, None);
        assert!(before.0 > 50.0 && before.1 > 0.0);
        assert!(MEASURER.with_borrow(Option::is_some), "measure populates thread-local MEASURER");

        rest();
        assert!(MEASURER.with_borrow(Option::is_none), "measure::rest drops fallback MEASURER");

        let after = measure("Fallback measurer rest drop check", &[], style, None);
        assert_eq!(after.0.to_bits(), before.0.to_bits());
        assert_eq!(after.1.to_bits(), before.1.to_bits());
        assert!(MEASURER.with_borrow(Option::is_some), "subsequent measure rebuilds MEASURER");
    })
    .join()
    .unwrap();
}

#[test]
fn worker_measurer_trims_accumulated_layouts_every_256_calls() {
    assert_eq!(TRIM_EVERY, 256);
    let run = || {
        let style = TextStyle::new(14.0, 400.0);
        let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
        rest();
        assert!(MEASURER.with_borrow(Option::is_none));

        // 255 distinct short measurements span 3 `EVICT_EVERY` commits (`calls` 64, 128, 192);
        // at call 192 `PROB_MAX_AGE_COMMITS = 1` ages out the initial 63-item commit, leaving
        // 3 * 64 = 192 cached fallback layouts before the 256th call.
        for i in 0..255 {
            let _ = measure(&format!("worker item {i}"), &[], style, None);
        }
        let (count_before, calls_before) = MEASURER.with_borrow(|m| {
            let m = m.as_ref().expect("measurer initialized");
            (m.text.cached_layout_count(), m.calls)
        });
        assert_eq!(count_before, 192, "192 fallback layouts survive PROB_MAX_AGE_COMMITS before the 256th call");
        assert_eq!(calls_before, 255);

        // Call 256 runs end_commit() + trim_unused_local(), dropping prior commits' 128 layouts and
        // keeping only the latest 64-call commit plus call 256 itself (65 total).
        let _ = measure("worker item 255", &[], style, None);
        let (count_after, calls_after, shapes_valid) = MEASURER.with_borrow(|m| {
            let m = m.as_ref().expect("measurer stays live across trim_unused_local");
            (
                m.text.cached_layout_count(),
                m.calls,
                m.text.shape_index.values().all(|k| m.text.layouts.contains_key(k)),
            )
        });
        assert_eq!(calls_after, 256);
        assert_eq!(count_after, 65, "256th call trims prior commits down to latest window + current");
        assert!(shapes_valid, "shapes map stays consistent with surviving layouts");

        // Another 256 distinct measurements remain bounded to 65 at call 512.
        for i in 256..512 {
            let _ = measure(&format!("worker item {i}"), &[], style, None);
        }
        let (count_second, calls_second) = MEASURER.with_borrow(|m| {
            let m = m.as_ref().expect("measurer stays live");
            (m.text.cached_layout_count(), m.calls)
        });
        assert_eq!(calls_second, 512);
        assert_eq!(count_second, 65, "subsequent 256-call window stays bounded");
        rest();
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(run).join().unwrap();
    #[cfg(target_arch = "wasm32")]
    run();
}

#[test]
fn measure_line_metrics_exposes_parley_vertical_bounds_and_custom_measurer() {
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(13.0, 400.0).mono().lh(19.6);
    assert!(measure_line_metrics("", style, None).is_empty());

    let sample = "first line\nsecond line\nthird line";
    let mut ts = TextSystem::default();
    let metrics = lend(&mut ts, || {
        measure_line_metrics_with(
            sample,
            style,
            None,
            RichLayoutOptions::new().direction(crate::Direction::Ltr),
        )
    });
    let layout = ts.layout_rich_with(
        sample,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::new().direction(crate::Direction::Ltr),
    );
    let parley_bounds: Vec<(f32, f32, f32)> = layout
        .lines()
        .map(|l| {
            let m = l.metrics();
            (m.baseline, m.block_min_coord, m.block_max_coord)
        })
        .collect();
    assert_eq!(metrics.len(), parley_bounds.len());
    assert_eq!(metrics.len(), 3);
    for (got, (baseline, min_y, max_y)) in metrics.iter().zip(parley_bounds) {
        assert_eq!(got.baseline.to_bits(), baseline.to_bits());
        assert_eq!(got.block_min.to_bits(), min_y.to_bits());
        assert_eq!(got.block_max.to_bits(), max_y.to_bits());
        assert!(got.block_max > got.block_min);
    }

    // Legacy measure_lines_with stays consistent with measure_line_metrics_with.
    let legacy = lend(&mut ts, || {
        measure_lines_with(
            sample,
            style,
            None,
            RichLayoutOptions::new().direction(crate::Direction::Ltr),
        )
    });
    let projected: Vec<(std::ops::Range<usize>, f32)> =
        metrics.iter().map(|m| (m.range.clone(), m.baseline)).collect();
    assert_eq!(legacy, projected);
}

#[test]
fn measure_byte_x_with_tracks_ascii_tabs_cjk_and_clamping() {
    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(12.0, 400.0).mono().lh(18.0);
    let opts = RichLayoutOptions::new().direction(crate::Direction::Ltr);

    assert_eq!(measure_byte_x_with("", 0, style, opts), 0.0);
    assert_eq!(measure_byte_x_with("", 10, style, opts), 0.0);

    let line = "abcdef";
    let x0 = measure_byte_x_with(line, 0, style, opts);
    let x1 = measure_byte_x_with(line, 1, style, opts);
    let x3 = measure_byte_x_with(line, 3, style, opts);
    let x6 = measure_byte_x_with(line, 6, style, opts);
    let x_oob = measure_byte_x_with(line, 999, style, opts);
    assert_eq!(x0, 0.0);
    assert!(x1 > 0.0 && x3 > x1 && x6 > x3);
    assert!((x3 - 3.0 * x1).abs() < 0.5, "mono x3={x3} vs 3*x1={}", 3.0 * x1);
    assert_eq!(x_oob.to_bits(), x6.to_bits());

    // Monospace tabs expand to 4-column tab stops.
    let tabbed = "\t\tx";
    let t1 = measure_byte_x_with(tabbed, 1, style, opts);
    let t2 = measure_byte_x_with(tabbed, 2, style, opts);
    let t3 = measure_byte_x_with(tabbed, 3, style, opts);
    assert!(t1 > 2.0 * x1 && t2 > t1 && t3 > t2, "tab stops: t1={t1} t2={t2} t3={t3} x1={x1}");
    assert!((t2 - 2.0 * t1).abs() < 0.5, "second tab stop should double first: t1={t1} t2={t2}");

    // Multi-byte UTF-8 / CJK floors mid-character byte offsets safely.
    let cjk = "你好世界";
    let c0 = measure_byte_x_with(cjk, 0, style, opts);
    let c_mid = measure_byte_x_with(cjk, 1, style, opts);
    let c1 = measure_byte_x_with(cjk, 3, style, opts);
    let c2 = measure_byte_x_with(cjk, 6, style, opts);
    let c_end = measure_byte_x_with(cjk, cjk.len(), style, opts);
    assert_eq!(c0, 0.0);
    assert_eq!(c_mid, 0.0);
    assert!(c1 > 0.0 && c2 > c1 && c_end > c2);
}

#[test]
fn active_measurer_and_measure_byte_x_with_measurer_stay_scoped_to_capture() {
    struct FixedCellMeasurer(f32);
    impl crate::TextMeasurer for FixedCellMeasurer {
        fn layout(&self, req: &crate::TextMeasureRequest<'_>) -> Option<crate::MeasuredText> {
            let mut x = 0.0f32;
            let mut carets = vec![crate::CaretStop {
                byte: 0,
                side: crate::CaretSide::Downstream,
                x: 0.0,
            }];
            let mut clusters = Vec::new();
            for (i, ch) in req.display.char_indices() {
                let end = i + ch.len_utf8();
                clusters.push(crate::VisualCluster { bytes: i..end, x: x..x + self.0 });
                x += self.0;
                carets.push(crate::CaretStop {
                    byte: end,
                    side: crate::CaretSide::Downstream,
                    x,
                });
            }
            Some(crate::MeasuredText {
                lines: vec![crate::MeasuredLine {
                    bytes: 0..req.display.len(),
                    end: crate::LineEnd::EndOfText,
                    top: 0.0,
                    height: 18.0,
                    baseline: 14.0,
                    advance: x,
                    full_advance: x,
                    clusters,
                    carets,
                }],
            })
        }
    }

    let style = TextStyle::new(12.0, 400.0).mono().lh(18.0);
    let opts = RichLayoutOptions::new().direction(crate::Direction::Ltr);
    assert!(active_measurer().is_none());

    let mut ts_a = TextSystem::default().with_measurer(Rc::new(FixedCellMeasurer(13.0)));
    let parley_x = measure_byte_x_with_measurer("abcd", 3, style, opts, None);
    let captured = lend(&mut ts_a, || {
        assert!(active_measurer().is_some());
        let _override = with_families("Inter", "ui-monospace");
        assert!(active_measurer().is_none(), "font/family override bypasses lent measurer");
        drop(_override);
        active_measurer()
    })
    .expect("lent measurer captured");

    assert!(active_measurer().is_none());
    assert_eq!(measure_byte_x_with_measurer("abcd", 3, style, opts, Some(&*captured)), 39.0);

    let mut ts_b = TextSystem::default().with_measurer(Rc::new(FixedCellMeasurer(23.0)));
    lend(&mut ts_b, || {
        assert_eq!(measure_byte_x_with_measurer("abcd", 3, style, opts, Some(&*captured)), 39.0);
        assert_eq!(measure_byte_x_with_measurer("abcd", 3, style, opts, None).to_bits(), parley_x.to_bits());
    });
}

#[test]
fn measure_line_metrics_styled_empty_spans_matches_plain_and_preserves_custom_measurer() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingMeasurer {
        calls: Arc<AtomicUsize>,
    }
    impl crate::TextMeasurer for CountingMeasurer {
        fn layout(&self, req: &crate::TextMeasureRequest<'_>) -> Option<crate::MeasuredText> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Some(crate::MeasuredText {
                lines: vec![crate::MeasuredLine {
                    bytes: 0..req.display.len(),
                    end: crate::LineEnd::EndOfText,
                    top: 2.0,
                    height: 20.0,
                    baseline: 15.5,
                    advance: 48.0,
                    full_advance: 48.0,
                    clusters: Vec::new(),
                    carets: Vec::new(),
                }],
            })
        }
    }

    let style = TextStyle::new(14.0, 400.0);
    let opts = RichLayoutOptions::new().direction(crate::Direction::Ltr);

    {
        let _guard = with_fonts(&[], ("Inter", "ui-monospace"));

        // Empty input returns no visual lines even when spans are passed.
        assert!(measure_line_metrics_styled("", &[], style, None, opts).is_empty());
        assert!(measure_line_metrics_styled("", &[Span::new(0, 0).bold()], style, None, opts).is_empty());
        assert!(measure_lines_styled("", &[], style, None, opts).is_empty());
        assert!(measure_lines_styled("", &[Span::new(0, 0).bold()], style, None, opts).is_empty());

        // Empty spans match `measure_line_metrics_with` / `measure_lines_with` across unwrapped,
        // wrapped, and multi-line inputs.
        for (sample, max_w) in [
            ("hello world", None),
            ("alpha beta gamma delta epsilon", Some(90.0)),
            ("first line\nsecond line\r\nthird line", None),
        ] {
            assert_eq!(
                measure_line_metrics_styled(sample, &[], style, max_w, opts),
                measure_line_metrics_with(sample, style, max_w, opts),
                "empty spans should match plain metrics for {sample:?} at {max_w:?}",
            );
            assert_eq!(
                measure_lines_styled(sample, &[], style, max_w, opts),
                measure_lines_with(sample, style, max_w, opts),
                "empty spans should match plain lines for {sample:?} at {max_w:?}",
            );
        }

        // Stabilized `primary_extents` resolves positive per-em extents for built-in sans.
        let (ascent, descent) = primary_extents(style).expect("built-in Inter primary extents");
        assert!(ascent > 0.0 && descent > 0.0, "expected positive per-em extents: ({ascent}, {descent})");
    }

    // Empty spans preserve the active `TextMeasurer` fast path; non-empty spans bypass it and
    // shape through Parley. (Runs outside `with_fonts` so `lend` is active.)
    let calls = Arc::new(AtomicUsize::new(0));
    let mut ts = TextSystem::default().with_measurer(Rc::new(CountingMeasurer {
        calls: Arc::clone(&calls),
    }));
    lend(&mut ts, || {
        let plain_metrics = measure_line_metrics_styled("hello", &[], style, None, opts);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            plain_metrics,
            vec![MeasuredLineMetrics {
                range: 0..5,
                baseline: 15.5,
                block_min: 2.0,
                block_max: 22.0,
                line_height: 20.0,
            }]
        );

        let plain_lines = measure_lines_styled("hello", &[], style, None, opts);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(plain_lines, vec![(0..5, 15.5)]);

        let styled_metrics =
            measure_line_metrics_styled("hello", &[Span::new(0, 5).size(24.0).bold()], style, None, opts);
        assert_eq!(calls.load(Ordering::Relaxed), 2, "styled spans must bypass plain TextMeasurer");
        assert_eq!(styled_metrics.len(), 1);
        assert_eq!(styled_metrics[0].range, 0..5);
        assert_ne!(styled_metrics[0].baseline.to_bits(), 15.5f32.to_bits());
    });
}

#[test]
fn measure_line_metrics_styled_reflects_span_weight_size_and_wrap_points() {
    let style = TextStyle::new(14.0, 400.0);
    let opts = RichLayoutOptions::new().direction(crate::Direction::Ltr);
    let sample = "alpha beta gamma delta epsilon";

    // Unwrapped (`max_width: None`): larger bold span keeps one visual line but increases
    // vertical line metrics relative to plain text.
    let large_spans = [Span::new(6, 16).size(28.0).bold()];
    let mut ts = TextSystem::default();
    let plain_unwrapped = lend(&mut ts, || measure_line_metrics_styled(sample, &[], style, None, opts));
    let large_unwrapped = lend(&mut ts, || measure_line_metrics_styled(sample, &large_spans, style, None, opts));
    assert_eq!(plain_unwrapped.len(), 1);
    assert_eq!(large_unwrapped.len(), 1);
    assert_eq!(large_unwrapped[0].range, 0..sample.len());
    assert!(
        large_unwrapped[0].line_height > plain_unwrapped[0].line_height,
        "larger span should increase line_height: {} vs {}",
        large_unwrapped[0].line_height,
        plain_unwrapped[0].line_height,
    );
    assert!(
        large_unwrapped[0].baseline > plain_unwrapped[0].baseline,
        "larger span should increase baseline: {} vs {}",
        large_unwrapped[0].baseline,
        plain_unwrapped[0].baseline,
    );
    assert!(
        (large_unwrapped[0].block_max - large_unwrapped[0].block_min)
            > (plain_unwrapped[0].block_max - plain_unwrapped[0].block_min),
    );

    // Wrapped (`max_width: Some(...)`): a bold-only span widens text enough to force wrapping at
    // a width where plain text still fits on one line.
    let bold_spans = [Span::new(0, sample.len()).weight(700.0)];
    let (plain_w, _) = lend(&mut ts, || measure_with(sample, &[], style, None, opts));
    let (bold_w, _) = lend(&mut ts, || measure_with(sample, &bold_spans, style, None, opts));
    assert!(bold_w > plain_w, "bold span should widen text: bold={bold_w} plain={plain_w}");
    let mid_w = (plain_w + bold_w) * 0.5;
    let plain_wrapped = lend(&mut ts, || measure_line_metrics_styled(sample, &[], style, Some(mid_w), opts));
    let bold_wrapped = lend(&mut ts, || measure_line_metrics_styled(sample, &bold_spans, style, Some(mid_w), opts));
    assert_eq!(plain_wrapped.len(), 1);
    assert!(bold_wrapped.len() >= 2, "bold span should wrap at mid_w={mid_w}: {bold_wrapped:?}");

    // Larger span also wraps at a width where plain text stays single-line and matches Parley
    // `layout_rich_with` bit-for-bit.
    let large_wrapped = lend(&mut ts, || measure_line_metrics_styled(sample, &large_spans, style, Some(plain_w + 1.0), opts));
    let large_lines = lend(&mut ts, || measure_lines_styled(sample, &large_spans, style, Some(plain_w + 1.0), opts));
    assert!(large_wrapped.len() >= 2, "large span should wrap at plain width: {large_wrapped:?}");
    let layout = ts.layout_rich_with(sample, &large_spans, style, 1.0, Some(plain_w + 1.0), opts);
    assert_eq!(large_wrapped.len(), layout.lines().count());
    for (got, expected_line) in large_wrapped.iter().zip(layout.lines()) {
        let m = expected_line.metrics();
        assert_eq!(got.baseline.to_bits(), m.baseline.to_bits());
        assert_eq!(got.block_min.to_bits(), m.block_min_coord.to_bits());
        assert_eq!(got.block_max.to_bits(), m.block_max_coord.to_bits());
        assert_eq!(got.line_height.to_bits(), m.line_height.to_bits());
        assert!(got.block_max > got.block_min);
    }
    let projected: Vec<(std::ops::Range<usize>, f32)> =
        large_wrapped.iter().map(|m| (m.range.clone(), m.baseline)).collect();
    assert_eq!(large_lines, projected);
}

#[test]
fn measure_line_metrics_styled_strips_crlf_and_lf_and_honors_rich_layout_options() {
    use std::num::NonZeroU8;

    let _guard = with_fonts(&[], ("Inter", "ui-monospace"));
    let style = TextStyle::new(14.0, 400.0);
    let opts = RichLayoutOptions::new().direction(crate::Direction::Ltr);

    // Mixed CRLF and LF line breaks are stripped from every visual line's byte range.
    let text = "first\r\nsecond\nthird";
    let spans = [Span::new(0, 5).bold(), Span::new(7, 13).size(22.0)];
    let metrics = measure_line_metrics_styled(text, &spans, style, None, opts);
    let lines = measure_lines_styled(text, &spans, style, None, opts);
    assert_eq!(metrics.len(), 3);
    assert_eq!(&text[metrics[0].range.clone()], "first");
    assert_eq!(&text[metrics[1].range.clone()], "second");
    assert_eq!(&text[metrics[2].range.clone()], "third");
    for m in &metrics {
        let slice = &text[m.range.clone()];
        assert!(!slice.ends_with('\r') && !slice.ends_with('\n'));
    }
    assert!(metrics[1].line_height > metrics[0].line_height);
    assert_eq!(
        lines,
        metrics.iter().map(|m| (m.range.clone(), m.baseline)).collect::<Vec<_>>(),
    );

    // `RichLayoutOptions::mono_tab_columns` controls tab-stop expansion for styled text.
    let mono = TextStyle::new(12.0, 400.0).mono().lh(18.0);
    let tabbed = "\talpha\tbeta";
    let tab_spans = [Span::new(1, 6).bold()];
    let opts_2 = RichLayoutOptions::new()
        .direction(crate::Direction::Ltr)
        .mono_tab_columns(NonZeroU8::new(2).unwrap());
    let opts_8 = RichLayoutOptions::new()
        .direction(crate::Direction::Ltr)
        .mono_tab_columns(NonZeroU8::new(8).unwrap());
    let (w2, _) = measure_with(tabbed, &tab_spans, mono, None, opts_2);
    let (w8, _) = measure_with(tabbed, &tab_spans, mono, None, opts_8);
    assert!(w8 > w2, "8-column tabs should widen styled text: w2={w2} w8={w8}");
    let tab_mid = (w2 + w8) * 0.5;
    assert_eq!(measure_lines_styled(tabbed, &tab_spans, mono, Some(tab_mid), opts_2).len(), 1);
    assert!(measure_lines_styled(tabbed, &tab_spans, mono, Some(tab_mid), opts_8).len() >= 2);

    // `RichLayoutOptions::wrap_anywhere` breaks unbroken styled tokens within `max_width`.
    let token = "unbreakable_styled_identifier_1234567890";
    let token_spans = [Span::new(0, 11).bold()];
    let word_only = measure_lines_styled(token, &token_spans, style, Some(80.0), opts);
    let anywhere = measure_lines_styled(token, &token_spans, style, Some(80.0), opts.wrap_anywhere());
    assert_eq!(word_only.len(), 1);
    assert!(anywhere.len() >= 2, "wrap_anywhere should split unbroken styled token: {anywhere:?}");
}
