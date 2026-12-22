use alloc::vec;
use alloc::vec::Vec;

use super::{
    BUCKET_COUNT, BUCKET_DIR_MIN_LEN, SuffixArray, bigram_at, common_prefix_len, suffix_lt_needle,
};
use crate::{Match, PatchError, Translator, diff, patch};

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn fill(&mut self, len: usize, mask: u8) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for b in &mut out {
            *b = (self.next_u64() as u8) & mask;
        }
        out
    }
}

fn ref_longest_match(text: &[u8], sa: &[u32], needle: &[u8]) -> (usize, usize) {
    if sa.is_empty() || needle.is_empty() {
        return (0, 0);
    }
    let mut lo = 0usize;
    let mut hi = sa.len() - 1;
    let mut lo_lcp = common_prefix_len(&text[sa[lo] as usize..], needle);
    if lo == hi {
        return (sa[lo] as usize, lo_lcp);
    }
    let mut hi_lcp = common_prefix_len(&text[sa[hi] as usize..], needle);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        let suf = &text[sa[mid] as usize..];
        let skip = lo_lcp.min(hi_lcp);
        let lcp = skip + common_prefix_len(&suf[skip..], &needle[skip..]);
        if suffix_lt_needle(suf, needle, lcp) {
            lo = mid;
            lo_lcp = lcp;
        } else {
            hi = mid;
            hi_lcp = lcp;
        }
    }
    if lo_lcp >= hi_lcp {
        (sa[lo] as usize, lo_lcp)
    } else {
        (sa[hi] as usize, hi_lcp)
    }
}

fn assert_valid_sa(text: &[u8], sa: &SuffixArray<'_>) {
    let n = text.len();
    assert_eq!(sa.sa.len(), n);
    let mut seen = vec![false; n];
    for &idx in &sa.sa {
        let pos = idx as usize;
        assert!(pos < n && !seen[pos]);
        seen[pos] = true;
    }
    for pair in sa.sa.windows(2) {
        assert!(text[pair[0] as usize..] < text[pair[1] as usize..]);
    }
    if n >= BUCKET_DIR_MIN_LEN {
        let buckets = sa.buckets.as_deref().expect("expected retained buckets");
        assert_eq!(buckets.len(), BUCKET_COUNT + 1);
        assert_eq!(buckets[0], 0);
        assert_eq!(buckets[BUCKET_COUNT] as usize, n);
        for (i, &idx) in sa.sa.iter().enumerate() {
            let key = bigram_at(text, idx as usize);
            assert!(buckets[key] as usize <= i && i < buckets[key + 1] as usize);
        }
    } else {
        assert!(sa.buckets.is_none());
    }
}

fn check_needles(text: &[u8], sa: &SuffixArray<'_>, needles: &[&[u8]]) {
    for &needle in needles {
        assert_eq!(
            sa.longest_match(needle),
            ref_longest_match(text, &sa.sa, needle),
            "mismatch for needle len {}",
            needle.len()
        );
    }
}

#[test]
fn boundary_sizes_and_bucket_retention() {
    let mut rng = XorShift64::new(0xC0FF_EE12_3456_789A);
    for n in [0usize, 1, 2, 3, 255, 256, 257, 511, 512, 513, 600, 1024, 4096] {
        let text = rng.fill(n, 0xFF);
        let sa = SuffixArray::new(&text).expect("suffix array build");
        assert_valid_sa(&text, &sa);
        check_needles(&text, &sa, &[b"", &[0x00], &[0xFF], &[0x00, 0x00], &[0xFF, 0xFF]]);
        if n > 0 {
            check_needles(&text, &sa, &[&text[n - 1..], &text[..n.min(4)], &text[n / 2..]]);
        }
        for _ in 0..16 {
            let nlen = 1 + (rng.next_u64() as usize) % 6;
            let needle = rng.fill(nlen, 0xFF);
            assert_eq!(sa.longest_match(&needle), ref_longest_match(&text, &sa.sa, &needle));
        }
    }
}

#[test]
fn trailing_eof_and_embedded_zero_bytes() {
    for n in [255usize, 256, 511, 512, 599] {
        let mut text = vec![0u8; n];
        for (i, b) in text.iter_mut().enumerate() {
            *b = if i % 2 == 0 { 0x41 } else { 0x00 };
        }
        text[n - 1] = 0x41;
        let sa = SuffixArray::new(&text).expect("suffix array build");
        assert_valid_sa(&text, &sa);
        if let Some(buckets) = sa.buckets.as_deref() {
            assert_eq!(sa.sa[buckets[0x4100] as usize] as usize, n - 1);
        }
        check_needles(
            &text,
            &sa,
            &[&[0x41], &[0x41, 0x00], &[0x41, 0x00, 0x41], &[0x41, 0x41], &[0x00, 0x00]],
        );
    }

    // Singleton trailing-byte buckets at start, middle, and end (`b_hi == n`).
    let cases: [(&[u8], u8, &[&[u8]]); 3] = [
        (&[0x01; 511], 0x00, &[&[0x00], &[0x00, 0x00], &[0x00, 0x01], &[0x00, 0xFF]]),
        (&[0x02; 511], 0x01, &[&[0x01], &[0x01, 0x00], &[0x01, 0x01], &[0x01, 0xFF]]),
        (&[0x01; 511], 0xFF, &[&[0xFF], &[0xFF, 0x00], &[0xFF, 0x01], &[0xFF, 0xFF]]),
    ];
    for (prefix, tail, needles) in cases {
        let mut text = Vec::from(prefix);
        text.push(tail);
        let sa = SuffixArray::new(&text).expect("suffix array build");
        assert_valid_sa(&text, &sa);
        check_needles(&text, &sa, needles);
    }

    // Singleton `[0x00]` followed immediately by `[0x00, 0x01, ...]` (equal 1-byte tie).
    let mut tied_zero = [0x01u8; 512];
    tied_zero[0] = 0x00;
    tied_zero[511] = 0x00;
    let sa = SuffixArray::new(&tied_zero).expect("suffix array build");
    assert_valid_sa(&tied_zero, &sa);
    check_needles(&tied_zero, &sa, &[&[0x00, 0x00], &[0x00, 0x01], &[0x00]]);
}

#[test]
fn repetitive_runs_and_tie_breaking_boundaries() {
    let long_zero = [0u8; 600];
    for n in [255usize, 256, 511, 512, 4096] {
        let zeros = vec![0u8; n];
        let sa = SuffixArray::new(&zeros).expect("suffix array build");
        let expected: Vec<u32> = (0..n as u32).rev().collect();
        assert_eq!(sa.sa, expected);
        assert_eq!(sa.buckets.is_some(), n >= BUCKET_DIR_MIN_LEN);
        check_needles(&zeros, &sa, &[&[0], &[0, 0], &[0, 1], &[1, 0], &long_zero]);
    }

    // Binary `{0, 1}` inputs exercise repeated bigrams across every boundary.
    let mut rng = XorShift64::new(0x1357_9BDF_2468_ACE0);
    for n in [256usize, 511, 512, 600] {
        let text = rng.fill(n, 0x01);
        let sa = SuffixArray::new(&text).expect("suffix array build");
        assert_valid_sa(&text, &sa);
        for _ in 0..32 {
            let nlen = 1 + (rng.next_u64() as usize) % 10;
            let needle = rng.fill(nlen, 0x01);
            assert_eq!(sa.longest_match(&needle), ref_longest_match(&text, &sa.sa, &needle));
        }
    }

    // Equal-LCP ties after non-empty buckets (`b_hi < n` and `b_hi == n`) and empty buckets.
    let mut text = [b'm'; 512];
    text[10..14].copy_from_slice(b"abaX");
    text[20..24].copy_from_slice(b"abbY");
    text[30..33].copy_from_slice(b"acZ");
    text[40..43].copy_from_slice(b"aaW");
    text[50..53].copy_from_slice(&[0xFF, 0xFF, 0x01]);
    text[60..63].copy_from_slice(&[0xFF, 0xFF, 0x02]);
    let sa = SuffixArray::new(&text).expect("suffix array build");
    assert_valid_sa(&text, &sa);
    check_needles(
        &text,
        &sa,
        &[b"abc", b"ab", b"aa", b"ad", &[0x00, 0x00], &[0xFF, 0xFF, 0x03], &[0xFF, 0xFF, 0x00]],
    );
    assert_eq!(sa.longest_match(b"abc"), (20, 2));
    assert_eq!(sa.longest_match(&[0xFF, 0xFF, 0x03]), (50, 2));

    // Three-suffix trailing bucket (`b_hi == n`, `prev != lo`) picks the middle suffix on tie.
    text[70..73].copy_from_slice(&[0xFF, 0xFF, 0x03]);
    let sa3 = SuffixArray::new(&text).expect("suffix array build");
    assert_valid_sa(&text, &sa3);
    check_needles(
        &text,
        &sa3,
        &[&[0xFF, 0xFF, 0x00], &[0xFF, 0xFF, 0x02], &[0xFF, 0xFF, 0x04]],
    );
    assert_eq!(sa3.longest_match(&[0xFF, 0xFF, 0x04]), (60, 2));

    // Empty bucket at `b_hi == n` picks `sa[n - 2]` over `sa[n - 1]` on equal 1-byte tie.
    let mut tail_empty = [b'a'; 512];
    tail_empty[10..12].copy_from_slice(&[0xFF, 0x01]);
    tail_empty[20..22].copy_from_slice(&[0xFF, 0x02]);
    let sa_tail = SuffixArray::new(&tail_empty).expect("suffix array build");
    assert_valid_sa(&tail_empty, &sa_tail);
    assert_eq!(sa_tail.longest_match(&[0xFF, 0xFF]), (10, 1));
    assert_eq!(
        sa_tail.longest_match(&[0xFF, 0xFF]),
        ref_longest_match(&tail_empty, &sa_tail.sa, &[0xFF, 0xFF])
    );
}

#[test]
fn unique_bigrams_and_translator_diff_roundtrip() {
    // 512-byte sequence where every consecutive bigram is distinct (`classes == n` early exit).
    let mut unique = Vec::with_capacity(512);
    for step in [1usize, 3] {
        let mut cur = 0usize;
        for _ in 0..256 {
            unique.push(cur as u8);
            cur = (cur + step) & 0xFF;
        }
    }
    let sa = SuffixArray::new(&unique).expect("suffix array build");
    assert_valid_sa(&unique, &sa);
    assert!(sa.buckets.is_some());
    check_needles(&unique, &sa, &[&unique[0..4], &unique[508..512], &[0x00, 0x02]]);

    // Exercise `Translator::translate` slice-diff loop across empty, odd, and long runs.
    let mut rng = XorShift64::new(0xA5A5_5A5A_0123_4567);
    let old = rng.fill(1024, 0xFF);
    let mut new = old.clone();
    for (i, b) in new.iter_mut().enumerate().take(600) {
        *b = b.wrapping_add((i as u8).wrapping_mul(37).wrapping_add(1));
    }
    let mut captured = Vec::new();
    let mut tr = Translator::new(&old, &new, |c| {
        captured.push(Vec::from(c.add));
        Ok::<(), PatchError>(())
    });
    for (old_s, new_s, len) in [(0usize, 0usize, 0usize), (0, 0, 1), (1, 1, 33), (34, 34, 512)] {
        tr.translate(Match {
            add_old_start: old_s,
            add_new_start: new_s,
            add_length: len,
            copy_end: new_s + len,
        })
        .expect("translate");
    }
    tr.close().expect("close");
    assert_eq!(captured.len(), 4);
    for (got, (s, len)) in captured.iter().zip([(0usize, 0usize), (0, 1), (1, 33), (34, 512)]) {
        let want: Vec<u8> = new[s..s + len]
            .iter()
            .zip(&old[s..s + len])
            .map(|(&nb, &ob)| nb.wrapping_sub(ob))
            .collect();
        assert_eq!(got, &want);
    }

    let delta = diff(&old, &new).expect("diff");
    assert_eq!(patch(&old, &delta).expect("patch"), new);
}
