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
        let parsed = parse_full(&s, super::parser::parse_doc_with_refs, false, Dialect::default(), None);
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
        let parsed = parse_full(&s, super::parser::parse_doc_with_refs, false, dialect, None);
        let mut h = cache.hash_builder.build_hasher();
        write_src_bytes(&mut h, s.as_bytes());
        let hash = finish_key_hash(h.clone(), dialect, None);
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
