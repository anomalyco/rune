use super::{
    BuiltinDxbcEntry, DXBC_MAGIC, DXBC_MIN_LEN, archive_blake3_hex, flat_archive,
    lookup_builtin_dxbc, lookup_builtin_dxbc_by_hash, lookup_builtin_dxbc_key,
    lookup_builtin_dxbc_with_constants, register_builtin_dxbc_library,
    register_effects_dxbc_library, register_uber_dxbc_library, registered_occurrences, stage_key,
    table,
};
use crate::shader_hash::source_hash;

#[test]
fn flat_uber_and_effects_dxbc_archives_are_sorted_and_valid() {
    let flat = flat_archive();
    assert!(flat.len() >= DXBC_MIN_LEN);
    assert_eq!(&flat[..4], DXBC_MAGIC);
    assert!(
        flat.len() <= 20 * 1024,
        "builtin_flat_dx12.dxbc must stay lean (actual: {} bytes)",
        flat.len()
    );
    assert_eq!(
        archive_blake3_hex(flat).as_str(),
        table::FLAT_ARCHIVE_BLAKE3,
        "builtin_flat_dx12.dxbc payload hash must match FLAT_ARCHIVE_BLAKE3"
    );
    assert_eq!(table::FLAT_ENTRIES.len(), 4, "expected rect_fast + glyph_compact_unfaded vs/fs");

    for pair in table::FLAT_ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "FLAT_ENTRIES must be strictly sorted: {:?} >= {:?}",
            pair[0].key,
            pair[1].key
        );
    }
    for entry in table::FLAT_ENTRIES {
        let blob = entry
            .slice_from(flat)
            .unwrap_or_else(|| panic!("invalid flat DXBC entry {:?}", entry.key));
        assert!(blob.len() >= DXBC_MIN_LEN);
        assert_eq!(&blob[..4], DXBC_MAGIC);
        assert_eq!(
            lookup_builtin_dxbc_key(entry.key),
            Some(blob),
            "flat entry {:?} must resolve via lookup_builtin_dxbc_key without registering uber",
            entry.key
        );
    }

    let uber = include_bytes!("../shaders/uber_dx12.dxbc").as_slice();
    assert_eq!(
        archive_blake3_hex(uber).as_str(),
        table::UBER_ARCHIVE_BLAKE3,
        "uber_dx12.dxbc payload hash must match UBER_ARCHIVE_BLAKE3"
    );
    assert!(!table::UBER_ENTRIES.is_empty());
    for pair in table::UBER_ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "UBER_ENTRIES must be strictly sorted: {:?} >= {:?}",
            pair[0].key,
            pair[1].key
        );
    }
    for entry in table::UBER_ENTRIES {
        assert!(
            table::FLAT_ENTRIES.binary_search_by(|e| e.key.cmp(entry.key)).is_err(),
            "uber entry {:?} must not duplicate FLAT_ENTRIES",
            entry.key
        );
    }
    register_uber_dxbc_library();
    register_uber_dxbc_library();
    for entry in table::UBER_ENTRIES {
        let blob = lookup_builtin_dxbc_key(entry.key)
            .unwrap_or_else(|| panic!("uber entry {:?} must resolve after registration", entry.key));
        assert_eq!(&blob[..4], DXBC_MAGIC);
    }

    let effects = include_bytes!("../shaders/effects_dx12.dxbc").as_slice();
    assert_eq!(
        archive_blake3_hex(effects).as_str(),
        table::EFFECTS_ARCHIVE_BLAKE3,
        "effects_dx12.dxbc payload hash must match EFFECTS_ARCHIVE_BLAKE3"
    );
    assert!(!table::EFFECTS_ENTRIES.is_empty());
    for pair in table::EFFECTS_ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "EFFECTS_ENTRIES must be strictly sorted: {:?} >= {:?}",
            pair[0].key,
            pair[1].key
        );
    }
    register_effects_dxbc_library();
    register_effects_dxbc_library();
    for entry in table::EFFECTS_ENTRIES {
        let blob = lookup_builtin_dxbc_key(entry.key)
            .unwrap_or_else(|| panic!("effects entry {:?} must resolve after registration", entry.key));
        assert_eq!(&blob[..4], DXBC_MAGIC);
    }
}

#[test]
fn mipmap_dxbc_resolves_via_raw_wgsl_crlf_and_b3_sentinel() {
    register_effects_dxbc_library();
    let wgsl = crate::mipmap::DOWNSAMPLE_WGSL;
    for entry in ["vs_main", "fs_main"] {
        let blob = lookup_builtin_dxbc(wgsl, entry)
            .unwrap_or_else(|| panic!("mipmap DOWNSAMPLE_WGSL::{entry} must resolve"));
        assert_eq!(&blob[..4], DXBC_MAGIC);

        let crlf = wgsl.replace('\n', "\r\n");
        assert_eq!(lookup_builtin_dxbc(&crlf, entry), Some(blob));

        let hash = source_hash(wgsl);
        let sentinel = format!("b3:{}", hash.to_hex());
        assert_eq!(lookup_builtin_dxbc(&sentinel, entry), Some(blob));
        assert_eq!(lookup_builtin_dxbc_by_hash(&hash, entry), Some(blob));
        assert_eq!(lookup_builtin_dxbc_with_constants(&sentinel, entry, &[]), Some(blob));
    }
}

#[test]
fn stage_key_formats_constants_and_entry_point() {
    let hash = source_hash("fn dummy() {}");
    let a = stage_key(&hash, &[("MODE", 2.0), ("ADDITIVE", -0.0)], "fs");
    let b = stage_key(&hash, &[("ADDITIVE", 0.0), ("MODE", 2.0)], "fs");
    assert_eq!(a, b);
    assert!(a.ends_with("|ADDITIVE=0,MODE=2:fs"), "unexpected stage key: {a}");
    assert_eq!(stage_key(&hash, &[], "vs"), format!("{}:vs", &hash.to_hex()[..32]));
}

#[test]
fn register_builtin_dxbc_library_is_idempotent_and_validates_inputs() {
    static DUMMY_ARCHIVE: &[u8] = &[
        b'D', b'X', b'B', b'C', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 1, 0, 0, 0, 32, 0, 0, 0, 0, 0, 0, 0,
    ];
    static DUMMY_ENTRIES: &[BuiltinDxbcEntry] = &[BuiltinDxbcEntry {
        key: "ffffffffffffffffffffffffffffffff:main",
        byte_offset: 0,
        byte_len: 32,
    }];

    register_builtin_dxbc_library(&[], DUMMY_ENTRIES);
    register_builtin_dxbc_library(DUMMY_ARCHIVE, &[]);
    assert_eq!(registered_occurrences(DUMMY_ARCHIVE, DUMMY_ENTRIES), 0);

    register_builtin_dxbc_library(DUMMY_ARCHIVE, DUMMY_ENTRIES);
    register_builtin_dxbc_library(DUMMY_ARCHIVE, DUMMY_ENTRIES);
    assert_eq!(registered_occurrences(DUMMY_ARCHIVE, DUMMY_ENTRIES), 1);

    let blob = lookup_builtin_dxbc_key("ffffffffffffffffffffffffffffffff:main")
        .expect("registered dummy DXBC entry must resolve");
    assert_eq!(blob, DUMMY_ARCHIVE);
    assert!(lookup_builtin_dxbc("/* nonexistent shader */", "main").is_none());
}

#[test]
fn layer_blur_dxbc_specialization_constants_resolve_distinct_blobs() {
    register_effects_dxbc_library();
    let lb = include_str!("../../../rune-render-fx/src/shaders/layer_blur.wgsl");
    let def_fs = lookup_builtin_dxbc_with_constants(lb, "fs", &[])
        .expect("layer_blur default fs DXBC must resolve");
    let mode2_add_fs =
        lookup_builtin_dxbc_with_constants(lb, "fs", &[("MODE", 2.0), ("ADDITIVE", 1.0)])
            .expect("layer_blur MODE=2,ADDITIVE=1 fs DXBC must resolve");
    let mode3_fs =
        lookup_builtin_dxbc_with_constants(lb, "fs", &[("MODE", 3.0), ("ADDITIVE", 0.0)])
            .expect("layer_blur MODE=3,ADDITIVE=0 fs DXBC must resolve");
    assert_eq!(&def_fs[..4], DXBC_MAGIC);
    assert_eq!(&mode2_add_fs[..4], DXBC_MAGIC);
    assert_eq!(&mode3_fs[..4], DXBC_MAGIC);
    assert_ne!(def_fs, mode2_add_fs, "specialized DXBC must differ from default");
    assert_ne!(mode2_add_fs, mode3_fs, "distinct override variants must yield distinct DXBC");
}