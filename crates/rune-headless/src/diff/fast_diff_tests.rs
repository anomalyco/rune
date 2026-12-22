//! Parity and boundary tests for affix trimming in Myers/hunk diffing, streaming unified-patch
//! parsing, SWAR `ESC` scanning, and ASCII whitespace stripping.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Debug;

use super::compute;
use super::model::Source;
use super::myers::{self, Op};
use super::pairs;
use super::parse::parse_unpaired;
use super::words::js_space;
use super::{DiffOptions, FileDiff, Line, LineKind, parse, parse_folded, strip_ansi};

fn apply_and_verify<T: Copy + Eq + Debug>(a: &[T], b: &[T], ops: &[Op]) -> (Vec<T>, usize) {
    let mut out = Vec::with_capacity(b.len());
    let (mut old_pos, mut new_pos, mut same) = (0usize, 0usize, 0usize);
    let mut prev_tag = 0u8;
    for op in ops {
        match *op {
            Op::Equal { old, new, len } => {
                assert!(len > 0, "empty Equal op: {ops:?}");
                assert_ne!(prev_tag, 1, "adjacent Equal ops: {ops:?}");
                assert_eq!((old, new), (old_pos, new_pos), "non-contiguous Equal: {ops:?}");
                assert_eq!(a[old..old + len], b[new..new + len]);
                out.extend_from_slice(&a[old..old + len]);
                old_pos += len;
                new_pos += len;
                same += len;
                prev_tag = 1;
            }
            Op::Delete { old, len } => {
                assert!(len > 0, "empty Delete op: {ops:?}");
                assert_ne!(prev_tag, 2, "adjacent Delete ops: {ops:?}");
                assert_eq!(old, old_pos, "non-contiguous Delete: {ops:?}");
                old_pos += len;
                prev_tag = 2;
            }
            Op::Insert { new, len } => {
                assert!(len > 0, "empty Insert op: {ops:?}");
                assert_ne!(prev_tag, 3, "adjacent Insert ops: {ops:?}");
                assert_eq!(new, new_pos, "non-contiguous Insert: {ops:?}");
                out.extend_from_slice(&b[new..new + len]);
                new_pos += len;
                prev_tag = 3;
            }
        }
    }
    assert_eq!((old_pos, new_pos), (a.len(), b.len()), "unconsumed tail: {ops:?}");
    (out, same)
}

fn lcs_len(a: &[u8], b: &[u8]) -> usize {
    let mut dp = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    dp[0][0]
}

fn intern_all<'a>(
    s: &'a Source,
    ids: &mut HashMap<(&'a str, bool), u32>,
    ignore_ws: bool,
) -> Vec<u32> {
    let last = s.len();
    let no_nl = s.ends_without_newline();
    (1..=last)
        .map(|n| {
            let raw = s.line(n).unwrap_or("");
            let text = if ignore_ws { raw.trim_matches([' ', '\t']) } else { raw };
            let next = ids.len() as u32;
            *ids.entry((text, n == last && no_nl)).or_insert(next)
        })
        .collect()
}

fn all_words(alphabet: usize, max_len: usize) -> Vec<Vec<u8>> {
    let mut words = Vec::new();
    for len in 0..=max_len {
        let total = alphabet.pow(len as u32);
        for mut code in 0..total {
            let mut w = Vec::with_capacity(len);
            for _ in 0..len {
                w.push((code % alphabet) as u8);
                code /= alphabet;
            }
            words.push(w);
        }
    }
    words
}

#[test]
fn myers_exhaustive_small_alphabet_and_affix_boundaries() {
    let empty = myers::diff::<u8>(&[], &[]);
    assert!(empty.is_empty() && empty.capacity() == 0);
    assert_eq!(
        myers::diff(&[1u8, 2, 3], &[1, 2, 3]),
        vec![Op::Equal { old: 0, new: 0, len: 3 }]
    );
    assert_eq!(
        myers::diff(&[1u8, 2], &[1, 7, 8, 2]),
        vec![
            Op::Equal { old: 0, new: 0, len: 1 },
            Op::Insert { new: 1, len: 2 },
            Op::Equal { old: 1, new: 3, len: 1 },
        ]
    );
    assert_eq!(
        myers::diff(&[1u8, 7, 8, 2], &[1, 2]),
        vec![
            Op::Equal { old: 0, new: 0, len: 1 },
            Op::Delete { old: 1, len: 2 },
            Op::Equal { old: 3, new: 1, len: 1 },
        ]
    );

    for (alphabet, max_len) in [(2, 5), (3, 3)] {
        let words = all_words(alphabet, max_len);
        for a in &words {
            for b in &words {
                let ops = myers::diff(a, b);
                let (rebuilt, same) = apply_and_verify(a, b, &ops);
                assert_eq!(rebuilt, *b, "{a:?} -> {b:?}: {ops:?}");
                assert_eq!(same, lcs_len(a, b), "{a:?} -> {b:?}: {ops:?}");
            }
        }
    }

    // Past MAX_D with shared prefix and suffix intact and coalesced.
    let mut a: Vec<u32> = (0..50).collect();
    a.extend(10_000..11_500);
    a.extend(50_000..50_050);
    let mut b: Vec<u32> = (0..50).collect();
    b.extend(20_000..21_500);
    b.extend(50_000..50_050);
    let ops = myers::diff(&a, &b);
    let (rebuilt, same) = apply_and_verify(&a, &b, &ops);
    assert_eq!((rebuilt, same), (b, 100));
    assert_eq!(ops.first(), Some(&Op::Equal { old: 0, new: 0, len: 50 }));
    assert_eq!(ops.last(), Some(&Op::Equal { old: 1_550, new: 1_550, len: 50 }));
}

#[test]
fn compute_hunks_preserves_newline_and_edge_whitespace_parity() {
    let opts = DiffOptions::new();
    let ws_opts = DiffOptions::new().ignore_edge_whitespace(true);
    for (old, new, opt) in [
        ("", "", opts),
        ("alpha\nbeta\n", "alpha\nbeta\n", opts),
        ("  alpha\t\n\tbeta  \n", "alpha\nbeta\n", ws_opts),
    ] {
        let h = compute::hunks(&Source::new(old), &Source::new(new), opt);
        assert!(h.is_empty() && h.capacity() == 0, "{old:?} vs {new:?}");
    }

    // Trailing newline mismatch must stop suffix trimming.
    for opt in [opts, ws_opts] {
        let h = compute::hunks(&Source::new("a\nb\n"), &Source::new("a\nb"), opt);
        assert_eq!(h.len(), 1);
        let summary: Vec<_> = h[0]
            .lines
            .iter()
            .map(|l| (l.kind, l.text.as_str(), l.no_newline))
            .collect();
        assert_eq!(
            summary,
            vec![
                (LineKind::Context, "a", false),
                (LineKind::Removed, "b", false),
                (LineKind::Added, "b", true),
            ]
        );
    }

    let both_no_nl = compute::hunks(&Source::new("a\nb"), &Source::new("a\nx\nb"), opts);
    assert_eq!(both_no_nl[0].lines[2].kind, LineKind::Context);
    assert!(both_no_nl[0].lines[2].no_newline);

    // Context text preserves the old side verbatim under ignore_edge_whitespace.
    let ws_mid = FileDiff::from_texts_with(
        "f.txt",
        "  head\nold\nfoot  \n",
        "\thead\nnew\n  foot\n",
        ws_opts,
    );
    assert_eq!(ws_mid.hunks[0].lines[0].text, "  head");
    assert_eq!(ws_mid.hunks[0].lines[3].text, "foot  ");

    let samples = ["", "a\n", "a", "a\nb\n", "a\nb", "  a", "\ta\n", "  a\tb\n", "a\rx\n", "a\r\nb\r", "a\r\nb\r\n"];
    for &old in &samples {
        for &new in &samples {
            for ignore_ws in [false, true] {
                let (so, sn) = (Source::new(old), Source::new(new));
                let mut ids = HashMap::new();
                let (ia, ib) = (intern_all(&so, &mut ids, ignore_ws), intern_all(&sn, &mut ids, ignore_ws));
                let ops = myers::diff(&ia, &ib);
                let exp_del: usize = ops.iter().map(|o| match *o { Op::Delete { len, .. } => len, _ => 0 }).sum();
                let exp_add: usize = ops.iter().map(|o| match *o { Op::Insert { len, .. } => len, _ => 0 }).sum();
                let h = compute::hunks(&so, &sn, DiffOptions::new().context(1).ignore_edge_whitespace(ignore_ws));
                let got_del = h.iter().flat_map(|x| &x.lines).filter(|l| l.kind == LineKind::Removed).count();
                let got_add = h.iter().flat_map(|x| &x.lines).filter(|l| l.kind == LineKind::Added).count();
                assert_eq!((got_del, got_add), (exp_del, exp_add), "old={old:?} new={new:?} ws={ignore_ws}");
                assert_eq!(h.is_empty(), exp_del == 0 && exp_add == 0);
            }
        }
    }
}

#[test]
fn parse_and_parse_folded_handle_line_endings_and_trimmed_blanks() {
    let patch_lf = concat!(
        "diff --git a/one.rs b/one.rs\n",
        "--- a/one.rs\n",
        "+++ b/one.rs\n",
        "@@ -1,4 +1,4 @@ fn one()\n",
        " top\n",
        "\n",
        "-old\n",
        "+new\n",
        " bot\n",
        "\\ No newline at end of file\n",
        "diff --git a/two.rs b/two.rs\n",
        "--- a/two.rs\n",
        "+++ b/two.rs\n",
        "@@ -1 +1 @@\n",
        "-p\n",
        "+q\n",
        "@@ -10 +10 @@\n",
        "-r\n",
        "+s\n",
        "--- not-a-file\n",
        "+++ also-not-a-file\n",
        "plain text\n",
        "--- a/bare.txt\n",
        "+++ b/bare.txt\n",
        "@@ -1 +1 @@\n",
        "-x\n",
        "+y\n",
    );
    let patch_no_nl = patch_lf.trim_end_matches('\n');
    let patch_crlf = patch_lf.replace('\n', "\r\n");

    let base = parse(patch_lf);
    assert_eq!(base.len(), 3);
    assert_eq!(base[0].hunks[0].lines[1].kind, LineKind::Context);
    assert!(base[0].hunks[0].lines[1].text.is_empty());
    assert!(base[0].hunks[0].lines[4].no_newline);
    assert_eq!(base[1].hunks.len(), 2);
    assert_eq!(base[2].path(), "bare.txt");
    assert_eq!(parse(patch_no_nl), base);
    assert_eq!(parse(&patch_crlf), base);

    for p in [patch_lf, patch_no_nl, &patch_crlf] {
        let expected: Vec<FileDiff> = parse(p).into_iter().map(|f| f.fold(1)).collect();
        assert_eq!(parse_folded(p, 1), expected);
    }

    // Trailing newline after a short hunk is not an editor-trimmed blank context line.
    let short_lf = "--- a/s\n+++ b/s\n@@ -1,3 +1,3 @@\n a\n-b\n+c\n";
    let short_blank = "--- a/s\n+++ b/s\n@@ -1,3 +1,3 @@\n a\n-b\n+c\n\n";
    assert_eq!(parse(short_lf)[0].hunks[0].lines.len(), 3);
    let with_blank = parse(short_blank);
    assert_eq!(with_blank[0].hunks[0].lines.len(), 4);
    assert_eq!(with_blank[0].hunks[0].lines[3].kind, LineKind::Context);
    assert!(with_blank[0].hunks[0].lines[3].text.is_empty());
    assert!(parse("").is_empty());

    let huge = parse_unpaired("--- a/h\n+++ b/h\n@@ -1,100000 +1,100000 @@\n one\n+two\n");
    assert_eq!(huge[0].hunks[0].lines.len(), 2);
    assert!(huge[0].hunks[0].lines.capacity() <= 64);

    let multi_trunc = parse_unpaired(concat!(
        "diff --git a/t.rs b/t.rs\n",
        "--- a/t.rs\n",
        "+++ b/t.rs\n",
        "@@ -1,4096 +1,4096 @@\n",
        " keep\n",
        "@@ -5000,100000 +5000,100000 @@\n",
        "@@ -9000,8192 +9000,8192 @@\n",
        "-gone\n",
        "+here\n",
    ));
    assert_eq!(multi_trunc.len(), 1);
    assert_eq!(multi_trunc[0].hunks.len(), 3);
    for (h, exp_len) in multi_trunc[0].hunks.iter().zip([1usize, 0, 2]) {
        assert_eq!(h.lines.len(), exp_len);
        assert!(h.lines.capacity() <= 64);
    }
}

#[test]
fn strip_ansi_matches_all_esc_alignments() {
    for align in 0..24usize {
        let pad = "a".repeat(align);
        let clean = format!("{pad}\x1a\x1c\x7féplain");
        assert!(matches!(strip_ansi(&clean), Cow::Borrowed(s) if std::ptr::eq(s, clean.as_str())));

        let suffix = "y".repeat(24 - align);
        let csi = format!("{pad}\x1b[31mhi\x1b[m{suffix}");
        let exp_csi = format!("{pad}hi{suffix}");
        assert_eq!(strip_ansi(&csi), exp_csi.as_str());

        let tail = format!("{pad}\x1b");
        assert_eq!(strip_ansi(&tail), pad.as_str());

        let bare = format!("{pad}\x1b\x01z\x1b]8;;https://example.com\x07ok\x1b]8;;\x1b\\");
        let exp_bare = format!("{pad}\x1b\x01zok");
        assert_eq!(strip_ansi(&bare), exp_bare.as_str());
    }
}

#[test]
fn push_stripped_matches_js_space_reference() {
    let reference = |s: &str| -> Vec<u16> {
        let mut out = Vec::new();
        let mut buf = [0u16; 2];
        for c in s.chars().filter(|&c| !js_space(c)) {
            out.extend_from_slice(c.encode_utf16(&mut buf));
        }
        out
    };

    let mut all_ascii = String::with_capacity(128);
    for b in 0u8..128 {
        let ch = char::from(b);
        all_ascii.push(ch);
        let one = String::from(ch);
        let mut got = Vec::new();
        pairs::push_stripped(&Line::new(LineKind::Context, None, None, &one), &mut got);
        assert_eq!(got, reference(&one), "ASCII byte {b:#04x}");
    }
    let samples = [
        all_ascii.as_str(),
        "",
        " \t\n\x0b\x0c\r ",
        "a\u{0085}b\u{00A0}c\u{2028}d\u{2029}e\u{FEFF}f",
        "  \u{1680}\u{2000}\u{200A}\u{202F}\u{205F}\u{3000}x  ",
        "  \u{1F600}\u{00A0}\u{10FFFF}\t!",
    ];
    for &s in &samples {
        let mut got = vec![0x0041u16];
        pairs::push_stripped(&Line::new(LineKind::Added, None, None, s), &mut got);
        let mut exp = vec![0x0041u16];
        exp.extend(reference(s));
        assert_eq!(got, exp, "input={s:?}");
    }
}
