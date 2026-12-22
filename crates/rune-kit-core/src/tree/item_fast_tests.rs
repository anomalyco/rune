use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use crate::diff::{DiffState, LineRef, PreparedDiff, Side, parse};
use crate::search::Fold;

use super::{
    ACTIVE_TRIM_QUERY_CAP, ACTIVE_TRIM_SCRATCH_BYTES, MAX_RETAINED_QUERY_CAP, MAX_RETAINED_SCRATCH_BYTES,
    TREE_FIND_CACHE, TreeFindCache, find_ci, find_first_ascii_ci, park_tree_find_cache, tree_find_cache_rest_epoch,
    tree_find_cache_stats, with_tree_find_cache,
};

fn ref_find_ascii_ci(hay: &[u8], needle: &[u8]) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return Some((0, 0));
    }
    hay.windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
        .map(|a| (a, a + needle.len()))
}

fn ref_find_fold(s: &str, q: &str) -> Option<(usize, usize)> {
    if q.is_empty() {
        return Some((0, 0));
    }
    Fold::default()
        .find(s, q)
        .into_iter()
        .next()
        .map(|r| (r.start, r.end))
        .or_else(|| s.find(q).map(|a| (a, a + q.len())))
        .filter(|&(a, b)| a <= b && b <= s.len() && s.is_char_boundary(a) && s.is_char_boundary(b))
}

fn ref_attached_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut starts = vec![0usize];
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' && i + 1 < bytes.len() {
            starts.push(i + 1);
        }
    }
    (0..starts.len())
        .map(|idx| {
            let a = starts[idx];
            let b = starts.get(idx + 1).copied().unwrap_or(text.len());
            text[a..b].trim_end_matches(['\r', '\n'])
        })
        .collect()
}

#[test]
fn find_ci_ascii_swar_matches_scalar_across_alignments_and_punctuation() {
    let base_needle = b"AbC[0]@_xYz123!#q";
    for nlen in 0..=17 {
        let needle = &base_needle[..nlen];
        let needle_str = std::str::from_utf8(needle).expect("ASCII needle");
        let flipped: Vec<u8> = needle
            .iter()
            .map(|&b| if b.is_ascii_alphabetic() { b ^ 0x20 } else { b })
            .collect();
        for align in 0..24 {
            let mut hay = vec![b'.'; align];
            hay.extend_from_slice(&flipped);
            hay.extend_from_slice(b"...tail");
            let hay_str = std::str::from_utf8(&hay).expect("ASCII hay");
            let want = ref_find_ascii_ci(&hay, needle);
            assert_eq!(find_first_ascii_ci(&hay, needle), want, "nlen={nlen} align={align}");
            assert_eq!(find_ci(hay_str, needle_str), want, "find_ci nlen={nlen} align={align}");

            // False-positive first/last byte prefix before the real match.
            if nlen >= 3 {
                let mut decoy = vec![b'.'; align];
                decoy.extend_from_slice(&flipped);
                decoy[align + 1] = b'~';
                decoy.push(b'.');
                decoy.extend_from_slice(&flipped);
                let decoy_str = std::str::from_utf8(&decoy).expect("ASCII decoy");
                let decoy_want = ref_find_ascii_ci(&decoy, needle);
                assert_eq!(find_ci(decoy_str, needle_str), decoy_want, "decoy nlen={nlen} align={align}");
            }
        }
        // Needle longer than haystack never matches.
        if nlen > 0 {
            let short = &flipped[..nlen - 1];
            assert_eq!(find_first_ascii_ci(short, needle), None);
        }
    }

    // Non-letter pairs differing only by bit 0x20 must never collide in single- or multi-byte paths.
    for (a, b) in [
        ('[', '{'),
        (']', '}'),
        ('\\', '|'),
        ('^', '~'),
        ('@', '`'),
        ('_', '\x7f'),
        (' ', '\0'),
        ('0', '\x10'),
        ('-', '\r'),
    ] {
        for pad in 0..16 {
            let prefix = "x".repeat(pad);
            let s1 = format!("{prefix}{b}zzzzzzzz");
            let q1 = a.to_string();
            assert_eq!(find_ci(&s1, &q1), None, "a={a:?} b={b:?} pad={pad}");
            let s2 = format!("{prefix}m{b}mzzzzzzzz");
            let q2 = format!("M{a}M");
            assert_eq!(find_ci(&s2, &q2), None, "mid a={a:?} b={b:?} pad={pad}");
            let s3 = format!("{prefix}{b}m{b}zzzzzzzz");
            let q3 = format!("{a}m{a}");
            assert_eq!(find_ci(&s3, &q3), None, "edge a={a:?} b={b:?} pad={pad}");
        }
    }

    // Multiple hits within the same 8-byte word and overlapping repeats return the earliest start.
    assert_eq!(find_ci("xxxxxxxxaaAAaaAA", "AA"), Some((8, 10)));
    assert_eq!(find_ci("xxxxxxxx_a_A_a_A", "A"), Some((9, 10)));
    assert_eq!(find_ci("", ""), Some((0, 0)));
    assert_eq!(find_ci("", "a"), None);
}

#[test]
fn find_ci_unicode_parity_and_alternating_query_cache_invalidation() {
    let labels = [
        "",
        "plain_ascii.rs",
        "Straße.rs",
        "GROẞE_datei.rs",
        "ﬁle_ﬀ_ligature.rs",
        "Việt Nam.txt",
        "tieng_khong_dau.txt",
        "tiếng_co_dau.txt",
        "cafe\u{0301}_latte.md",
        "café_mocha.md",
        "koc\u{030C}ka.rs",
        "Łódź_map.rs",
        "İ_Ω_Kelvin.rs",
        "ＡＰＩ_ﾃｽﾄ_ｶﾞ.txt",
        "ß_ﬁ_ß_ﬁ",
    ];
    let queries = [
        "",
        "ss",
        "SS",
        "strasse",
        "fi",
        "ﬁ",
        "FF",
        "viet",
        "việt",
        "tiếng",
        "cafe",
        "café",
        "cafe\u{0301}",
        "kocka",
        "lodz",
        "i_ω_kelvin",
        "api",
        "テスト",
        "ガ",
        "\u{0301}",
        "plain",
        "ß",
    ];

    for round in 0..3 {
        for (qi, &q) in queries.iter().enumerate() {
            let alt_q = queries[(qi * 7 + round) % queries.len()];
            for &label in &labels {
                for query in [q, alt_q, q] {
                    assert_eq!(
                        find_ci(label, query),
                        ref_find_fold(label, query),
                        "round={round} label={label:?} query={query:?}"
                    );
                }
            }
        }
    }
}

fn verify_tree_find_cache_pool() {
    run_thread_rest_hooks();
    assert!(tree_find_cache_stats().is_none());

    // Pure ASCII queries and empty-haystack/empty-query calls skip TLS entirely.
    assert_eq!(find_ci("Hello World", "WORLD"), Some((6, 11)));
    assert_eq!(find_ci("", "café"), None);
    assert_eq!(find_ci("café", ""), Some((0, 0)));
    assert!(tree_find_cache_stats().is_none());

    // Non-ASCII query warms the cache; switching queries replaces it while growing scratch peak.
    assert_eq!(find_ci("Việt Nam", "viet"), Some((0, "Việt".len())));
    let first = tree_find_cache_stats().expect("cache primed");
    assert_eq!(first.0, "viet".len());
    assert!(first.1 >= "viet".len() && first.1 <= MAX_RETAINED_QUERY_CAP);
    assert!(first.2);
    assert_eq!(first.3, "Việt Nam".len());

    assert_eq!(find_ci("Straße_longer.rs", "ss"), Some((4, 6)));
    let second = tree_find_cache_stats().expect("cache updated");
    assert_eq!(second.0, 2);
    assert_eq!(second.3, "Straße_longer.rs".len());

    // Oversized query skips retaining in TLS without clobbering the cached short query.
    let huge_q = "é".repeat(MAX_RETAINED_QUERY_CAP);
    assert_eq!(find_ci("café", &huge_q), None);
    let after_huge_q = tree_find_cache_stats().expect("short query retained");
    assert_eq!(after_huge_q.0, 2);
    assert!(after_huge_q.1 <= MAX_RETAINED_QUERY_CAP);
    assert!(after_huge_q.2);

    // Oversized haystack drops its FoldScratch outside the RefCell borrow on return.
    let huge_label = format!("{}ß", "a".repeat(MAX_RETAINED_SCRATCH_BYTES + 16));
    assert_eq!(find_ci(&huge_label, "ss"), Some((MAX_RETAINED_SCRATCH_BYTES + 16, huge_label.len())));
    let after_huge_s = tree_find_cache_stats().expect("query retained after scratch reset");
    assert_eq!(after_huge_s.0, 2);
    assert_eq!(after_huge_s.3, 0);

    // Steady-state query cap, active trim hook shrink, and rest hook eviction.
    run_thread_rest_hooks();
    assert!(tree_find_cache_stats().is_none());
    assert_eq!(find_ci("café", "café"), Some((0, "café".len())));
    with_tree_find_cache(|c| c.query.reserve(MAX_RETAINED_QUERY_CAP + 64));
    let warm = tree_find_cache_stats().expect("warm cache parked");
    assert_eq!(warm.0, "café".len());
    assert!(warm.1 > ACTIVE_TRIM_QUERY_CAP && warm.1 <= MAX_RETAINED_QUERY_CAP, "warm cap={}", warm.1);
    assert!(warm.2);

    let epoch = tree_find_cache_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(tree_find_cache_rest_epoch(), epoch.wrapping_add(1));
    let trimmed = tree_find_cache_stats().expect("short query remains parked after trim");
    assert_eq!(trimmed.0, "café".len());
    assert!(trimmed.1 > 0 && trimmed.1 <= ACTIVE_TRIM_QUERY_CAP, "trimmed cap={}", trimmed.1);
    assert!(trimmed.2);

    // Medium query and scratch above trim thresholds stay in steady state and clear on trim.
    let med_q = "é".repeat(ACTIVE_TRIM_QUERY_CAP / 2 + 16);
    let med_s = format!("{}é", "a".repeat(ACTIVE_TRIM_SCRATCH_BYTES + 32));
    assert_eq!(find_ci(&med_s, &med_q), None);
    let med = tree_find_cache_stats().expect("medium query and scratch retained");
    assert_eq!(med.0, med_q.len());
    assert_eq!(med.3, med_s.len());
    run_thread_trim_hooks();
    assert!(tree_find_cache_stats().is_none());

    // Rest hook evicts even a small warm cache and advances the epoch.
    assert_eq!(find_ci("café", "café"), Some((0, "café".len())));
    let epoch_before_rest = tree_find_cache_rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(tree_find_cache_rest_epoch(), epoch_before_rest.wrapping_add(1));
    assert!(tree_find_cache_stats().is_none());

    // Re-entrant entry uses a fresh fallback; outer drop does not overwrite inner.
    with_tree_find_cache(|outer| {
        assert!(tree_find_cache_stats().is_none());
        outer.query.push_str("outer");
        with_tree_find_cache(|inner| {
            assert!(inner.query.is_empty() && inner.searcher.is_none());
            inner.query.push_str("in");
        });
        assert_eq!(tree_find_cache_stats().map(|s| s.0), Some(2));
    });
    assert_eq!(tree_find_cache_stats().map(|s| s.0), Some(2));
    run_thread_rest_hooks();

    // Borrow contention falls back cleanly without panicking.
    TREE_FIND_CACHE
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            assert_eq!(find_ci("Việt", "viet"), Some((0, "Việt".len())));
        })
        .expect("TLS available");
    assert!(tree_find_cache_stats().is_none());

    // In-flight trim/rest bumps the epoch so the returning guard drops instead of parking.
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_tree_find_cache(|c| {
            c.query.push_str("in-flight");
            hook();
        });
        assert!(tree_find_cache_stats().is_none());
    }

    // Explicit stale-epoch park is rejected and dropped outside TLS.
    let cur_epoch = tree_find_cache_rest_epoch();
    let mut stale = TreeFindCache::default();
    stale.query.push_str("stale");
    park_tree_find_cache(stale, cur_epoch.wrapping_sub(1));
    assert!(tree_find_cache_stats().is_none());

    run_thread_rest_hooks();
}

#[test]
fn tree_find_cache_pool_honors_caps_reentrancy_and_hooks() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(verify_tree_find_cache_pool)
        .join()
        .expect("pool lifecycle thread panicked");
    #[cfg(target_arch = "wasm32")]
    verify_tree_find_cache_pool();
}

#[test]
fn attached_text_swar_matches_scalar_reference() {
    let far_patch = concat!(
        "diff --git a/a.rs b/a.rs\n",
        "--- a/a.rs\n",
        "+++ b/a.rs\n",
        "@@ -10000,1 +10000,1 @@\n",
        "-x\n",
        "+y\n",
    );
    let files = parse(far_patch);
    assert_eq!(files.len(), 1);
    let mut state = DiffState::new(files);

    let check_case = |state: &mut DiffState, text: &str| {
        assert!(state.attach_file_text(0, text));
        let want = ref_attached_lines(text);
        assert_eq!(state.line_text(0, LineRef::new(Side::New, 0)), None, "line 0 for {text:?}");
        for (idx, &expected) in want.iter().enumerate() {
            assert_eq!(
                state.line_text(0, LineRef::new(Side::New, idx as u32 + 1)),
                Some(expected),
                "line {} for {text:?}",
                idx + 1
            );
        }
        assert_eq!(
            state.line_text(0, LineRef::new(Side::New, want.len() as u32 + 1)),
            None,
            "past end for {text:?}"
        );
        assert_eq!(
            state.line_text(0, LineRef::new(Side::New, want.len() as u32 + 2)),
            None,
            "past end + 1 for {text:?}"
        );
    };

    for fixed in [
        "",
        "a",
        "\n",
        "\r",
        "\r\n",
        "\n\n",
        "\n\n\n",
        "a\n",
        "a\r\n",
        "a\nb",
        "a\nb\n",
        "a\r\nb\r\n",
        "a\r\nb",
        "\na",
        "a\rb\n",
        "a\r\r\n",
        "é\n中\n🦀\n",
    ] {
        check_case(&mut state, fixed);
    }
    check_case(&mut state, &"\n".repeat(33));
    check_case(&mut state, &"x".repeat(33));

    // Place `\n` and `\r\n` at every 8-byte lane across chunk boundaries and lengths 1..=36.
    for len in 1..=36 {
        let mut buf = String::with_capacity(len + 16);
        for lane in 0..8 {
            buf.clear();
            for i in 0..len {
                if i % 8 == lane {
                    buf.push('\n');
                } else {
                    buf.push('a');
                }
            }
            check_case(&mut state, &buf);
        }
        buf.clear();
        for i in 0..len {
            if i % 8 == len % 8 {
                buf.push_str("\r\n");
            } else {
                buf.push('b');
            }
        }
        check_case(&mut state, &buf);
    }

    // Verify `PreparedDiff::with_attached_texts` tail-gap counts with and without trailing newline.
    let head_patch = concat!(
        "diff --git a/a.rs b/a.rs\n",
        "--- a/a.rs\n",
        "+++ b/a.rs\n",
        "@@ -1,1 +1,1 @@\n",
        "-x\n",
        "+y\n",
    );
    let with_nl: String = (1..=25).map(|i| format!("line-{i:02}\n")).collect();
    let without_nl = with_nl.trim_end_matches('\n');
    for text in [with_nl.as_str(), without_nl] {
        let st = PreparedDiff::new(parse(head_patch))
            .with_attached_texts([(0, text)])
            .into_state();
        assert_eq!(st.hidden(0, 1), Some(24));
        assert_eq!(st.line_text(0, LineRef::new(Side::New, 25)), Some("line-25"));
        assert_eq!(st.line_text(0, LineRef::new(Side::New, 26)), None);
    }
}
