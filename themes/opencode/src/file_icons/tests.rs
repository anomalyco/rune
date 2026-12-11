use super::{all, file, folder, has_registered_pack, register_file_icons_json};

#[test]
fn core_fallback_icons_are_always_available() {
    assert_eq!(file("unmatched-file-without-known-ext.zzz").name, "document");
    assert_eq!(folder("unmatched-folder-name", false).name, "folder");
    assert_eq!(folder("unmatched-folder-name", true).name, "folder-open");
    assert!(all().len() >= 3);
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

    // Idempotent re-registration does not leak or change icon pointers.
    assert_eq!(register_file_icons_json(pack).expect("idempotent"), 0);
    assert!(std::ptr::eq(file("app.w3r5"), lang));
}

#[test]
fn register_file_icons_json_rejects_malformed_packs_atomically() {
    assert!(register_file_icons_json("not json").is_err());
    assert!(register_file_icons_json("[]").is_err());
    assert!(register_file_icons_json(r##"{"icons": []}"##).is_err());
    assert!(register_file_icons_json(r##"{"icons": {"x": {"view": 0, "body": "<path/>"}}}"##).is_err());
    assert!(register_file_icons_json(r##"{"icons": {"x": {"view": 16, "body": ""}}}"##).is_err());
    assert!(register_file_icons_json(r##"{"fileNames": {"a": "missing-icon"}}"##).is_err());
    assert!(register_file_icons_json(r##"{"folderNames": {"a": ["folder"]}}"##).is_err());
    assert!(register_file_icons_json(r##"{"folderNames": {"a": ["folder", "missing-open"]}}"##).is_err());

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
    let parsed: serde_json::Value = serde_json::from_str(&exported).expect("valid exported JSON");
    assert_eq!(parsed["icons"].as_object().unwrap().len(), 311);
    assert_eq!(parsed["fileNames"].as_object().unwrap().len(), 106);
    assert_eq!(parsed["fileExtensions"].as_object().unwrap().len(), 125);
    assert_eq!(parsed["folderNames"].as_object().unwrap().len(), 174);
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
