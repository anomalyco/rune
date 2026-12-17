use super::*;

fn assert_send_sync<T: Send + Sync + 'static>() {}

#[test]
fn core_diff_types_are_send_sync_static() {
    assert_send_sync::<Side>();
    assert_send_sync::<LineKind>();
    assert_send_sync::<LineRef>();
    assert_send_sync::<Line>();
    assert_send_sync::<Hunk>();
    assert_send_sync::<FileStatus>();
    assert_send_sync::<DiffBacking>();
    assert_send_sync::<DiffOptions>();
    assert_send_sync::<FileDiff>();
    assert_send_sync::<SplitRow>();
    assert_send_sync::<DiffMode>();
    assert_send_sync::<DiffLineRef>();
    assert_send_sync::<DiffLineRange>();
    assert_send_sync::<DiffVisibleRow>();
    assert_send_sync::<DiffHighlight>();
    assert_send_sync::<DiffKeyAction>();
    assert_send_sync::<DiffState>();
}

#[test]
fn texts_make_hunks_with_three_lines_of_context() {
    let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    let new = old
        .replace("line 5\n", "line five\n")
        .replace("line 17\n", "")
        .replace("line 20\n", "line 20\nline 21\n");
    let f = FileDiff::from_texts("a.txt", &old, &new);
    assert_eq!(f.backing(), DiffBacking::SourceBacked);
    assert!(f.expandable());
    let headers: Vec<String> = f.hunks.iter().map(Hunk::header).collect();
    assert_eq!(
        headers,
        vec!["@@ -2,7 +2,7 @@ line 1", "@@ -14,7 +14,7 @@ line 13"]
    );
    let second: Vec<(LineKind, Option<u32>, Option<u32>)> = f.hunks[1]
        .lines
        .iter()
        .map(|l| (l.kind, l.old, l.new))
        .collect();
    assert_eq!(second[3], (LineKind::Removed, Some(17), None));
    assert_eq!(second.last(), Some(&(LineKind::Added, None, Some(20))));
    assert_eq!((f.additions(), f.deletions()), (2, 2));
    let added = f.hunks[0]
        .lines
        .iter()
        .find(|l| l.kind == LineKind::Added)
        .unwrap();
    assert_eq!(&added.text[added.changes[0].clone()], "five");
}

#[test]
fn a_missing_final_newline_is_a_change() {
    let f = FileDiff::from_texts("a", "one\ntwo", "one\ntwo\n");
    let l: Vec<(LineKind, &str, bool)> = f.hunks[0]
        .lines
        .iter()
        .map(|l| (l.kind, l.text.as_str(), l.no_newline))
        .collect();
    assert_eq!(
        l,
        vec![
            (LineKind::Context, "one", false),
            (LineKind::Removed, "two", true),
            (LineKind::Added, "two", false),
        ]
    );
    let both_missing = FileDiff::from_texts("a", "one\ntwo", "one\nthree");
    let l2: Vec<(LineKind, &str, bool)> = both_missing.hunks[0]
        .lines
        .iter()
        .map(|l| (l.kind, l.text.as_str(), l.no_newline))
        .collect();
    assert_eq!(
        l2,
        vec![
            (LineKind::Context, "one", false),
            (LineKind::Removed, "two", true),
            (LineKind::Added, "three", true),
        ]
    );
    let ctx_missing = FileDiff::from_texts("a", "one\ntwo", "ONE\ntwo");
    assert!(ctx_missing.hunks[0].lines.last().unwrap().no_newline);
    assert_eq!(
        ctx_missing.hunks[0].lines.last().unwrap().kind,
        LineKind::Context
    );
    assert!(
        FileDiff::from_texts("a", "same\n", "same\n")
            .hunks
            .is_empty()
    );
    assert!(FileDiff::from_texts("a", "same", "same").hunks.is_empty());
    // CRLF normalizes line endings while preserving changes.
    assert!(
        FileDiff::from_texts("a", "one\r\ntwo\r\n", "one\ntwo\n")
            .hunks
            .is_empty()
    );
    let crlf = FileDiff::from_texts("a", "one\r\ntwo\r\n", "one\r\nthree\r\n");
    assert_eq!(crlf.hunks[0].lines[1].text, "two");
    assert_eq!(crlf.hunks[0].lines[2].text, "three");
    // NUL bytes mark a binary file with PatchOnly backing.
    let bin = FileDiff::from_texts("img.bin", "a\0b", "c\0d");
    assert!(bin.binary && bin.hunks.is_empty());
    assert_eq!(bin.backing(), DiffBacking::PatchOnly);
    assert!(!bin.expandable());
}

#[test]
fn an_added_file_and_an_insertion_count_from_zero() {
    let f = FileDiff::between(None, Some("new.rs".into()), "", "fn main() {}\n");
    assert_eq!(
        (f.status, f.hunks[0].header()),
        (FileStatus::Added, "@@ -0,0 +1 @@".to_owned())
    );
    let reparsed = parse("--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+fn main() {}\n");
    assert_eq!(reparsed[0].hunks[0].lines, f.hunks[0].lines);
    assert_eq!(reparsed[0].status, FileStatus::Added);
    assert_eq!(reparsed[0].backing(), DiffBacking::PatchOnly);
}

#[test]
fn diff_options_context_and_edge_whitespace() {
    assert_eq!(DiffOptions::default(), DiffOptions::new());
    let old = "   keep\n  old\n";
    let new = "\tkeep\n  new\n";
    let plain = FileDiff::from_texts("a.txt", old, new);
    let with_default = FileDiff::from_texts_with("a.txt", old, new, DiffOptions::default());
    assert_eq!(plain.hunks, with_default.hunks);
    assert_eq!((plain.additions(), plain.deletions()), (2, 2));

    // Saturating huge context does not overflow.
    let full = FileDiff::from_texts_with_context("a.txt", "a\nb\nc\nd\n", "a\nB\nc\nd\n", u32::MAX);
    assert_eq!(full.hunks.len(), 1);
    assert_eq!(full.hunks[0].old_count, 4);

    let renamed = FileDiff::between_with(
        Some("old.txt".into()),
        Some("new.txt".into()),
        old,
        new,
        DiffOptions::new().context(0),
    );
    assert_eq!(renamed.status, FileStatus::Renamed);
    assert_eq!(renamed.hunks.len(), 1);

    let opts = DiffOptions::new().ignore_edge_whitespace(true);
    let f = FileDiff::from_texts_with("a.txt", old, new, opts);
    assert_eq!((f.additions(), f.deletions()), (1, 1));
    assert_eq!(f.hunks[0].lines[0].kind, LineKind::Context);
    assert_eq!(f.side_text_line(Side::Old, 1), Some("   keep"));
    assert_eq!(f.side_text_line(Side::New, 1), Some("\tkeep"));
    assert_eq!(f.side_text_line(Side::Old, 2), Some("  old"));
    assert_eq!(f.side_text_line(Side::New, 2), Some("  new"));
    assert_eq!(f.side_text_line(Side::Old, 0), None);
    assert_eq!(f.side_text_line(Side::Old, 3), None);

    // Trailing spaces/tabs and whitespace-only lines match.
    let trailing =
        FileDiff::from_texts_with("a.txt", "keep   \n   \nold\n", "keep\t \n\t\nnew\n", opts);
    assert_eq!((trailing.additions(), trailing.deletions()), (1, 1));
    assert_eq!(trailing.side_text_line(Side::Old, 1), Some("keep   "));
    assert_eq!(trailing.side_text_line(Side::New, 1), Some("keep\t "));

    // Interior whitespace, NBSP, and EOF newline differences remain changes.
    let interior = FileDiff::from_texts_with("a.txt", "a b\n", "a  b\n", opts);
    assert_eq!((interior.additions(), interior.deletions()), (1, 1));
    let interior_tab = FileDiff::from_texts_with("a.txt", "a b\n", "a\tb\n", opts);
    assert_eq!((interior_tab.additions(), interior_tab.deletions()), (1, 1));
    let nbsp = FileDiff::from_texts_with("a.txt", "\u{00A0}keep\n", "keep\n", opts);
    assert_eq!((nbsp.additions(), nbsp.deletions()), (1, 1));
    let eof = FileDiff::from_texts_with("a.txt", "   keep", "\tkeep\n", opts);
    assert_eq!((eof.additions(), eof.deletions()), (1, 1));
    assert!(
        FileDiff::from_texts_with("a.txt", "   keep", "\tkeep", opts)
            .hunks
            .is_empty()
    );

    // Empty, binary, and parsed patches.
    assert!(
        FileDiff::from_texts_with("empty.txt", "", "", opts)
            .hunks
            .is_empty()
    );
    assert!(FileDiff::from_texts_with("bin.dat", "a\0b", "c\0d", opts).binary);
    let parsed = parse("--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-a\n+b\n");
    assert_eq!(parsed[0].side_text_line(Side::Old, 1), None);
    assert_eq!(parsed[0].side_text_line(Side::New, 1), None);
}

#[test]
fn parse_handles_quoted_paths_copy_rename_modes_and_binary_metadata() {
    let patch = concat!(
        "Commit message header that should be skipped.\n",
        "@@ -99,1 +99,1 @@ not a real hunk\n",
        "diff --git a/src/base.rs b/src/cloned.rs\n",
        "similarity index 87%\n",
        "copy from src/base.rs\n",
        "copy to src/cloned.rs\n",
        "index 1111111..2222222 100644\n",
        "--- a/src/base.rs\n",
        "+++ b/src/cloned.rs\n",
        "@@ -1,2 +1,2 @@\n",
        " fn f() {}\n",
        "-let x = 1;\n",
        "+let x = 2;\n",
        "diff --git a/plain.txt \"b/caf\\303\\251\\t\\\"q\\\".txt\"\n",
        "similarity index 100%\n",
        "rename from plain.txt\n",
        "rename to \"caf\\303\\251\\t\\\"q\\\".txt\"\n",
        "diff --git \"a/with space.txt\" \"b/with space.txt\"\n",
        "old mode 100644\n",
        "new mode 100755\n",
        "--- \"a/with space.txt\"\t2026-12-09 10:00:00 +0000\n",
        "+++ \"b/with space.txt\"\t2026-12-09 10:01:00 +0000\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "+new\n",
        "diff --git a/asset.bin b/asset.bin\n",
        "new file mode 100644\n",
        "GIT binary patch\n",
        "literal 0\n",
        "HcmV?d00001\n",
        "diff --git a/old.bin b/old.bin\n",
        "deleted file mode 100755\n",
        "Binary files a/old.bin and /dev/null differ\n",
    );
    let files = parse(patch);
    assert_eq!(files.len(), 5);

    assert_eq!(files[0].status, FileStatus::Copied);
    assert_eq!(files[0].similarity, Some(87));
    assert_eq!(files[0].old_path.as_deref(), Some("src/base.rs"));
    assert_eq!(files[0].new_path.as_deref(), Some("src/cloned.rs"));
    assert_eq!(files[0].old_mode.as_deref(), Some("100644"));
    assert_eq!(files[0].new_mode.as_deref(), Some("100644"));

    assert_eq!(files[1].status, FileStatus::Renamed);
    assert_eq!(files[1].similarity, Some(100));
    assert_eq!(files[1].old_path.as_deref(), Some("plain.txt"));
    assert_eq!(files[1].new_path.as_deref(), Some("café\t\"q\".txt"));

    assert_eq!(files[2].status, FileStatus::Modified);
    assert_eq!(files[2].old_path.as_deref(), Some("with space.txt"));
    assert_eq!(files[2].new_path.as_deref(), Some("with space.txt"));
    assert_eq!(files[2].old_mode.as_deref(), Some("100644"));
    assert_eq!(files[2].new_mode.as_deref(), Some("100755"));

    assert_eq!(files[3].status, FileStatus::Added);
    assert!(files[3].binary);
    assert_eq!(files[3].new_mode.as_deref(), Some("100644"));

    assert_eq!(files[4].status, FileStatus::Deleted);
    assert!(files[4].binary);
    assert_eq!(files[4].old_mode.as_deref(), Some("100755"));
}

#[test]
fn parse_and_patch_round_trip_git_c_escape_control_chars() {
    let patch = concat!(
        "diff --git \"a/bell\\a_bs\\b.txt\" \"b/ff\\f_vt\\v.txt\"\n",
        "similarity index 100%\n",
        "rename from \"bell\\a_bs\\b.txt\"\n",
        "rename to \"ff\\f_vt\\v.txt\"\n",
        "--- \"a/bell\\a_bs\\b.txt\"\n",
        "+++ \"b/ff\\f_vt\\v.txt\"\n",
        "@@ -1 +1 @@\n",
        "-old\n",
        "+new\n",
    );
    let parsed = parse(patch);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].old_path.as_deref(), Some("bell\x07_bs\x08.txt"));
    assert_eq!(parsed[0].new_path.as_deref(), Some("ff\x0c_vt\x0b.txt"));
    assert_eq!(parsed[0].status, FileStatus::Renamed);

    let exported = parsed[0].patch();
    assert!(exported.contains("\"a/bell\\a_bs\\b.txt\""), "patch:\n{exported}");
    assert!(exported.contains("\"b/ff\\f_vt\\v.txt\""), "patch:\n{exported}");
    let reparsed = parse(&exported);
    assert_eq!(reparsed, parsed);
}

#[test]
fn line_pairing_shifts_when_similarity_improves_and_word_diff_bounds_length() {
    // 1 removed line vs 3 added lines where the last added line closely matches the removed line.
    let patch = concat!(
        "--- a/f.rs\n",
        "+++ b/f.rs\n",
        "@@ -1,1 +1,3 @@\n",
        "-let total_amount = compute_invoice_total(items, discount_rate);\n",
        "+// Prepare billing state.\n",
        "+let currency = Currency::Usd;\n",
        "+let total_amount = compute_invoice_total(items, updated_rate);\n",
    );
    let files = parse(patch);
    let h = &files[0].hunks[0];
    let rows: Vec<SplitRow> = h.split_rows().collect();
    assert_eq!(
        rows,
        vec![
            SplitRow::Line(0),
            SplitRow::Line(1),
            SplitRow::Pair { del: 2, add: 3 },
        ]
    );
    assert_eq!(h.lines[2].pair, Some(3));
    assert_eq!(h.lines[3].pair, Some(2));
    assert_eq!(
        &h.lines[2].text[h.lines[2].changes[0].clone()],
        "discount_rate"
    );
    assert_eq!(
        &h.lines[3].text[h.lines[3].changes[0].clone()],
        "updated_rate"
    );

    // Lines exceeding 1,000 UTF-16 code units return no word diff range.
    let long_a = "a".repeat(1001);
    let long_b = "b".repeat(1001);
    assert_eq!(word_diff(&long_a, &long_b), (None, None));
    // Surrogate pairs count as 2 UTF-16 code units each (501 emoji = 1002 > 1000).
    let emoji_a = "😀".repeat(501);
    let emoji_b = "😎".repeat(501);
    assert_eq!(word_diff(&emoji_a, &emoji_b), (None, None));
}

#[test]
fn patch_export_round_trips_all_file_kinds_and_quoted_paths() {
    let mut modified = FileDiff::from_texts("src/lib.rs", "one\ntwo", "one\nTWO");
    modified.old_mode = Some("100644".into());
    modified.new_mode = Some("100755".into());

    let added = FileDiff::between(None, Some("dir/new file.rs".into()), "", "fn hi() {}\n");
    let deleted = FileDiff::between(Some("old.txt".into()), None, "bye", "");

    let mut copied = FileDiff::between(
        Some(" lead.txt".into()),
        Some("dir/\"q\"\t\\trail.txt ".into()),
        "alpha\nbeta\n",
        "alpha\ngamma\n",
    );
    copied.status = FileStatus::Copied;
    copied.similarity = Some(75);

    let mut renamed_bin = FileDiff::between(
        Some("a b/old.bin".into()),
        Some("new.bin".into()),
        "x\0y",
        "x\0z",
    );
    renamed_bin.similarity = Some(50);

    for orig in [modified, added, deleted, copied, renamed_bin] {
        let text = orig.patch();
        let reparsed = parse(&text);
        assert_eq!(reparsed.len(), 1, "patch:\n{text}");
        let got = &reparsed[0];
        assert_eq!(got.old_path, orig.old_path, "patch:\n{text}");
        assert_eq!(got.new_path, orig.new_path, "patch:\n{text}");
        assert_eq!(got.status, orig.status, "patch:\n{text}");
        assert_eq!(got.similarity, orig.similarity, "patch:\n{text}");
        assert_eq!(got.binary, orig.binary, "patch:\n{text}");
        assert_eq!(got.hunks, orig.hunks, "patch:\n{text}");
        assert_eq!(got.backing(), DiffBacking::PatchOnly);
    }
}

#[test]
fn fold_promotes_full_context_patch_to_source_backed() {
    let mut patch = String::from("--- a/f.rs\n+++ b/f.rs\n@@ -1,12 +1,12 @@\n");
    for i in 1..=12 {
        if i == 2 {
            patch.push_str("-line 2\n+LINE 2\n");
        } else if i == 11 {
            patch.push_str("-line 11\n+LINE 11\n");
        } else {
            patch.push_str(&format!(" line {i}\n"));
        }
    }
    let parsed = parse(&patch).pop().unwrap();
    assert_eq!(parsed.backing(), DiffBacking::PatchOnly);
    let folded = parsed.fold(1);
    assert_eq!(folded.backing(), DiffBacking::SourceBacked);
    assert_eq!(folded.hunks.len(), 2);
    assert_eq!(folded.side_text_line(Side::Old, 6), Some("line 6"));
    assert_eq!(folded.side_text_line(Side::New, 11), Some("LINE 11"));
}

#[cfg(feature = "serde")]
#[test]
fn serde_round_trips_patch_only_and_source_backed_file_diff() {
    let backed = FileDiff::from_texts("a.rs", "one\ntwo\n", "one\nTWO\n");
    let json = serde_json::to_string(&backed).unwrap();
    let decoded: FileDiff = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, backed);
    assert_eq!(decoded.backing(), DiffBacking::SourceBacked);

    let stripped = backed.into_patch_only();
    let stripped_json = serde_json::to_string(&stripped).unwrap();
    assert!(!stripped_json.contains("\"sources\""));
    let decoded_stripped: FileDiff = serde_json::from_str(&stripped_json).unwrap();
    assert_eq!(decoded_stripped, stripped);
    assert_eq!(decoded_stripped.backing(), DiffBacking::PatchOnly);

    let patch_only = parse("--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n")
        .pop()
        .unwrap();
    let json = serde_json::to_string(&patch_only).unwrap();
    let decoded: FileDiff = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, patch_only);
    assert_eq!(decoded.backing(), DiffBacking::PatchOnly);
}

#[test]
fn strip_sources_drops_arcs_and_preserves_hunks_and_metadata() {
    use std::sync::Arc;

    let old_text = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\n";
    let new_text = "alpha\nBETA\ngamma\ndelta\nepsilon\nzeta\n";
    let mut file = FileDiff::between(
        Some("src/old.rs".into()),
        Some("src/new.rs".into()),
        old_text,
        new_text,
    );
    file.status = FileStatus::Copied;
    file.similarity = Some(83);
    file.old_mode = Some("100644".into());
    file.new_mode = Some("100755".into());

    let expected_hunks = file.hunks.clone();
    assert_eq!(file.backing(), DiffBacking::SourceBacked);
    assert!(file.expandable());
    assert!(file.source_bytes() >= old_text.len() + new_text.len());

    let (old_weak, new_weak) = match &file.sources {
        model::Sources::Both { old, new } => (Arc::downgrade(old), Arc::downgrade(new)),
        model::Sources::PatchOnly => panic!("expected SourceBacked diff"),
    };
    assert_eq!(old_weak.strong_count(), 1);
    assert_eq!(new_weak.strong_count(), 1);

    file.strip_sources();

    assert_eq!(old_weak.strong_count(), 0);
    assert_eq!(new_weak.strong_count(), 0);
    assert!(old_weak.upgrade().is_none());
    assert!(new_weak.upgrade().is_none());
    assert_eq!(file.backing(), DiffBacking::PatchOnly);
    assert!(!file.expandable());
    assert_eq!(file.source_bytes(), 0);
    assert_eq!(file.text(Side::Old), None);
    assert_eq!(file.text(Side::New), None);
    assert_eq!(file.side_text_line(Side::Old, 1), None);
    assert_eq!(file.side_text_line(Side::New, 1), None);
    assert_eq!(file.context_line(1, 1), None);
    assert_eq!(file.old_len(), None);
    assert_eq!(file.new_len(), None);
    assert_eq!(file.line_text(LineRef::new(Side::New, 2)), Some("BETA"));

    assert_eq!(file.old_path.as_deref(), Some("src/old.rs"));
    assert_eq!(file.new_path.as_deref(), Some("src/new.rs"));
    assert_eq!(file.status, FileStatus::Copied);
    assert_eq!(file.similarity, Some(83));
    assert_eq!(file.old_mode.as_deref(), Some("100644"));
    assert_eq!(file.new_mode.as_deref(), Some("100755"));
    assert!(!file.binary);
    assert_eq!(file.hunks, expected_hunks);

    // Stripping an already patch-only or binary diff is a no-op.
    file.strip_sources();
    assert_eq!(file.backing(), DiffBacking::PatchOnly);
    assert_eq!(file.source_bytes(), 0);

    let mut binary = FileDiff::from_texts("bin.dat", "a\0b", "a\0c");
    assert!(binary.binary);
    assert_eq!(binary.source_bytes(), 0);
    binary.strip_sources();
    assert!(binary.binary);
    assert_eq!(binary.backing(), DiffBacking::PatchOnly);
    assert_eq!(binary.source_bytes(), 0);
}

#[test]
fn into_patch_only_drops_arcs_and_updates_modified_sole_side() {
    use std::sync::Arc;

    let created_as_modified = FileDiff::from_texts("a.txt", "", "hello\n");
    assert_eq!(created_as_modified.status, FileStatus::Modified);
    assert_eq!(created_as_modified.sole_side(), Some(Side::New));
    assert!(created_as_modified.source_bytes() >= "hello\n".len());
    let (old_weak, new_weak) = match &created_as_modified.sources {
        model::Sources::Both { old, new } => (Arc::downgrade(old), Arc::downgrade(new)),
        model::Sources::PatchOnly => panic!("expected SourceBacked diff"),
    };
    let expected_hunks = created_as_modified.hunks.clone();

    let stripped = created_as_modified.into_patch_only();
    assert_eq!(old_weak.strong_count(), 0);
    assert_eq!(new_weak.strong_count(), 0);
    assert_eq!(stripped.backing(), DiffBacking::PatchOnly);
    assert_eq!(stripped.source_bytes(), 0);
    assert_eq!(stripped.sole_side(), None);
    assert_eq!(stripped.hunks, expected_hunks);

    let emptied_as_modified = FileDiff::from_texts("b.txt", "bye\n", "");
    assert_eq!(emptied_as_modified.sole_side(), Some(Side::Old));
    assert_eq!(emptied_as_modified.into_patch_only().sole_side(), None);

    let added = FileDiff::between(None, Some("new.txt".into()), "", "hi\n");
    assert_eq!(added.sole_side(), Some(Side::New));
    assert_eq!(added.into_patch_only().sole_side(), Some(Side::New));

    let deleted = FileDiff::between(Some("old.txt".into()), None, "hi\n", "");
    assert_eq!(deleted.sole_side(), Some(Side::Old));
    assert_eq!(deleted.into_patch_only().sole_side(), Some(Side::Old));
}

#[test]
fn parse_splits_unquoted_old_and_quoted_new_path_containing_space_b_slash() {
    let header_only = "diff --git a/old.txt \"b/dir b/new\\tfile.txt\"\n";
    let parsed = parse(header_only);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].old_path.as_deref(), Some("old.txt"));
    assert_eq!(parsed[0].new_path.as_deref(), Some("dir b/new\tfile.txt"));
    assert_eq!(parsed[0].status, FileStatus::Renamed);

    let orig = FileDiff::between(
        Some("old.bin".into()),
        Some("dir b/new\tfile.bin".into()),
        "a\0b",
        "a\0c",
    );
    let reparsed = parse(&orig.patch());
    assert_eq!(reparsed.len(), 1);
    assert_eq!(reparsed[0].old_path, orig.old_path);
    assert_eq!(reparsed[0].new_path, orig.new_path);
    assert!(reparsed[0].binary);
}

#[test]
fn patch_round_trips_unicode_edge_whitespace_paths() {
    let cases = [
        FileDiff::from_texts("\u{00A0}lead.txt", "a\n", "b\n"),
        FileDiff::from_texts("trail.txt\u{2003}", "a\n", "b\n"),
        FileDiff::between(
            Some("plain.txt".into()),
            Some("trail.txt\u{2003}".into()),
            "a\n",
            "b\n",
        ),
        {
            let mut copied = FileDiff::between(
                Some("\u{3000}both.txt\u{3000}".into()),
                Some("\u{2009}dst.txt\u{00A0}".into()),
                "one\n",
                "two\n",
            );
            copied.status = FileStatus::Copied;
            copied
        },
        FileDiff::between(
            Some("\u{00A0}only-mode.txt\u{2003}".into()),
            Some("\u{00A0}only-mode.txt\u{2003}".into()),
            "",
            "",
        ),
    ];

    for orig in cases {
        let patch = orig.patch();
        let reparsed = parse(&patch);
        assert_eq!(reparsed.len(), 1, "patch:\n{patch}");
        assert_eq!(reparsed[0].old_path, orig.old_path, "patch:\n{patch}");
        assert_eq!(reparsed[0].new_path, orig.new_path, "patch:\n{patch}");
        assert_eq!(reparsed[0].status, orig.status, "patch:\n{patch}");
        assert_eq!(reparsed[0].hunks, orig.hunks, "patch:\n{patch}");
    }
}

#[test]
fn word_diff_utf16_limit_checks_exact_boundary_and_rejects_large_lines() {
    // Exactly 1,000 UTF-16 code units still produces a word diff.
    let exact_a = format!("{}x", "a".repeat(999));
    let exact_b = format!("{}y", "a".repeat(999));
    assert_eq!(
        word_diff(&exact_a, &exact_b),
        (Some(0..1000), Some(0..1000))
    );

    // 500 surrogate-pair emoji = 1,000 UTF-16 code units (accepted); +1 ASCII = 1,001 (rejected).
    let emoji_1000_a = format!("{}😀", "😀".repeat(499));
    let emoji_1000_b = format!("{}😎", "😀".repeat(499));
    assert!(word_diff(&emoji_1000_a, &emoji_1000_b).0.is_some());
    let emoji_1001_a = format!("{emoji_1000_a}a");
    let emoji_1001_b = format!("{emoji_1000_b}b");
    assert_eq!(word_diff(&emoji_1001_a, &emoji_1001_b), (None, None));

    // Multi-megabyte minified lines short-circuit after 1,001 UTF-16 units.
    let huge = "x".repeat(2 * 1024 * 1024);
    assert_eq!(word_diff(&huge, "short"), (None, None));
    assert_eq!(word_diff("short", &huge), (None, None));
}
