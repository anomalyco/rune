use super::*;

fn s(tags: &[&str]) -> Vec<String> {
    tags.iter().map(|t| (*t).to_owned()).collect()
}

fn make_wake() -> (Arc<rune_core::live::Wake>, Arc<std::sync::atomic::AtomicUsize>) {
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = Arc::clone(&count);
    (rune_core::live::Wake::new(Arc::new(move || { c.fetch_add(1, Ordering::Relaxed); })), count)
}

fn notify_all(waiters: Vec<std::sync::Weak<rune_core::live::Wake>>) {
    for w in waiters.iter().filter_map(std::sync::Weak::upgrade) { w.notify(); }
}

#[test]
fn regional_variants_and_underscores_match_available_dictionaries() {
    assert_eq!(
        default_languages(&s(&["de-DE", "en-US"]), &s(&["de-AT"])),
        s(&["de-DE", "en-US"]),
        "de-AT should fall back to de-DE when de is not listed"
    );
    assert_eq!(
        default_languages(&s(&["en-GB"]), &s(&["en-AU"])),
        s(&["en-GB"]),
        "en-AU should fall back to en-GB when only en-GB is available"
    );
    assert_eq!(
        default_languages(&s(&["en-US"]), &s(&["en_US"])),
        s(&["en-US"]),
        "underscore separator should match hyphenated dictionary"
    );
    assert_eq!(
        default_languages(&s(&["en_US", "fr-FR"]), &s(&["fr-CA"])),
        s(&["fr-FR", "en_US"]),
        "en-US fallback should match case/underscore variants and preserve the dictionary's own tag"
    );
}

#[test]
fn exact_and_bare_matches_win_over_regional_fallback() {
    assert_eq!(
        default_languages(&s(&["de-DE", "de", "de-AT"]), &s(&["de-AT"])),
        s(&["de-AT"])
    );
    assert_eq!(
        default_languages(&s(&["de-DE", "de"]), &s(&["de-AT"])),
        s(&["de"]),
        "bare base tag wins over another regional variant"
    );
}

#[test]
fn prefix_similar_language_tags_do_not_cross_match() {
    assert_eq!(
        default_languages(&s(&["est-EE", "en-US"]), &s(&["es-MX"])),
        s(&["en-US"]),
        "es must not match est-EE by prefix"
    );
    assert_eq!(
        default_languages(&s(&["eng-GB"]), &s(&["en-AU"])),
        Vec::<String>::new(),
        "en must not match eng-GB by prefix"
    );
}

#[test]
fn chosen_languages_match_case_underscores_and_regional_variants() {
    assert_eq!(
        resolve_languages(&s(&["en-US", "de-DE"]), &s(&["en_us", "de-AT"]), &s(&["fr-FR"])),
        s(&["en-US", "de-DE"])
    );
    assert_eq!(
        resolve_languages(&s(&["en-GB", "en-US"]), &s(&["en-GB", "en-US"]), &s(&[])),
        s(&["en-GB", "en-US"]),
        "explicit selection keeps multiple regional variants of the same language"
    );
    assert_eq!(
        resolve_languages(&s(&["en-US"]), &s(&["fr-FR"]), &s(&["en-AU"])),
        s(&["en-US"]),
        "unmatched chosen list falls back to preferred languages"
    );
}

#[test]
fn active_dicts_excludes_deselected_loaded_dictionaries() {
    let loaded: Vec<(Box<str>, u8)> = vec![("en-US".into(), 1), ("de-DE".into(), 2)];
    assert_eq!(active_dicts(&loaded, &s(&["en-US"])), vec![&1]);
    assert_eq!(active_dicts(&loaded, &s(&["de_de"])), vec![&2]);
    assert_eq!(active_dicts(&loaded, &s(&["en-US", "de-DE"])), vec![&1, &2]);
    assert!(active_dicts(&loaded, &s(&["fr-FR"])).is_empty());
}

#[test]
fn dialect_names_normalize_case_and_underscores() {
    assert_eq!(language_name("en_US"), "American English");
    assert_eq!(language_name("en-au"), "Australian English");
}

#[test]
fn pause_typing_schedules_one_wake_and_settles_at_deadline() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut watch = None;
    // Newly focused field starts settled with no wake.
    assert_eq!(pause::observe(&mut watch, "field", "hello", (5, 5), 1.0), None);
    assert_eq!(pause::tick(&mut watch, 1.0), (None, false));

    // Typing a character hides the caret's word and schedules a wake at now + PAUSE.
    assert_eq!(pause::observe(&mut watch, "field", "hellx", (5, 5), 2.0), Some(5));
    // A repaint with identical text and caret before tick must keep the pending wake intact.
    assert_eq!(pause::observe(&mut watch, "field", "hellx", (5, 5), 2.1), Some(5));
    assert_eq!(pause::tick(&mut watch, 2.1), (Some(2.0 + pause::PAUSE), false));

    // Before the deadline, the pause stays active with no extra wake and no redraw.
    assert_eq!(pause::tick(&mut watch, 2.5), (None, false));
    assert_eq!(pause::observe(&mut watch, "field", "hellx", (5, 5), 2.5), Some(5));

    // Extending the pause by typing again moves the deadline forward; the earlier deadline
    // must not settle the word.
    assert_eq!(pause::observe(&mut watch, "field", "hellxx", (6, 6), 2.6), Some(6));
    assert_eq!(pause::tick(&mut watch, 2.6), (Some(2.6 + pause::PAUSE), false));
    assert_eq!(pause::tick(&mut watch, 3.0), (None, false));
    assert_eq!(pause::observe(&mut watch, "field", "hellxx", (6, 6), 3.0), Some(6));

    // At the new deadline, the pause settles and requests one redraw.
    assert_eq!(pause::tick(&mut watch, 2.6 + pause::PAUSE), (None, true));
    assert_eq!(pause::observe(&mut watch, "field", "hellxx", (6, 6), 4.0), None);
    assert_eq!(pause::tick(&mut watch, 4.0), (None, false));
}

#[test]
fn pause_selection_and_field_switch_stay_settled() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut watch = None;
    assert_eq!(pause::observe(&mut watch, "a", "teh", (3, 3), 1.0), None);
    assert_eq!(pause::observe(&mut watch, "a", "tehh", (4, 4), 1.5), Some(4));
    // Switching to another field resets the watch to settled with no carried-over wake.
    assert_eq!(pause::observe(&mut watch, "b", "other", (5, 5), 1.6), None);
    assert_eq!(pause::tick(&mut watch, 1.6), (None, false));

    // A non-empty selection after typing does not hide a caret word.
    assert_eq!(pause::observe(&mut watch, "b", "other!", (1, 6), 2.0), None);
}

#[test]
fn pause_caret_moved_clears_pending_wake_and_stale_attempt_is_ignored() {
    use rune_core::machine::Seq;
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Watch-level regression: typing schedules a wake, then CaretMoved cancels the pause before
    // tick runs; tick must NOT return the stale scheduled wake.
    let mut watch = None;
    assert_eq!(pause::observe(&mut watch, "field", "teh", (3, 3), 1.0), None);
    assert_eq!(pause::observe(&mut watch, "field", "tehh", (4, 4), 2.0), Some(4));
    assert_eq!(watch.as_ref().unwrap().wake, Some(2.0 + pause::PAUSE));

    // Caret moves without typing -> settles immediately and clears the pending wake.
    assert_eq!(pause::observe(&mut watch, "field", "tehh", (1, 1), 2.1), None);
    assert_eq!(watch.as_ref().unwrap().wake, None);
    assert_eq!(pause::tick(&mut watch, 2.1), (None, false));
    assert_eq!(pause::tick(&mut watch, 3.5), (None, false));

    // Already-due typing pause settles directly on tick without handing out an expired wake.
    assert_eq!(pause::observe(&mut watch, "field", "tehhh", (5, 5), 4.0), Some(5));
    assert_eq!(pause::tick(&mut watch, 5.5), (None, true));
    assert_eq!(watch.as_ref().unwrap().wake, None);

    // State-machine-level Attempt fencing: stale tick from an earlier typing attempt after
    // CaretMoved + re-typing must be ignored even when `now` is past the new deadline.
    let mut seq = Seq::default();
    let (p1, eff1) = pause::step(&mut seq, pause::Pause::Settled, pause::Event::Typed { caret: 3, now: 1.0 });
    let Some(pause::Effect::WakeAt { attempt: a1, at: due1 }) = eff1 else { panic!("expected WakeAt") };
    assert_eq!(due1, 1.0 + pause::PAUSE);

    let (p2, eff2) = pause::step(&mut seq, p1, pause::Event::CaretMoved);
    assert_eq!(p2, pause::Pause::Settled);
    assert_eq!(eff2, Some(pause::Effect::Redraw));

    let (p3, eff3) = pause::step(&mut seq, p2, pause::Event::Typed { caret: 4, now: 1.5 });
    let Some(pause::Effect::WakeAt { attempt: a2, at: due2 }) = eff3 else { panic!("expected second WakeAt") };
    assert_ne!(a1, a2);
    assert_eq!(due2, 1.5 + pause::PAUSE);

    // Stale wake from a1 arrives after CaretMoved and even past due2 -> must be ignored.
    let (after_stale, stale_eff) = pause::step(&mut seq, p3, pause::Event::Tick { attempt: a1, now: 10.0 });
    assert_eq!(after_stale, p3);
    assert_eq!(stale_eff, None);

    // Matching wake for a2 before due2 stays typing; at due2 settles.
    let (before_due, early_eff) = pause::step(&mut seq, p3, pause::Event::Tick { attempt: a2, now: due2 - 0.1 });
    assert_eq!(before_due, p3);
    assert_eq!(early_eff, None);
    let (settled, due_eff) = pause::step(&mut seq, p3, pause::Event::Tick { attempt: a2, now: due2 });
    assert_eq!(settled, pause::Pause::Settled);
    assert_eq!(due_eff, Some(pause::Effect::Redraw));
}

#[test]
fn web_dict_waiters_survive_sibling_dict_completing_and_deduplicate() {
    let mut store = web::DictStore::<u8>::default();
    let (w_en, c_en) = make_wake();
    let (w_de, c_de) = make_wake();
    let (w_both, c_both) = make_wake();

    // Window 1 asks for en-US, Window 2 asks for de-DE, Window 3 asks for both concurrently.
    assert_eq!(store.prepare(&s(&["en-US"]), Some(&w_en)), (false, s(&["en-US"])));
    assert_eq!(store.prepare(&s(&["de-DE"]), Some(&w_de)), (false, s(&["de-DE"])));
    // Repeated prepare on an already-loading dict starts no duplicate fetch and deduplicates waiters.
    assert_eq!(store.prepare(&s(&["en_us", "de_de"]), Some(&w_both)), (false, Vec::<String>::new()));
    assert_eq!(store.prepare(&s(&["de-DE"]), Some(&w_de)), (false, Vec::<String>::new()));
    assert_eq!(store.prepare(&s(&["en-US", "de-DE"]), Some(&w_both)), (false, Vec::<String>::new()));

    // Dict A (en-US) finishes first: notifies w_en and w_both once each (deduped), leaving w_de
    // untouched AND leaving w_both registered on de-DE.
    let woken_a = store.finish("en-US", Some(1));
    assert_eq!(woken_a.len(), 2, "only en-US waiters (deduplicated) should be drained");
    notify_all(woken_a);
    assert_eq!(c_en.load(Ordering::Relaxed), 1);
    assert_eq!(c_de.load(Ordering::Relaxed), 0, "waiter for dict B must not be woken by dict A");
    assert_eq!(c_both.load(Ordering::Relaxed), 1);
    assert!(w_both.take_visible(), "Window 3 drains its wake from dict A");
    assert_eq!(store.active_ready(&s(&["en-US", "de-DE"])), vec![&1]);

    // Preparing en-US alone is now ready; preparing de-DE is still loading.
    assert_eq!(store.prepare(&s(&["en-US"]), Some(&w_en)), (true, Vec::<String>::new()));
    assert_eq!(store.prepare(&s(&["de-DE"]), None), (false, Vec::<String>::new()));

    // Dict B (de-DE) now finishes: notifies w_de (which survived dict A completing!) and w_both.
    let woken_b = store.finish("de-DE", Some(2));
    assert_eq!(woken_b.len(), 2, "de-DE waiters (w_de and w_both, deduplicated) must survive dict A");
    notify_all(woken_b);
    assert_eq!(c_en.load(Ordering::Relaxed), 1);
    assert_eq!(c_de.load(Ordering::Relaxed), 1, "waiter for dict B must still be woken when dict B finishes");
    assert_eq!(c_both.load(Ordering::Relaxed), 2);
    assert_eq!(store.active_ready(&s(&["en-US", "de-DE"])), vec![&1, &2]);

    // Failed dictionary notifies its own waiters once and marks itself settled so it does not retry.
    let (w_fr, c_fr) = make_wake();
    assert_eq!(store.prepare(&s(&["fr-FR"]), Some(&w_fr)), (false, s(&["fr-FR"])));
    notify_all(store.finish("fr-FR", None));
    assert_eq!(c_fr.load(Ordering::Relaxed), 1);
    assert_eq!(store.prepare(&s(&["fr-FR"]), Some(&w_fr)), (true, Vec::<String>::new()));
    assert!(store.active_ready(&s(&["fr-FR"])).is_empty());
}

#[test]
fn non_checkable_inputs_short_circuit_without_worker_or_com_init() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let checked_before = CHECKED.with_borrow(|checked| checked.entries.len());
    let words_before = WORDS.with_borrow(|w| (w.known.len(), w.lines.len(), w.asked.len()));
    // Snapshot process-global Windows worker/COM counters before the test so assertions stay
    // isolated even under `--test-threads=1` if a sibling test initializes COM earlier.
    #[cfg(target_os = "windows")]
    let (started_before, factory_inits_before) = (worker::is_started(), platform::factory_init_count());

    let skipped = ["", "   \n\t ", "12345", "...", "/", "@", "---", ":)", "a", "a b c", "/h", "1 + 2 = 3"];
    for text in skipped {
        assert!(!has_checkable_word(text), "{text:?} must not trigger spellcheck");
        assert!(misspelled(text, None).is_empty());
        assert_eq!(misspelled_at(text, 0), None);
        assert!(suggest(text).is_empty());
    }
    assert!(is_checkable_token("ok"));
    assert!(is_checkable_token("teh"));
    assert!(is_checkable_token("don't"));
    assert!(is_checkable_token("café"));
    assert!(has_checkable_word("123 hello 456"));
    assert_eq!(words("123 hello ... a wrld").collect::<Vec<_>>(), vec![(4, "hello"), (16, "wrld")]);
    assert_eq!(misspelled_at("hello", 99), None);

    learn("");
    learn("   \t\n ");
    worker::ask(0, Vec::new(), &worker::Inbox::new(), None);

    CHECKED.with_borrow(|checked| {
        assert_eq!(checked.entries.len(), checked_before, "non-checkable queries must not populate CHECKED");
    });
    WORDS.with_borrow(|w| {
        assert_eq!(
            (w.known.len(), w.lines.len(), w.asked.len()),
            words_before,
            "non-checkable queries must not populate WORDS",
        );
    });

    #[cfg(target_os = "windows")]
    {
        for text in skipped {
            assert!(platform::misspelled(text).is_empty());
            assert!(platform::suggest(text).is_empty());
        }
        platform::learn("");
        platform::learn("   ");
        assert_eq!(worker::is_started(), started_before, "empty/non-checkable queries must not spawn rune-spell worker");
        assert_eq!(
            platform::factory_init_count(),
            factory_inits_before,
            "empty/non-checkable queries must not initialize Windows COM SpellCheckerFactory",
        );
    }
}

#[test]
fn suggestion_wire_codec_round_trips_and_clamps() {
    let mut buf = Vec::new();

    // Empty suggestion list encodes to 0 bytes and decodes back to empty.
    wire::encode_suggestions::<&str>(&[], &mut buf).expect("encode empty");
    assert!(buf.is_empty());
    assert_eq!(wire::decode_suggestions(&buf), Ok(Vec::new()));

    // Mixed ASCII, apostrophe, accented Latin, and RTL UTF-8 round-trip losslessly.
    let items = ["hello", "don't", "don\u{2019}t", "café", "مرحبا"];
    wire::encode_suggestions(&items, &mut buf).expect("encode unicode suggestions");
    assert_eq!(
        wire::decode_suggestions(&buf),
        Ok(items.iter().map(|s| (*s).to_owned()).collect())
    );

    // Clamped encoder caps count, skips oversized entries, and preserves valid neighbors.
    let long = "x".repeat(wire::MAX_SUGGESTION_BYTES + 1);
    let mixed = ["first", long.as_str(), "second", "third"];
    let len = wire::encode_suggestions_clamped(&mixed, 2, &mut buf);
    assert_eq!(len, buf.len());
    assert_eq!(
        wire::decode_suggestions(&buf),
        Ok(vec!["first".to_owned(), "second".to_owned()])
    );

    // Zero limit or all-oversized entries yield 0 bytes cleanly.
    assert_eq!(wire::encode_suggestions_clamped(&items, 0, &mut buf), 0);
    assert!(buf.is_empty());
    assert_eq!(
        wire::encode_suggestions_clamped(&[long.as_str()], 5, &mut buf),
        0
    );
    assert!(buf.is_empty());

    // Clamped encoder never exceeds MAX_SUGGESTIONS even if caller asks for more.
    let many: Vec<String> = (0..wire::MAX_SUGGESTIONS + 10)
        .map(|i| format!("w{i}"))
        .collect();
    let clamped_len = wire::encode_suggestions_clamped(&many, usize::MAX, &mut buf);
    assert_eq!(clamped_len, buf.len());
    let decoded = wire::decode_suggestions(&buf).expect("decode clamped");
    assert_eq!(decoded.len(), wire::MAX_SUGGESTIONS);
    assert_eq!(decoded[0], "w0");
    assert_eq!(
        decoded[wire::MAX_SUGGESTIONS - 1],
        format!("w{}", wire::MAX_SUGGESTIONS - 1)
    );
}

#[test]
fn suggestion_wire_codec_rejects_malformed_truncated_and_oversized_payloads() {
    let mut buf = Vec::new();

    let too_many = vec!["ok"; wire::MAX_SUGGESTIONS + 1];
    assert_eq!(wire::encode_suggestions(&too_many, &mut buf), Err(wire::WireError::TooManySuggestions));
    let too_long = "a".repeat(wire::MAX_SUGGESTION_BYTES + 1);
    assert_eq!(wire::encode_suggestions(&[too_long.as_str()], &mut buf), Err(wire::WireError::SuggestionTooLong));
    for n in 1..4 {
        assert_eq!(wire::decode_suggestions(&vec![0u8; n]), Err(wire::WireError::Truncated));
    }
    assert_eq!(wire::decode_suggestions(&vec![0u8; wire::MAX_WIRE_BYTES + 1]), Err(wire::WireError::Oversized));
    let bad_count = ((wire::MAX_SUGGESTIONS as u32) + 1).to_le_bytes();
    assert_eq!(wire::decode_suggestions(&bad_count), Err(wire::WireError::TooManySuggestions));
    let mut trunc_len = 1u32.to_le_bytes().to_vec();
    trunc_len.extend_from_slice(&[0u8, 0u8]);
    assert_eq!(wire::decode_suggestions(&trunc_len), Err(wire::WireError::Truncated));
    let mut bad_entry_len = 1u32.to_le_bytes().to_vec();
    bad_entry_len.extend_from_slice(&((wire::MAX_SUGGESTION_BYTES as u32) + 1).to_le_bytes());
    assert_eq!(wire::decode_suggestions(&bad_entry_len), Err(wire::WireError::SuggestionTooLong));
    let mut trunc_body = 1u32.to_le_bytes().to_vec();
    trunc_body.extend_from_slice(&5u32.to_le_bytes());
    trunc_body.extend_from_slice(b"abc");
    assert_eq!(wire::decode_suggestions(&trunc_body), Err(wire::WireError::Truncated));
    let mut bad_utf8 = 1u32.to_le_bytes().to_vec();
    bad_utf8.extend_from_slice(&2u32.to_le_bytes());
    bad_utf8.extend_from_slice(&[0xFF, 0xFE]);
    assert_eq!(wire::decode_suggestions(&bad_utf8), Err(wire::WireError::InvalidUtf8));
    wire::encode_suggestions(&["hello"], &mut buf).expect("encode valid");
    buf.push(0x00);
    assert_eq!(wire::decode_suggestions(&buf), Err(wire::WireError::TrailingBytes));
}

#[test]
fn web_module_machine_transitions_and_binary_validation() {
    use wasm_state::{
        ALL_EXPORTS_MASK, DEFAULT_WEB_SPELL_URL, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect,
        ModuleEvent, ModuleMachine, ModuleState, WASM_MAGIC, is_supported_import,
        is_valid_wasm_header, required_export_bit,
    };

    // Binary header & size bounds (8 B ..= 4 MiB).
    assert_eq!(MAX_WASM_BYTES, 4 * 1024 * 1024);
    assert!(is_valid_wasm_header(&WASM_MAGIC, MIN_WASM_BYTES));
    assert!(is_valid_wasm_header(&WASM_MAGIC, MAX_WASM_BYTES));
    assert!(!is_valid_wasm_header(&WASM_MAGIC, MIN_WASM_BYTES - 1));
    assert!(!is_valid_wasm_header(&WASM_MAGIC, MAX_WASM_BYTES + 1));
    assert!(!is_valid_wasm_header(b"<!do", 1024));
    assert!(!is_valid_wasm_header(b"\0as", 1024));

    // Exact exports bitmask and zero host imports.
    let required = [
        ("alloc", "function"),
        ("dealloc", "function"),
        ("out_ptr", "function"),
        ("load_dict", "function"),
        ("free_dict", "function"),
        ("check_word", "function"),
        ("suggest", "function"),
        ("add_word", "function"),
        ("memory", "memory"),
    ];
    let mut mask = 0u32;
    for (name, kind) in required {
        let bit = required_export_bit(name, kind);
        assert_ne!(bit, 0, "expected export bit for ({name}, {kind})");
        assert_eq!(mask & bit, 0, "export bits must be distinct");
        mask |= bit;
        // Wrong export kind must not match.
        let wrong_kind = if kind == "memory" {
            "function"
        } else {
            "memory"
        };
        assert_eq!(required_export_bit(name, wrong_kind), 0);
    }
    assert_eq!(mask, ALL_EXPORTS_MASK);
    assert_eq!(required_export_bit("unknown", "function"), 0);
    assert!(!is_supported_import("env", "anything", "function"));
    assert!(!is_supported_import("wbg", "__wbg_foo", "function"));

    // Explicit ModuleMachine lifecycle transitions.
    let mut m: ModuleMachine<&'static str> = ModuleMachine::default();
    assert_eq!(m.state(), &ModuleState::Unloaded);
    assert_eq!(m.url(), DEFAULT_WEB_SPELL_URL);
    assert!(m.ready_module().is_none());
    assert!(!m.is_failed());

    assert_eq!(m.step(ModuleEvent::SetUrl("   ".to_owned())), None);
    assert_eq!(m.step(ModuleEvent::SetUrl("spell.wasm".to_owned())), None);
    assert_eq!(m.step(ModuleEvent::SetUrl(" /assets/spell.wasm ".to_owned())), None);
    assert_eq!(m.url(), "/assets/spell.wasm");
    assert_eq!(m.step(ModuleEvent::Request), Some(ModuleEffect::StartFetch { attempt: 1, url: "/assets/spell.wasm".to_owned() }));
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(m.step(ModuleEvent::SetUrl("/v2/spell.wasm".to_owned())), Some(ModuleEffect::StartFetch { attempt: 2, url: "/v2/spell.wasm".to_owned() }));
    assert_eq!(m.step(ModuleEvent::Loaded { attempt: 1, module: "stale" }), None);
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(m.state(), &ModuleState::Loading { attempt: 2 });
    assert_eq!(m.step(ModuleEvent::Loaded { attempt: 2, module: "mod-v2" }), Some(ModuleEffect::ModuleReady));
    assert_eq!(m.ready_module(), Some(&"mod-v2"));
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(m.step(ModuleEvent::SetUrl("/v3/spell.wasm".to_owned())), Some(ModuleEffect::ResetForNewUrl));
    assert_eq!(m.state(), &ModuleState::Unloaded);
    assert_eq!(m.step(ModuleEvent::Request), Some(ModuleEffect::StartFetch { attempt: 3, url: "/v3/spell.wasm".to_owned() }));
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 3 }), Some(ModuleEffect::ModuleFailed));
    assert!(m.is_failed());
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(m.step(ModuleEvent::SetUrl("/v4/spell.wasm".to_owned())), Some(ModuleEffect::ResetForNewUrl));
    assert!(!m.is_failed());
    assert_eq!(m.state(), &ModuleState::Unloaded);

    // Public native no-op hook accepts &str and String cleanly.
    set_web_spell_url("/custom/spell.wasm");
    set_web_spell_url(String::from("/custom/spell2.wasm"));
}

#[test]
fn web_dict_store_parks_for_module_fails_cleanly_and_handles_trap_and_reset() {
    // Case 1: Dict finishes fetching BEFORE spell.wasm -> parked in PendingModule preserving waiters.
    let mut store = web::DictStore::<(u64, i32)>::default();
    let (w1, c1) = make_wake();
    let (w2, c2) = make_wake();
    assert!(!store.is_in_flight("en-US"));
    assert_eq!(
        store.prepare(&s(&["en-US"]), Some(&w1)),
        (false, s(&["en-US"]))
    );
    assert!(store.is_in_flight("en-US"));
    assert!(store.park_for_module(
        "en-US",
        web::PendingDict {
            aff: "SET UTF-8\n".to_owned(),
            dic: "1\nhello\n".to_owned(),
        }
    ));
    assert!(store.is_in_flight("en-US"));
    // While parked, prepare reports not-ready, starts no duplicate fetch, and registers new waiters.
    assert_eq!(
        store.prepare(&s(&["en-US"]), Some(&w2)),
        (false, Vec::<String>::new())
    );
    assert!(store.active_ready(&s(&["en-US"])).is_empty());

    // When spell.wasm becomes ready, take_pending_for_module hands back the payload while
    // keeping both w1 and w2 attached so finish() wakes both.
    let pending = store.take_pending_for_module();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, "en-US");
    assert_eq!(pending[0].1.dic, "1\nhello\n");
    notify_all(store.finish("en-US", Some((1, 0))));
    assert!(!store.is_in_flight("en-US"));
    assert_eq!(c1.load(Ordering::Relaxed), 1);
    assert_eq!(c2.load(Ordering::Relaxed), 1);
    assert_eq!(store.active_ready(&s(&["en-US"])), vec![&(1, 0)]);

    // Case 2: handle_trap allows up to MAX_TRAP_RELOADS clean reloads before failing closed.
    assert_eq!(store.prepare(&s(&["de-DE"]), None), (false, s(&["de-DE"])));
    store.finish("de-DE", Some((2, 0)));
    // Trap 1 on gen 1: evicts en-US for reload while leaving healthy gen 2 (de-DE) intact.
    assert!(store.handle_trap(|&(gen_id, _)| gen_id == 1));
    assert!(store.active_ready(&s(&["en-US"])).is_empty());
    assert_eq!(store.active_ready(&s(&["de-DE"])), vec![&(2, 0)]);
    // Duplicate trap report for already-evicted gen 1 is a no-op and does not burn reload budget.
    assert!(!store.handle_trap(|&(gen_id, _)| gen_id == 1));
    // Reload en-US on fresh gen 3 -> Trap 2 still evicts for reload (budget == MAX_TRAP_RELOADS).
    assert_eq!(
        store.prepare(&s(&["en-US"]), None),
        (false, s(&["en-US"]))
    );
    store.finish("en-US", Some((3, 0)));
    assert!(store.handle_trap(|&(gen_id, _)| gen_id == 3));
    assert_eq!(
        store.prepare(&s(&["en-US"]), None),
        (false, s(&["en-US"]))
    );
    // Reload en-US on gen 4 -> Trap 3 exhausts MAX_TRAP_RELOADS and fails closed to Dict::Failed.
    store.finish("en-US", Some((4, 0)));
    assert_eq!(web::MAX_TRAP_RELOADS, 2);
    assert!(!store.handle_trap(|&(gen_id, _)| gen_id == 4));
    assert!(store.active_ready(&s(&["en-US"])).is_empty());
    assert_eq!(
        store.prepare(&s(&["en-US"]), None),
        (true, Vec::<String>::new()),
        "exhausted trap budget must settle as Dict::Failed without looping"
    );

    // Case 3: spell.wasm fails while one dict is PendingModule and another is Loading.
    let (w_es, c_es) = make_wake();
    let (w_fr, c_fr) = make_wake();
    assert_eq!(
        store.prepare(&s(&["es-ES", "fr-FR"]), Some(&w_es)),
        (false, s(&["es-ES", "fr-FR"]))
    );
    assert_eq!(
        store.prepare(&s(&["fr-FR"]), Some(&w_fr)),
        (false, Vec::<String>::new())
    );
    assert!(store.park_for_module(
        "es-ES",
        web::PendingDict {
            aff: "SET UTF-8\n".to_owned(),
            dic: "1\nhola\n".to_owned(),
        }
    ));
    let failed_waiters = store.fail_all_pending();
    assert_eq!(
        failed_waiters.len(),
        2,
        "w_es and w_fr should be deduplicated across slots"
    );
    notify_all(failed_waiters);
    assert_eq!(c_es.load(Ordering::Relaxed), 1);
    assert_eq!(c_fr.load(Ordering::Relaxed), 1);
    // Stale completion on already-Failed slot does not overwrite or re-wake.
    assert!(store.finish("fr-FR", Some((2, 1))).is_empty());
    assert!(store.active_ready(&s(&["fr-FR"])).is_empty());

    // Case 4: reset clears all slots, restores trap reload budget, and wakes in-flight waiters.
    let (w_it, c_it) = make_wake();
    assert_eq!(
        store.prepare(&s(&["it-IT"]), Some(&w_it)),
        (false, s(&["it-IT"]))
    );
    notify_all(store.reset());
    assert_eq!(c_it.load(Ordering::Relaxed), 1);
    assert!(store.active_ready(&s(&["de-DE"])).is_empty());
    assert_eq!(store.prepare(&s(&["de-DE"]), None), (false, s(&["de-DE"])));
    store.finish("de-DE", Some((5, 0)));
    assert!(
        store.handle_trap(|&(gen_id, _)| gen_id == 5),
        "reset must restore bounded trap reload budget for a new module lifecycle"
    );
}

#[test]
fn web_dict_store_all_ready_and_deselected_eviction_prevent_slot_exhaustion() {
    let mut store = web::DictStore::<i32>::default();
    assert_eq!(store.prepare(&s(&["en-US", "de-DE"]), None), (false, s(&["en-US", "de-DE"])));
    store.finish("en-US", Some(0));
    store.finish("de-DE", Some(1));
    assert_eq!(store.active_ready(&s(&["de-DE"])), vec![&1]);
    assert_eq!(store.all_ready(), vec![&0, &1]);
    let (w_fr, c_fr) = make_wake();
    assert_eq!(store.prepare(&s(&["fr-FR"]), Some(&w_fr)), (false, s(&["fr-FR"])));
    let (evicted, woken) = store.evict_deselected(&s(&["de-DE"]));
    assert_eq!(evicted, vec![0]);
    assert_eq!(woken.len(), 1);
    notify_all(woken);
    assert_eq!(c_fr.load(Ordering::Relaxed), 1);
    assert_eq!(store.all_ready(), vec![&1]);
    // Stale completion for evicted fr-FR is ignored cleanly.
    assert!(!store.is_in_flight("fr-FR"));
    assert!(store.finish("fr-FR", Some(2)).is_empty());

    // Cycling through > 16 distinct languages never exceeds 1 live slot when deselected slots are
    // evicted before loading the next language.
    for idx in 0..24 {
        let tag = format!("l{idx}-US");
        let keep = vec![tag.clone()];
        let (freed, _) = store.evict_deselected(&keep);
        assert_eq!(freed.len(), 1);
        assert_eq!(store.prepare(&keep, None), (false, keep.clone()));
        store.finish(&tag, Some(idx % 16));
        assert_eq!(store.all_ready().len(), 1);
    }
}

#[test]
fn web_misspelled_across_fails_open_when_unchecked_or_trapped() {
    use web::{CheckOutcome, misspelled_across};

    let text = "hello teh wrld";

    // When every active handle returns Skipped (e.g. Unavailable), checked_any == false -> fail
    // open with zero misspelled words instead of red-underlining the whole document.
    assert_eq!(
        misspelled_across(&[0u32, 1u32], text, |_, _| CheckOutcome::Skipped),
        (Vec::new(), None)
    );

    // One Skipped handle + one live handle rejecting "teh" and "wrld" still marks both words.
    let (found, trapped) = misspelled_across(&[0u32, 1u32], text, |h, word| {
        if h == 0 {
            CheckOutcome::Skipped
        } else if word == "hello" {
            CheckOutcome::Correct
        } else {
            CheckOutcome::Misspelled
        }
    });
    assert_eq!(trapped, None);
    let words: Vec<&str> = found.iter().map(|&(a, b)| &text[a..b]).collect();
    assert_eq!(words, vec!["teh", "wrld"]);

    // A word accepted by ANY active dictionary is correct (multilingual semantics).
    let (multi, trapped) = misspelled_across(&[0u32, 1u32], "hello welt wrld", |h, word| {
        match (h, word) {
            (0, "hello") | (1, "welt") => CheckOutcome::Correct,
            _ => CheckOutcome::Misspelled,
        }
    });
    assert_eq!(trapped, None);
    assert_eq!(multi, vec![(11, 15)]);

    // Guest trap aborts immediately, fails open with empty ranges, and reports trapped gen_id.
    let mut calls = 0usize;
    let (on_trap, trap_gen) = misspelled_across(&[7u64], text, |gen_id, _| {
        calls += 1;
        CheckOutcome::Trapped(gen_id)
    });
    assert!(on_trap.is_empty());
    assert_eq!(trap_gen, Some(7));
    assert_eq!(calls, 1, "trap must short-circuit remaining words");
}

#[test]
fn hunspell_misspelled_with_matches_direct_rune_hunspell_parity() {
    let aff = b"SET UTF-8\nTRY esianrtolcdugmphbyfvkwz'\nSFX S Y 1\nSFX S 0 s .\n";
    let dic = b"5\nhello\nworld\ncat/S\ndon't\nspelling\n";
    let dict = hunspell::parse(aff, dic).expect("parse test dict");
    let text = "Hello world, don't miss cats or teh wrld! HTTP camelCase a/b foo_bar a::b 1234";
    let direct = hunspell::misspelled(&[&dict], text);
    let via_predicate = hunspell::misspelled_with(text, |word| dict.check(word));
    assert_eq!(via_predicate, direct);
    let bad: Vec<&str> = via_predicate.iter().map(|&(a, b)| &text[a..b]).collect();
    assert_eq!(bad, vec!["miss", "or", "teh", "wrld"]);
}

#[test]
fn words_overflow_shrinks_backing_capacity_and_tracks_spell_caches_gauge() {
    assert_eq!(SPELL_CACHES_GAUGE.name(), "rune.spell.caches");
    assert_eq!(SPELL_CACHES_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let mut w = Words::default();
    assert_eq!(w.backing_bytes(), 0);
    assert_eq!(w.gauge.bytes(), 0);

    for i in 0..=MAX_WORDS {
        w.insert_line(i as u64, Box::from(&[(0u32, 3u32)][..]));
        w.insert_known(format!("word{i}").into_boxed_str(), Box::from(&[(0u32, 4u32)][..]));
    }
    w.sync_gauge();

    let peak_lines_cap = w.lines.capacity();
    let peak_known_cap = w.known.capacity();
    let peak_bytes = w.backing_bytes();
    assert!(peak_lines_cap >= MAX_WORDS, "lines table grew past MAX_WORDS");
    assert!(peak_known_cap >= MAX_WORDS, "known table grew past MAX_WORDS");
    assert!(peak_bytes > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(w.gauge.bytes(), peak_bytes);
        assert!(SPELL_CACHES_GAUGE.get() >= peak_bytes as i64);
    }

    w.clear_lines_if_over();
    w.clear_known_if_over(1);
    w.sync_gauge();

    assert!(w.lines.is_empty());
    assert!(w.known.is_empty());
    assert!(
        w.lines.capacity() <= RESET_CAPACITY * 2,
        "lines capacity must shrink after hitting MAX_WORDS (got {}, peak {})",
        w.lines.capacity(),
        peak_lines_cap,
    );
    assert!(
        w.known.capacity() <= RESET_CAPACITY * 2,
        "known capacity must shrink after hitting MAX_WORDS (got {}, peak {})",
        w.known.capacity(),
        peak_known_cap,
    );
    let shrunk_bytes = w.backing_bytes();
    assert!(
        shrunk_bytes < peak_bytes / 10,
        "shrunk backing bytes ({shrunk_bytes}) must drop sharply from peak ({peak_bytes})",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(w.gauge.bytes(), shrunk_bytes);
        assert!(SPELL_CACHES_GAUGE.get() >= shrunk_bytes as i64);
    }

    // Large `asked` burst shrinks cleanly once pending words drain back.
    for i in 0..(RESET_CAPACITY * 6) {
        w.insert_asked(format!("pending{i}").into_boxed_str());
    }
    let peak_asked_cap = w.asked.capacity();
    assert!(peak_asked_cap > RESET_CAPACITY * 2);
    for i in 0..(RESET_CAPACITY * 6) {
        w.remove_asked(&format!("pending{i}"));
    }
    w.shrink_asked();
    w.sync_gauge();
    assert_eq!(w.asked.capacity(), 0, "empty oversized asked set must drop its bucket table");

    drop(w);
    assert!(SPELL_CACHES_GAUGE.get() >= 0, "rune.spell.caches must never underflow");
}

#[test]
fn checked_cache_and_worker_done_queue_balance_spell_caches_gauge() {
    let mut checked = CheckedCache::default();
    for i in 0..=256u64 {
        checked.insert(i, Rc::from(&[(0usize, 3usize)][..]));
    }
    // Overwriting an existing key adjusts payload accounting without drift.
    checked.insert(0, Rc::from(&[(0usize, 3usize), (4usize, 8usize)][..]));
    checked.sync_gauge();
    let grown = checked.backing_bytes();
    checked.insert(0, Rc::from(&[(0usize, 3usize)][..]));
    checked.sync_gauge();
    let checked_bytes = checked.backing_bytes();
    assert!(checked_bytes > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(grown - checked_bytes, std::mem::size_of::<(usize, usize)>());
        assert_eq!(checked.gauge.bytes(), checked_bytes);
        assert!(SPELL_CACHES_GAUGE.get() >= checked_bytes as i64);
    }

    assert!(checked.clear_overflow());
    checked.sync_gauge();
    assert!(checked.entries.is_empty());
    assert_eq!(checked.entries.capacity(), 0, "overflowed CHECKED must release bucket table");
    assert_eq!(checked.backing_bytes(), 0);
    assert_eq!(checked.gauge.bytes(), 0);
    drop(checked);

    let mut done = worker::DoneQueue::new();
    done.push_batch(
        1,
        vec![
            (Box::<str>::from("teh"), Box::from(&[(0u32, 3u32)][..])),
            (Box::<str>::from("wrld"), Box::from(&[(0u32, 4u32)][..])),
        ],
    );
    let done_bytes = done.backing_bytes();
    assert!(done_bytes > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(done.gauge.bytes(), done_bytes);
        assert!(SPELL_CACHES_GAUGE.get() >= done_bytes as i64);
    }

    let taken = done.take_all();
    assert_eq!(taken.len(), 2);
    assert_eq!(done.backing_bytes(), 0);
    assert_eq!(done.gauge.bytes(), 0);
    drop(done);
    assert!(SPELL_CACHES_GAUGE.get() >= 0, "rune.spell.caches must never underflow");
}

#[test]
fn uax29_word_bounds_split_cjk_into_single_chars_skipped_by_checked() {
    let zh: Vec<(usize, &str)> = word_bounds::split_word_bound_indices("中文").collect();
    assert_eq!(zh, vec![(0, "中"), (3, "文")]);
    for &(_, seg) in &zh {
        assert!(!hunspell::checked(seg), "single CJK ideograph {seg:?} must be skipped by checked()");
    }
    assert!(hunspell::misspelled_with("中文", |_| false).is_empty());

    // Mixed Latin + CJK keeps Latin words intact while skipping per-ideograph CJK segments.
    let mixed = "hello中文helo";
    let mixed_segs: Vec<(usize, &str)> = word_bounds::split_word_bound_indices(mixed).collect();
    assert_eq!(mixed_segs, vec![(0, "hello"), (5, "中"), (8, "文"), (11, "helo")]);
    let bad = hunspell::misspelled_with(mixed, |w| w == "hello");
    assert_eq!(bad, vec![(11, 15)]);

    // Hiragana and Thai also split per character under pure UAX #29 WB999.
    let hira: Vec<&str> = word_bounds::split_word_bound_indices("ひらがな").map(|(_, s)| s).collect();
    assert_eq!(hira, vec!["ひ", "ら", "が", "な"]);
    assert!(hunspell::misspelled_with("ひらがな ภาษา", |_| false).is_empty());

    // Apostrophe contractions remain single words.
    let contr: Vec<&str> = word_bounds::split_word_bound_indices("don't").map(|(_, s)| s).collect();
    assert_eq!(contr, vec!["don't"]);
    let curly: Vec<&str> = word_bounds::split_word_bound_indices("don\u{2019}t").map(|(_, s)| s).collect();
    assert_eq!(curly, vec!["don\u{2019}t"]);
}

#[test]
fn worker_process_batch_isolates_inboxes_dedups_and_drops_stale_generations() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (inbox_a, inbox_b, inbox_stale) = (worker::Inbox::new(), worker::Inbox::new(), worker::Inbox::new());
    let ((wake_a, hits_a), (wake_b, hits_b), (wake_stale, hits_stale)) = (make_wake(), make_wake(), make_wake());
    let jobs = vec![
        worker::Job { generation: 5, words: s(&["teh", "ok"]), inbox: Arc::clone(&inbox_a), wake: Some(Arc::downgrade(&wake_a)) },
        worker::Job { generation: 5, words: s(&["ok"]), inbox: Arc::clone(&inbox_b), wake: Some(Arc::downgrade(&wake_b)) },
        worker::Job { generation: 4, words: s(&["stale"]), inbox: Arc::clone(&inbox_stale), wake: Some(Arc::downgrade(&wake_stale)) },
    ];
    let mut seen = Vec::new();
    worker::process_batch(jobs, || 5, |words| {
        seen = words.iter().map(|&w| w.to_owned()).collect();
        words.iter().map(|&w| {
            let parts: Parts = if w == "teh" { Box::from(&[(0u32, 3u32)][..]) } else { Parts::default() };
            (Box::<str>::from(w), parts)
        }).collect()
    });
    assert_eq!(seen, s(&["ok", "teh"]));
    assert_eq!((hits_a.load(Ordering::Relaxed), hits_b.load(Ordering::Relaxed), hits_stale.load(Ordering::Relaxed)), (1, 0, 0));
    assert_eq!((inbox_a.take_arrived(), inbox_a.take_arrived(), inbox_b.take_arrived(), inbox_stale.take_arrived()), (true, false, false, false));
    let (got_a, got_b) = (inbox_a.take_all(), inbox_b.take_all());
    assert_eq!(got_a.len(), 2);
    assert_eq!((got_a[0].0, &*got_a[0].1, &*got_a[0].2), (5, "teh", &[(0, 3)][..]));
    assert_eq!((got_a[1].0, &*got_a[1].1, &*got_a[1].2), (5, "ok", &[][..]));
    assert_eq!(got_b.len(), 1);
    assert_eq!((got_b[0].0, &*got_b[0].1, &*got_b[0].2), (5, "ok", &[][..]));
    assert!(inbox_stale.take_all().is_empty());

    // Generation advancing mid-check drops the whole batch without pushing, flagging arrival, or waking.
    let (inbox_mid, (wake_mid, hits_mid)) = (worker::Inbox::new(), make_wake());
    let cur_gen = AtomicU64::new(7);
    worker::process_batch(
        vec![worker::Job { generation: 7, words: s(&["teh"]), inbox: Arc::clone(&inbox_mid), wake: Some(Arc::downgrade(&wake_mid)) }],
        || cur_gen.load(Ordering::Acquire),
        |_| { cur_gen.store(8, Ordering::Release); vec![(Box::<str>::from("teh"), Box::from(&[(0u32, 3u32)][..]))] },
    );
    assert!(inbox_mid.take_all().is_empty() && !inbox_mid.take_arrived() && hits_mid.load(Ordering::Relaxed) == 0);

    // Clean-only batch still delivers into its inbox without waking or setting the arrival flag.
    let (inbox_clean, (wake_clean, hits_clean)) = (worker::Inbox::new(), make_wake());
    worker::process_batch(
        vec![worker::Job { generation: 8, words: s(&["ok"]), inbox: Arc::clone(&inbox_clean), wake: Some(Arc::downgrade(&wake_clean)) }],
        || cur_gen.load(Ordering::Acquire),
        |_| vec![(Box::<str>::from("ok"), Parts::default())],
    );
    assert!(inbox_clean.take_all().len() == 1 && !inbox_clean.take_arrived() && hits_clean.load(Ordering::Relaxed) == 0);

    // Thread A's arrival flag never wakes or is consumed by Thread B, and survives re-entrant borrows.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let a0 = arrivals();
        let inbox_a_tls = WORDS.with_borrow(|w| Arc::clone(&w.inbox));
        WORDS.with_borrow_mut(|_| { inbox_a_tls.mark_arrived(); assert_eq!(arrivals(), a0); });
        std::thread::spawn(|| {
            let b0 = arrivals();
            WORDS.with_borrow(|_| assert_eq!(arrivals(), b0));
            assert_eq!(arrivals(), b0);
        }).join().unwrap();
        assert_eq!((arrivals(), arrivals()), (a0.wrapping_add(1), a0.wrapping_add(1)));
    }
}

#[test]
fn learn_trims_bumps_generation_and_resets_stale_words_and_inboxes() {
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = with_test_misspelled(|_| Vec::new());
    let (g0, c0) = (generation(), thread_learn_count());
    learn("");
    learn(" \t\n ");
    assert_eq!((generation(), thread_learn_count()), (g0, c0));

    CHECKED.with_borrow_mut(|c| { c.reset(g0); c.insert(1, Rc::from(&[(0usize, 3usize)][..])); });
    let old_inbox = WORDS.with_borrow_mut(|w| {
        w.reset(g0);
        w.insert_known(Box::from("qzword"), Box::from(&[(0u32, 6u32)][..]));
        w.insert_asked(Box::from("qzask"));
        w.inbox.push_batch(g0, vec![(Box::from("qzask"), Box::from(&[(0u32, 5u32)][..]))]);
        Arc::clone(&w.inbox)
    });

    learn("  qzword  ");
    let g1 = generation();
    assert!(g1 > g0 && thread_learn_count() == c0 + 1);
    let cg = CHECKED.with_borrow(|c| { assert!(c.entries.is_empty()); c.generation });
    assert!(cg > g0 && cg <= g1 && old_inbox.take_all().is_empty());
    // A late delivery into the replaced inbox must never enter the fresh cache.
    old_inbox.push_batch(cg, vec![(Box::from("qzword"), Box::from(&[(0u32, 6u32)][..]))]);
    WORDS.with_borrow_mut(|w| {
        assert!(w.generation == cg && w.known.is_empty() && w.asked.is_empty() && !Arc::ptr_eq(&w.inbox, &old_inbox));
        w.take_done();
        assert!(w.known.is_empty());
    });

    // A sibling thread's stale Words resets and drops queued results on take_done().
    let mut sibling = Words::for_generation(g0);
    sibling.insert_known(Box::from("qzword"), Box::from(&[(0u32, 6u32)][..]));
    sibling.insert_asked(Box::from("qzword"));
    let sib_old = Arc::clone(&sibling.inbox);
    sib_old.push_batch(g0, vec![(Box::from("qzword"), Box::from(&[(0u32, 6u32)][..]))]);
    sibling.take_done();
    assert!(sibling.generation >= g1 && sibling.known.is_empty() && sibling.asked.is_empty());
    assert!(!Arc::ptr_eq(&sibling.inbox, &sib_old) && sib_old.take_all().is_empty());
}

#[test]
fn pause_guards_non_finite_timestamps_without_dropping_pending_wake() {
    use rune_core::machine::Seq;
    let _lock = GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut seq = Seq::default();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(pause::step(&mut seq, pause::Pause::Settled, pause::Event::Typed { caret: 2, now: bad }), (pause::Pause::Settled, None));
        let (typing, eff) = pause::step(&mut seq, pause::Pause::Settled, pause::Event::Typed { caret: 2, now: 1.0 });
        let Some(pause::Effect::WakeAt { attempt, .. }) = eff else { panic!("expected WakeAt") };
        assert_eq!(pause::step(&mut seq, typing, pause::Event::Tick { attempt, now: bad }), (typing, None));
        assert_eq!(pause::step(&mut seq, typing, pause::Event::Typed { caret: 3, now: bad }), (pause::Pause::Settled, Some(pause::Effect::Redraw)));
    }
    let mut watch = None;
    assert_eq!(pause::observe(&mut watch, "f", "teh", (3, 3), 1.0), None);
    assert_eq!(pause::observe(&mut watch, "f", "tehh", (4, 4), 2.0), Some(4));
    let expected = Some(2.0 + pause::PAUSE);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(pause::tick(&mut watch, bad), (None, false));
        assert_eq!(watch.as_ref().unwrap().wake, expected);
        assert_eq!(pause::observe(&mut watch, "f", "tehh", (4, 4), 2.1), Some(4));
    }
    assert_eq!(pause::tick(&mut watch, 2.5), (expected, false));
    assert_eq!(watch.as_ref().unwrap().wake, None);
    assert_eq!(pause::observe(&mut watch, "f", "tehhh", (5, 5), f64::NAN), None);
    assert_eq!(watch.as_ref().unwrap().wake, None);

    // Non-finite tick surfaces per-inbox and async arrivals without clearing the pending finite wake.
    assert_eq!(pause::observe(&mut watch, "f", "tehhhh", (6, 6), 3.0), Some(6));
    WORDS.with_borrow(|w| w.inbox.mark_arrived());
    assert_eq!(pause::tick(&mut watch, f64::NAN), (None, true));
    assert_eq!(pause::tick(&mut watch, f64::NAN), (None, false));
    note_async_arrival();
    assert_eq!(pause::tick(&mut watch, f64::INFINITY), (None, true));
    assert_eq!(watch.as_ref().unwrap().wake, Some(3.0 + pause::PAUSE));
}
