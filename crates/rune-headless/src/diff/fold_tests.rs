use std::fmt::Write as _;

use super::*;

fn assert_valid_pairing(hunks: &[Hunk]) {
    let mut fresh = hunks.to_vec();
    pair_lines(&mut fresh);
    assert_eq!(
        hunks,
        fresh.as_slice(),
        "hunks diverged from fresh pair_lines"
    );
    for h in hunks {
        for (i, line) in h.lines.iter().enumerate() {
            for r in &line.changes {
                assert!(
                    r.start <= r.end
                        && r.end <= line.text.len()
                        && line.text.is_char_boundary(r.start)
                        && line.text.is_char_boundary(r.end),
                    "invalid word-change range {r:?} for {:?}",
                    line.text
                );
                let _ = &line.text[r.clone()];
            }
            if let Some(p) = line.pair {
                assert!(
                    p < h.lines.len(),
                    "pair index {p} out of bounds ({})",
                    h.lines.len()
                );
                assert_eq!(h.lines[p].pair, Some(i), "non-reciprocal pair {i} <-> {p}");
                assert_ne!(line.kind, LineKind::Context);
                assert_ne!(h.lines[p].kind, line.kind);
            }
        }
    }
}

fn naive_fold_hunks(h: &Hunk, context: u32) -> Vec<Hunk> {
    let lines = &h.lines;
    let last_idx = lines.len().saturating_sub(1);
    let ranges = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.kind != LineKind::Context)
        .fold(Vec::<(usize, usize)>::new(), |mut out, (i, _)| {
            let start = i.saturating_sub(context as usize);
            let end = i.saturating_add(context as usize).min(last_idx);
            match out.last_mut() {
                Some(r) if start <= r.1.saturating_add(1) => r.1 = end,
                _ => out.push((start, end)),
            }
            out
        });
    let mut out: Vec<Hunk> = ranges
        .into_iter()
        .map(|(start, end)| {
            let slice = lines[start..=end].to_vec();
            let ob = lines[..start]
                .iter()
                .filter(|l| l.number(Side::Old).is_some())
                .count() as u32;
            let nb = lines[..start]
                .iter()
                .filter(|l| l.number(Side::New).is_some())
                .count() as u32;
            let oc = slice
                .iter()
                .filter(|l| l.number(Side::Old).is_some())
                .count() as u32;
            let nc = slice
                .iter()
                .filter(|l| l.number(Side::New).is_some())
                .count() as u32;
            Hunk {
                old_start: if oc == 0 { ob } else { ob.saturating_add(1) },
                old_count: oc,
                new_start: if nc == 0 { nb } else { nb.saturating_add(1) },
                new_count: nc,
                section: String::new(),
                lines: slice,
            }
        })
        .collect();
    pair_lines(&mut out);
    out
}

#[test]
fn fold_and_parse_folded_match_reference_across_context_values() {
    let body = concat!(
        "-fn top_old() {\n",
        "+fn top_new() {\n",
        "     let a = 1;\n",
        "     let b = 2;\n",
        "     let c = 3;\n",
        "     let d = 4;\n",
        " fn alpha() {\n",
        "     let near_1 = 10;\n",
        "-    let touch_a = 1;\n",
        "+    let touch_a = 2;\n",
        "     let gap_1 = 0;\n",
        "     let gap_2 = 0;\n",
        "-    let touch_b = 3;\n",
        "+    let touch_b = 4;\n",
        "     let pad_1 = 0;\n",
        "     let pad_2 = 0;\n",
        "     let pad_3 = 0;\n",
        "     let pad_4 = 0;\n",
        "     let pad_5 = 0;\n",
        "+    let inserted_only = true;\n",
        "     let mid_1 = 0;\n",
        "     let mid_2 = 0;\n",
        "     let mid_3 = 0;\n",
        "     let mid_4 = 0;\n",
        "     let mid_5 = 0;\n",
        " fn beta() {\n",
        "     let keep = 0;\n",
        "-    let deleted_only = true;\n",
        "     let sep_1 = 0;\n",
        "     let sep_2 = 0;\n",
        "     let sep_3 = 0;\n",
        "     let sep_4 = 0;\n",
        "     let sep_5 = 0;\n",
        "-    let alpha_timeout_ms = 30;\n",
        "+    // extra heading comment\n",
        "+    let alpha_timeout_ms = 60;\n",
        "+    // extra trailing comment\n",
        "     let tail_1 = 0;\n",
        "     let tail_2 = 0;\n",
        "     let tail_3 = 0;\n",
        "     let tail_4 = 0;\n",
        "     let tail_5 = 0;\n",
        "-    let first = 1;\n",
        "+    let first = 11;\n",
        "-    let second = 2;\n",
        "+    let second = 22;\n",
        "     let end_1 = 0;\n",
        "     let end_2 = 0;\n",
        "     let end_3 = 0;\n",
        "     let end_4 = 0;\n",
        "     let end_5 = 0;\n",
        "-    let last = old;\n",
        "\\ No newline at end of file\n",
        "+    let last = new;\n",
        "\\ No newline at end of file\n",
    );
    let old_n = body
        .lines()
        .filter(|l| l.starts_with(' ') || l.starts_with('-'))
        .count();
    let new_n = body
        .lines()
        .filter(|l| l.starts_with(' ') || l.starts_with('+'))
        .count();
    let patch = format!(
        "diff --git a/lib.rs b/lib.rs\n--- a/lib.rs\n+++ b/lib.rs\n@@ -1,{old_n} +1,{new_n} @@\n{body}"
    );

    for ctx in [0, 1, 2, 3, 4, u32::MAX] {
        let parsed = parse(&patch).pop().unwrap();
        let expected = naive_fold_hunks(&parsed.hunks[0], ctx);
        let folded = parsed.fold(ctx);
        let fused = parse_folded(&patch, ctx);

        assert_eq!(fused.len(), 1, "ctx={ctx}");
        assert_eq!(fused[0], folded, "parse_folded diverged at ctx={ctx}");
        assert_eq!(folded.backing(), DiffBacking::SourceBacked);
        assert_eq!(folded.hunks.len(), expected.len(), "ctx={ctx}");
        for (got, want) in folded.hunks.iter().zip(&expected) {
            assert_eq!(
                (got.old_start, got.old_count, got.new_start, got.new_count),
                (
                    want.old_start,
                    want.old_count,
                    want.new_start,
                    want.new_count
                ),
                "header mismatch at ctx={ctx}"
            );
            assert_eq!(got.lines, want.lines, "lines mismatch at ctx={ctx}");
        }
        assert_valid_pairing(&folded.hunks);
        assert!(
            folded
                .text(Side::Old)
                .unwrap()
                .ends_with("    let last = old;"),
            "no-newline lost on old side"
        );
        assert!(
            folded
                .text(Side::New)
                .unwrap()
                .ends_with("    let last = new;"),
            "no-newline lost on new side"
        );
        if ctx == 0 {
            // Verify zero-count header convention (`start == lines_before`) for pure add/delete.
            assert!(
                folded.hunks.iter().any(|h| h.old_count == 0
                    && h.new_count == 1
                    && h.old_start == 16
                    && h.new_start == 17),
                "missing pure-insertion zero-count hunk: {:?}",
                folded.hunks.iter().map(Hunk::header).collect::<Vec<_>>()
            );
            assert!(
                folded.hunks.iter().any(|h| h.new_count == 0
                    && h.old_count == 1
                    && h.old_start == 24
                    && h.new_start == 24),
                "missing pure-deletion zero-count hunk: {:?}",
                folded.hunks.iter().map(Hunk::header).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn parse_folded_matches_parse_then_fold_for_mixed_and_ineligible_files() {
    let patch = concat!(
        "diff --git a/full.rs b/full.rs\n",
        "--- a/full.rs\n+++ b/full.rs\n",
        "@@ -1,8 +1,8 @@\n",
        " a\n-old_one\n+new_one\n b\n c\n d\n-old_two\n+new_two\n e\n",
        "diff --git a/unchanged.rs b/unchanged.rs\n",
        "--- a/unchanged.rs\n+++ b/unchanged.rs\n",
        "@@ -1,3 +1,3 @@\n",
        " one\n two\n three\n",
        "diff --git a/added.rs b/added.rs\n",
        "new file mode 100644\n",
        "--- /dev/null\n+++ b/added.rs\n",
        "@@ -0,0 +1,2 @@\n",
        "+alpha\n+beta\n",
        "diff --git a/deleted.rs b/deleted.rs\n",
        "deleted file mode 100644\n",
        "--- a/deleted.rs\n+++ /dev/null\n",
        "@@ -1,2 +0,0 @@\n",
        "-alpha\n-beta\n",
        "diff --git a/empty.rs b/empty.rs\n",
        "--- a/empty.rs\n+++ b/empty.rs\n",
        "@@ -0,0 +0,0 @@\n",
        "diff --git a/multi.rs b/multi.rs\n",
        "--- a/multi.rs\n+++ b/multi.rs\n",
        "@@ -1,2 +1,2 @@\n",
        "-foo_1\n+bar_1\n keep\n",
        "@@ -20,2 +20,2 @@\n",
        "-foo_2\n+bar_2\n keep\n",
        "diff --git a/offset.rs b/offset.rs\n",
        "--- a/offset.rs\n+++ b/offset.rs\n",
        "@@ -5,2 +5,2 @@\n",
        "-left_val\n+right_val\n keep\n",
        "diff --git a/asym_new.rs b/asym_new.rs\n",
        "--- a/asym_new.rs\n+++ b/asym_new.rs\n",
        "@@ -1,2 +5,2 @@\n",
        "-old_a\n+new_a\n keep\n",
        "diff --git a/asym_old.rs b/asym_old.rs\n",
        "--- a/asym_old.rs\n+++ b/asym_old.rs\n",
        "@@ -5,2 +1,2 @@\n",
        "-old_b\n+new_b\n keep\n",
        "diff --git a/img.png b/img.png\n",
        "Binary files a/img.png and b/img.png differ\n",
        "diff --git a/old_name.rs b/new_name.rs\n",
        "similarity index 100%\n",
        "rename from old_name.rs\n",
        "rename to new_name.rs\n",
    );

    let expected: Vec<FileDiff> = parse(patch).into_iter().map(|f| f.fold(1)).collect();
    let got = parse_folded(patch, 1);
    assert_eq!(got, expected);

    // Eligible files become SourceBacked; context-only and empty hunks fold to zero hunks.
    assert_eq!(got[0].backing(), DiffBacking::SourceBacked);
    assert_eq!(got[0].hunks.len(), 2);
    assert_eq!(got[1].backing(), DiffBacking::SourceBacked);
    assert!(got[1].hunks.is_empty());
    assert_eq!(got[2].backing(), DiffBacking::SourceBacked);
    assert_eq!(got[3].backing(), DiffBacking::SourceBacked);
    assert_eq!(got[4].backing(), DiffBacking::SourceBacked);
    assert!(got[4].hunks.is_empty());

    // Ineligible files stay PatchOnly and still receive word pairing.
    for idx in [5, 6, 7, 8] {
        assert_eq!(got[idx].backing(), DiffBacking::PatchOnly);
        assert_eq!(got[idx].hunks[0].lines[0].pair, Some(1));
        assert!(!got[idx].hunks[0].lines[0].changes.is_empty());
        assert_valid_pairing(&got[idx].hunks);
    }
    assert!(got[9].binary);
    assert_eq!(got[9].backing(), DiffBacking::PatchOnly);
    assert!(got[10].hunks.is_empty());
    assert_eq!(got[10].backing(), DiffBacking::PatchOnly);
}

#[test]
fn fold_recomputes_pairing_after_direct_public_field_mutations() {
    let mut patch = String::from("--- a/f.rs\n+++ b/f.rs\n@@ -1,14 +1,14 @@\n");
    for i in 1..=14 {
        match i {
            2 => patch.push_str("-    let alpha = 100;\n+    let alpha = 200;\n"),
            8 => patch.push_str("-    let value = 123456789;\n+    let value = 987654321;\n"),
            13 => patch.push_str("-    let count = 111;\n+    let count = 222;\n"),
            _ => patch.push_str(&format!("     let keep_{i} = {i};\n")),
        }
    }

    // Same-length edit: partner stays reciprocal and in bounds, but cached `changes` is stale.
    let mut same_len = parse(&patch).pop().unwrap();
    let del_idx = same_len.hunks[0]
        .lines
        .iter()
        .position(|l| l.text.contains("alpha = 100"))
        .unwrap();
    let stale_changes = same_len.hunks[0].lines[del_idx].changes.clone();
    same_len.hunks[0].lines[del_idx].text = "    let omega = 100;".to_owned();
    let folded_same = same_len.fold(1);
    let del_after = folded_same.hunks[0]
        .lines
        .iter()
        .find(|l| l.kind == LineKind::Removed)
        .unwrap();
    assert_ne!(del_after.changes, stale_changes);
    assert_eq!(
        del_after.changes,
        word_diff("    let omega = 100;", "    let alpha = 200;")
            .0
            .into_iter()
            .collect::<Vec<_>>()
    );
    assert_valid_pairing(&folded_same.hunks);

    // Shorter multi-byte UTF-8 edit, stale `pair` below slice `start` (underflow hazard),
    // and out-of-bounds `changes` range.
    let mut tampered = parse(&patch).pop().unwrap();
    let h = &mut tampered.hunks[0];
    let idx8 = h
        .lines
        .iter()
        .position(|l| l.text.contains("123456789"))
        .unwrap();
    h.lines[idx8].text = "é".to_owned();
    h.lines[idx8 + 1].text = "😀a".to_owned();
    let idx13 = h
        .lines
        .iter()
        .position(|l| l.text.contains("count = 111"))
        .unwrap();
    h.lines[idx13].pair = Some(0);
    h.lines[idx13].changes = vec![0..999];
    // Clear `old` on a skipped context line to prove the monotone counter matches `number()`.
    h.lines[5].old = None;
    // Flip line kind on one removed line to ensure run boundaries are recomputed cleanly.
    h.lines[del_idx].kind = LineKind::Context;
    let expected = naive_fold_hunks(h, 1);
    let folded_tampered = tampered.fold(1);
    assert_eq!(folded_tampered.hunks.len(), expected.len());
    for (got, want) in folded_tampered.hunks.iter().zip(&expected) {
        assert_eq!(
            (got.old_start, got.old_count, got.new_start, got.new_count),
            (
                want.old_start,
                want.old_count,
                want.new_start,
                want.new_count
            )
        );
        assert_eq!(got.lines, want.lines);
    }
    assert_valid_pairing(&folded_tampered.hunks);
}

#[cfg(feature = "serde")]
#[test]
fn fold_repairs_stale_pairing_from_deserialized_file_diff() {
    let mut patch = String::from("--- a/s.rs\n+++ b/s.rs\n@@ -1,10 +1,10 @@\n");
    for i in 1..=10 {
        if i == 8 {
            patch.push_str("-old_token\n+new_token\n");
        } else {
            writeln!(patch, " ctx_{i}").ok();
        }
    }
    let mut value = serde_json::to_value(parse(&patch).pop().unwrap()).unwrap();
    let line = &mut value["hunks"][0]["lines"][7];
    line["text"] = serde_json::json!("é");
    line["pair"] = serde_json::json!(0);
    line["changes"] = serde_json::json!([{ "start": 0, "end": 999 }]);

    let decoded: FileDiff = serde_json::from_value(value).unwrap();
    let folded = decoded.fold(1);
    assert_eq!(folded.hunks.len(), 1);
    assert_valid_pairing(&folded.hunks);
}

#[test]
fn fold_and_parse_folded_large_200_hunks_10k_lines() {
    const HUNKS: usize = 200;
    const STRIDE: usize = 50;
    const TOTAL: usize = HUNKS * STRIDE;

    let mut body = String::with_capacity(TOTAL * 28);
    let (mut old_total, mut new_total) = (0u32, 0u32);
    for i in 0..TOTAL {
        if i % STRIDE == 0 {
            let sec = i / STRIDE;
            writeln!(body, " fn section_{sec}() {{").ok();
            old_total += 1;
            new_total += 1;
        } else if i % STRIDE == 25 {
            match (i / STRIDE) % 4 {
                0 => {
                    writeln!(body, "-    let v = {i};\n+    let v = {};", i + 1).ok();
                    old_total += 1;
                    new_total += 1;
                }
                1 => {
                    writeln!(body, "+    let added = {i};").ok();
                    new_total += 1;
                }
                2 => {
                    writeln!(body, "-    let removed = {i};").ok();
                    old_total += 1;
                }
                _ => {
                    writeln!(
                        body,
                        "-    let aligned_value = {i};\n+    // lead {i}\n+    let aligned_value = {};\n+    // trail {i}",
                        i + 7
                    )
                    .ok();
                    old_total += 1;
                    new_total += 3;
                }
            }
        } else {
            writeln!(body, "     let ctx_{i} = {i};").ok();
            old_total += 1;
            new_total += 1;
        }
    }
    let patch = format!(
        "diff --git a/big.rs b/big.rs\n--- a/big.rs\n+++ b/big.rs\n@@ -1,{old_total} +1,{new_total} @@\n{body}"
    );

    let via_fold = parse(&patch).pop().unwrap().fold(3);
    let via_fused = parse_folded(&patch, 3).pop().unwrap();
    assert_eq!(via_fused, via_fold);
    assert_eq!(via_fused.backing(), DiffBacking::SourceBacked);
    assert_eq!(via_fused.hunks.len(), HUNKS);
    assert_eq!(via_fused.old_len(), Some(old_total));
    assert_eq!(via_fused.new_len(), Some(new_total));

    let (mut prev_old_end, mut prev_new_end) = (0u64, 0u64);
    for (idx, h) in via_fused.hunks.iter().enumerate() {
        assert_eq!(h.section, format!("fn section_{idx}() {{"));
        assert!(h.first_u64(Side::Old) > prev_old_end);
        assert!(h.first_u64(Side::New) > prev_new_end);
        prev_old_end = h.end_u64(Side::Old);
        prev_new_end = h.end_u64(Side::New);
    }
    assert_valid_pairing(&via_fused.hunks);
}
