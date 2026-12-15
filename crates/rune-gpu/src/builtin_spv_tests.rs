use super::{
    AlignedSpv, BuiltinSpvEntry, SPIRV_MAGIC, SPIRV_VERSION_1_3, core_archive,
    lookup_builtin_spv, lookup_builtin_spv_by_hash, lookup_builtin_spv_key,
    lookup_builtin_spv_with_constants, parse_prebuilt_blake3, register_builtin_spv_library,
    register_effects_spv_library, registered_occurrences, source_hash, spv_table, variant_key,
};

#[test]
fn core_and_effects_archives_are_word_aligned_sorted_and_valid_spirv() {
    let core = core_archive();
    assert_eq!(
        (core.as_bytes().as_ptr() as usize) % 4,
        0,
        "core SPIR-V archive must be 4-byte aligned"
    );
    assert_eq!(core.as_bytes().len() % 4, 0);
    assert_eq!(
        rune_core::blake3::hash(core.as_bytes()).to_hex().as_str(),
        spv_table::CORE_ARCHIVE_BLAKE3,
        "builtin_vulkan.spv payload hash must match CORE_ARCHIVE_BLAKE3"
    );
    assert!(!spv_table::CORE_ENTRIES.is_empty());

    for pair in spv_table::CORE_ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "CORE_ENTRIES must be strictly sorted: {:?} >= {:?}",
            pair[0].key,
            pair[1].key
        );
    }
    for entry in spv_table::CORE_ENTRIES {
        let words = core
            .slice_entry(*entry)
            .unwrap_or_else(|| panic!("invalid core SPV entry {:?}", entry.key));
        assert_eq!(words[0], SPIRV_MAGIC);
        assert_eq!(words[1], SPIRV_VERSION_1_3);
        assert_eq!(
            lookup_builtin_spv_key(entry.key),
            Some(words),
            "core entry {:?} must resolve via lookup_builtin_spv_key",
            entry.key
        );
    }

    assert_eq!(
        rune_core::blake3::hash(include_bytes!("shaders/effects_vulkan.spv"))
            .to_hex()
            .as_str(),
        spv_table::EFFECTS_ARCHIVE_BLAKE3,
        "effects_vulkan.spv payload hash must match EFFECTS_ARCHIVE_BLAKE3"
    );
    assert!(!spv_table::EFFECTS_ENTRIES.is_empty());
    for pair in spv_table::EFFECTS_ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "EFFECTS_ENTRIES must be strictly sorted: {:?} >= {:?}",
            pair[0].key,
            pair[1].key
        );
    }
    register_effects_spv_library();
    register_effects_spv_library();
    for entry in spv_table::EFFECTS_ENTRIES {
        let words = lookup_builtin_spv_key(entry.key)
            .unwrap_or_else(|| panic!("effects entry {:?} must resolve after registration", entry.key));
        assert_eq!(words[0], SPIRV_MAGIC);
        assert_eq!(words[1], SPIRV_VERSION_1_3);
    }
}

#[test]
fn mipmap_shader_resolves_via_raw_wgsl_crlf_and_b3_sentinel() {
    register_effects_spv_library();
    let wgsl = crate::mipmap::DOWNSAMPLE_WGSL;
    let words = lookup_builtin_spv(wgsl).expect("mipmap DOWNSAMPLE_WGSL must resolve");
    assert_eq!(words[0], SPIRV_MAGIC);
    assert_eq!(words[1], SPIRV_VERSION_1_3);

    // CRLF line endings must hash identically to LF.
    let crlf = wgsl.replace('\n', "\r\n");
    assert_eq!(lookup_builtin_spv(&crlf), Some(words));

    // Pre-hashed `"b3:<64-hex>"` sentinel must resolve identically without raw WGSL text.
    let hash = source_hash(wgsl);
    let sentinel = format!("b3:{}", hash.to_hex());
    assert_eq!(parse_prebuilt_blake3(&sentinel), Some(hash));
    assert_eq!(lookup_builtin_spv(&sentinel), Some(words));
    assert_eq!(lookup_builtin_spv_by_hash(&hash), Some(words));
    assert_eq!(lookup_builtin_spv_with_constants(&sentinel, &[]), Some(words));
}

#[test]
fn variant_key_sorts_constants_and_normalizes_negative_zero() {
    let hash = source_hash("fn dummy() {}");
    let a = variant_key(&hash, &[("MODE", 2.0), ("ADDITIVE", -0.0)]);
    let b = variant_key(&hash, &[("ADDITIVE", 0.0), ("MODE", 2.0)]);
    assert_eq!(a, b);
    assert!(a.ends_with("|ADDITIVE=0,MODE=2"), "unexpected variant key: {a}");
    assert_eq!(variant_key(&hash, &[]), &hash.to_hex()[..32]);
}

#[test]
fn register_builtin_spv_library_is_idempotent_and_validates_inputs() {
    static DUMMY_ARCHIVE: &AlignedSpv<[u8]> = &AlignedSpv([
        0x03, 0x02, 0x23, 0x07, // SPIR-V magic
        0x00, 0x03, 0x01, 0x00, // version 1.3
        0x00, 0x00, 0x00, 0x00, // generator
        0x01, 0x00, 0x00, 0x00, // bound
        0x00, 0x00, 0x00, 0x00, // schema
    ]);
    static DUMMY_ENTRIES: &[BuiltinSpvEntry] = &[BuiltinSpvEntry {
        key: "ffffffffffffffffffffffffffffffff",
        word_offset: 0,
        word_len: 5,
    }];
    static EMPTY_ARCHIVE: &AlignedSpv<[u8]> = &AlignedSpv([]);

    // Invalid registrations must be ignored safely.
    register_builtin_spv_library(EMPTY_ARCHIVE, DUMMY_ENTRIES);
    register_builtin_spv_library(DUMMY_ARCHIVE, &[]);
    assert_eq!(registered_occurrences(DUMMY_ARCHIVE, DUMMY_ENTRIES), 0);

    // Valid registration is idempotent and resolves the exact aligned word slice.
    register_builtin_spv_library(DUMMY_ARCHIVE, DUMMY_ENTRIES);
    register_builtin_spv_library(DUMMY_ARCHIVE, DUMMY_ENTRIES);
    assert_eq!(registered_occurrences(DUMMY_ARCHIVE, DUMMY_ENTRIES), 1);

    let words = lookup_builtin_spv_key("ffffffffffffffffffffffffffffffff")
        .expect("registered dummy SPV entry must resolve");
    assert_eq!(words, &[SPIRV_MAGIC, SPIRV_VERSION_1_3, 0, 1, 0]);
    assert!(lookup_builtin_spv("/* nonexistent shader */").is_none());
}