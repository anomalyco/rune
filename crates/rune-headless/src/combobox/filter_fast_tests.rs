use super::*;

fn ref_score(query: &str, value: &str) -> Option<i32> {
    if query.is_ascii() && value.is_ascii() {
        let needle = query.as_bytes();
        let (mut n, mut score, mut previous, mut boundary) = (0, 0, false, true);
        for &b in value.as_bytes() {
            let c = b.to_ascii_lowercase();
            if n < needle.len() && c == needle[n] {
                score += 10 + if previous { 12 } else { 0 } + if boundary { 8 } else { 0 };
                previous = true;
                n += 1;
            } else {
                previous = false;
                score -= 1;
            }
            boundary = !c.is_ascii_alphanumeric();
        }
        return (n == needle.len()).then_some(score);
    }
    let mut needle = query.chars();
    let mut expected = needle.next();
    let (mut score, mut previous, mut boundary) = (0, false, true);
    let mut step = |c: char| {
        if expected == Some(c) {
            score += 10 + if previous { 12 } else { 0 } + if boundary { 8 } else { 0 };
            previous = true;
            expected = needle.next();
        } else {
            previous = false;
            score -= 1;
        }
        boundary = !c.is_alphanumeric();
    };
    if value.contains('\u{03A3}') {
        for c in value.to_lowercase().chars() { step(c); }
    } else {
        for c in value.chars().flat_map(char::to_lowercase) { step(c); }
    }
    expected.is_none().then_some(score)
}

fn ref_filter(options: &[ComboboxOption], query: &str) -> Vec<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() { return (0..options.len()).collect(); }
    let query: Cow<'_, str> =
        if trimmed.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
            Cow::Borrowed(trimmed)
        } else {
            Cow::Owned(trimmed.to_lowercase())
        };
    let mut matches: Vec<_> = options
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            ref_score(&query, &o.label).into_iter().chain(ref_score(&query, &o.detail)).max().map(|s| (i, s))
        })
        .collect();
    matches.sort_unstable_by_key(|&(i, s)| (Reverse(s), i));
    matches.into_iter().map(|(i, _)| i).collect()
}

fn parked_cap() -> Option<usize> {
    FILTER_SCRATCH.try_with(|c| c.borrow().as_ref().map(Vec::capacity)).ok().flatten()
}
fn parked_len() -> Option<usize> {
    FILTER_SCRATCH.try_with(|c| c.borrow().as_ref().map(Vec::len)).ok().flatten()
}
fn parked_ptr() -> Option<*const (usize, i32)> {
    FILTER_SCRATCH.try_with(|c| c.borrow().as_ref().map(Vec::as_ptr)).ok().flatten()
}
fn reset_scratch() {
    release_filter_scratch();
    assert_eq!(parked_cap(), None);
}

#[test]
fn eq_byte_mask_is_carry_free_across_lanes() {
    let neighbors = [0x00u8, 0x01, 0x7E, 0x7F, 0x80, 0x81, 0xFE, 0xFF];
    let needles = [0x00u8, b'a', b'A', b'z', b'Z', b'[', b'{', b'@', b'`', b'-', b'0', 0x7F, 0x80, 0xFF];
    for (lo_lane, hi_lane) in [(0usize, 1usize), (3, 4), (6, 7)] {
        for fill in [0x00u8, 0x7F, 0x80, 0xFF] {
            for nb in neighbors {
                for b in 0u8..=255 {
                    let mut bytes = [fill; 8];
                    bytes[lo_lane] = b;
                    bytes[hi_lane] = nb;
                    let word = u64::from_le_bytes(bytes);
                    for needle in needles {
                        let mut want = 0u64;
                        for (lane, &lb) in bytes.iter().enumerate() {
                            if lb == needle { want |= 0x80u64 << (lane * 8); }
                        }
                        assert_eq!(eq_byte_mask(word, needle), want, "({lo_lane},{hi_lane}) {fill:#x} {b:#x} {nb:#x} {needle:#x}");
                    }
                }
            }
        }
    }
}

#[test]
fn find_ascii_lower_byte_alignments_and_high_bit_bytes() {
    let needles = [b'a', b'z', b'm', b'A', b'Z', b'[', b'{', b'@', b'`', b'\\', b'|', b'_', b'-', b'0', 0x00, 0x7F];
    for len in 0usize..=65 {
        let mut base = vec![0xE1u8; len]; // 0x80 | b'a' must never match b'a'
        for (i, slot) in base.iter_mut().enumerate() {
            if i % 3 == 0 { *slot = 0xC1; } else if i % 3 == 1 { *slot = 0xFF; }
        }
        for needle in needles {
            assert_eq!(find_ascii_lower_byte(&base, needle), None, "len={len} needle={needle:#x}");
            for pos in [0, 1, 6, 7, 8, 9, 15, 16, 31, 32, len.saturating_sub(1)] {
                if pos >= len { continue; }
                let mut buf = base.clone();
                buf[pos] = needle;
                let want = if needle.is_ascii_uppercase() { None } else { Some(pos) };
                assert_eq!(find_ascii_lower_byte(&buf, needle), want, "exact len={len} pos={pos} needle={needle:#x}");
                if needle.is_ascii_lowercase() {
                    buf[pos] = needle.to_ascii_uppercase();
                    assert_eq!(find_ascii_lower_byte(&buf, needle), Some(pos), "upper len={len} pos={pos} needle={needle:#x}");
                }
            }
        }
    }
}

#[test]
fn score_ascii_alignments_boundaries_and_non_alpha_parity() {
    let edge_cases = [
        ("", ""), ("", "a"), ("", "0123456789abcdef"), ("a", ""),
        ("abcd", "abc"), ("abc", "a______b"), ("abc", "xxabc"), ("abc", "xxa_bc"), ("abc", "xxab_c"),
        ("A", "a"), ("A", "A"), ("A", "baA"), ("aB", "ab"), ("aB", "aB"),
        ("fast", "Fast"), ("fast", "Ultra Fast"), ("fast", "F x a x s x t"), ("fast", "01234567fast89abcdef"),
        ("[", "{"), ("{", "["), ("@", "`"), ("`", "@"), ("\\", "|"), ("|", "\\"),
        ("[-_]", "prefix[-_]suffix"), ("a[b]", "xA[B]y"), ("a[b]", "xA{B}y"),
        ("0-9", "id_0-9_end"), ("\x00\x7f", "abc\x00def\x7fghi"),
    ];
    for (q, v) in edge_cases {
        assert_eq!(score_combobox_match(q, v), ref_score(q, v), "q={q:?} v={v:?}");
    }
    for prefix in 0usize..=20 {
        for suffix in [0usize, 1, 7, 8, 9, 16, 33, 64] {
            for sep in ['x', ' ', '-', '_', '[', '{', '@', '`', '7'] {
                let mut hay = "x".repeat(prefix);
                hay.push(sep);
                hay.push_str("Fa");
                hay.push(sep);
                hay.push_str("St");
                hay.push_str(&"y".repeat(suffix));
                for q in ["fast", "fs", "f", "t", "s", "[", "{", "@", "`", "7"] {
                    assert_eq!(score_combobox_match(q, &hay), ref_score(q, &hay), "p={prefix} s={suffix} sep={sep:?} q={q:?}");
                }
            }
        }
    }
}

#[test]
fn score_unicode_and_final_sigma_parity() {
    let cases = [
        ("", "\u{0130}"), ("i\u{0307}", "\u{0130}"), ("i", "\u{0130}"), ("\u{0307}", "\u{0130}"),
        ("i\u{0307}x", "\u{0130}X"), ("i\u{0307}y", "\u{0130}X"), ("\u{00e9}", ""), ("\u{00e9}", "\u{00c9}clair"),
        ("\u{00df}", "Stra\u{00df}e"), ("k", "\u{212A}"), ("a", "\u{00e9}a"), ("A", "\u{00e9}A"),
        ("\u{03c2}", "\u{039f}\u{0394}\u{03a5}\u{03a3}\u{03a3}\u{0395}\u{03a5}\u{03a3}"),
        ("\u{03c3}\u{03c3}\u{03c2}", "\u{039f}\u{0394}\u{03a5}\u{03a3}\u{03a3}\u{0395}\u{03a5}\u{03a3}"),
        ("\u{1f980}", "rust \u{1f980} lang"), ("\u{1f980}\u{1f680}", "\u{1f980} \u{1f680}"),
    ];
    for (q, v) in cases {
        assert_eq!(score_combobox_match(q, v), ref_score(q, v), "q={q:?} v={v:?}");
    }
    let opts = [
        ComboboxOption::new("k", "kelvin"),
        ComboboxOption::new("i", "\u{0130}stanbul"),
        ComboboxOption::new("e", "").detail("\u{00c9}lan"),
    ];
    for q in ["\u{212A}", "i\u{0307}", "\u{00c9}", "   \u{0130}  "] {
        assert_eq!(filter_combobox_options(&opts, q), ref_filter(&opts, q), "q={q:?}");
    }
}

#[test]
fn filter_parity_empty_detail_ties_and_deterministic_fuzz() {
    reset_scratch();
    for q in ["", "ABC", "\u{0130}"] { assert!(filter_combobox_options(&[], q).is_empty()); }
    assert_eq!(parked_cap(), None, "empty options skip TLS scratch checkout");

    let tied = [
        ComboboxOption::new("0", "alpha"),
        ComboboxOption::new("1", "ALPHA"),
        ComboboxOption::new("2", "beta").detail("alpha"),
        ComboboxOption::new("3", "alpha").detail(""),
        ComboboxOption::new("4", "alpha").detail("zzzz alpha"),
        ComboboxOption::new("5", "a_l_p_h_a").detail("alpha"),
    ];
    for q in ["", "   ", "\t\n", "alpha", "ALPHA", "a", "nope"] {
        assert_eq!(filter_combobox_options(&tied, q), ref_filter(&tied, q), "tied q={q:?}");
    }

    let alphabet: &[char] = &[
        'a', 'A', 'b', 'B', 'c', 'C', 'f', 'F', 'z', 'Z', '0', '9', ' ', '-', '_', '[', '{', '@',
        '`', '\\', '|', '/', '.', '\u{00e9}', '\u{00c9}', '\u{0130}', '\u{03a3}', '\u{00df}',
    ];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for case in 0usize..200 {
        let count = (next_u64() as usize) % 24;
        let pool_len = if case % 2 == 0 { 23 } else { alphabet.len() };
        let mut opts = Vec::with_capacity(count);
        for idx in 0..count {
            let l_len = (next_u64() as usize) % 40;
            let d_len = if next_u64() % 3 == 0 { 0 } else { (next_u64() as usize) % 40 };
            let label: String = (0..l_len).map(|_| alphabet[(next_u64() as usize) % pool_len]).collect();
            let detail: String = (0..d_len).map(|_| alphabet[(next_u64() as usize) % pool_len]).collect();
            opts.push(ComboboxOption::new(idx.to_string(), label).detail(detail));
        }
        for q_idx in 0usize..5 {
            let q_len = (next_u64() as usize) % 8;
            let mut q: String = (0..q_len).map(|_| alphabet[(next_u64() as usize) % pool_len]).collect();
            if q_idx == 4 { q = format!("  {q}  "); }
            assert_eq!(filter_combobox_options(&opts, &q), ref_filter(&opts, &q), "case={case} q={q:?}");
        }
    }
}

#[test]
fn scratch_warm_reuse_cap_trim_rest_and_reentrancy() {
    reset_scratch();

    let no_hit = [ComboboxOption::new("0", "hello"), ComboboxOption::new("1", "world")];
    assert!(filter_combobox_options(&no_hit, "zzz").is_empty());
    assert_eq!(parked_cap(), None);

    // Warm reuse across calls.
    let many: Vec<_> = (0..32).map(|i| ComboboxOption::new(i.to_string(), "item")).collect();
    assert_eq!(filter_combobox_options(&many, "it").len(), 32);
    assert_eq!(parked_len(), Some(0));
    let warmed_cap = parked_cap().expect("scratch parked after matches");
    assert!(warmed_cap >= 32 && warmed_cap <= MAX_RETAINED_CAP);
    let warmed_ptr = parked_ptr().expect("parked pointer");
    let checkout = take_filter_scratch();
    assert_eq!(parked_cap(), None);
    assert!(checkout.buf.is_empty() && checkout.buf.capacity() >= 32);
    assert_eq!(checkout.buf.as_ptr(), warmed_ptr);
    drop(checkout);
    assert_eq!(parked_ptr(), Some(warmed_ptr));

    // Re-entrancy and borrow contention.
    let mut outer = take_filter_scratch();
    outer.buf.push((1, 10));
    {
        let mut inner = take_filter_scratch();
        assert!(inner.buf.is_empty());
        inner.buf.push((2, 20));
    }
    assert_eq!(outer.buf, [(1, 10)]);
    assert_eq!(parked_len(), Some(0));
    drop(outer);
    assert_eq!(parked_len(), Some(0));

    FILTER_SCRATCH.with(|cell| {
        let _held = cell.borrow_mut();
        assert_eq!(filter_combobox_options(&many[..4], "it"), [0, 1, 2, 3]);
        trim_filter_scratch();
        release_filter_scratch();
    });

    // Oversize cap on drop, trim shrink, small buffer retention, and 0 B rest.
    reset_scratch();
    { let mut big = take_filter_scratch(); big.buf.reserve(MAX_RETAINED_CAP + 256); }
    assert!(parked_cap().is_none_or(|c| c <= MAX_RETAINED_CAP));

    reset_scratch();
    { let mut med = take_filter_scratch(); med.buf.reserve(ACTIVE_TRIM_CAP + 128); }
    trim_filter_scratch();
    assert!(parked_cap().is_none_or(|c| c <= ACTIVE_TRIM_CAP));

    reset_scratch();
    let (small_cap, small_ptr) = {
        let mut small = take_filter_scratch();
        small.buf.reserve(16);
        (small.buf.capacity(), small.buf.as_ptr())
    };
    trim_filter_scratch();
    if small_cap <= ACTIVE_TRIM_CAP {
        assert!(parked_cap().is_some_and(|c| c >= 16 && c <= ACTIVE_TRIM_CAP));
        assert_eq!(parked_ptr(), Some(small_ptr));
    }
    release_filter_scratch();
    assert_eq!(parked_cap(), None);

    // Epoch ordering: `take(A) -> rest -> take(B) -> drop(A) -> drop(B)`.
    reset_scratch();
    let mut a = take_filter_scratch();
    a.buf.reserve(200);
    let ptr_a = a.buf.as_ptr();
    release_filter_scratch();
    let mut b = take_filter_scratch();
    b.buf.reserve(32);
    let (cap_b, ptr_b) = (b.buf.capacity(), b.buf.as_ptr());
    assert!(cap_b >= 32 && ptr_a != ptr_b);
    drop(a);
    assert_eq!(parked_cap(), None);
    drop(b);
    if cap_b <= MAX_RETAINED_CAP { assert_eq!(parked_ptr(), Some(ptr_b)); }

    // Epoch ordering: `take(A) -> rest -> take(B) -> drop(B) -> drop(A)`.
    reset_scratch();
    let mut a = take_filter_scratch();
    a.buf.reserve(200);
    release_filter_scratch();
    let mut b = take_filter_scratch();
    b.buf.reserve(32);
    let (cap_b, ptr_b) = (b.buf.capacity(), b.buf.as_ptr());
    drop(b);
    if cap_b <= MAX_RETAINED_CAP { assert_eq!(parked_ptr(), Some(ptr_b)); }
    drop(a);
    if cap_b <= MAX_RETAINED_CAP { assert_eq!(parked_ptr(), Some(ptr_b)); }

    // Trim while checked out invalidates the stale guard.
    reset_scratch();
    let mut a = take_filter_scratch();
    a.buf.reserve(200);
    trim_filter_scratch();
    drop(a);
    assert_eq!(parked_cap(), None);
}

#[cfg(panic = "unwind")]
#[test]
fn scratch_discarded_on_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    reset_scratch();
    { let mut prime = take_filter_scratch(); prime.buf.reserve(64); }
    assert!(parked_cap().is_some_and(|c| c >= 64));
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut guard = take_filter_scratch();
        guard.buf.push((0, 42));
        panic!("expected unwind");
    }));
    assert!(outcome.is_err());
    assert_eq!(parked_cap(), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scratch_hooks_fire_via_runtime_rest_and_trim() {
    use rune::{Cx, Env, Runtime, el};

    std::thread::spawn(|| {
        let mut rt_a = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (64.0, 64.0), Env::new(true, 1.0));
        let mut rt_b = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (64.0, 64.0), Env::new(true, 1.0));
        rt_a.frame(0.0);
        rt_b.frame(0.0);
        let many: Vec<_> = (0..ACTIVE_TRIM_CAP + 96)
            .map(|i| ComboboxOption::new(i.to_string(), "entry"))
            .collect();
        assert_eq!(filter_combobox_options(&many, "en").len(), many.len());
        assert!(FILTER_HOOKS_REGISTERED.with(Cell::get));
        assert!(parked_cap().is_some_and(|c| c >= many.len()));
        rt_b.rest(); // sibling stays active -> thread trim hook
        assert!(parked_cap().is_none_or(|c| c <= ACTIVE_TRIM_CAP));
        assert_eq!(filter_combobox_options(&many[..24], "en").len(), 24);
        assert!(parked_cap().is_some_and(|c| c >= 24));
        rt_a.rest(); // final active runtime -> thread rest hook (0 B retained)
        assert_eq!(parked_cap(), None);
    })
    .join()
    .expect("hook test thread finished");
}
