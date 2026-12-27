//! Tests for Unicode NFC/NFD + case-folded path confinement and on-disk dangling symlink validation
//! in `delta::format` and `path_confinement`.

#![forbid(unsafe_code)]

use crate::delta::format::{Entry, PatchManifest, RUNE_FORMAT_NAME, validate_manifest};

fn symlink_manifest(entries: Vec<Entry>) -> PatchManifest {
    PatchManifest {
        format: RUNE_FORMAT_NAME.to_owned(),
        from_sha256: None,
        to_sha256: None,
        dirs: Vec::new(),
        entries,
    }
}

#[test]
fn delta_manifest_rejects_unicode_nfc_nfd_and_case_folded_symlink_escapes() {
    // NFC symlink traversed via NFD reference.
    let nfc_nfd = symlink_manifest(vec![
        Entry::Symlink {
            path: "a/caf\u{00e9}".into(),
            target: "..".into(),
        },
        Entry::Symlink {
            path: "a/escape".into(),
            target: "cafe\u{0301}/../outside_new_file".into(),
        },
    ]);
    let err = validate_manifest(&nfc_nfd).expect_err("NFC/NFD symlink escape must be rejected");
    assert!(err.contains("escapes bundle root"), "unexpected error: {err}");

    // Non-ASCII Unicode case-folded symlink escape (`Caf\u{00e9}` vs `CAF\u{00c9}`).
    let unicode_case = symlink_manifest(vec![
        Entry::Symlink {
            path: "a/Caf\u{00e9}".into(),
            target: "..".into(),
        },
        Entry::Symlink {
            path: "a/escape".into(),
            target: "CAF\u{00c9}/../outside_new_file".into(),
        },
    ]);
    let err = validate_manifest(&unicode_case)
        .expect_err("Unicode case-folded symlink escape must be rejected");
    assert!(err.contains("escapes bundle root"), "unexpected error: {err}");

    // Duplicate entries differing only in NFC vs NFD.
    let dup_nfd = symlink_manifest(vec![
        Entry::Symlink {
            path: "a/caf\u{00e9}".into(),
            target: "ok1".into(),
        },
        Entry::Symlink {
            path: "a/cafe\u{0301}".into(),
            target: "ok2".into(),
        },
    ]);
    let err = validate_manifest(&dup_nfd).expect_err("NFC/NFD duplicate entry must be rejected");
    assert!(err.contains("duplicate"), "unexpected error: {err}");

    // Ancestor collision across NFC vs NFD.
    let anc_nfd = symlink_manifest(vec![
        Entry::Symlink {
            path: "caf\u{00e9}".into(),
            target: "real".into(),
        },
        Entry::Symlink {
            path: "cafe\u{0301}/child".into(),
            target: "ok".into(),
        },
    ]);
    let err =
        validate_manifest(&anc_nfd).expect_err("NFC/NFD ancestor collision must be rejected");
    assert!(err.contains("ancestor"), "unexpected error: {err}");

    // Unicode CaseFolding status `C` multi-hop symlink escapes (`U+017F` vs `s`, `U+00B5` vs `μ`/`Μ`).
    for (link_path, hop_target, label) in [
        ("a/\u{017F}ym", "sym/../outside_new_file", "U+017F vs s"),
        ("a/\u{00B5}link", "\u{03BC}link/../outside_new_file", "U+00B5 vs μ"),
        ("a/\u{00B5}link", "\u{039C}link/../outside_new_file", "U+00B5 vs Μ"),
    ] {
        let esc = symlink_manifest(vec![
            Entry::Symlink {
                path: link_path.into(),
                target: "..".into(),
            },
            Entry::Symlink {
                path: "a/escape".into(),
                target: hop_target.into(),
            },
        ]);
        let err = validate_manifest(&esc)
            .expect_err(&format!("status-C escape ({label}) must be rejected"));
        assert!(err.contains("escapes bundle root"), "{label}: {err}");
    }

    // Status `C` duplicate entries (`U+017F` vs `s`, `U+00B5` vs `Μ`).
    for (p1, p2, label) in [
        ("a/\u{017F}ym", "a/sym", "U+017F vs s dup"),
        ("a/\u{00B5}dir", "a/\u{039C}dir", "U+00B5 vs Μ dup"),
    ] {
        let dup = symlink_manifest(vec![
            Entry::Symlink {
                path: p1.into(),
                target: "ok1".into(),
            },
            Entry::Symlink {
                path: p2.into(),
                target: "ok2".into(),
            },
        ]);
        let err = validate_manifest(&dup)
            .expect_err(&format!("status-C duplicate ({label}) must be rejected"));
        assert!(err.contains("duplicate"), "{label}: {err}");
    }

    // Status `C` ancestor collisions (`U+017F` vs `s`, `U+00B5` vs `μ`).
    for (p1, p2, label) in [
        ("\u{017F}ym", "sym/child", "U+017F vs s ancestor"),
        ("\u{00B5}dir", "\u{03BC}dir/child", "U+00B5 vs μ ancestor"),
    ] {
        let anc = symlink_manifest(vec![
            Entry::Symlink {
                path: p1.into(),
                target: "real".into(),
            },
            Entry::Symlink {
                path: p2.into(),
                target: "ok".into(),
            },
        ]);
        let err = validate_manifest(&anc)
            .expect_err(&format!("status-C ancestor ({label}) must be rejected"));
        assert!(err.contains("ancestor"), "{label}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn delta_validate_on_disk_symlinks_rejects_dangling_escapes_and_allows_in_root() {
    use std::fs;
    use crate::path_confinement::validate_on_disk_symlinks;
    use crate::tests::rng::TempDir;

    let out = TempDir::new("delta-on-disk-sym");
    fs::create_dir_all(out.join("a")).unwrap();
    std::os::unix::fs::symlink("..", out.join("a/hop")).unwrap();
    std::os::unix::fs::symlink("hop/../outside_nonexistent", out.join("a/escape")).unwrap();
    let err = validate_on_disk_symlinks(out.path(), &[("a/escape", "hop/../outside_nonexistent")])
        .expect_err("dangling escape must be rejected");
    assert!(err.contains("escapes bundle root"), "unexpected error: {err}");

    let ok_dir = TempDir::new("delta-on-disk-sym-ok");
    fs::create_dir_all(ok_dir.join("a")).unwrap();
    std::os::unix::fs::symlink("../future/missing", ok_dir.join("a/dangling_ok")).unwrap();
    validate_on_disk_symlinks(ok_dir.path(), &[("a/dangling_ok", "../future/missing")]).unwrap();
}

#[test]
fn delta_manifest_rejects_overlong_and_overdeep_paths_before_ancestor_recording() {
    use crate::delta::format::{
        MAX_REL_PATH_BYTES, MAX_REL_PATH_DEPTH, RUNE_MAGIC, read_header_with_format,
        validate_rel_path,
    };

    let at_depth = vec!["a"; MAX_REL_PATH_DEPTH].join("/");
    validate_rel_path(&at_depth, "dir").expect("exact max depth should be accepted");

    let over_depth = vec!["a"; MAX_REL_PATH_DEPTH + 1].join("/");
    let err = validate_rel_path(&over_depth, "dir").expect_err("over-deep path must be rejected");
    assert!(err.contains("max path depth"), "unexpected error: {err}");

    let over_len = "a".repeat(MAX_REL_PATH_BYTES + 1);
    let err = validate_rel_path(&over_len, "dir").expect_err("over-long path must be rejected");
    assert!(err.contains("max path length"), "unexpected error: {err}");

    let huge_deep = vec!["a"; 25_000].join("/");
    let manifest_json = format!(r#"{{"format":"{RUNE_FORMAT_NAME}","dirs":["{huge_deep}"],"entries":[]}}"#);
    let mut blob = Vec::with_capacity(12 + manifest_json.len());
    blob.extend_from_slice(RUNE_MAGIC);
    blob.extend_from_slice(&(manifest_json.len() as u32).to_le_bytes());
    blob.extend_from_slice(manifest_json.as_bytes());
    let mut reader = blob.as_slice();
    let err = read_header_with_format(&mut reader).expect_err("huge deep manifest must fail");
    assert!(err.contains("max path length"), "unexpected error: {err}");
}
