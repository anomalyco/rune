use rune_json::Value;

use super::{DynamicFileIcons, all, file, folder, has_registered_pack, register_file_icons_json, register_into};
use crate::pack::{
    MAX_BODY_BYTES, MAX_DYNAMIC_ICONS, MAX_DYNAMIC_MAPPINGS, MAX_LEAKED_BYTES, MAX_NAME_BYTES, MAX_PACK_JSON_BYTES,
    MAX_VIEW_BOX, validate_svg_body,
};

#[test]
fn core_fallback_icons_are_always_available() {
    assert_eq!(file("unmatched-file-without-known-ext.zzz").name, "document");
    assert_eq!(folder("unmatched-folder-name", false).name, "folder");
    assert_eq!(folder("unmatched-folder-name", true).name, "folder-open");
    assert!(all().len() >= 3);
    for &icon in all() {
        assert!(icon.view > 0.0 && icon.view <= MAX_VIEW_BOX, "{} view out of range", icon.name);
        validate_svg_body(icon.name, icon.body).unwrap_or_else(|e| panic!("file icon {}: {e}", icon.name));
    }
}

#[test]
fn register_file_icons_json_maps_files_extensions_and_folders() {
    let pack = r##"{
        "icons": {
            "test-w3r5-lang": { "view": 24.0, "body": "<path d=\"M2 2h20v20H2Z\" fill=\"#ff7043\"/>" },
            "test-w3r5-spec": { "view": 24.0, "body": "<path d=\"M4 4h16v16H4Z\" fill=\"#4caf50\"/>" },
            "test-w3r5-dir": { "view": 16.0, "body": "<path d=\"M1 2h14v12H1Z\" fill=\"#42a5f5\"/>" },
            "test-w3r5-dir-open": { "view": 16.0, "body": "<path d=\"M1 3h14v11H1Z\" fill=\"#90caf9\"/>" }
        },
        "fileNames": {
            "W3R5File": "test-w3r5-lang"
        },
        "fileExtensions": {
            "w3r5": "test-w3r5-lang",
            "spec.w3r5": "test-w3r5-spec"
        },
        "folderNames": {
            "w3r5dir": ["test-w3r5-dir", "test-w3r5-dir-open"],
            ".w3r5dot": ["test-w3r5-dir", "folder-open"]
        }
    }"##;

    let added = register_file_icons_json(pack).expect("valid file icon pack registers");
    assert_eq!(added, 4);
    assert!(has_registered_pack());

    let lang = file("a/b/W3R5File");
    assert_eq!(lang.name, "test-w3r5-lang");
    assert!(std::ptr::eq(file("app.w3r5"), lang));
    // Longest dotted suffix wins over shorter suffix.
    assert_eq!(file("app.spec.w3r5").name, "test-w3r5-spec");

    assert_eq!(folder("x/w3r5dir", false).name, "test-w3r5-dir");
    assert_eq!(folder("x/w3r5dir", true).name, "test-w3r5-dir-open");
    // Leading-dot folder lookup variant and inline "folder-open" reuse.
    assert_eq!(folder("w3r5dot", false).name, "test-w3r5-dir");
    assert_eq!(folder("w3r5dot", true).name, "folder-open");

    // Idempotent re-registration does not leak, overwrite existing mappings, or change pointers.
    assert_eq!(register_file_icons_json(pack).expect("idempotent"), 0);
    let overwrite_attempt = r##"{
        "fileNames": { "w3r5file": "test-w3r5-spec" },
        "fileExtensions": { "W3R5": "test-w3r5-spec" },
        "folderNames": { "W3R5DIR": ["folder", "folder-open"] }
    }"##;
    assert_eq!(register_file_icons_json(overwrite_attempt).expect("skip existing mappings"), 0);
    assert!(std::ptr::eq(file("a/b/W3R5File"), lang));
    assert!(std::ptr::eq(file("app.w3r5"), lang));
    assert_eq!(folder("x/w3r5dir", false).name, "test-w3r5-dir");
}

#[test]
fn register_file_icons_json_rejects_malformed_and_invalid_svg_atomically() {
    assert!(register_file_icons_json("not json").is_err());
    assert!(register_file_icons_json("[]").is_err());
    assert!(register_file_icons_json(r##"{"icons": []}"##).is_err());
    assert!(register_file_icons_json(r##"{"icons": {"x": {"view": 0, "body": "<path d=\"M0 0h1\"/>"}}}"##).is_err());
    assert!(
        register_file_icons_json(r##"{"icons": {"x": {"view": 16385, "body": "<path d=\"M0 0h1\"/>"}}}"##).is_err()
    );
    assert!(register_file_icons_json(r##"{"icons": {"x": {"view": 16, "body": ""}}}"##).is_err());
    assert!(register_file_icons_json(r##"{"fileNames": {"a": "missing-icon"}}"##).is_err());
    assert!(register_file_icons_json(r##"{"folderNames": {"a": ["folder"]}}"##).is_err());
    assert!(register_file_icons_json(r##"{"folderNames": {"a": ["folder", "missing-open"]}}"##).is_err());

    // Invalid / truncated / unsafe SVG bodies must be rejected.
    for bad_body in [
        r#"<path d=\"M\"/>"#,
        r#"<path d=\"M0 0C1 2 3\"/>"#,
        r#"<path/>"#,
        r#"<g><path d=\"M0 0h1\"/>"#,
        r#"<script>x</script><path d=\"M0 0h1\"/>"#,
        r#"<use href=\"https://example.com/a.svg#x\"/>"#,
        r#"<path d=\"M0 0h1\" onload=\"x\"/>"#,
    ] {
        let json = format!(r#"{{"icons": {{"test-w3r5-bad-fi": {{"view": 16, "body": "{bad_body}"}}}}}}"#);
        assert!(register_file_icons_json(&json).is_err(), "should reject SVG body {bad_body}");
    }

    let bad_with_sibling = r##"{
        "icons": {
            "test-w3r5-atomic": { "view": 16.0, "body": "<path d=\"M0 0h1v1Z\" fill=\"#fff\"/>" }
        },
        "fileExtensions": {
            "w3r5atomic": "test-w3r5-atomic",
            "w3r5broken": "does-not-exist"
        }
    }"##;
    assert!(register_file_icons_json(bad_with_sibling).is_err());
    assert_eq!(file("sample.w3r5atomic").name, "document");
}

#[test]
fn register_file_icons_enforces_size_caps_and_idempotent_skips() {
    // Reject > MAX_PACK_JSON_BYTES before JSON parsing.
    let huge = " ".repeat(MAX_PACK_JSON_BYTES + 1);
    assert!(register_file_icons_json(&huge).is_err());

    // Reject oversized name/key (> MAX_NAME_BYTES) and oversized body (> MAX_BODY_BYTES).
    let long_key = "k".repeat(MAX_NAME_BYTES + 1);
    let long_key_json = format!(r#"{{"fileExtensions": {{"{long_key}": "document"}}}}"#);
    assert!(register_file_icons_json(&long_key_json).is_err());

    let pad = " ".repeat(MAX_BODY_BYTES);
    let long_body_json = format!(r#"{{"icons": {{"big": {{"view": 16, "body": "<path d=\"M0 0h1\"/>{pad}"}}}}}}"#);
    assert!(register_file_icons_json(&long_body_json).is_err());

    // Public API rejects a pack exceeding MAX_DYNAMIC_MAPPINGS atomically without mutating global state.
    let over_map: Vec<(String, Value)> =
        (0..=MAX_DYNAMIC_MAPPINGS).map(|i| (format!("w3r5cap{i}"), Value::String("document".to_owned()))).collect();
    let over_map_json =
        rune_json::to_string(&Value::Object(vec![("fileExtensions".to_owned(), Value::Object(over_map))])).unwrap();
    assert!(register_file_icons_json(&over_map_json).is_err());

    // Isolated registry verifies cumulative multi-call mapping, icon, and leaked-byte caps.
    let mut state = DynamicFileIcons::new();
    let m1: Vec<(String, Value)> =
        (0..1200).map(|i| (format!("isoexta{i}"), Value::String("document".to_owned()))).collect();
    let m1_json = rune_json::to_string(&Value::Object(vec![("fileExtensions".to_owned(), Value::Object(m1))])).unwrap();
    assert_eq!(register_into(&mut state, &m1_json).unwrap(), (0, 1200));
    assert_eq!(state.total_mappings(), 1200);

    // Re-registering same keys with different case adds 0 mappings (idempotent skip).
    let repeat = r#"{"fileExtensions":{"ISOEXTA0":"folder"}}"#;
    assert_eq!(register_into(&mut state, repeat).unwrap(), (0, 0));
    assert_eq!(state.extensions.get("isoexta0").unwrap().name, "document");

    // Exceeding MAX_DYNAMIC_MAPPINGS rolls back atomically.
    let m2: Vec<(String, Value)> =
        (0..900).map(|i| (format!("isoextb{i}"), Value::String("document".to_owned()))).collect();
    let m2_json = rune_json::to_string(&Value::Object(vec![("fileExtensions".to_owned(), Value::Object(m2))])).unwrap();
    assert!(register_into(&mut state, &m2_json).is_err());
    assert_eq!(state.total_mappings(), 1200);

    // Exceeding MAX_DYNAMIC_ICONS rolls back atomically.
    let many_icons: Vec<(String, Value)> = (0..=MAX_DYNAMIC_ICONS)
        .map(|i| {
            let entry = Value::Object(vec![
                ("view".to_owned(), Value::Float(16.0)),
                ("body".to_owned(), Value::String("<path d=\"M0 0h1\"/>".to_owned())),
            ]);
            (format!("iso-ic-{i}"), entry)
        })
        .collect();
    let many_icons_json =
        rune_json::to_string(&Value::Object(vec![("icons".to_owned(), Value::Object(many_icons))])).unwrap();
    assert!(register_into(&mut state, &many_icons_json).is_err());
    assert_eq!(state.icons.len(), 0);

    // Cumulative leaked-bytes cap blocks insertion exceeding MAX_LEAKED_BYTES.
    state.leaked_bytes = MAX_LEAKED_BYTES - 16;
    let one = r#"{"icons":{"iso-bytes":{"view":16.0,"body":"<path d=\"M0 0h1\"/>"}}}"#;
    assert!(register_into(&mut state, one).is_err());
    assert!(state.icons.is_empty());
}

#[cfg(not(feature = "slim-web-icons"))]
#[test]
fn full_catalog_lookup_tables_are_sorted_and_export_roundtrips() {
    assert_eq!(all().len(), 314);
    assert!(super::catalog::FILE_NAMES.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(super::catalog::EXTENSIONS.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(super::catalog::FOLDER_NAMES.windows(2).all(|w| w[0].0 < w[1].0));

    assert_eq!(file("src/main.rs").name, "rust");
    assert_eq!(file("types.d.ts").name, "typescript-def");
    assert_eq!(file("src/util/format.ts").name, "typescript");
    assert_eq!(file("package.json").name, "nodejs");
    assert_eq!(folder("src", false).name, "folder-src");
    assert_eq!(folder("src", true).name, "folder-src-open");
    assert_eq!(folder("github", false).name, "folder-github");

    let exported = super::export_extra_json();
    let parsed = rune_json::parse_owned(&exported).expect("valid exported JSON");
    assert_eq!(parsed.get("icons").and_then(Value::as_object).unwrap().len(), 311);
    assert_eq!(parsed.get("fileNames").and_then(Value::as_object).unwrap().len(), 106);
    assert_eq!(parsed.get("fileExtensions").and_then(Value::as_object).unwrap().len(), 125);
    assert_eq!(parsed.get("folderNames").and_then(Value::as_object).unwrap().len(), 174);

    // Every exported icon & mapping is already inline, so isolated registration adds (0, 0)
    // and leaves the lock-free fast path intact.
    let mut isolated = DynamicFileIcons::new();
    assert_eq!(register_into(&mut isolated, &exported).expect("skip inline catalog"), (0, 0));
    assert_eq!(isolated.icons.len(), 0);
    assert_eq!(isolated.total_mappings(), 0);
    assert_eq!(register_file_icons_json(&exported).expect("round-trip"), 0);
}

#[cfg(feature = "slim-web-icons")]
#[test]
fn slim_mode_falls_back_to_core_until_registered() {
    assert_eq!(all().len(), 3);
    assert_eq!(file("main.zig").name, "document");
    assert_eq!(folder("prisma", false).name, "folder");
    assert_eq!(folder("prisma", true).name, "folder-open");

    let pack = r##"{
        "icons": {
            "rust": { "view": 32.0, "body": "<path fill=\"#ff7043\" d=\"M4 4h24v24H4Z\"/>" }
        },
        "fileExtensions": { "rs": "rust" }
    }"##;
    assert_eq!(register_file_icons_json(pack).expect("register"), 1);
    assert_eq!(file("src/main.rs").name, "rust");
}

#[test]
fn streaming_file_parser_handles_reordered_sections_and_rejects_trailing_tokens() {
    let mut state = DynamicFileIcons::new();
    // Mappings appearing BEFORE "icons" resolve cleanly once the full object finishes streaming.
    let pack = r#"{
        "unknownSection": {"ignored": [1, 2, 3]},
        "fileExtensions": { "STRX": "document", "strx": "stream-ext-icon" },
        "folderNames": { "streamdir": ["stream-ext-icon", "folder-open"] },
        "icons": {
            "stream-ext-icon": { "body": "<path d=\"M0 0h16v16H0Z\"/>", "view": 16 }
        }
    }"#;
    assert_eq!(register_into(&mut state, pack).expect("reordered streaming pack"), (1, 2));
    assert_eq!(state.extensions.get("strx").unwrap().name, "stream-ext-icon");
    assert_eq!(state.folder_names.get("streamdir").unwrap().0.name, "stream-ext-icon");
    assert_eq!(state.folder_names.get("streamdir").unwrap().1.name, "folder-open");

    // Trailing tokens and 3-element folder arrays are rejected atomically.
    assert!(register_into(&mut state, r#"{"icons": {}} junk"#).is_err());
    assert!(register_into(&mut state, r#"{"folderNames": {"bad": ["folder", "folder-open", "extra"]}}"#).is_err());
}

#[cfg(not(feature = "slim-web-icons"))]
#[test]
fn packed_catalog_tables_match_reference_slices() {
    use super::catalog;

    assert_eq!(catalog::FILE_NAMES.len(), 106);
    assert_eq!(catalog::FILE_NAME_ICONS.len(), catalog::FILE_NAMES.len());
    assert_eq!(catalog::FILE_NAME_OFFS.len(), catalog::FILE_NAMES.len() + 1);
    assert_eq!(usize::from(*catalog::FILE_NAME_OFFS.last().unwrap()), catalog::FILE_NAME_KEYS.len());
    for (index, &(key, expected)) in catalog::FILE_NAMES.iter().enumerate() {
        assert_eq!(super::packed_key(&catalog::FILE_NAME_KEYS, &catalog::FILE_NAME_OFFS, index), Some(key));
        assert!(std::ptr::eq(catalog::ALL[usize::from(catalog::FILE_NAME_ICONS[index])], expected));
        assert!(catalog::by_file_name(key).is_some_and(|got| std::ptr::eq(got, expected)));
    }
    assert!(catalog::by_file_name("").is_none());
    assert!(catalog::by_file_name("zzz-no-such-file").is_none());

    assert_eq!(catalog::EXTENSIONS.len(), 125);
    assert_eq!(catalog::EXTENSION_ICONS.len(), catalog::EXTENSIONS.len());
    assert_eq!(catalog::EXTENSION_OFFS.len(), catalog::EXTENSIONS.len() + 1);
    assert_eq!(usize::from(*catalog::EXTENSION_OFFS.last().unwrap()), catalog::EXTENSION_KEYS.len());
    for (index, &(key, expected)) in catalog::EXTENSIONS.iter().enumerate() {
        assert_eq!(super::packed_key(&catalog::EXTENSION_KEYS, &catalog::EXTENSION_OFFS, index), Some(key));
        assert!(std::ptr::eq(catalog::ALL[usize::from(catalog::EXTENSION_ICONS[index])], expected));
        assert!(catalog::by_extension(key).is_some_and(|got| std::ptr::eq(got, expected)));
    }
    assert!(catalog::by_extension("").is_none());
    assert!(catalog::by_extension("0").is_none());
    assert!(catalog::by_extension("zzz").is_none());

    assert_eq!(catalog::FOLDER_NAMES.len(), 174);
    assert_eq!(catalog::FOLDER_NAME_ICONS.len(), catalog::FOLDER_NAMES.len());
    assert_eq!(catalog::FOLDER_NAME_OFFS.len(), catalog::FOLDER_NAMES.len() + 1);
    assert_eq!(usize::from(*catalog::FOLDER_NAME_OFFS.last().unwrap()), catalog::FOLDER_NAME_KEYS.len());
    for (index, &(key, expected_closed, expected_open)) in catalog::FOLDER_NAMES.iter().enumerate() {
        assert_eq!(super::packed_key(&catalog::FOLDER_NAME_KEYS, &catalog::FOLDER_NAME_OFFS, index), Some(key));
        let (closed_idx, open_idx) = catalog::FOLDER_NAME_ICONS[index];
        assert!(std::ptr::eq(catalog::ALL[usize::from(closed_idx)], expected_closed));
        assert!(std::ptr::eq(catalog::ALL[usize::from(open_idx)], expected_open));
        assert!(
            catalog::by_folder_name(key)
                .is_some_and(|(c, o)| std::ptr::eq(c, expected_closed) && std::ptr::eq(o, expected_open))
        );
    }
    assert!(catalog::by_folder_name("").is_none());
    assert!(catalog::by_folder_name("zzz-no-such-folder").is_none());
}
