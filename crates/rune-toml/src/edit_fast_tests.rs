//! Unit tests for the flat CSR `SpanIndex` path arena and single-pass dotted inline-table
//! group removal in `edit`.

use alloc::borrow::Cow;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::TomlErrorKind;
use crate::parse;
use crate::parser::{ParseOptions, parse_indexed};
use crate::span::{EntrySpan, PathSpan, SectionSpan, SpanIndex};
use crate::value::Value;

use super::DocumentMut;

#[test]
fn path_span_layout_and_arena_reuse() {
    assert_eq!(core::mem::size_of::<PathSpan>(), 8);
    assert!(!core::mem::needs_drop::<EntrySpan>());
    assert!(!core::mem::needs_drop::<SectionSpan>());

    let mut src = String::from("[workspace.package.metadata.rune.build]\n");
    for i in 0..20usize {
        src.push_str(&format!("key_{i:02} = {i}\n"));
    }
    src.push_str("inline_cfg = { a = 1, nested.x = 2, nested.y = 3 }\n");

    let (root, spans) = parse_indexed(&src, ParseOptions::default()).expect("valid fixture");
    assert_eq!(parse(&src), Ok(root));
    assert_eq!(spans.sections.len(), 2);
    assert_eq!(spans.inline_tables.len(), 1);
    assert_eq!(spans.entries.len(), 24);

    // Header (33 B) + 20 * 6 B + "inline_cfg" (10 B) + "a" (1 B) + "nestedx" (7 B) + "nestedy" (7 B).
    let expected_arena_bytes = 33 + 20 * 6 + 10 + 1 + 7 + 7;
    assert_eq!(spans.key_arena.len(), expected_arena_bytes);
    // Header (5) + 20 * 6 + inline_cfg (6, shared with InlineTableSpan) + a (7) + 2 * 8.
    assert_eq!(spans.seg_spans.len(), 5 + 20 * 6 + 6 + 7 + 8 + 8);

    // `parse_value` records inner inline-table entries (20..23) before the owning entry (23).
    // InlineTableSpan shares the exact PathSpan of its owning EntrySpan (0 extra descriptors).
    assert_eq!(spans.inline_tables[0].path, spans.entries[23].path);

    // Every entry under the section reuses the exact ancestor (offset, len) descriptors.
    let sec_path = spans.sections[1].path;
    let sec_range = sec_path.start as usize..(sec_path.start + sec_path.len) as usize;
    let sec_descs = &spans.seg_spans[sec_range];
    assert_eq!(sec_descs.len(), 5);
    for entry in &spans.entries[..20] {
        let es = entry.path.start as usize;
        assert_eq!(&spans.seg_spans[es..es + 5], sec_descs);
    }

    // Path comparison and lookup helpers.
    assert!(spans.path_eq(PathSpan::EMPTY, &[]));
    assert!(!spans.path_eq(PathSpan::EMPTY, &["workspace"]));
    assert_eq!(spans.path_len(PathSpan::EMPTY), 0);
    assert!(spans.path_is_prefix(PathSpan::EMPTY, &[]));
    assert!(spans.path_is_prefix(PathSpan::EMPTY, &["a"]));
    assert!(spans.path_starts_with(sec_path, &[]));
    assert!(spans.path_starts_with(sec_path, &["workspace", "package"]));
    assert!(!spans.path_starts_with(sec_path, &["workspace", "other"]));
    assert!(spans.path_eq(
        sec_path,
        &["workspace", "package", "metadata", "rune", "build"]
    ));
    assert_eq!(spans.path_seg(sec_path, 0), "workspace");
    assert_eq!(spans.path_seg(sec_path, 4), "build");
    let nested_x = spans.entries[21].path;
    assert_eq!(spans.path_len(nested_x), 8);
    assert!(spans.path_is_prefix(sec_path, &["workspace", "package", "metadata", "rune", "build", "inline_cfg"]));
    assert!(!spans.path_is_prefix(nested_x, &["workspace", "package"]));
    let collected: Vec<&str> = spans.path_iter(nested_x).collect();
    assert_eq!(
        collected.as_slice(),
        &[
            "workspace",
            "package",
            "metadata",
            "rune",
            "build",
            "inline_cfg",
            "nested",
            "x"
        ]
    );
}

#[test]
fn push_path_empty_suffix_and_decoded_segments() {
    let mut index = SpanIndex::default();
    assert_eq!(index.push_path(PathSpan::EMPTY, &[]), Some(PathSpan::EMPTY));
    assert!(index.key_arena.is_empty());
    assert!(index.seg_spans.is_empty());

    let prefix_segs = [Cow::Borrowed("alpha"), Cow::Owned(String::from("beta\ngamma"))];
    let prefix = index
        .push_path(PathSpan::EMPTY, &prefix_segs)
        .expect("prefix fits in u32");
    assert_eq!(index.push_path(prefix, &[]), Some(prefix));
    assert_eq!(index.seg_spans.len(), 2);

    let child_segs = [Cow::Borrowed("leaf")];
    let child = index
        .push_path(prefix, &child_segs)
        .expect("child fits in u32");
    assert_eq!(index.key_arena, "alphabeta\ngammaleaf");
    assert_eq!(index.seg_spans.len(), 5);
    assert_eq!(index.seg_spans[2..4], index.seg_spans[0..2]);
    assert!(index.path_eq(child, &["alpha", "beta\ngamma", "leaf"]));
}

#[test]
fn escaped_empty_and_utf8_keys_round_trip() {
    let src = concat!(
        "bare_key = 1\n",
        "'lit.key' = 2\n",
        "\"escaped\\\"key\\n\" = 7\n",
        "\"\" = \"blank\"\n",
        "\"café\" = \"espresso\"\n",
        "\"日本語\" = 42\n",
        "bag = { \"escaped\\\"key\\n\".a = 1, \"escaped\\\"key\\n\".b = 2, \"\".\"sub\" = 3, keep = 4 }\n",
        "[\"sec\\\"quote\".\"café\"]\n",
        "\"\" = true\n",
        "val = 9\n",
    );

    let mut doc = DocumentMut::parse(src).expect("valid quoted/utf8 doc");
    assert_eq!(doc.get(&["escaped\"key\n"]).and_then(Value::as_integer), Some(7));
    assert_eq!(doc.get(&[""]).and_then(Value::as_str), Some("blank"));
    assert_eq!(doc.get(&["café"]).and_then(Value::as_str), Some("espresso"));
    assert_eq!(doc.get(&["日本語"]).and_then(Value::as_integer), Some(42));
    assert_eq!(doc.get(&["sec\"quote", "café", ""]).and_then(Value::as_bool), Some(true));

    assert_eq!(doc.set(&["escaped\"key\n"], Value::from(7)), Ok(false));
    assert_eq!(doc.set(&["escaped\"key\n"], Value::from(77)), Ok(true));
    assert_eq!(doc.get(&["escaped\"key\n"]).and_then(Value::as_integer), Some(77));

    assert_eq!(doc.insert(&["café"], Value::from("latte")), Ok(Some(Value::from("espresso"))));
    assert_eq!(doc.set(&["sec\"quote", "café", "val"], Value::from(10)), Ok(true));

    let removed_bag = doc
        .remove(&["bag", "escaped\"key\n"])
        .expect("remove escaped dotted group");
    assert_eq!(
        removed_bag,
        Some(Value::Table(vec![
            (String::from("a"), Value::from(1)),
            (String::from("b"), Value::from(2)),
        ]))
    );
    assert!(doc.as_str().contains("bag = { \"\".\"sub\" = 3, keep = 4 }\n"));
    assert_eq!(parse(doc.as_str()), Ok(doc.as_value().clone()));

    let removed_empty = doc.remove(&["bag", ""]).expect("remove empty dotted group");
    assert_eq!(
        removed_empty,
        Some(Value::Table(vec![(String::from("sub"), Value::from(3))]))
    );
    assert!(doc.as_str().contains("bag = { keep = 4 }\n"));
    assert_eq!(parse(doc.as_str()), Ok(doc.as_value().clone()));
}

#[test]
fn inline_dotted_group_removal_all_positions_and_layouts() {
    let cases: &[(&str, &[&str], &str)] = &[
        (
            "cfg = { p.a = 1, p.b = 2, x = 3 }\n",
            &["cfg", "p"],
            "cfg = { x = 3 }\n",
        ),
        (
            "cfg = { x = 1, p.a = 2, p.b = 3, y = 4 }\n",
            &["cfg", "p"],
            "cfg = { x = 1, y = 4 }\n",
        ),
        (
            "cfg = { x = 1, p.a = 2, p.b = 3 }\n",
            &["cfg", "p"],
            "cfg = { x = 1 }\n",
        ),
        (
            "cfg = { x = 1, p.a = 2, p.b = 3, }\n",
            &["cfg", "p"],
            "cfg = { x = 1, }\n",
        ),
        (
            "cfg = { p.a = 1, p.b = 2, p.c = 3 }\n",
            &["cfg", "p"],
            "cfg = {}\n",
        ),
        (
            "cfg = { p.a = 1, p.b = 2, }\n",
            &["cfg", "p"],
            "cfg = {}\n",
        ),
        (
            "cfg = { p.a = 1, x = 2, p.b = 3, y = 4, p.c = 5 }\n",
            &["cfg", "p"],
            "cfg = { x = 2, y = 4 }\n",
        ),
        (
            "cfg = { p.a = 1, p.b = 2, keep = 3, p.c = 4, p.d = 5 }\n",
            &["cfg", "p"],
            "cfg = { keep = 3 }\n",
        ),
        (
            "cfg = { p.a = 1, x = 2, \"p\".b = 3, 'p'.c = 4 }\n",
            &["cfg", "p"],
            "cfg = { x = 2 }\n",
        ),
        (
            "cfg = { p.a.x = 1, p.b = 2, p.a.y = 3 }\n",
            &["cfg", "p", "a"],
            "cfg = { p.b = 2 }\n",
        ),
        (
            "cfg = { sub = { p.a = 1, keep = 2, p.b = 3 }, top = 4 }\n",
            &["cfg", "sub", "p"],
            "cfg = { sub = { keep = 2 }, top = 4 }\n",
        ),
        (
            "cfg = { p.a = { m = 1, n = 2 }, keep = 3, p.b = { k = 4 } }\n",
            &["cfg", "p"],
            "cfg = { keep = 3 }\n",
        ),
        (
            "cfg = { x = 1, p.only = 2 }\n",
            &["cfg", "p"],
            "cfg = { x = 1 }\n",
        ),
        (
            "cfg = {\n    # keep header\n    p.a = 1, # drop a\n    p.b = 2, # drop b\n}\n",
            &["cfg", "p"],
            "cfg = {\n    # keep header\n}\n",
        ),
        (
            "cfg = {\n    # keep header\n    x = 1, # keep x\n    p.a = 2, # drop a\n    p.b = 3 # drop b\n    # keep mid\n    ,\n}\n",
            &["cfg", "p"],
            "cfg = {\n    # keep header\n    x = 1, # keep x\n    # keep mid\n}\n",
        ),
        (
            "cfg = {\r\n\tx = 1, # keep\r\n\tp.a = 2, # drop a\r\n\tp.b = 3,\r\n}\r\n",
            &["cfg", "p"],
            "cfg = {\r\n\tx = 1, # keep\r\n}\r\n",
        ),
        (
            "cfg = { p.a = 1,\n p.b = 2 }\n",
            &["cfg", "p"],
            "cfg = {\n}\n",
        ),
    ];

    for &(input, path, expected) in cases {
        let mut doc = DocumentMut::parse(input).expect("valid inline-table case");
        let removed = doc.remove(path).expect("remove inline dotted group");
        assert!(removed.is_some(), "expected removal for {input:?}");
        assert_eq!(doc.as_str(), expected, "input: {input:?}");
        assert!(!doc.contains(path), "path still present for {input:?}");
        assert_eq!(parse(doc.as_str()), Ok(doc.as_value().clone()));
    }

    // Replacing a dotted group with a scalar removes all leaves and appends the replacement.
    let mut rep = DocumentMut::parse("cfg = { x = 1, p.a = 2, p.b = 3, y = 4 }\n").expect("valid");
    assert_eq!(rep.set(&["cfg", "p"], Value::from(99)), Ok(true));
    assert_eq!(rep.as_str(), "cfg = { x = 1, y = 4, p = 99 }\n");
    assert_eq!(parse(rep.as_str()), Ok(rep.as_value().clone()));

    // Missing dotted group is a no-op and preserves text verbatim.
    assert_eq!(rep.remove(&["cfg", "missing"]), Ok(None));
    assert_eq!(rep.as_str(), "cfg = { x = 1, y = 4, p = 99 }\n");

    // Leading-comma comment variant keeps opening newline.
    let mut lead = DocumentMut::parse("cfg = { p.a = 1 # c\n, p.b = 2 }\n").expect("valid");
    assert!(lead.remove(&["cfg", "p"]).expect("remove").is_some());
    assert_eq!(lead.as_str(), "cfg = {\n}\n");
}

#[test]
fn realistic_150_entry_manifest_edits_and_aot() {
    let mut src = String::from(concat!(
        "# top-level manifest comment\n",
        "[package]\n",
        "name = \"demo-app\"\n",
        "version = \"0.1.0\"\n",
        "edition = \"2024\"\n",
        "description = \"realistic fixture\"\n",
        "\"escaped\\\"key\\n\" = \"v1\"\n",
        "'literal-meta' = 'raw'\n",
        "\"\" = 0\n",
        "\"café\" = true\n",
        "\n[dependencies]\n",
    ));
    for i in 0..24usize {
        src.push_str(&format!(
            "dep_{i:02} = {{ version = \"0.{i}\", opt.x = {i}, features = [\"a\"], opt.y = {} }}\n",
            i + 1
        ));
    }
    src.push_str("\n[dev-dependencies]\n");
    for i in 0..10usize {
        src.push_str(&format!("dev_{i:02} = \"0.1.{i}\"\n"));
    }
    src.push_str("\n[features]\n");
    for i in 0..10usize {
        src.push_str(&format!("feat_{i:02} = []\n"));
    }
    src.push_str("\n[workspace.metadata.rune]\n");
    for i in 0..16usize {
        src.push_str(&format!("group_{i:02}.alpha = {i}\n"));
    }
    src.push_str(concat!(
        "\n[patch.crates-io]\n",
        "rune = {\n",
        "    # pin comment\n",
        "    git = \"https://example.invalid/rune\",\n",
        "    meta.a = 1, # drop\n",
        "    meta.b = 2, # drop\n",
        "}\n",
        "\n[profile.release]\n",
        "opt-level = \"s\"\n",
        "lto = \"thin\"\n",
        "codegen-units = 1\n",
        "\n[[bin]]\nname = \"one\"\npath = \"src/one.rs\"\n",
        "\n[[bin]]\nname = \"two\"\npath = \"src/two.rs\"\n",
        "\n[[bin]]\nname = \"three\"\npath = \"src/three.rs\"\n",
    ));

    let (_, spans) = parse_indexed(&src, ParseOptions::default()).expect("valid manifest");
    assert!(spans.entries.len() >= 150, "entries={}", spans.entries.len());
    assert!(spans.entries.iter().all(|e| !spans.path_starts_with(e.path, &["bin"])));
    assert_eq!(
        spans
            .sections
            .iter()
            .filter(|s| s.in_aot && spans.path_eq(s.path, &["bin"]))
            .count(),
        3
    );

    let mut doc = DocumentMut::parse(&src).expect("valid DocumentMut");
    assert_eq!(doc.set(&["package", "version"], Value::from("0.1.0")), Ok(false));
    assert_eq!(doc.as_str(), src.as_str());
    assert_eq!(doc.set(&["package", "version"], Value::from("0.2.0")), Ok(true));
    assert_eq!(
        doc.insert(&["package", "license"], Value::from("MIT")),
        Ok(None)
    );
    assert_eq!(
        doc.set_inline(
            &["dependencies", "extra"],
            Value::Table(vec![
                (String::from("version"), Value::from("1.0")),
                (String::from("default-features"), Value::from(false)),
            ])
        ),
        Ok(true)
    );
    assert!(doc.remove(&["dependencies", "dep_05", "opt"]).expect("remove opt").is_some());
    assert!(!doc.contains(&["dependencies", "dep_05", "opt"]));
    assert!(doc.as_str().contains("dep_05 = { version = \"0.5\", features = [\"a\"] }\n"));
    assert_eq!(
        doc.get(&["dependencies", "dep_05", "version"]).and_then(Value::as_str),
        Some("0.5")
    );
    assert!(doc.remove(&["patch", "crates-io", "rune", "meta"]).expect("remove meta").is_some());
    assert!(doc.as_str().contains("# pin comment"));
    assert!(doc.remove(&["dev-dependencies"]).expect("remove section").is_some());
    assert!(!doc.contains(&["dev-dependencies"]));
    assert!(doc.remove(&["workspace", "metadata", "rune", "group_03"]).expect("remove dotted").is_some());
    assert!(doc.remove(&["bin"]).expect("remove aot").is_some());
    assert!(!doc.contains(&["bin"]));
    assert_eq!(
        doc.remove(&[]).err().map(|e| e.kind),
        Some(TomlErrorKind::InvalidPath)
    );

    assert!(doc.as_str().starts_with("# top-level manifest comment\n"));
    assert_eq!(doc.get(&["package", "version"]).and_then(Value::as_str), Some("0.2.0"));
    assert_eq!(doc.get(&["package", "license"]).and_then(Value::as_str), Some("MIT"));
    assert_eq!(doc.get(&["package", "escaped\"key\n"]).and_then(Value::as_str), Some("v1"));
    assert_eq!(doc.get(&["package", ""]).and_then(Value::as_integer), Some(0));
    assert_eq!(doc.get(&["package", "café"]).and_then(Value::as_bool), Some(true));
    assert_eq!(doc.get(&["dependencies", "extra", "version"]).and_then(Value::as_str), Some("1.0"));
    assert_eq!(parse(doc.as_str()), Ok(doc.as_value().clone()));
}
