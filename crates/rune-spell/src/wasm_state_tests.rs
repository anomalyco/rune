use super::*;

#[test]
fn spell_worker_machine_lifecycle_fallback_pagehide_fault_and_disposal() {
    let mut m = SpellWorkerMachine::default();
    assert_eq!(m.state(), SpellWorkerState::Idle);
    assert!(!m.is_worker_active());
    assert!(!m.is_fallback());

    // Unavailable Worker enters Fallback cleanly without spawning.
    let mut no_worker = SpellWorkerMachine::default();
    assert_eq!(no_worker.step(SpellWorkerEvent::Start { supports_worker: false }), None);
    assert!(no_worker.is_fallback());
    // PageHide while in Fallback leaves Fallback intact.
    assert_eq!(no_worker.step(SpellWorkerEvent::PageHide), None);
    assert!(no_worker.is_fallback());
    assert_eq!(
        no_worker.step(SpellWorkerEvent::Dispose),
        Some(SpellWorkerEffect::RejectPendingUnavailable)
    );
    assert!(no_worker.is_disposed());

    // Normal start -> Ready -> PageHide -> Idle (BFCache restore) -> Start -> Ready.
    assert_eq!(
        m.step(SpellWorkerEvent::Start { supports_worker: true }),
        Some(SpellWorkerEffect::SpawnWorker { worker_id: 1 })
    );
    assert!(m.is_worker_active());
    // Stale worker_id events are ignored.
    assert_eq!(m.step(SpellWorkerEvent::Ready { worker_id: 99, instance_gen: 7 }), None);
    assert_eq!(m.step(SpellWorkerEvent::InitFailed { worker_id: 99 }), None);
    assert_eq!(
        m.step(SpellWorkerEvent::Ready { worker_id: 1, instance_gen: 7 }),
        Some(SpellWorkerEffect::FlushQueued { instance_gen: 7 })
    );
    assert_eq!(m.ready_gen(), Some(7));

    // Browser `pagehide` terminates worker cleanly and returns to Idle so BFCache `pageshow`
    // lazily respawns a fresh Worker on demand.
    assert_eq!(
        m.step(SpellWorkerEvent::PageHide),
        Some(SpellWorkerEffect::TerminateForPageHide { worker_id: 1 })
    );
    assert_eq!(m.state(), SpellWorkerState::Idle);
    assert_eq!(
        m.step(SpellWorkerEvent::Start { supports_worker: true }),
        Some(SpellWorkerEffect::SpawnWorker { worker_id: 2 })
    );
    assert_eq!(
        m.step(SpellWorkerEvent::Ready { worker_id: 2, instance_gen: 8 }),
        Some(SpellWorkerEffect::FlushQueued { instance_gen: 8 })
    );

    // Live worker fault terminates worker and reports Trap for instance_gen 8.
    assert_eq!(
        m.step(SpellWorkerEvent::Faulted { worker_id: 2 }),
        Some(SpellWorkerEffect::TerminateAndTrap { worker_id: 2, instance_gen: 8 })
    );
    assert_eq!(m.state(), SpellWorkerState::Idle);

    // Respawn -> InitFailed transitions safely to main-thread Fallback.
    assert_eq!(
        m.step(SpellWorkerEvent::Start { supports_worker: true }),
        Some(SpellWorkerEffect::SpawnWorker { worker_id: 3 })
    );
    assert_eq!(
        m.step(SpellWorkerEvent::InitFailed { worker_id: 3 }),
        Some(SpellWorkerEffect::TerminateAndFallback { worker_id: 3 })
    );
    assert!(m.is_fallback());

    // Reset restores Idle; Dispose while Starting terminates deterministically.
    assert_eq!(m.step(SpellWorkerEvent::Reset), Some(SpellWorkerEffect::RejectPendingUnavailable));
    assert_eq!(m.state(), SpellWorkerState::Idle);
    assert_eq!(
        m.step(SpellWorkerEvent::Start { supports_worker: true }),
        Some(SpellWorkerEffect::SpawnWorker { worker_id: 4 })
    );
    assert_eq!(
        m.step(SpellWorkerEvent::Dispose),
        Some(SpellWorkerEffect::TerminateAndDispose { worker_id: 4 })
    );
    assert!(m.is_disposed());
    assert_eq!(m.step(SpellWorkerEvent::Start { supports_worker: true }), None);
}

#[test]
fn rw01_spell_wire_codecs_inline_suggestions_and_worker_cache_roundtrip() {
    let load = encode_load_dict_payload("SET UTF-8\n", "1\nhello\n", &["rune".to_owned()]).unwrap();
    let req = encode_rw01_request(42, &load).unwrap();
    assert_eq!(&req[..4], &WIRE_MAGIC);
    assert_eq!(req[4], WIRE_VERSION);
    assert_eq!(req[5], WIRE_KIND_REQUEST);
    assert_eq!(u32::from_le_bytes(req[8..12].try_into().unwrap()), 42);
    assert_eq!(u32::from_le_bytes(req[12..16].try_into().unwrap()) as usize, load.len());
    assert!(encode_rw01_request(0, &load).is_none());

    // Valid OK reply with dict_id = 3.
    let mut reply = Vec::new();
    reply.extend_from_slice(&WIRE_MAGIC);
    reply.push(WIRE_VERSION);
    reply.push(WIRE_KIND_REPLY_OK);
    reply.extend_from_slice(&0u16.to_le_bytes());
    reply.extend_from_slice(&42u32.to_le_bytes());
    reply.extend_from_slice(&4u32.to_le_bytes());
    reply.extend_from_slice(&3i32.to_le_bytes());
    let (kind, id, body) = decode_rw01_reply(&reply, 64).unwrap();
    assert_eq!((kind, id), (WIRE_KIND_REPLY_OK, 42));
    assert_eq!(decode_load_dict_reply(body), Some(3));

    // Reject bad magic, wrong kind, non-zero reserved, oversized payload.
    let mut bad = reply.clone();
    bad[0] = b'X';
    assert!(decode_rw01_reply(&bad, 64).is_none());
    let mut bad_kind = reply.clone();
    bad_kind[5] = WIRE_KIND_REQUEST;
    assert!(decode_rw01_reply(&bad_kind, 64).is_none());
    let mut bad_res = reply.clone();
    bad_res[6] = 1;
    assert!(decode_rw01_reply(&bad_res, 64).is_none());
    assert!(decode_rw01_reply(&reply, 2).is_none());

    // Check-words reply codec decodes statuses + inline suggestions and rejects invalid status/idx.
    let mut sug_wire = Vec::new();
    crate::wire::encode_suggestions(&["the", "tea"], &mut sug_wire).unwrap();
    let mut cw = Vec::new();
    cw.extend_from_slice(&2u32.to_le_bytes());
    cw.extend_from_slice(&[WORD_CORRECT, WORD_MISSPELLED]);
    cw.extend_from_slice(&1u32.to_le_bytes());
    cw.extend_from_slice(&1u32.to_le_bytes());
    cw.extend_from_slice(&(sug_wire.len() as u32).to_le_bytes());
    cw.extend_from_slice(&sug_wire);
    let parsed = decode_check_words_reply(&cw, 2).unwrap();
    assert_eq!(parsed.statuses, vec![WORD_CORRECT, WORD_MISSPELLED]);
    assert_eq!(parsed.suggestions, vec![(1, vec!["the".to_owned(), "tea".to_owned()])]);
    assert!(decode_check_words_reply(&cw, 1).is_none());

    // Remaining request payload encoders.
    assert_eq!(encode_free_dict_payload(2)[0], OP_FREE_DICT);
    assert_eq!(encode_check_words_payload(&[0], &["teh".to_owned()], 5).unwrap()[0], OP_CHECK_WORDS);
    assert_eq!(encode_suggest_payload(&[0], 5, "teh").unwrap()[0], OP_SUGGEST);
    assert_eq!(encode_add_word_payload(&[0], "rune").unwrap()[0], OP_ADD_WORD);

    // WorkerCache stores inline suggestions immediately, handles deferred large-doc wake, and bounds retries.
    let mut cache = WorkerCache::default();
    let epoch0 = cache.dict_epoch;
    let words = vec!["hello".to_owned(), "teh".to_owned()];
    let (needs_wake, prefetch) = cache.apply_check_reply(epoch0, &words, parsed);
    assert!(needs_wake);
    assert!(prefetch.is_empty(), "inline suggestions already populated cache");
    assert_eq!(cache.words.get("hello"), Some(&true));
    assert_eq!(cache.words.get("teh"), Some(&false));
    assert_eq!(cache.suggests.get("teh"), Some(&vec!["the".to_owned(), "tea".to_owned()]));

    // Deferred words wake even when a chunk has zero misspellings.
    cache.has_deferred_words = true;
    let clean = CheckWordsReply { statuses: vec![WORD_CORRECT], suggestions: Vec::new() };
    let (wake_deferred, _) = cache.apply_check_reply(epoch0, &["ok".to_owned()], clean);
    assert!(wake_deferred && !cache.has_deferred_words);

    // Bounded retries on transient batch failure.
    assert!(cache.clear_failed_batch(epoch0, &words));
    assert!(cache.clear_failed_batch(epoch0, &words));
    assert!(!cache.clear_failed_batch(epoch0, &words));

    // Invalidation bumps epoch and ignores stale replies.
    cache.invalidate();
    assert!(cache.words.is_empty() && cache.suggests.is_empty());
    let stale = CheckWordsReply { statuses: vec![WORD_MISSPELLED], suggestions: Vec::new() };
    let (stale_wake, _) = cache.apply_check_reply(epoch0, &["old".to_owned()], stale);
    assert!(!stale_wake);
}

#[test]
fn stamped_spell_url_applies_only_while_unloaded_and_explicit_set_url_always_wins() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert!(m.can_apply_stamped_url());
    assert!(!m.apply_stamped_url(None));
    assert!(!m.apply_stamped_url(Some("   ")));
    assert!(m.apply_stamped_url(Some("  spell.a1b2c3d4.wasm  ")));
    assert_eq!(m.url(), "spell.a1b2c3d4.wasm");
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "spell.a1b2c3d4.wasm".to_owned(),
        })
    );
    assert!(!m.can_apply_stamped_url());
    assert!(!m.apply_stamped_url(Some("spell.other.wasm")));
    assert_eq!(m.url(), "spell.a1b2c3d4.wasm");

    // Explicit SetUrl wins even when setting the default URL before Request.
    let mut custom: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(
        custom.step(ModuleEvent::SetUrl(DEFAULT_WEB_SPELL_URL.to_owned())),
        None
    );
    assert!(!custom.can_apply_stamped_url());
    assert!(!custom.apply_stamped_url(Some("spell.deadbeef.wasm")));
    assert_eq!(custom.url(), DEFAULT_WEB_SPELL_URL);
    assert_eq!(
        custom.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_SPELL_URL.to_owned(),
        })
    );

    // Explicit SetUrl after a stamped URL overrides cleanly.
    let mut overridden: ModuleMachine<u32> = ModuleMachine::new();
    assert!(overridden.apply_stamped_url(Some("spell.deadbeef.wasm")));
    assert_eq!(
        overridden.step(ModuleEvent::SetUrl("/cdn/spell.wasm".to_owned())),
        None
    );
    assert!(!overridden.can_apply_stamped_url());
    assert!(!overridden.apply_stamped_url(Some("spell.second.wasm")));
    assert_eq!(
        overridden.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "/cdn/spell.wasm".to_owned(),
        })
    );
}

#[test]
fn worker_cache_uses_random_state_and_preserves_prefetch_dedup() {
    use std::collections::hash_map::RandomState;

    fn assert_map<K, V>(_: &std::collections::HashMap<K, V, RandomState>) {}
    fn assert_set<K>(_: &std::collections::HashSet<K, RandomState>) {}

    let mut cache = WorkerCache::default();
    assert_map(&cache.words);
    assert_set(&cache.in_flight_words);
    assert_map(&cache.suggests);
    assert_set(&cache.in_flight_suggests);

    assert!(cache.in_flight_words.insert(Box::<str>::from("teh")));
    assert!(cache.in_flight_words.insert(Box::<str>::from("recieve")));
    assert!(cache.in_flight_words.insert(Box::<str>::from("skipme")));
    let batch = [
        "teh".to_owned(),
        "recieve".to_owned(),
        "teh".to_owned(),
        "skipme".to_owned(),
    ];
    let reply = CheckWordsReply {
        statuses: vec![WORD_MISSPELLED, WORD_MISSPELLED, WORD_MISSPELLED, WORD_SKIPPED],
        suggestions: Vec::new(),
    };
    let (needs_wake, prefetch) = cache.apply_check_reply(cache.dict_epoch, &batch, reply);
    assert!(needs_wake);
    assert_eq!(prefetch, vec!["teh".to_owned(), "recieve".to_owned()]);
    assert!(cache.in_flight_words.is_empty());
    assert!(cache.in_flight_suggests.contains("teh"));
    assert!(cache.in_flight_suggests.contains("recieve"));
    assert_eq!(cache.words.get("teh"), Some(&false));
    assert_eq!(cache.words.get("recieve"), Some(&false));
    assert!(!cache.words.contains_key("skipme"));

    cache.insert_suggest_result("teh", vec!["the".to_owned()]);
    assert!(!cache.in_flight_suggests.contains("teh"));
    assert_eq!(cache.suggests.get("teh"), Some(&vec!["the".to_owned()]));
    cache.invalidate();
    assert!(cache.in_flight_suggests.is_empty());
}
