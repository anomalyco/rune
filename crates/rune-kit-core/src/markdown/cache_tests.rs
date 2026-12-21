use super::*;

fn parses() -> (usize, usize) { PARSES.with(Cell::get) }

fn doc(prefix: &str) -> String {
    (0..60).map(|i| format!("{prefix} line {i} with **bold** and `code`.\n\n")).collect()
}

/// Two streams growing in turn each extend their own last block instead of making the other
/// one parse whole: a recent ring of four holds both views' prefixes.
#[test]
fn two_concurrent_streams_each_keep_extending_their_own_parse() {
    let (a, b) = (doc("alpha"), doc("beta"));
    let before = parses();
    let step = 40;
    let mut at = 0;
    while at < a.len().max(b.len()) {
        at = (at + step).min(a.len().max(b.len()));
        let ea = at.min(a.len());
        let eb = at.min(b.len());
        let (ap, _) = stream_cached_with_meta(&a[..ea], Dialect::default());
        let (bp, _) = stream_cached_with_meta(&b[..eb], Dialect::default());
        if at >= a.len() {
            assert_eq!(*ap.0, super::super::parser::parse_doc(&a, true).0, "alpha matches its whole parse");
        }
        if at >= b.len() {
            assert_eq!(*bp.0, super::super::parser::parse_doc(&b, true).0, "beta matches its whole parse");
        }
    }
    let (whole, tail) = (parses().0 - before.0, parses().1 - before.1);
    assert!(whole <= 4, "a few strings parse whole, not one per chunk: {whole} of 90");
    assert!(tail > 40, "both streams extend their own parse: {tail} tail parses");
    STREAMS.with_borrow(|c| {
        assert!((2..=4).contains(&c.recent.len()), "both streams keep a live prefix");
        assert!(c.recent[0].key.src.len() >= c.recent[1].key.src.len());
    });
}

#[test]
fn the_recent_ring_keeps_only_the_newest_four_sources() {
    for i in 0..7 {
        stream_cached_with_meta(&format!("document {i}\n\n- item"), Dialect::default());
    }
    STREAMS.with_borrow(|c| {
        assert_eq!(c.recent.len(), 4);
        assert_eq!(&*c.recent[0].key.src, "document 6\n\n- item");
        assert_eq!(&*c.recent[3].key.src, "document 3\n\n- item");
    });
}

#[test]
fn span_map_u32_round_trip_and_overflow_guard() {
    assert_eq!(std::mem::size_of::<super::parser::SpanMapEntry>(), 16);
    assert_eq!(std::mem::size_of::<(u32, u32, Style)>(), 12);

    let mut map = SpanMap::default();
    // Contiguous 1:1 entries coalesce cleanly.
    map.push(0..5, 0..5);
    map.push(5..11, 5..11);
    assert_eq!(map.0.len(), 1);
    assert_eq!(map.0[0].src(), 0..11);
    assert_eq!(map.0[0].out(), 0..11);

    // Shift and truncate round-trip exact byte coordinates.
    map.shift_src(100);
    assert_eq!(map.0[0].src(), 100..111);
    map.truncate_out(8);
    assert_eq!(map.0[0].src(), 100..108);
    assert_eq!(map.0[0].out(), 0..8);
    assert_eq!(map.map_ranges(&[102..106], "hello wo"), vec![2..6]);

    // Image alt-text ranges pack into u32 and truncate safely.
    map.set_images(&[(2, 7), (9, 12)]);
    map.truncate_out(5);
    assert_eq!(&*map.1, &[(2u32, 5u32)]);

    // Offsets past u32::MAX fail safely without panicking or wrapping.
    let huge = usize::try_from(u32::MAX).unwrap();
    let mut overflow = SpanMap::default();
    overflow.push(huge..huge.saturating_add(4), 0..4);
    assert!(overflow.0.is_empty(), "u32 overflow entry must be skipped safely");
    overflow.push(0..4, 0..4);
    overflow.shift_src(huge);
    assert!(overflow.0.is_empty(), "shift_src past u32::MAX must drop entry without wrapping");
}

#[test]
fn cache_budget_counts_actual_ast_heap_bytes_and_enforces_cap() {
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || { rt.invalidate(); rt.frame(0.01); };
    commit();

    // A styled document with many spans and links allocates well over 2 * src.len() on the
    // heap; the cache budget must reflect the real AST + map + meta footprint.
    let rich: String = (0..120)
        .map(|i| format!("- Item **{i}** with `code_{i}` and [link {i}](https://example.com/{i})\n"))
        .collect();
    let before = CACHE.with_borrow(|c| c.docs.bytes());
    doc_cached(&rich);
    let (charged, expected) = CACHE.with_borrow(|c| {
        let exp = c.expected_bytes(&rich, Dialect::default()).expect("cached");
        (c.docs.bytes().saturating_sub(before), exp)
    });
    assert_eq!(charged, expected);
    assert!(
        expected > 2 * rich.len(),
        "accurate AST accounting ({expected} B) must exceed the old 2 * src.len() ({} B) underestimate",
        2 * rich.len(),
    );

    // Verify CACHE_BYTES (4 MiB) and STREAM_BYTES (1 MiB) budgets are tightened and enforced.
    assert_eq!(CACHE_BYTES, 4 << 20);
    assert_eq!(STREAM_BYTES, 1 << 20);
    let mut evict_test = Cache::new(16 * 1024);
    for i in 0..8 {
        commit();
        let s: String = (0..60).map(|j| format!("doc {i} para {j} **bold** `x`\n\n")).collect();
        let parsed = parse_full(&s, super::parser::parse_doc_with_refs, false, Dialect::default(), None, true);
        let key = CacheKey::new(s.into(), Dialect::default(), None, i as u64);
        let b = bytes::parsed_heap_bytes(&key, &parsed);
        evict_test.docs.insert(key, parsed, b);
    }
    assert!(
        evict_test.docs.bytes() <= 16 * 1024 + 64 * 1024,
        "budget must evict cold entries rather than growing unboundedly: {}",
        evict_test.docs.bytes(),
    );
}

#[test]
fn markdown_trim_unused_sweeps_stale_docs_and_keeps_live_window_entries() {
    let mut rt_a = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut rt_b = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    // Seed Window B on its own live commit, plus a stale document from an earlier commit on Window A.
    rt_a.invalidate();
    rt_a.frame(0.01);
    let stale_doc = "stale markdown trim_unused probe **old**";
    doc_cached(stale_doc);
    rt_b.invalidate();
    rt_b.frame(0.01);
    let live_b_doc = "window b markdown trim_unused probe **live**";
    doc_cached(live_b_doc);

    // Advance Window A past STALE_COMMITS while Window B remains on its live commit.
    for _ in 0..=1025 {
        rt_a.invalidate();
        rt_a.frame(0.01);
    }
    let fresh_doc = "fresh markdown trim_unused probe **new**";
    doc_cached(fresh_doc);

    trim_unused();
    CACHE.with_borrow(|c| {
        assert!(c.peek(stale_doc, Dialect::default()).is_none(), "stale doc must be evicted by trim_unused");
        assert!(c.peek(live_b_doc, Dialect::default()).is_some(), "live Window B doc must stay warm on trim_unused");
        assert!(c.peek(fresh_doc, Dialect::default()).is_some(), "fresh doc must stay warm on trim_unused");
    });
}

#[test]
fn cache_recent_ring_trims_oversized_capacity_on_trim_and_rest() {
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.invalidate();
    rt.frame(0.01);

    let mut cache = Cache::new(64 * 1024);
    let dialect = Dialect::default();
    for i in 0..8 {
        let s = format!("recent ring probe {i}");
        let parsed = parse_full(&s, super::parser::parse_doc_with_refs, false, dialect, None, true);
        let mut h = FxStreamHasher::new();
        write_src_bytes(&mut h, s.as_bytes());
        let hash = finish_key_hash(&h, dialect, None);
        let key = CacheKey::new(copy_src_rc(&s), dialect, None, hash);
        let b = bytes::parsed_heap_bytes(&key, &parsed);
        cache.docs.insert(key.clone(), parsed, b);
        cache.remember(RecentEntry { key, src_hasher: h });
    }
    assert_eq!(cache.recent.len(), RECENT);

    cache.recent.reserve(64);
    let cap_before = cache.recent.capacity();
    cache.trim_unused();
    assert_eq!(cache.recent.len(), RECENT, "live entries must stay in recent ring");
    assert!(cache.recent.capacity() < cap_before, "trim_unused must shrink oversized recent ring");

    // Advance commit past live entries and rest: empty ring shrinks to 0 capacity.
    rt.invalidate();
    rt.frame(0.01);
    cache.rest();
    assert!(cache.recent.is_empty());
    assert_eq!(cache.recent.capacity(), 0);
    assert_eq!(cache.max_len, 0);
}

fn insert_weighted_doc(cache: &mut Cache, src: &str, weight: usize) -> Rc<str> {
    let dialect = Dialect::default();
    let parsed = parse_full(src, super::parser::parse_doc_with_refs, false, dialect, None, true);
    let mut h = FxStreamHasher::new();
    write_src_bytes(&mut h, src.as_bytes());
    let hash = finish_key_hash(&h, dialect, None);
    let rc = copy_src_rc(src);
    let key = CacheKey::new(Rc::clone(&rc), dialect, None, hash);
    cache.docs.insert(key.clone(), parsed, weight);
    cache.max_len = cache.max_len.max(src.len());
    cache.remember(RecentEntry { key, src_hasher: h });
    rc
}

#[test]
fn cache_rest_evicts_oversized_live_entry_and_keeps_small_entry_warm() {
    std::thread::spawn(|| {
        let mut rt =
            rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        rt.invalidate();
        rt.frame(0.01);

        let dialect = Dialect::default();
        let oversized = 4 << 20;
        let small_bytes = 256usize;
        let big_src = "oversized markdown document **body**";
        let small_src = "small note";

        // Single oversized entry (> 3 MiB docs budget) stays during the active commit and drops to 0 on rest().
        let mut only_big = Cache::new(CACHE_BYTES);
        let weak_big = Rc::downgrade(&insert_weighted_doc(&mut only_big, big_src, oversized));
        assert!(only_big.peek(big_src, dialect).is_some());
        assert_eq!(only_big.docs.bytes(), oversized);
        only_big.rest();
        assert!(only_big.peek(big_src, dialect).is_none(), "oversized live doc must evict on Cache::rest()");
        assert_eq!((only_big.docs.bytes(), only_big.docs.capacity(), only_big.docs.gauge_bytes()), (0, 0, 0));
        assert!(only_big.recent.is_empty() && only_big.recent.capacity() == 0);
        assert_eq!(only_big.max_len, 0);
        assert!(weak_big.upgrade().is_none(), "evicting oversized doc must drop RecentEntry source Rc too");
        // Second rest() stays at zero.
        only_big.rest();
        assert_eq!((only_big.docs.bytes(), only_big.docs.capacity(), only_big.docs.gauge_bytes()), (0, 0, 0));

        // Mixed cache: oversized entry evicts while a small live entry (< limit) stays warm.
        let mut mixed = Cache::new(CACHE_BYTES);
        let _ = insert_weighted_doc(&mut mixed, small_src, small_bytes);
        let _ = insert_weighted_doc(&mut mixed, big_src, oversized);
        assert_eq!(mixed.docs.bytes(), small_bytes + oversized);
        mixed.rest();
        assert!(mixed.peek(big_src, dialect).is_none());
        assert!(mixed.peek(small_src, dialect).is_some(), "small live doc must remain warm across Cache::rest()");
        assert_eq!(mixed.docs.bytes(), small_bytes);
        assert_eq!(mixed.docs.gauge_bytes(), small_bytes + mixed.docs.table_bytes());
        assert_eq!(mixed.max_len, small_src.len());
    })
    .join()
    .unwrap();
}

#[test]
fn unchanged_markdown_rebuild_after_rest_hits_root_memo() {
    std::thread::spawn(|| {
        fn view(src: &String, _: &mut rune::Cx<String>) -> rune::El {
            let st = MarkdownStyle::neutral(true);
            rune::col().w(640.0).child(Markdown::new(src.as_str()).selectable(true).render(&st).key("md"))
        }
        let doc = "# Title\n\nBody with **bold**.\n\n```rust\nfn main() { let x = 1; }\n```\n".to_owned();
        let big_src = "oversized markdown entry exceeding 3 MiB docs limit";
        let mut rt = rune::Runtime::new(doc.clone(), view, (640.0, 400.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);

        CACHE.with_borrow_mut(|c| {
            assert!(c.peek(&doc, Dialect::default()).is_some());
            let _ = insert_weighted_doc(c, big_src, CACHE_BYTES);
        });
        #[cfg(feature = "syntax")]
        {
            assert!(crate::syntax::cache_stats().0 > 0);
            assert!(crate::syntax::shared_span_cache_stats().0 > 0);
        }

        rt.rest();
        CACHE.with_borrow(|c| {
            assert!(c.peek(big_src, Dialect::default()).is_none(), "rt.rest() must evict oversized markdown doc");
            assert!(c.peek(&doc, Dialect::default()).is_some(), "rt.rest() must keep small live markdown doc");
        });
        #[cfg(feature = "syntax")]
        {
            assert_eq!(crate::syntax::cache_stats(), (0, 0));
            assert_eq!(crate::syntax::shared_span_cache_stats(), (0, 0, 0));
        }

        // Also drop the small parsed entry so we confirm root memo avoids re-parsing even on a docs miss.
        CACHE.with_borrow_mut(|c| {
            c.docs.rest_clear();
            c.trim_recent();
        });
        let r0 = super::super::RENDERS.with(Cell::get);
        let p0 = parses();
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        assert_eq!(super::super::RENDERS.with(Cell::get), r0, "unchanged rebuild after rest must hit root memo");
        assert_eq!(parses(), p0, "unchanged rebuild after rest must not re-parse");
        #[cfg(feature = "syntax")]
        {
            assert_eq!(crate::syntax::cache_stats(), (0, 0), "unchanged rebuild after rest must not re-highlight");
            assert_eq!(crate::syntax::shared_span_cache_stats(), (0, 0, 0));
        }
    })
    .join()
    .unwrap();
}

#[test]
fn lazy_meta_materializes_on_demand_extend_and_updates_budget_and_rest() {
    std::thread::spawn(|| {
        let mut rt =
            rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        rt.invalidate();
        rt.frame(0.01);

        let dialect = Dialect::default();
        let src: String = (0..40)
            .map(|i| format!("Paragraph {i} with **bold** and [link {i}](https://example.test/{i}).\n\n"))
            .collect();

        // 1. `need_meta = false` omits `PreBlock` metadata and records `meta_bytes == 0`.
        let (doc_lazy, meta_lazy) = doc_cached_for_render(&src, dialect, None, false);
        assert_eq!(doc_lazy.0.len(), 40);
        assert!(meta_lazy.is_empty());
        let without_meta = CACHE.with_borrow(|c| {
            let entry = c.peek(&src, dialect).expect("cached lazy entry");
            assert!(entry.meta.is_empty());
            assert_eq!(entry.meta_bytes, 0);
            let exp = c.expected_bytes(&src, dialect).expect("expected bytes");
            assert_eq!(c.docs.bytes(), exp);
            assert_eq!(c.docs.gauge_bytes(), exp + c.docs.table_bytes());
            exp
        });

        // 2. A subsequent `doc_cached_with_meta` hits the cache without re-parsing, materializes
        // exact `PreBlock` metadata, and updates both `Budget::bytes` and the gauge lease.
        let p0 = parses();
        let (doc_full, meta_full) = doc_cached_with_meta(&src, dialect);
        assert_eq!(parses(), p0, "meta upgrade must hit existing cache entry without re-parsing");
        assert_eq!(meta_full.len(), doc_full.0.len());
        for (i, b) in doc_full.0.iter().enumerate() {
            let fresh = super::super::memo::precompute_block(b, doc_full.4.get(i));
            assert_eq!(meta_full[i].digest, fresh.digest, "meta digest mismatch at block {i}");
        }
        let with_meta = CACHE.with_borrow(|c| {
            let mut entry = c.peek(&src, dialect).expect("upgraded entry").clone();
            assert_eq!(entry.meta.len(), doc_full.0.len());
            assert!(entry.meta_bytes > 0);
            assert!(!entry.ensure_meta(), "ensure_meta must be idempotent once populated");
            let exp = c.expected_bytes(&src, dialect).expect("expected upgraded bytes");
            assert!(exp > without_meta + 128, "upgraded entry must charge meta bytes: {without_meta} -> {exp}");
            assert_eq!(c.docs.bytes(), exp);
            assert_eq!(c.docs.gauge_bytes(), exp + c.docs.table_bytes());
            exp
        });

        // 3. Extending a deferred `need_meta = false` prefix materializes metadata cleanly.
        let prefix = "Alpha paragraph.\n\nBeta paragraph.\n\n";
        let extended = format!("{prefix}Gamma paragraph.\n\n");
        let (_, pm) = doc_cached_for_render(prefix, dialect, None, false);
        assert!(pm.is_empty());
        let (ed, em) = doc_cached_for_render(&extended, dialect, None, false);
        let fresh_ext = super::super::parser::parse_doc_with(&extended, dialect);
        assert_eq!(*ed.0, fresh_ext.0);
        assert_eq!(em.len(), ed.0.len());
        for (i, b) in ed.0.iter().enumerate() {
            assert_eq!(em[i].digest, super::super::memo::precompute_block(b, ed.4.get(i)).digest);
        }
        CACHE.with_borrow(|c| {
            let expected_sum: usize =
                [src.as_str(), prefix, extended.as_str()].into_iter().filter_map(|s| c.expected_bytes(s, dialect)).sum();
            assert_eq!(c.docs.bytes(), expected_sum);
            assert_eq!(c.docs.gauge_bytes(), expected_sum + c.docs.table_bytes());
        });

        // 4. `Cache::rest()` keeps a deferred entry that fits under the docs budget and evicts it
        // once `ensure_meta()` pushes its tracked weight past `docs_bytes`.
        let target = without_meta + (with_meta - without_meta) / 2;
        let mut bounded = Cache::new((target * 4) / 3);
        let mut parsed = parse_full(&src, super::super::parser::parse_doc_with_refs, false, dialect, None, false);
        assert!(parsed.meta.is_empty());
        let mut h = FxStreamHasher::new();
        write_src_bytes(&mut h, src.as_bytes());
        let key = CacheKey::new(copy_src_rc(&src), dialect, None, finish_key_hash(&h, dialect, None));
        let b_no_meta = bytes::parsed_heap_bytes(&key, &parsed);
        bounded.docs.insert(key.clone(), parsed.clone(), b_no_meta);
        bounded.max_len = src.len();
        bounded.rest();
        assert!(bounded.peek(&src, dialect).is_some(), "deferred entry below limit must survive rest()");
        assert_eq!(bounded.docs.bytes(), b_no_meta);
        assert_eq!(bounded.docs.gauge_bytes(), b_no_meta + bounded.docs.table_bytes());

        assert!(parsed.ensure_meta());
        let b_with_meta = bytes::parsed_heap_bytes(&key, &parsed);
        assert!(b_with_meta > b_no_meta);
        bounded.docs.insert(key, parsed, b_with_meta);
        assert_eq!(bounded.docs.bytes(), b_with_meta);
        assert_eq!(bounded.docs.gauge_bytes(), b_with_meta + bounded.docs.table_bytes());
        bounded.rest();
        assert!(bounded.peek(&src, dialect).is_none(), "upgraded oversized entry must evict on rest()");
        assert_eq!((bounded.docs.bytes(), bounded.docs.gauge_bytes(), bounded.max_len), (0, 0, 0));
    })
    .join()
    .unwrap();
}
