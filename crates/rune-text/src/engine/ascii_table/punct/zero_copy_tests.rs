//! Zero-copy parity tests for `has_punct_pair` inline scanning, exact pair-mask filtering, and
//! `pure_ascii_run` seam windows with `ascii_ctx` and non-empty `pre`/`post`.

#![forbid(unsafe_code)]

use rune_font::{Tag, tags};

use super::super::{ASCII_BIT_LUT, AsciiShapeTable, has_byte};
use super::ctx::check_punct_run_parity;
use super::ext_tests::{
    GID_LIG, GID_NNBSP, IBM_MONO, INTER_REG, INTER_SEMI, ascii_gid, build_lookup, build_ot_latn,
    build_sfnt, build_table, cov1, pu16, synth_base_tables,
};
use super::{
    PUNCT_CHARS, UI_PUNCT_COUNT, decode_ui_punct_at, punct_tok, scan_plain_ascii_or_punct,
    scan_plain_ascii_or_ui_punct,
};

fn tok_mask(s: &[u8]) -> u128 {
    s.iter()
        .fold(0_u128, |m, &b| m | ASCII_BIT_LUT[usize::from(b)])
}

fn check(label: &str, t: &AsciiShapeTable, pre: &[u8], run: &str, post: &[u8]) -> bool {
    let punct = t.punct_table().expect("punct table");
    let used = scan_plain_ascii_or_punct(run.as_bytes()).expect("valid ascii/punct run");
    let (fast, oracle) = check_punct_run_parity(
        t,
        punct,
        pre,
        run.as_bytes(),
        post,
        used,
        tok_mask(pre),
        tok_mask(post),
    );
    assert_eq!(
        fast, oracle,
        "{label}: pre={pre:?} run={run:?} post={post:?}"
    );
    oracle
}

fn build_ssub(from: u16, to: u16) -> Vec<u8> {
    let mut s = vec![0_u8, 2, 0, 8, 0, 1];
    pu16(&mut s, to);
    s.extend_from_slice(&cov1(&[from]));
    s
}

#[test]
fn ascii_bit_lut_and_ui_punct_count_invariants() {
    assert_eq!(UI_PUNCT_COUNT, 10);
    for b in 0_u8..128 {
        assert_eq!(ASCII_BIT_LUT[usize::from(b)], 1_u128 << b);
    }
    for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
        let mut buf = [0_u8; 4];
        let s = ch.encode_utf8(&mut buf);
        assert_eq!(decode_ui_punct_at(s.as_bytes(), 0).is_some(), slot < 10);
        assert_eq!(
            scan_plain_ascii_or_ui_punct(s.as_bytes()).is_some(),
            slot < 10
        );
    }
}

#[test]
fn zero_copy_punct_pair_and_pure_ascii_seam_parity() {
    // 1. Inter-Regular / Inter-SemiBold / IBMPlexMono: calt lookup 52, CodePad, ZWSP, pure-ASCII seams.
    let pres: &[&[u8]] = &[
        &[],
        b"A",
        b"B",
        b":",
        b"x",
        b"ABCDEF",
        &[punct_tok(10)],
        &[punct_tok(11)],
        &[punct_tok(12)],
        &[b'A', punct_tok(10)],
        &[punct_tok(10), b'A'],
        &[punct_tok(11), b'x', b'A'],
    ];
    let posts: &[&[u8]] = &[
        &[],
        b"V",
        b"A",
        b":",
        b"x",
        b"0123456789",
        &[punct_tok(10)],
        &[punct_tok(11)],
        &[punct_tok(13)],
        &[punct_tok(10), b'V'],
        &[b'A', punct_tok(10)],
        &[b'x', punct_tok(11), b'A'],
    ];
    for &(label, bytes) in &[
        ("Inter-Regular", INTER_REG),
        ("Inter-SemiBold", INTER_SEMI),
        ("IBMPlexMono", IBM_MONO),
    ] {
        let t = build_table(bytes);
        let p = t.punct_table().expect("punct");
        for run in [
            "",
            "A",
            "x",
            "alpha beta",
            "A:B",
            "A - B",
            "1:30",
            "0123456789abcdef",
            "\u{202f}\u{202f}\u{2066}",
            "\u{202f}\u{202f}",
            "\u{200b}, and bounded caches",
            "A\u{200b}V",
            "A\u{202f}V",
            "A\u{200b}\u{202f}V",
            "\u{202f}\u{200b}A",
            "A\u{200b}\u{202f}",
            "\u{202f}fooA",
            "Afoo\u{202f}",
            "A:B\u{202f}(A)\u{200b}--",
        ] {
            for &pre in pres {
                for &post in posts {
                    check(label, &t, pre, run, post);
                }
            }
        }
        // Verify has_any_pair_in rejects CodePad/ZWSP false positives when cross-product collides.
        for sample in ["\u{202f}\u{202f}\u{2066}", "\u{200b}abc", "\u{200b}, and"] {
            let m = scan_plain_ascii_or_punct(sample.as_bytes()).unwrap();
            if label == "Inter-Regular" && sample == "\u{202f}\u{202f}\u{2066}" {
                assert!(
                    !p.has_any_pair_in(m),
                    "CodePad must not trigger cross-product has_punct_pair"
                );
            }
            let brute = (0_u8..128).any(|t0| {
                has_byte(m, t0)
                    && (0_u8..128)
                        .any(|t1| has_byte(m, t1) && super::ctx::pair_falls_back_punct(p, t0, t1))
            });
            assert_eq!(
                p.has_any_pair_in(m),
                brute,
                "{label}: has_any_pair_in mismatch for {sample:?}"
            );
        }
    }

    // 2. Synthetic SFNT: asymmetric punct pairs (U+202F A, B U+202F) + ASCII liga (A V) + ZWSP hidden.
    let ssub_a = build_ssub(ascii_gid(b'A'), GID_LIG);
    let ssub_b = build_ssub(ascii_gid(b'B'), GID_LIG);
    let mut chain_pa = Vec::new();
    for v in [3_u16, 1, 18, 1, 24, 0, 1, 0, 1] {
        pu16(&mut chain_pa, v);
    }
    chain_pa.extend_from_slice(&cov1(&[GID_NNBSP]));
    chain_pa.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut chain_ap = Vec::new();
    for v in [3_u16, 0, 1, 18, 1, 24, 1, 0, 2] {
        pu16(&mut chain_ap, v);
    }
    chain_ap.extend_from_slice(&cov1(&[ascii_gid(b'B')]));
    chain_ap.extend_from_slice(&cov1(&[GID_NNBSP]));
    let mut lig_av = vec![0_u8, 1, 0, 8, 0, 1, 0, 14];
    lig_av.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    for v in [1_u16, 4, GID_LIG, 2, ascii_gid(b'V')] {
        pu16(&mut lig_av, v);
    }
    let mut ts = synth_base_tables(true, 500);
    ts.push((
        tags::GSUB,
        build_ot_latn(
            tags::CALT,
            &[0, 3],
            &[
                build_lookup(6, &[&chain_pa, &chain_ap]),
                build_lookup(1, &[&ssub_a]),
                build_lookup(1, &[&ssub_b]),
                build_lookup(4, &[&lig_av]),
            ],
        ),
    ));
    let t_combo = build_table(&build_sfnt(ts));
    let p_combo = t_combo.punct_table().expect("punct");
    let nnbsp_only = scan_plain_ascii_or_punct("\u{202f}\u{202f}".as_bytes()).unwrap();
    assert!(
        (nnbsp_only & p_combo.pair_first_mask) != 0 && (nnbsp_only & p_combo.pair_second_mask) != 0
    );
    assert!(!p_combo.has_any_pair_in(nnbsp_only));
    assert!(!check("pa-adj", &t_combo, b"", "\u{202f}A", b""));
    assert!(!check("pa-hid", &t_combo, b"", "\u{202f}\u{200b}A", b""));
    assert!(!check("ap-adj", &t_combo, b"", "B\u{202f}", b""));
    assert!(!check("ap-hid", &t_combo, b"", "B\u{200b}\u{202f}", b""));
    assert!(check("rev-ok", &t_combo, b"", "A\u{202f}", b""));
    assert!(check("rev-ok2", &t_combo, b"", "\u{202f}B", b""));
    assert!(!check("av-hid", &t_combo, b"", "A\u{200b}V", b""));
    assert!(check(
        "av-blk",
        &t_combo,
        b"",
        "A\u{200b}\u{202f}\u{200b}V",
        b""
    ));
    assert!(check(
        "pre-nobridge",
        &t_combo,
        b"B",
        "\u{200b}\u{202f}",
        b""
    ));
    assert!(check(
        "post-nobridge",
        &t_combo,
        b"",
        "\u{202f}\u{200b}",
        b"A"
    ));
    assert!(!check(
        "pre-win",
        &t_combo,
        &[b'B', punct_tok(10)],
        "x\u{200b}",
        b""
    ));
    assert!(!check(
        "post-win",
        &t_combo,
        b"",
        "\u{200b}x",
        &[punct_tok(10), b'A']
    ));
    assert!(!check("empty-seam", &t_combo, b"B", "", &[punct_tok(10)]));
    assert!(!check("ascii-seam", &t_combo, &[punct_tok(10)], "A", b""));

    // 3. Synthetic SFNT: pure-ASCII short run crossing BOTH pre & post seams, with ignore_bounds inside run.
    let mut ign_b2 = Vec::new();
    for v in [3_u16, 2, 16, 16, 1, 22, 0, 0] {
        pu16(&mut ign_b2, v);
    }
    ign_b2.extend_from_slice(&cov1(&[ascii_gid(b'x')]));
    ign_b2.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    let mut ign_l2 = Vec::new();
    for v in [3_u16, 0, 1, 16, 2, 22, 22, 0] {
        pu16(&mut ign_l2, v);
    }
    ign_l2.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    ign_l2.extend_from_slice(&cov1(&[ascii_gid(b'y')]));
    let mut chain_b3_l3 = Vec::new();
    for v in [3_u16, 3, 28, 28, 28, 1, 34, 3, 40, 40, 40, 1, 0, 1] {
        pu16(&mut chain_b3_l3, v);
    }
    chain_b3_l3.extend_from_slice(&cov1(&[ascii_gid(b'x')]));
    chain_b3_l3.extend_from_slice(&cov1(&[ascii_gid(b'A')]));
    chain_b3_l3.extend_from_slice(&cov1(&[ascii_gid(b'y')]));
    let mut ts = synth_base_tables(true, 500);
    ts.push((
        tags::GSUB,
        build_ot_latn(
            Tag::new(*b"calt"),
            &[0],
            &[
                build_lookup(6, &[&ign_b2, &ign_l2, &chain_b3_l3]),
                build_lookup(1, &[&ssub_a]),
            ],
        ),
    ));
    let t_both = build_table(&build_sfnt(ts));
    assert!(!check("both-1", &t_both, b"xxx", "A", b"yyy"));
    assert!(check("both-ign-b", &t_both, b"x", "xxA", b"yyy"));
    assert!(check("both-ign-l", &t_both, b"xxx", "Ayy", b"y"));
    assert!(!check("both-no-ign", &t_both, b"xx", "xAy", b"yy"));
    for len in 0..=24 {
        let mid = "z".repeat(len);
        check(
            "seam-sweep-l",
            &t_both,
            b"xxx",
            &format!("Ayyy{mid}"),
            b"yyy",
        );
        check(
            "seam-sweep-r",
            &t_both,
            b"xxx",
            &format!("{mid}xxxA"),
            b"yyy",
        );
        check("seam-sweep-m", &t_both, b"xxx", &format!("x{mid}y"), b"yyy");
    }
}
