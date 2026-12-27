use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, el};

use super::compact::{DocFingerprints, SUPERBLOCK_GROUPS, SuperblockDigest, choose_block_lines};
use super::super::plan::{
    DecimalCursor, GutterPlanCache, TEST_MAX_PLAN_CACHE_BYTES, format_uniform_gutter_numbers, plan_cache_slot,
    uniform_gutter_num_range,
};
use super::scan::{
    SuperblockCandidate, match_grouped_shifted_suffix, scan_grouped_into, scan_grouped_with_superblocks,
    superblock_digest_bytes, take_shifted_superblock_hits, take_superblock_hits, take_superblock_probes,
};
use super::{
    CachedLineMetrics, WRAP_ROWS_BUDGET, cached_entry_has_superblocks, line_metrics_per_logical_line,
    line_metrics_per_logical_line_in_budget, line_metrics_per_logical_line_uncached, take_measured_logical_lines,
    wrap_rows_scratch_slot,
};
use crate::Kit;
use crate::code_editor::fold::{FoldMap, FoldRange};
use crate::code_editor::gutter::{GutterCaches, GutterOptions, GutterPlan, LineNumberGutter, gutter_caches_slot};
use crate::syntax::SYNTAX_GAUGE;

fn assert_metrics_eq(got: &CachedLineMetrics, oracle: &CachedLineMetrics, ctx: &str) {
    assert_eq!(got.line_count(), oracle.line_count(), "{ctx}: line_count mismatch");
    assert_eq!(got.total_rows(), oracle.total_rows(), "{ctx}: total_rows mismatch");
    assert_eq!(
        got.default_row_height().to_bits(),
        oracle.default_row_height().to_bits(),
        "{ctx}: default_row_height mismatch",
    );
    assert_eq!(got.height_overrides().len(), oracle.height_overrides().len(), "{ctx}: overrides len mismatch");
    for (a, b) in got.height_overrides().iter().zip(oracle.height_overrides().iter()) {
        assert_eq!(a.0, b.0, "{ctx}: override idx mismatch");
        assert_eq!(a.1.to_bits(), b.1.to_bits(), "{ctx}: override line_h mismatch at {}", a.0);
        assert_eq!(a.2.to_bits(), b.2.to_bits(), "{ctx}: override first_h mismatch at {}", a.0);
    }
    for i in 0..got.line_count() {
        assert_eq!(got.visual_rows(i), oracle.visual_rows(i), "{ctx}: visual_rows mismatch at {i}");
    }
    assert!(got.same_layout(oracle), "{ctx}: same_layout must hold");
}

fn scan_cold(text: &str, line_count: usize, block_lines: u32) -> (Vec<u64>, Vec<u32>, Vec<usize>) {
    let (mut h, mut l, mut starts) = (Vec::new(), Vec::new(), Vec::new());
    assert!(scan_grouped_into(text, line_count, None, block_lines, &mut h, &mut l, &mut starts));
    (h, l, starts)
}

fn assert_superblock_scan_matches_cold(
    text: &str,
    line_count: usize,
    block_lines: u32,
    cand: Option<SuperblockCandidate<'_>>,
    ctx: &str,
) -> (Vec<u64>, Vec<u32>, Vec<usize>, Vec<SuperblockDigest>) {
    let (mut h, mut l, mut starts, mut sbs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    assert!(scan_grouped_with_superblocks(
        text,
        line_count,
        None,
        block_lines,
        cand,
        &mut h,
        &mut l,
        &mut starts,
        &mut sbs,
    ));
    let (ch, cl, cstarts) = scan_cold(text, line_count, block_lines);
    assert_eq!(h, ch, "{ctx}: block_hashes diverged from cold scan_grouped_into");
    assert_eq!(l, cl, "{ctx}: block_lens diverged from cold scan_grouped_into");
    assert_eq!(starts, cstarts, "{ctx}: block_byte_starts diverged from cold scan_grouped_into");
    (h, l, starts, sbs)
}

fn make_lines(n: usize, sep: &str, trailing_sep: bool) -> String {
    let mut out = String::with_capacity(n * 16);
    for i in 0..n {
        out.push_str("row_");
        out.push_str(&i.to_string());
        out.push_str("_body");
        if i + 1 < n || trailing_sep {
            out.push_str(sep);
        }
    }
    out
}

#[test]
fn superblock_scan_bit_for_bit_parity_across_endings_replacements_and_boundaries() {
    let bs = 32u32;
    let n = 33_000usize; // > 21,845 Tier 2 threshold; 64 full superblocks + tail.

    // 1. Pure LF + same-length single-byte replacements (first byte, interior, pre-'\n', shifted '\n').
    let base_lf = make_lines(n, "\n", false);
    let (bh0, bl0, _, sbs0) = assert_superblock_scan_matches_cold(&base_lf, n, bs, None, "cold pure LF");
    assert_eq!(sbs0.len(), (n / 32) / SUPERBLOCK_GROUPS);
    assert!(sbs0.iter().all(|d| d.is_valid()), "pure LF full superblocks must all be valid");
    let cand_lf = SuperblockCandidate { block_hashes: &bh0, block_lens: &bl0, superblocks: &sbs0 };

    // Replace first byte of superblock 10, interior byte of superblock 20, pre-'\n' byte of superblock 30.
    for (label, target_sb, offset_kind) in [
        ("first_byte", 10usize, 0usize),
        ("interior_byte", 20, 1),
        ("pre_newline", 30, 2),
        ("shifted_newline", 40, 3),
    ] {
        let mut edited = base_lf.clone().into_bytes();
        let sb_byte_start: usize = sbs0[..target_sb].iter().map(|d| d.raw_len as usize).sum();
        let first_nl = sb_byte_start + edited[sb_byte_start..].iter().position(|&b| b == b'\n').unwrap();
        match offset_kind {
            0 => edited[sb_byte_start] = b'X',
            1 => edited[sb_byte_start + 3] = b'Y',
            2 => edited[first_nl - 1] = b'Z',
            _ => {
                // Swap '\n' with preceding byte so line count and byte length stay identical while 2 lines change.
                let prev = edited[first_nl - 1];
                edited[first_nl - 1] = b'\n';
                edited[first_nl] = prev;
            }
        }
        let edited_str = String::from_utf8(edited).unwrap();
        take_superblock_hits();
        let (h1, l1, _, _) =
            assert_superblock_scan_matches_cold(&edited_str, n, bs, Some(cand_lf), label);
        let hits = take_superblock_hits();
        assert_eq!(hits, sbs0.len() - 1, "{label}: expected all {} clean superblocks reused", sbs0.len() - 1);
        assert_ne!(
            (h1[target_sb * SUPERBLOCK_GROUPS], l1[target_sb * SUPERBLOCK_GROUPS]),
            (bh0[target_sb * SUPERBLOCK_GROUPS], bl0[target_sb * SUPERBLOCK_GROUPS]),
            "{label}: same-length replacement must invalidate the dirty block",
        );
    }

    // 2. Pure CRLF (term = 2) reuse and bit-for-bit block_byte_starts parity.
    let base_crlf = make_lines(n, "\r\n", false);
    let (ch0, cl0, _, csbs0) = assert_superblock_scan_matches_cold(&base_crlf, n, bs, None, "cold pure CRLF");
    assert!(csbs0.iter().all(|d| d.is_valid()), "pure CRLF full superblocks must all be valid");
    let mut edited_crlf = base_crlf.clone();
    let mid_pos = edited_crlf.len() / 2;
    let insert_at = edited_crlf[mid_pos..].find("\r\n").unwrap() + mid_pos;
    edited_crlf.insert_str(insert_at, "_edit");
    take_superblock_hits();
    let cand_crlf = SuperblockCandidate { block_hashes: &ch0, block_lens: &cl0, superblocks: &csbs0 };
    assert_superblock_scan_matches_cold(&edited_crlf, n, bs, Some(cand_crlf), "edited pure CRLF");
    assert_eq!(take_superblock_hits(), csbs0.len() - 1, "pure CRLF edit must reuse all clean superblocks");

    // 3. Mixed LF/CRLF: mixed superblock gets raw_len == 0 sentinel, uniform neighbors still reuse.
    let mut mixed = String::with_capacity(n * 16);
    for i in 0..n {
        mixed.push_str("mix_");
        mixed.push_str(&i.to_string());
        if i + 1 < n {
            // Superblock 5 (lines 2560..3072) mixes LF and CRLF; superblock 6 is pure CRLF; rest pure LF.
            if (2_560..3_072).contains(&i) {
                mixed.push_str(if i % 2 == 0 { "\r\n" } else { "\n" });
            } else if (3_072..3_584).contains(&i) {
                mixed.push_str("\r\n");
            } else {
                mixed.push('\n');
            }
        }
    }
    let (mh0, ml0, _, msbs0) = assert_superblock_scan_matches_cold(&mixed, n, bs, None, "cold mixed");
    assert!(!msbs0[5].is_valid(), "mixed LF/CRLF superblock must carry raw_len == 0 sentinel");
    assert!(msbs0[4].is_valid() && msbs0[6].is_valid(), "uniform LF and CRLF neighbors must remain valid");
    let mut mixed_edited = mixed.clone();
    mixed_edited.insert(10, 'q');
    take_superblock_hits();
    let cand_mix = SuperblockCandidate { block_hashes: &mh0, block_lens: &ml0, superblocks: &msbs0 };
    assert_superblock_scan_matches_cold(&mixed_edited, n, bs, Some(cand_mix), "edited mixed");
    assert_eq!(take_superblock_hits(), msbs0.len() - 2, "all valid clean superblocks (incl. CRLF sb 6) reuse");

    // 4. Exact 512-line boundary EOF (64 * 512 = 32,768 lines) without vs with trailing '\n'.
    let exact_n = 64 * SUPERBLOCK_GROUPS * (bs as usize); // 32,768
    let eof_no_nl = make_lines(exact_n, "\n", false);
    let (_, _, _, eof_sbs) =
        assert_superblock_scan_matches_cold(&eof_no_nl, exact_n, bs, None, "exact 512 boundary no trailing LF");
    assert_eq!(eof_sbs.len(), 64);
    assert!(eof_sbs[..63].iter().all(|d| d.is_valid()));
    assert!(!eof_sbs[63].is_valid(), "EOF-terminated final 512-line window must be INELIGIBLE");

    let eof_with_nl = make_lines(exact_n, "\n", true);
    let (_, _, _, nl_sbs) =
        assert_superblock_scan_matches_cold(&eof_with_nl, exact_n, bs, None, "exact 512 boundary trailing LF");
    assert!(nl_sbs.iter().all(|d| d.is_valid()), "all 64 LF-terminated windows are valid");

    // 5. Multi-caret edits across >4 superblocks (both consecutive and disjoint) + backoff reset.
    let mut multi = base_lf.clone();
    let dirty_sbs = [2usize, 3, 4, 5, 6, 18, 35, 50];
    for &sb in dirty_sbs.iter().rev() {
        let off: usize = sbs0[..sb].iter().map(|d| d.raw_len as usize).sum();
        multi.insert_str(off + 2, "mc");
    }
    take_superblock_hits();
    assert_superblock_scan_matches_cold(&multi, n, bs, Some(cand_lf), "multi-caret >4 superblocks");
    let multi_hits = take_superblock_hits();
    // 5 consecutive misses skip at most 1 clean sb before hitting sb 8 and resetting stride to 1.
    assert!(multi_hits >= sbs0.len() - dirty_sbs.len() - 2, "multi_hits={multi_hits} too low");

    // 5b. Nonlinear digest regression: moving a single '\n' across a 13-byte token within one
    // 512-line superblock must never collide in forward scan or shifted-suffix matching.
    let p = "x\n".repeat(31);
    let t = format!("F{}V", "t".repeat(11));
    let s = format!("xxx\n{}", "x\n".repeat(479));
    let old_sb = format!("{p}\n{t}{s}");
    let new_sb = format!("{p}{t}\n{s}");
    assert_eq!(old_sb.len(), new_sb.len());
    assert_ne!(
        superblock_digest_bytes(old_sb.as_bytes()),
        superblock_digest_bytes(new_sb.as_bytes()),
        "moving a single newline must produce distinct 96-bit superblock digests",
    );

    let (old_h, old_l, old_starts, old_sbs) =
        assert_superblock_scan_matches_cold(&old_sb, 512, bs, None, "collision regression old_sb");
    assert_eq!(old_starts[1], 63);
    assert!(old_sbs[0].is_valid());
    let cand_col = SuperblockCandidate { block_hashes: &old_h, block_lens: &old_l, superblocks: &old_sbs };
    take_superblock_hits();
    let (new_h, new_l, new_starts, _) =
        assert_superblock_scan_matches_cold(&new_sb, 512, bs, Some(cand_col), "collision regression new_sb");
    assert_eq!(take_superblock_hits(), 0, "moved newline must NOT trigger a stale superblock hit");
    assert_eq!(new_starts[1], 76);
    assert_ne!((old_h[0], old_l[0]), (new_h[0], new_l[0]));
    assert_ne!((old_h[1], old_l[1]), (new_h[1], new_l[1]));

    // Shifted-suffix matcher must also reject the false match on old_sb -> new_sb.
    let head_512 = "h\n".repeat(512);
    let tail_40 = "tail_row\n".repeat(40);
    let shift_old = format!("{head_512}{old_sb}{tail_40}");
    let shift_new = format!("inserted\n{head_512}{new_sb}{tail_40}");
    let (so_h, so_l, _, so_sbs) =
        assert_superblock_scan_matches_cold(&shift_old, 1_064, bs, None, "shift collision old");
    let (_, _, sn_starts, _) =
        assert_superblock_scan_matches_cold(&shift_new, 1_065, bs, None, "shift collision new");
    take_shifted_superblock_hits();
    let matched_suffix = match_grouped_shifted_suffix(
        1_064, &so_h, &so_l, &so_sbs, 1_065, bs, shift_new.as_bytes(), &sn_starts, 0,
    );
    assert_eq!(take_shifted_superblock_hits(), 0, "shifted-suffix must reject moved-newline superblock");
    assert_eq!(matched_suffix, 40 + 14 * 32, "only tail + 14 unchanged trailing blocks in sb 1 may match");

    // 5c. Zero-factor convergence regression: single-byte change ("A" -> "B") right after an 8-byte
    // prefix must never be suppressed by a zero multiplier in forward scan or shifted-suffix match.
    let zf_a = format!("Zh-{{J;:NA{}\n{}", "x".repeat(1370), "x\n".repeat(511));
    let zf_b = format!("Zh-{{J;:NB{}\n{}", "x".repeat(1370), "x\n".repeat(511));
    assert_eq!(zf_a.len(), zf_b.len());
    assert_ne!(
        superblock_digest_bytes(zf_a.as_bytes()),
        superblock_digest_bytes(zf_b.as_bytes()),
        "single-byte change must never suffer zero-factor digest convergence",
    );
    let (zfa_h, zfa_l, _, zfa_sbs) =
        assert_superblock_scan_matches_cold(&zf_a, 512, bs, None, "zero-factor regression a");
    assert!(zfa_sbs[0].is_valid());
    let cand_zf = SuperblockCandidate { block_hashes: &zfa_h, block_lens: &zfa_l, superblocks: &zfa_sbs };
    take_superblock_hits();
    let (zfb_h, zfb_l, _, _) =
        assert_superblock_scan_matches_cold(&zf_b, 512, bs, Some(cand_zf), "zero-factor regression b");
    assert_eq!(take_superblock_hits(), 0, "single-byte change must reject stale superblock");
    assert_ne!(zfa_h[0], zfb_h[0]);
    assert_eq!(zfa_l[0], zfb_l[0]);

    let zf_shift_old = format!("{head_512}{zf_a}{tail_40}");
    let zf_shift_new = format!("inserted\n{head_512}{zf_b}{tail_40}");
    let (zso_h, zso_l, _, zso_sbs) =
        assert_superblock_scan_matches_cold(&zf_shift_old, 1_064, bs, None, "zero-factor shift old");
    let (_, _, zsn_starts, _) =
        assert_superblock_scan_matches_cold(&zf_shift_new, 1_065, bs, None, "zero-factor shift new");
    take_shifted_superblock_hits();
    let zf_matched_suffix = match_grouped_shifted_suffix(
        1_064, &zso_h, &zso_l, &zso_sbs, 1_065, bs, zf_shift_new.as_bytes(), &zsn_starts, 0,
    );
    assert_eq!(take_shifted_superblock_hits(), 0, "shifted-suffix must reject single-byte zero-factor edit");
    assert_eq!(zf_matched_suffix, 40 + 15 * 32, "only tail + 15 unchanged trailing blocks in sb 1 may match");

    // 6. Unrelated 170,300-line doc probes <= 12 superblocks via exponential backoff (1,1,1,2,4,8...).
    let big_n = 170_300usize;
    let doc_a = make_lines(big_n, "\n", false);
    let (ah, al, _, asbs) = assert_superblock_scan_matches_cold(&doc_a, big_n, bs, None, "big_a cold");
    assert_eq!(asbs.len(), 332);
    let mut doc_b = String::with_capacity(big_n * 18);
    for i in 0..big_n {
        doc_b.push_str("other_");
        doc_b.push_str(&i.to_string());
        doc_b.push_str("_payload!");
        if i + 1 < big_n {
            doc_b.push('\n');
        }
    }
    take_superblock_hits();
    take_superblock_probes();
    let cand_a = SuperblockCandidate { block_hashes: &ah, block_lens: &al, superblocks: &asbs };
    assert_superblock_scan_matches_cold(&doc_b, big_n, bs, Some(cand_a), "unrelated 170k doc");
    let probes = take_superblock_probes();
    assert_eq!(take_superblock_hits(), 0, "unrelated doc must have 0 superblock hits");
    assert!(probes <= 12, "unrelated 170,300-line doc probed {probes} > 12 superblocks");
}

#[test]
fn large_170k_typing_enter_backspace_paste_undo_and_concurrent_editors() {
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let n = 170_300usize;
        let base = make_lines(n, "\n", false);

        // Cold load.
        take_measured_logical_lines();
        take_superblock_hits();
        let m0 = line_metrics_per_logical_line(&base, n, style, None, false, None);
        assert_eq!(take_measured_logical_lines(), n);
        assert!(m0.is_uniform_one());

        // Single-key edit at byte 251 and mid-file: >= 330 of 332 superblocks reused, <= 32 lines measured!
        for (label, at) in [("start_251", 251usize), ("middle", base.len() / 2)] {
            let _ = line_metrics_per_logical_line(&base, n, style, None, false, None);
            let mut edited = base.clone();
            edited.insert(at, 'x');
            take_measured_logical_lines();
            take_superblock_hits();
            let got = line_metrics_per_logical_line(&edited, n, style, None, false, None);
            let hits = take_superblock_hits();
            let measured = take_measured_logical_lines();
            assert!(hits >= 330, "{label}: reused only {hits}/332 superblocks (expected >= 330)");
            assert!(measured <= 32, "{label}: remeasured {measured} > 32 logical lines");
            let oracle = line_metrics_per_logical_line_uncached(&edited, n, style, None, false, None);
            assert_metrics_eq(&got, &oracle, label);
        }

        // Enter (+1 line), Backspace (-1 line), and 16-break paste + undo at byte 251 and mid-file.
        for (label, at) in [("start_251", 251usize), ("middle", base.len() / 2)] {
            let _ = line_metrics_per_logical_line(&base, n, style, None, false, None);

            // Enter (+1 newline)
            let mut with_enter = base.clone();
            with_enter.insert(at, '\n');
            take_measured_logical_lines();
            take_shifted_superblock_hits();
            let m_enter = line_metrics_per_logical_line(&with_enter, n + 1, style, None, false, None);
            let sb_shifted_enter = take_shifted_superblock_hits();
            let meas_enter = take_measured_logical_lines();
            assert!(sb_shifted_enter >= 160, "{label} Enter: shifted superblock hits {sb_shifted_enter} too low");
            assert!(meas_enter <= 64, "{label} Enter: remeasured {meas_enter} > 64 lines");
            let oracle_enter = line_metrics_per_logical_line_uncached(&with_enter, n + 1, style, None, false, None);
            assert_metrics_eq(&m_enter, &oracle_enter, &format!("{label} Enter"));

            // Backspace back to `base` (-1 newline)
            take_measured_logical_lines();
            take_shifted_superblock_hits();
            let m_bs = line_metrics_per_logical_line(&base, n, style, None, false, None);
            let sb_shifted_bs = take_shifted_superblock_hits();
            let meas_bs = take_measured_logical_lines();
            assert!(sb_shifted_bs >= 160, "{label} Backspace: shifted superblock hits {sb_shifted_bs} too low");
            assert!(meas_bs <= 64, "{label} Backspace: remeasured {meas_bs} > 64 lines");
            assert_metrics_eq(&m_bs, &m0, &format!("{label} Backspace"));

            // 16-break paste (+16 newlines) + undo
            let paste = "pasted_line\n".repeat(16);
            let mut with_paste = base.clone();
            with_paste.insert_str(at, &paste);
            take_measured_logical_lines();
            take_shifted_superblock_hits();
            let m_paste = line_metrics_per_logical_line(&with_paste, n + 16, style, None, false, None);
            let sb_shifted_paste = take_shifted_superblock_hits();
            let meas_paste = take_measured_logical_lines();
            assert!(sb_shifted_paste >= 160, "{label} 16-break paste: shifted hits {sb_shifted_paste} too low");
            assert!(meas_paste <= 80, "{label} 16-break paste: remeasured {meas_paste} > 80 lines");
            let oracle_paste = line_metrics_per_logical_line_uncached(&with_paste, n + 16, style, None, false, None);
            assert_metrics_eq(&m_paste, &oracle_paste, &format!("{label} 16-break paste"));

            // Undo 16-break paste returns cleanly to base (exact cache hit: 0 lines measured).
            take_measured_logical_lines();
            let m_undo = line_metrics_per_logical_line(&base, n, style, None, false, None);
            assert_eq!(take_measured_logical_lines(), 0, "{label} undo: base remains cached for 0-measure undo");
            assert_metrics_eq(&m_undo, &m0, &format!("{label} undo"));

            // Delete 16 lines (-16 shifted suffix) to exercise negative-delta superblock backward jumps.
            let del_start = base[at..].find('\n').unwrap() + at + 1;
            let mut del_end = del_start;
            for _ in 0..16 {
                del_end = base[del_end..].find('\n').unwrap() + del_end + 1;
            }
            let mut minus16 = String::with_capacity(base.len() - (del_end - del_start));
            minus16.push_str(&base[..del_start]);
            minus16.push_str(&base[del_end..]);
            take_measured_logical_lines();
            take_shifted_superblock_hits();
            let m_del16 = line_metrics_per_logical_line(&minus16, n - 16, style, None, false, None);
            let sb_shifted_del16 = take_shifted_superblock_hits();
            let meas_del16 = take_measured_logical_lines();
            assert!(sb_shifted_del16 >= 160, "{label} -16 delete: shifted hits {sb_shifted_del16} too low");
            assert!(meas_del16 <= 80, "{label} -16 delete: remeasured {meas_del16} > 80 lines");
            let oracle_del16 = line_metrics_per_logical_line_uncached(&minus16, n - 16, style, None, false, None);
            assert_metrics_eq(&m_del16, &oracle_del16, &format!("{label} -16 delete"));
        }

        // Two concurrent large editors in the same bucket keep independent superblock reuse.
        let mut doc_b = String::with_capacity(n * 16);
        for i in 0..n {
            doc_b.push_str("alt_");
            doc_b.push_str(&i.to_string());
            doc_b.push_str("_doc");
            if i + 1 < n {
                doc_b.push('\n');
            }
        }
        let _ = line_metrics_per_logical_line(&base, n, style, None, false, None);
        let _ = line_metrics_per_logical_line(&doc_b, n, style, None, false, None);

        let mut base_edit = base.clone();
        base_edit.insert(300, 'a');
        take_superblock_hits();
        let _ = line_metrics_per_logical_line(&base_edit, n, style, None, false, None);
        assert!(take_superblock_hits() >= 330, "concurrent editor A must select its own superblocks");

        let mut doc_b_edit = doc_b.clone();
        doc_b_edit.insert(300, 'b');
        take_superblock_hits();
        let _ = line_metrics_per_logical_line(&doc_b_edit, n, style, None, false, None);
        assert!(take_superblock_hits() >= 330, "concurrent editor B must select its own superblocks");
        assert!(gutter_caches_slot().borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET);
    })
    .join()
    .unwrap();
}

#[test]
fn block_size_crossing_262144_262145_and_borderline_budget_drop_superblocks() {
    std::thread::spawn(|| {
        assert_eq!(choose_block_lines(262_144), Some(32));
        assert_eq!(choose_block_lines(262_145), Some(64));
        let k = Kit::neutral(true);
        let style = k.ty.mono;

        let base_262k = vec!["x"; 262_144].join("\n");
        let m32 = line_metrics_per_logical_line(&base_262k, 262_144, style, None, false, None);
        assert!(m32.is_uniform_one());

        // 262,144 -> 262,145 crosses block_lines 32 -> 64 cleanly.
        let mut up = base_262k.clone();
        up.insert(200, '\n');
        take_measured_logical_lines();
        let m64 = line_metrics_per_logical_line(&up, 262_145, style, None, false, None);
        assert!(take_measured_logical_lines() <= 128, "32->64 crossing must stay incremental");
        assert_eq!(m64.line_count(), 262_145);

        // Subsequent same-length edit at 262,145 reuses block_lines=64 superblocks (256 full sbs).
        let mut up_edit = up.clone();
        up_edit.insert(202, 'y');
        take_superblock_hits();
        let m64_edit = line_metrics_per_logical_line(&up_edit, 262_145, style, None, false, None);
        assert!(take_superblock_hits() >= 250, "block_lines=64 edits must reuse superblocks");
        assert_eq!(m64_edit.line_count(), 262_145);

        // 262,145 -> 262,144 crosses block_lines 64 -> 32 cleanly.
        take_measured_logical_lines();
        let m32_back = line_metrics_per_logical_line(&base_262k, 262_144, style, None, false, None);
        assert_metrics_eq(&m32_back, &m32, "64->32 return");

        // Verify DocFingerprints::estimated_bytes charges superblocks accurately.
        let sbs: Rc<[SuperblockDigest]> = Rc::from(vec![SuperblockDigest::INELIGIBLE; 332]);
        let fp_with = DocFingerprints::Grouped {
            block_lines: 32,
            hashes: Rc::from(vec![0u64; 5322]),
            byte_lens: Rc::from(vec![0u32; 5322]),
            superblocks: Some(Rc::clone(&sbs)),
        };
        let fp_without = DocFingerprints::Grouped {
            block_lines: 32,
            hashes: Rc::from(vec![0u64; 5322]),
            byte_lens: Rc::from(vec![0u32; 5322]),
            superblocks: None,
        };
        assert_eq!(
            fp_with.estimated_bytes() - fp_without.estimated_bytes(),
            332 * size_of::<SuperblockDigest>(),
            "estimated_bytes must include exact superblocks byte weight",
        );

        assert!(gutter_caches_slot().borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET);
    })
    .join()
    .unwrap();

    // Real borderline budget check: base entry fits within budget, but adding superblocks would
    // push it over budget -> entry is still cached with superblocks omitted (None).
    let border_doc = make_lines(33_000, "\n", false);
    let num_blocks = 33_000usize.div_ceil(32); // 1,032
    let base_doc_bytes = num_blocks * (size_of::<u64>() + size_of::<u32>()) + 96; // 12,480
    let sb_bytes = ((33_000 / 32) / SUPERBLOCK_GROUPS) * size_of::<SuperblockDigest>(); // 1,024
    let borderline_budget = base_doc_bytes + sb_bytes / 2;
    assert!(borderline_budget >= base_doc_bytes && borderline_budget < base_doc_bytes + sb_bytes);

    let border_doc_omit = border_doc.clone();
    std::thread::spawn(move || {
        let k = Kit::neutral(true);
        let _ = line_metrics_per_logical_line_in_budget(
            &border_doc_omit, 33_000, k.ty.mono, None, false, rune::WordBreak::Normal, None, borderline_budget,
        );
        assert_eq!(gutter_caches_slot().borrow().wrap_rows_bytes(), base_doc_bytes);
        assert_eq!(
            cached_entry_has_superblocks(k.ty.mono, None, false),
            Some(false),
            "borderline entry must drop superblocks = None before allocation to stay within budget",
        );
    })
    .join()
    .unwrap();

    std::thread::spawn(move || {
        let k = Kit::neutral(true);
        let exact_budget = base_doc_bytes + sb_bytes;
        let _ = line_metrics_per_logical_line_in_budget(
            &border_doc, 33_000, k.ty.mono, None, false, rune::WordBreak::Normal, None, exact_budget,
        );
        assert_eq!(gutter_caches_slot().borrow().wrap_rows_bytes(), exact_budget);
        assert_eq!(
            cached_entry_has_superblocks(k.ty.mono, None, false),
            Some(true),
            "entry fitting base + superblocks within budget must retain superblocks = Some(_)",
        );
    })
    .join()
    .unwrap();
}

#[test]
fn gutter_numbers_tile_builder_and_decimal_cursor_match_oracle_everywhere() {
    let oracle_uniform = |first: usize, count: usize| -> String {
        let mut out = String::new();
        for i in 0..count {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&(first + i).to_string());
        }
        out
    };

    // 1. Power-of-10 carry boundaries and tricky first_line offsets including usize::MAX - 32.
    let cases: &[(usize, usize)] = &[
        (1, 0),
        (1, 1),
        (1, 9),
        (1, 10),
        (1, 11),
        (1, 25),
        (1, 1_050),
        (9, 25),
        (95, 25),
        (99, 25),
        (995, 25),
        (999, 25),
        (9_990, 35),
        (9_999, 35),
        (99_990, 35),
        (99_999, 35),
        (usize::MAX - 32, 33),
        (usize::MAX, 1),
    ];
    for &(first, count) in cases {
        let got = format_uniform_gutter_numbers(first, count);
        let expected = oracle_uniform(first, count);
        assert_eq!(got, expected, "uniform mismatch for first={first}, count={count}");
        if count > 0 {
            for idx in [0, count / 2, count - 1] {
                let r = uniform_gutter_num_range(first, idx);
                assert_eq!(
                    &got[r.clone()],
                    (first + idx).to_string().as_str(),
                    "uniform_gutter_num_range mismatch for first={first} idx={idx} range={r:?}",
                );
            }
        }
    }

    // 2. DecimalCursor across carries, folded jumps, repeated saturated values, and usize::MAX.
    let targets = [
        1usize,
        2,
        9,
        10,
        11,
        99,
        100,
        9_999,
        10_000,
        99_999,
        100_000,
        100_001,
        250_000,
        usize::MAX - 2,
        usize::MAX - 1,
        usize::MAX,
        usize::MAX,
    ];
    let mut cur = DecimalCursor::new(targets[0]);
    for &t in &targets {
        cur.advance_to(t);
        assert_eq!(std::str::from_utf8(cur.digits()).unwrap(), t.to_string());
        assert_eq!(std::str::from_utf8(cur.line_bytes()).unwrap(), format!("{t}\n"));
    }

    // 3. Folded jumps + wrapped continuations in GutterPlan vs simple oracle.
    std::thread::spawn(|| {
        let k = Kit::neutral(true);
        let style = k.ty.mono;
        let line_count = 130usize;
        let mut src_lines = Vec::with_capacity(line_count);
        for i in 0..line_count {
            if i == 8 || i == 98 {
                src_lines.push("wrapped_long_token_alpha beta gamma delta epsilon zeta eta theta iota kappa".to_string());
            } else {
                src_lines.push(format!("line_{i}"));
            }
        }
        let src = src_lines.join("\n");
        let folds = FoldMap::new(line_count, &[FoldRange::collapsed(12, 94)]);
        let disp = folds.display_text(&src, None);
        let plan = GutterPlan::build_with_folds(
            &src,
            &disp,
            line_count,
            style,
            GutterOptions {
                first_line: 1,
                min_digits: None,
                explicit_width: None,
                active_line: Some(98),
                wrap_width: Some(120.0),
                wrap_pending: false,
                wrap_anywhere: false,
                word_break: rune::WordBreak::Normal,
                line_starts: None,
                format_numbers: true,
            },
            Some(&folds),
            None,
        );
        // Active line 98 (1-based "99") must be sliced accurately after the collapsed fold and wrap continuations.
        assert_eq!(&plan.gutter_text[plan.active_num_range.clone()], "99");
        assert!(plan.gutter_text.contains("\n13\n96\n"), "folded jump must jump from line 13 to 96");
        assert!(plan.gutter_text.contains("9\n\n"), "wrapped line 9 must emit continuation newline");

        // Verify the runtime's actual GutterPlanCache (nonzero < 256 KiB, 0 > 256 KiB, 0 on rest)
        // and pooled WrapRowsScratch superblocks capacity zeroing on rt.rest().
        struct App {
            show: bool,
            doc: String,
            slot: Rc<RefCell<Option<Rc<RefCell<GutterCaches>>>>>,
            scratch: Rc<RefCell<Option<Rc<RefCell<super::WrapRowsScratch>>>>>,
            plan_cache: Rc<RefCell<Option<Rc<RefCell<GutterPlanCache>>>>>,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            let out = if s.show {
                LineNumberGutter::new(&s.doc).build(&Kit::neutral(true))
            } else {
                el()
            };
            *s.slot.borrow_mut() = Some(gutter_caches_slot());
            *s.scratch.borrow_mut() = Some(wrap_rows_scratch_slot());
            *s.plan_cache.borrow_mut() = Some(plan_cache_slot());
            out
        }
        let cap = Rc::new(RefCell::new(None));
        let scratch_cap = Rc::new(RefCell::new(None));
        let plan_cap = Rc::new(RefCell::new(None));
        // 1. Small doc (< 256 KiB uniform gutter text) populates the runtime's GutterPlanCache.
        let small_doc = make_lines(1_500, "\n", false);
        assert!(uniform_gutter_num_range(1, 1_499).end < TEST_MAX_PLAN_CACHE_BYTES);
        let mut rt = Runtime::new(
            App {
                show: true,
                doc: small_doc,
                slot: Rc::clone(&cap),
                scratch: Rc::clone(&scratch_cap),
                plan_cache: Rc::clone(&plan_cap),
            },
            view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let slot = cap.borrow().clone().unwrap();
        let scratch_slot = scratch_cap.borrow().clone().unwrap();
        let plan_slot = plan_cap.borrow().clone().unwrap();
        let small_plan_bytes = plan_slot.borrow().bytes();
        assert!(
            small_plan_bytes > 0 && small_plan_bytes <= TEST_MAX_PLAN_CACHE_BYTES,
            "small doc must populate runtime GutterPlanCache within 256 KiB (got {small_plan_bytes})",
        );
        rt.update(|s, _| s.show = false);
        rt.frame(1.0 / 60.0);
        rt.rest();
        assert_eq!(plan_slot.borrow().bytes(), 0, "rt.rest() must clear runtime GutterPlanCache");

        // 2. Oversized doc (50,000 lines => 288,893 B > 256 KiB) bypasses GutterPlanCache while
        //    populating Tier 2 wrap_rows + superblocks scratch within WRAP_ROWS_BUDGET.
        assert!(uniform_gutter_num_range(1, 49_999).end > TEST_MAX_PLAN_CACHE_BYTES);
        let big_doc = make_lines(50_000, "\n", false);
        rt.update(|s, _| {
            s.doc = big_doc;
            s.show = true;
        });
        rt.frame(2.0 / 60.0);
        assert_eq!(plan_slot.borrow().bytes(), 0, "oversized >256 KiB plan must bypass GutterPlanCache");
        assert!(slot.borrow().wrap_rows_bytes() > 0 && slot.borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET);
        assert!(scratch_slot.borrow().superblocks.capacity() > 0, "Tier 2 scan must pool superblocks scratch");
        if procwatch::gauges_enabled() {
            assert!(SYNTAX_GAUGE.get() >= slot.borrow().wrap_rows.gauge_bytes() as i64);
        }
        rt.update(|s, _| s.show = false);
        rt.frame(3.0 / 60.0);
        rt.rest();
        assert_eq!(slot.borrow().wrap_rows_bytes(), 0);
        assert_eq!(scratch_slot.borrow().superblocks.capacity(), 0, "rt.rest() must zero superblocks scratch");
        assert_eq!(plan_slot.borrow().bytes(), 0, "rt.rest() must keep runtime GutterPlanCache at 0");
    })
    .join()
    .unwrap();
}

fn make_large_tex_fixture(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 68);
    for i in 0..lines {
        match i % 5 {
            0 => out.push_str(&format!("\\section{{Chapter {i:05}: Streaming Wrap Analysis}} % note {i}\n")),
            1 => out.push_str(&format!("\\textbf{{Paragraph {i:05}}} with $x_{{{i}}} = \\alpha + \\beta$ and extra prose\n")),
            2 => out.push_str(&format!("\t\\item entry_{i:05} referencing \\ref{{eq:{i}}} across wrapped column boundaries\n")),
            3 => out.push('\n'),
            _ => out.push_str(&format!("% explanatory comment line {i:05} staying pure printable ascii\n")),
        }
    }
    out
}

fn make_large_typ_fixture(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 68);
    for i in 0..lines {
        match i % 5 {
            0 => out.push_str(&format!("= Section {i:05}: Typst Layout Streaming Check\n")),
            1 => out.push_str(&format!("#let metric_{i:05} = (alpha: {i}, label: \"wrapped prose segment for row {i}\")\n")),
            2 => out.push_str(&format!("\t- bullet item {i:05} with enough content to soft-wrap inside a narrow editor pane\n")),
            3 => out.push('\n'),
            _ => out.push_str(&format!("// comment line {i:05} in large typst document\n")),
        }
    }
    out
}

fn isolated_text_system(inter: &'static [u8], plex: &'static [u8]) -> rune::text::TextSystem {
    rune::text::TextSystem::with_config(
        rune::text::FontConfig::new()
            .fonts(&[inter, plex])
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    )
}

fn assert_snapshot_matches_oracle(
    snap: &crate::code_editor::CodeLayoutSnapshot,
    src: &str,
    style: rune::TextStyle,
    wrap_width: f32,
    inter: &'static [u8],
    plex: &'static [u8],
    ctx: &str,
) {
    let opts = rune::text::RichLayoutOptions::new().direction(rune::Direction::Ltr);
    let mut ts_ref = isolated_text_system(inter, plex);
    let oracle = rune::text::lend(&mut ts_ref, || {
        rune::text::measure_line_metrics_with(src, style, Some(wrap_width), opts)
    });
    let rows = snap.visual_rows();
    assert_eq!(rows.len(), oracle.len(), "{ctx}: visual row count mismatch");
    let line_height = {
        let h = style.line_px();
        if h.is_finite() && h > 0.0 { h } else { 1.0 }
    };
    let mut prev_y = 0.0_f32;
    for (i, (vr, om)) in rows.iter().zip(oracle.iter()).enumerate() {
        let raw_y = if om.block_min.is_finite() { om.block_min.max(0.0) } else { prev_y };
        let want_y = raw_y.max(prev_y);
        let raw_h = if om.block_max.is_finite() { om.block_max - raw_y } else { f32::NAN };
        let want_h = if raw_h.is_finite() && raw_h > 0.0 { raw_h } else { line_height };
        assert_eq!(vr.byte_start, om.range.start, "{ctx}: byte_start mismatch at row {i}");
        assert_eq!(vr.byte_end, om.range.end, "{ctx}: byte_end mismatch at row {i}");
        assert_eq!(vr.y.to_bits(), want_y.to_bits(), "{ctx}: y mismatch at row {i}");
        assert_eq!(vr.height.to_bits(), want_h.to_bits(), "{ctx}: height mismatch at row {i}");
        prev_y = want_y;
    }
}

#[test]
fn large_tex_and_typ_cold_open_wrap_settle_and_tab_switch_stay_within_shape_budget() {
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

    struct EditorApp {
        active: usize,
        docs: [rune::TextEdit; 2],
        langs: [&'static str; 2],
        layout: crate::code_editor::CodeLayoutHandle,
    }

    fn view(s: &EditorApp, _: &mut Cx<EditorApp>) -> El {
        let k = Kit::neutral(true);
        let active = s.active;
        rune::col().w(420.0).child(
            crate::CodeEditor::new(&s.docs[active])
                .language(s.langs[active])
                .wrap(true)
                .height(160.0)
                .layout_handle(&s.layout)
                .on_edit(move |st: &mut EditorApp| &mut st.docs[active])
                .build(&k),
        )
    }

    let tex_src = Rc::new(make_large_tex_fixture(8_000));
    let typ_src = Rc::new(make_large_typ_fixture(25_000));
    let tex_clone = tex_src.as_ref().clone();
    let typ_clone = typ_src.as_ref().clone();

    // 1. Cold-open 8k .tex with wrap + syntax, then tab-switch to 25k .typ.
    // Avoid `with_fonts` so streaming measurement uses `rt.text` directly instead of `OVERRIDE`.
    std::thread::spawn(move || {
        let style = Kit::neutral(true).ty.mono;
        let handle = crate::code_editor::CodeLayoutHandle::new();
        let mut rt = Runtime::with_text(
            EditorApp {
                active: 0,
                docs: [rune::TextEdit::new(&tex_clone), rune::TextEdit::new(&typ_clone)],
                langs: ["tex", "typ"],
                layout: handle.clone(),
            },
            view,
            (480.0, 220.0),
            Env::new(true, 1.0),
            isolated_text_system(INTER, PLEX),
        );
        let mut t = 0.0;
        for _ in 0..4 {
            rt.frame(t);
            t += 1.0 / 60.0;
            if handle.is_wrap_settled() {
                break;
            }
        }
        assert!(handle.is_wrap_settled(), "8k .tex cold open must settle wrap");
        assert!(
            rt.text.shaped > 0 && rt.text.shaped <= 96,
            "8k .tex cold open shaped {} not in 1..=96",
            rt.text.shaped,
        );
        let tex_snap = handle.snapshot().expect("8k .tex snapshot");
        assert_eq!(tex_snap.source_len(), tex_clone.len());
        let tex_w = tex_snap.wrap_width().expect("8k .tex wrap_width");
        assert_snapshot_matches_oracle(&tex_snap, &tex_clone, style, tex_w, INTER, PLEX, "8k_tex");

        // Tab switch 8k .tex -> 25k .typ at unchanged viewport width.
        let before_switch = rt.text.shaped;
        rt.update(|s, tx| {
            s.active = 1;
            tx.instant();
        });
        for _ in 0..4 {
            rt.frame(t);
            t += 1.0 / 60.0;
            if handle.is_wrap_settled()
                && handle.snapshot().is_some_and(|sn| sn.source_len() == typ_clone.len())
            {
                break;
            }
        }
        assert!(handle.is_wrap_settled(), "25k .typ tab switch must settle wrap");
        let switch_shaped = rt.text.shaped - before_switch;
        assert!(switch_shaped <= 96, "25k .typ tab switch shaped {switch_shaped} > 96");
        let typ_snap = handle.snapshot().expect("25k .typ snapshot after switch");
        assert_eq!(typ_snap.source_len(), typ_clone.len());
    })
    .join()
    .unwrap();

    // 2. Fresh-thread cold-open 25k .typ (cold TextSystem + cold GutterCaches) + 0-ULP parity.
    // Avoid `with_fonts` so streaming measurement uses `rt.text` directly instead of `OVERRIDE`.
    let typ_cold = typ_src.as_ref().clone();
    std::thread::spawn(move || {
        let style = Kit::neutral(true).ty.mono;
        let handle = crate::code_editor::CodeLayoutHandle::new();
        let mut rt = Runtime::with_text(
            EditorApp {
                active: 0,
                docs: [rune::TextEdit::new(&typ_cold), rune::TextEdit::new("")],
                langs: ["typ", "tex"],
                layout: handle.clone(),
            },
            view,
            (480.0, 220.0),
            Env::new(true, 1.0),
            isolated_text_system(INTER, PLEX),
        );
        let mut t = 0.0;
        for _ in 0..4 {
            rt.frame(t);
            t += 1.0 / 60.0;
            if handle.is_wrap_settled() {
                break;
            }
        }
        assert!(handle.is_wrap_settled(), "25k .typ cold open must settle wrap");
        assert!(
            rt.text.shaped > 0 && rt.text.shaped <= 96,
            "25k .typ cold open shaped {} not in 1..=96",
            rt.text.shaped,
        );
        let snap = handle.snapshot().expect("25k .typ cold snapshot");
        assert_eq!(snap.source_len(), typ_cold.len());
        let w = snap.wrap_width().expect("25k .typ wrap_width");
        assert_snapshot_matches_oracle(&snap, &typ_cold, style, w, INTER, PLEX, "25k_typ");
    })
    .join()
    .unwrap();
}
