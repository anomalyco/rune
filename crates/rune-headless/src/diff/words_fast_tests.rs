//! Parity and TLS scratch-lifecycle tests for `words.rs`, `pairs.rs`, and `scratch.rs`.

use std::cell::Cell;
use std::ops::Range;

use super::super::pairs::similarity;
use super::super::scratch::{
    ACTIVE_TRIM_CAP, DIFF_SCRATCH, DiffScratchGuard, MAX_RETAINED_CAP, REST_EPOCH,
    release_diff_scratch, trim_diff_scratch,
};
use super::{
    ASCII_CLASS, CLS_CR, CLS_OTHER, CLS_SPACE, CLS_WORD, WordDiffScratch, tokenize_into, word_diff,
    word_diff_ranges, word_diff_ranges_with_scratch, word_diff_with_scratch,
};

#[derive(Clone, Copy, Debug)]
struct ScratchStats {
    vecs: [(usize, usize); 13],
    ta_ptr: usize,
    span_best_ptr: usize,
}

impl ScratchStats {
    fn max_cap(self) -> usize {
        self.vecs.iter().map(|&(_, cap)| cap).max().unwrap_or(0)
    }
}

fn scratch_stats() -> Option<ScratchStats> {
    DIFF_SCRATCH
        .try_with(|cell| {
            let slot = cell.try_borrow().ok()?;
            let s = slot.as_ref()?;
            let w = &s.word;
            Some(ScratchStats {
                vecs: [
                    (w.ta.len(), w.ta.capacity()),
                    (w.tb.len(), w.tb.capacity()),
                    (w.ids_a.len(), w.ids_a.capacity()),
                    (w.ids_b.len(), w.ids_b.capacity()),
                    (w.intern.slots.len(), w.intern.slots.capacity()),
                    (w.intern.refs.len(), w.intern.refs.capacity()),
                    (w.span_best.len(), w.span_best.capacity()),
                    (w.nodes.len(), w.nodes.capacity()),
                    (w.path_best.len(), w.path_best.capacity()),
                    (w.stripped_buf.len(), w.stripped_buf.capacity()),
                    (w.stripped_spans.len(), w.stripped_spans.capacity()),
                    (s.run_old.len(), s.run_old.capacity()),
                    (s.run_new.len(), s.run_new.capacity()),
                ],
                ta_ptr: w.ta.as_ptr().addr(),
                span_best_ptr: w.span_best.as_ptr().addr(),
            })
        })
        .ok()
        .flatten()
}

fn rest_epoch() -> u64 {
    REST_EPOCH.try_with(Cell::get).unwrap_or(0)
}

fn assert_clean_and_capped(stats: ScratchStats, cap: usize) {
    for (idx, (len, capacity)) in stats.vecs.into_iter().enumerate() {
        assert_eq!(len, 0, "pooled vector {idx} must be cleared before parking");
        assert!(capacity <= cap, "pooled vector {idx} capacity {capacity} exceeded cap {cap}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_isolated(f: impl FnOnce() + Send + 'static) {
    let handle = std::thread::spawn(f);
    assert!(handle.join().is_ok(), "isolated scratch test thread panicked");
}

#[cfg(target_arch = "wasm32")]
fn run_isolated(f: impl FnOnce() + Send + 'static) {
    release_diff_scratch();
    f();
    release_diff_scratch();
}

fn xorshift64(state: &mut u64) -> usize {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x as usize
}

fn ref_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}'
            | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}'
            | '\u{3000}' | '\u{FEFF}'
    )
}

fn ref_word_char(c: char) -> bool {
    matches!(
        c,
        'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '\u{AD}' | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2C6}' | '\u{2C8}'..='\u{2D7}'
            | '\u{2DE}'..='\u{2FF}' | '\u{1E00}'..='\u{1EFF}'
    )
}

fn ref_tokenize(s: &str) -> Vec<Range<usize>> {
    #[derive(PartialEq, Clone, Copy)]
    enum K { Word, Space }
    let kind = |c: char| if ref_word_char(c) { Some(K::Word) } else if ref_js_space(c) && c != '\n' && c != '\r' { Some(K::Space) } else { None };
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut prev = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let k = kind(c);
        let end = i + c.len_utf8();
        if c == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n') {
            chars.next();
            out.push(i..end + 1);
            prev = None;
            continue;
        }
        match out.last_mut() {
            Some(last) if k.is_some() && prev == k => last.end = end,
            _ => out.push(i..end),
        }
        prev = k;
    }
    out
}

fn ref_similarity(a: &[u16], b: &[u16]) -> f64 {
    if a == b {
        return 1.0;
    }
    let (max, min) = (a.len().max(b.len()), a.len().min(b.len()));
    if min == 0 {
        return 0.0;
    }
    let prefix = a.iter().zip(b).take_while(|&(x, y)| *x == *y).count();
    let suffix = a.iter().rev().zip(b.iter().rev()).take(min - prefix).take_while(|&(x, y)| *x == *y).count();
    (prefix + suffix) as f64 / max as f64
}

#[test]
fn ascii_lut_and_tokenizer_match_reference() {
    for b in 0u8..128 {
        let c = char::from(b);
        let expected = if c == '\r' { CLS_CR } else if ref_word_char(c) { CLS_WORD } else if ref_js_space(c) && c != '\n' { CLS_SPACE } else { CLS_OTHER };
        assert_eq!(ASCII_CLASS[b as usize], expected, "ASCII byte {b:#04x}");
    }
    let fixed = [
        "", " ", "   ", "\t\x0b\x0c ", "\r", "\n", "\r\n", "\r\r\n", "\n\r", ");", "::;",
        "a.b-c_1", "caf\u{e9}", "\u{e9}lan", "foo_\u{03bb}", "a\u{ad}b", "a\u{d7}b\u{2c7}c\u{1e00}d",
        " \u{00a0}\t\u{2028}\u{2029}\u{3000}\u{feff}x", "a\u{0085}b", "\u{4e2d}\u{6587}",
        "\u{1f600}hi\u{1f600}", "a\r\nb\rc\nd\r\u{e9}",
    ];
    let mut got = Vec::new();
    for s in fixed {
        tokenize_into(s, &mut got);
        assert_eq!(got, ref_tokenize(s), "fixed input {s:?}");
    }
    let alphabet = [
        'a', 'Z', '0', '_', ' ', '\t', '\x0b', '\x0c', '\r', '\n', ';', ':', '-', '\u{ad}',
        '\u{c0}', '\u{d7}', '\u{e9}', '\u{2c7}', '\u{03bb}', '\u{1e00}', '\u{0085}', '\u{00a0}',
        '\u{1680}', '\u{2000}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
        '\u{feff}', '\u{4e2d}', '\u{1f600}',
    ];
    let mut seed = 0x51A7_9E37_79B9_7F4Au64;
    let mut buf = String::new();
    for _ in 0..2_000 {
        buf.clear();
        let n = xorshift64(&mut seed) % 48;
        for _ in 0..n {
            buf.push(alphabet[xorshift64(&mut seed) % alphabet.len()]);
        }
        tokenize_into(&buf, &mut got);
        assert_eq!(got, ref_tokenize(&buf), "random input {buf:?}");
    }
}

#[test]
fn similarity_and_word_diffs_match_reference() {
    assert_eq!(similarity(&[], &[]).to_bits(), 1.0f64.to_bits());
    assert_eq!(similarity(&[], &[1]).to_bits(), 0.0f64.to_bits());
    assert_eq!(similarity(&[1], &[]).to_bits(), 0.0f64.to_bits());
    for len in 0..=20 {
        let base: Vec<u16> = (0..len).map(|i| (i * 17 + 3) as u16).collect();
        assert_eq!(similarity(&base, &base).to_bits(), 1.0f64.to_bits());
        for pos in 0..len {
            let mut alt = base.clone();
            alt[pos] ^= 0x00FF;
            assert_eq!(similarity(&base, &alt).to_bits(), ref_similarity(&base, &alt).to_bits());
            let mut longer = base.clone();
            longer.insert(pos, 0xFFFF);
            assert_eq!(similarity(&base, &longer).to_bits(), ref_similarity(&base, &longer).to_bits());
            assert_eq!(similarity(&longer, &base).to_bits(), ref_similarity(&longer, &base).to_bits());
        }
    }
    let big_a: Vec<u16> = (0..1_025u16).collect();
    let mut big_b = big_a.clone();
    big_b[513] = 9_999;
    assert_eq!(similarity(&big_a, &big_b).to_bits(), ref_similarity(&big_a, &big_b).to_bits());
    let mut seed = 0xC0FF_EE12_3456_789Au64;
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..500 {
        a.clear();
        b.clear();
        let (la, lb) = (xorshift64(&mut seed) % 25, xorshift64(&mut seed) % 25);
        let alpha = (xorshift64(&mut seed) % 4 + 1) as u16;
        for _ in 0..la { a.push((xorshift64(&mut seed) as u16) % alpha); }
        for _ in 0..lb { b.push((xorshift64(&mut seed) as u16) % alpha); }
        assert_eq!(similarity(&a, &b).to_bits(), ref_similarity(&a, &b).to_bits());
    }
    run_isolated(|| {
        let (long_old, long_new) = ("a;".repeat(300), "b:".repeat(300));
        let cases = [
            ("", ""), ("x", "x"), ("x", "y"), ("", "tok"), ("tok", ""),
            ("caf\u{e9} \u{00a0}foo_\u{03bb}", "caf\u{e9} \u{00a0}bar_\u{03bb}"),
            ("a;b;a;c;a", "a;c;b;a;d"), ("a\r\nb", "a\nb"),
            (long_old.as_str(), long_new.as_str()),
        ];
        for (old, new) in cases {
            let mut fresh = WordDiffScratch::default();
            assert_eq!(word_diff(old, new), word_diff_with_scratch(old, new, &mut fresh));
            if old == new {
                assert_eq!(word_diff_ranges(old, new), (Vec::new(), Vec::new()));
            } else {
                assert_eq!(word_diff_ranges(old, new), word_diff_ranges_with_scratch(old, new, &mut fresh));
            }
        }
        assert_eq!(word_diff(&"a".repeat(1_001), &"b".repeat(1_001)), (None, None));
        assert_eq!(word_diff_ranges(&"a".repeat(1_001), &"b".repeat(1_001)), (vec![0..1_001], vec![0..1_001]));
    });
}

#[test]
fn pooled_scratch_reuse_bounds_epochs_and_contention() {
    run_isolated(|| {
        release_diff_scratch();
        assert!(word_diff("a;b;c;d;e", "x;a;y;d;z").0.is_some());
        let Some(first) = scratch_stats() else { panic!("expected warm pooled scratch"); };
        assert_clean_and_capped(first, MAX_RETAINED_CAP);
        assert!(first.vecs[0].1 > 0 && first.vecs[6].1 > 0);
        assert_eq!(word_diff("a;b", "a;c"), (Some(2..3), Some(2..3)));
        let Some(second) = scratch_stats() else { panic!("expected reused pooled scratch"); };
        assert_clean_and_capped(second, MAX_RETAINED_CAP);
        assert!(second.vecs[0].1 >= first.vecs[0].1 && second.ta_ptr == first.ta_ptr);
        assert!(second.vecs[6].1 >= first.vecs[6].1 && second.span_best_ptr == first.span_best_ptr);

        // Long lines (> 512 tokens) and range diffs stay capped at MAX_RETAINED_CAP.
        assert_eq!(word_diff(&"a;".repeat(300), &"b:".repeat(300)), (Some(0..600), Some(0..600)));
        assert!(!word_diff_ranges(&"a;".repeat(70), &"a:".repeat(70)).0.is_empty());
        if let Some(capped) = scratch_stats() { assert_clean_and_capped(capped, MAX_RETAINED_CAP); }

        // take(A) -> rest -> take(B) -> drop(A) -> drop(B)
        release_diff_scratch();
        let mut a = DiffScratchGuard::checkout();
        a.scratch.word.ta.reserve(32);
        release_diff_scratch();
        let mut b = DiffScratchGuard::checkout();
        b.scratch.word.tb.reserve(48);
        drop(a);
        assert!(scratch_stats().is_none(), "stale guard A must not repopulate slot");
        drop(b);
        let Some(after_b) = scratch_stats() else { panic!("fresh guard B must park"); };
        assert!(after_b.vecs[0].1 == 0 && after_b.vecs[1].1 >= 48);

        // take(A) -> rest -> take(B) -> drop(B) -> drop(A)
        release_diff_scratch();
        let mut a = DiffScratchGuard::checkout();
        a.scratch.word.ta.reserve(32);
        release_diff_scratch();
        let mut b = DiffScratchGuard::checkout();
        b.scratch.word.tb.reserve(48);
        drop(b);
        drop(a);
        let Some(kept_b) = scratch_stats() else { panic!("guard B must stay parked"); };
        assert!(kept_b.vecs[0].1 == 0 && kept_b.vecs[1].1 >= 48);

        // Trim shrink and rest release.
        release_diff_scratch();
        let mut g = DiffScratchGuard::checkout();
        g.scratch.word.ta.reserve(300);
        drop(g);
        let ep = rest_epoch();
        trim_diff_scratch();
        assert!(rest_epoch() > ep);
        if let Some(trimmed) = scratch_stats() { assert_clean_and_capped(trimmed, ACTIVE_TRIM_CAP); }
        release_diff_scratch();
        assert!(scratch_stats().is_none());

        // Re-entrancy and borrow contention.
        let mut outer = DiffScratchGuard::checkout();
        outer.scratch.word.ta.reserve(16);
        let mut inner = DiffScratchGuard::checkout();
        inner.scratch.word.tb.reserve(16);
        assert_eq!(word_diff("a;b", "a;c"), (Some(2..3), Some(2..3)));
        drop(inner);
        drop(outer);
        if let Some(re) = scratch_stats() { assert_clean_and_capped(re, MAX_RETAINED_CAP); }
        DIFF_SCRATCH.with(|cell| {
            let _held = cell.borrow_mut();
            trim_diff_scratch();
            release_diff_scratch();
            assert_eq!(word_diff("a;b", "a;c"), (Some(2..3), Some(2..3)));
        });
    });
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_discards_checked_out_scratch() {
    run_isolated(|| {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        release_diff_scratch();
        let res = catch_unwind(AssertUnwindSafe(|| {
            let mut guard = DiffScratchGuard::checkout();
            guard.scratch.word.ta.reserve(32);
            guard.scratch.word.ta.push(0..1);
            panic!("intentional unwind");
        }));
        assert!(res.is_err());
        assert!(scratch_stats().is_none());
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn runtime_rest_hooks_trim_and_release_scratch() {
    run_isolated(|| {
        use rune::{Cx, Env, Runtime, col};
        use super::super::model::{Hunk, Line, LineKind};
        use super::super::pairs::pair_lines;
        use super::super::scratch::HOOKS_REGISTERED;
        let mut rt_a = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
        let mut rt_b = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
        rt_a.frame(0.0);
        rt_b.frame(0.0);

        let mut hunks = [Hunk {
            old_start: 1, old_count: 1, new_start: 1, new_count: 2, section: String::new(),
            lines: vec![
                Line::new(LineKind::Removed, None, None, "let x = 1;"),
                Line::new(LineKind::Added, None, None, "// note"),
                Line::new(LineKind::Added, None, None, "let y = 1;"),
            ],
        }];
        pair_lines(&mut hunks);
        assert_eq!(hunks[0].lines[1].pair, Some(2));
        assert_eq!(hunks[0].lines[1].changes, vec![4..5]);
        assert_eq!(word_diff(&"a;".repeat(100), &"b:".repeat(100)), (Some(0..200), Some(0..200)));
        assert!(HOOKS_REGISTERED.try_with(Cell::get).unwrap_or(false));
        let Some(warm) = scratch_stats() else { panic!("expected warm scratch before trim"); };
        assert!(warm.max_cap() > ACTIVE_TRIM_CAP && warm.max_cap() <= MAX_RETAINED_CAP);

        rt_b.rest();
        if let Some(trimmed) = scratch_stats() { assert_clean_and_capped(trimmed, ACTIVE_TRIM_CAP); }

        assert_eq!(word_diff("a;b;c", "a;d;c"), (Some(2..3), Some(2..3)));
        assert!(scratch_stats().is_some());
        rt_a.rest();
        assert!(scratch_stats().is_none(), "full rest must release pooled scratch");
    });
}
