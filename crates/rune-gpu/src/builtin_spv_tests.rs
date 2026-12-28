use super::{
    AlignedSpv, BuiltinSpvEntry, SPIRV_MAGIC, SPIRV_VERSION_1_3, flat_archive,
    lookup_builtin_spv, lookup_builtin_spv_by_hash, lookup_builtin_spv_key,
    lookup_builtin_spv_with_constants, parse_prebuilt_blake3, register_builtin_spv_library,
    register_effects_spv_library, register_uber_spv_library, registered_occurrences, source_hash,
    spv_table, variant_key,
};

#[test]
fn flat_uber_and_effects_archives_are_word_aligned_sorted_and_valid_spirv() {
    let flat = flat_archive();
    assert_eq!(
        (flat.as_bytes().as_ptr() as usize) % 4,
        0,
        "flat SPIR-V archive must be 4-byte aligned"
    );
    assert_eq!(flat.as_bytes().len() % 4, 0);
    assert!(
        flat.as_bytes().len() <= 24 * 1024,
        "builtin_flat_vulkan.spv must stay lean (actual: {} bytes)",
        flat.as_bytes().len()
    );
    assert_eq!(
        rune_core::blake3::hash(flat.as_bytes()).to_hex().as_str(),
        spv_table::FLAT_ARCHIVE_BLAKE3,
        "builtin_flat_vulkan.spv payload hash must match FLAT_ARCHIVE_BLAKE3"
    );
    assert_eq!(spv_table::FLAT_ENTRIES.len(), 2, "expected rect_fast + glyph_compact_unfaded");

    for pair in spv_table::FLAT_ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "FLAT_ENTRIES must be strictly sorted: {:?} >= {:?}",
            pair[0].key,
            pair[1].key
        );
    }
    for entry in spv_table::FLAT_ENTRIES {
        let words = flat
            .slice_entry(*entry)
            .unwrap_or_else(|| panic!("invalid flat SPV entry {:?}", entry.key));
        assert_eq!(words[0], SPIRV_MAGIC);
        assert_eq!(words[1], SPIRV_VERSION_1_3);
        assert_eq!(
            lookup_builtin_spv_key(entry.key),
            Some(words),
            "flat entry {:?} must resolve via lookup_builtin_spv_key without registering uber",
            entry.key
        );
    }

    assert_eq!(
        rune_core::blake3::hash(include_bytes!("shaders/uber_vulkan.spv"))
            .to_hex()
            .as_str(),
        spv_table::UBER_ARCHIVE_BLAKE3,
        "uber_vulkan.spv payload hash must match UBER_ARCHIVE_BLAKE3"
    );
    assert!(!spv_table::UBER_ENTRIES.is_empty());
    for pair in spv_table::UBER_ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "UBER_ENTRIES must be strictly sorted: {:?} >= {:?}",
            pair[0].key,
            pair[1].key
        );
    }
    for entry in spv_table::UBER_ENTRIES {
        assert!(
            spv_table::FLAT_ENTRIES.binary_search_by(|e| e.key.cmp(entry.key)).is_err(),
            "uber entry {:?} must not duplicate FLAT_ENTRIES",
            entry.key
        );
    }
    register_uber_spv_library();
    register_uber_spv_library();
    for entry in spv_table::UBER_ENTRIES {
        let words = lookup_builtin_spv_key(entry.key)
            .unwrap_or_else(|| panic!("uber entry {:?} must resolve after registration", entry.key));
        assert_eq!(words[0], SPIRV_MAGIC);
        assert_eq!(words[1], SPIRV_VERSION_1_3);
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

#[test]
fn aligned_spv_odd_lengths_bare_cr_hashes_and_duplicate_override_keys_are_safe() {
    let empty: &AlignedSpv<[u8]> = &AlignedSpv([]);
    let one: &AlignedSpv<[u8]> = &AlignedSpv([0x01]);
    let two: &AlignedSpv<[u8]> = &AlignedSpv([0x01, 0x02]);
    let three: &AlignedSpv<[u8]> = &AlignedSpv([0x01, 0x02, 0x03]);
    let five: &AlignedSpv<[u8]> = &AlignedSpv([0x03, 0x02, 0x23, 0x07, 0xff]);
    assert!(empty.as_words().is_empty());
    assert!(one.as_words().is_empty());
    assert!(two.as_words().is_empty());
    assert!(three.as_words().is_empty());
    assert!(five.as_words().is_empty());

    let one_word: &AlignedSpv<[u8]> = &AlignedSpv([0x03, 0x02, 0x23, 0x07]);
    #[cfg(target_endian = "little")]
    assert_eq!(one_word.as_words(), &[SPIRV_MAGIC]);
    #[cfg(target_endian = "big")]
    assert!(one_word.as_words().is_empty());

    // Bare CR, CRLF, and mixed line endings must all hash identically to LF.
    let lf = source_hash("fn a() {}\nfn b() {}\n");
    assert_eq!(source_hash("fn a() {}\r\nfn b() {}\r\n"), lf);
    assert_eq!(source_hash("fn a() {}\rfn b() {}\r"), lf);
    assert_eq!(source_hash("fn a() {}\r\nfn b() {}\r"), lf);
    assert_eq!(source_hash("\r\r\n\n\r"), source_hash("\n\n\n\n"));
    assert_eq!(source_hash("\ra\rb"), source_hash("\na\nb"));
    assert_eq!(source_hash("a\n\rb"), source_hash("a\n\nb"));

    // Duplicate override keys keep the last value (highest index) and normalize -0.0 to 0.0.
    let dup = variant_key(
        &lf,
        &[("MODE", 1.0), ("ADDITIVE", 1.0), ("MODE", 3.0), ("ADDITIVE", -0.0), ("MODE", 2.0)],
    );
    let canon = variant_key(&lf, &[("ADDITIVE", 0.0), ("MODE", 2.0)]);
    assert_eq!(dup, canon);
    assert!(dup.ends_with("|ADDITIVE=0,MODE=2"), "unexpected duplicate-key variant: {dup}");
    let neg_zero_last = variant_key(&lf, &[("K", 5.0), ("K", -0.0)]);
    assert!(neg_zero_last.ends_with("|K=0"), "unexpected -0.0 last variant: {neg_zero_last}");
}

#[test]
fn builtin_archives_omit_injected_image_load_queries_and_point_size() {
    const OP_CAPABILITY: u16 = 17;
    const OP_DECORATE: u16 = 71;
    const OP_IMAGE_QUERY_SIZE_LOD: u16 = 103;
    const OP_IMAGE_QUERY_LEVELS: u16 = 106;
    const CAP_IMAGE_QUERY: u32 = 50;
    const DEC_BUILTIN: u32 = 11;
    const BUILTIN_POINT_SIZE: u32 = 1;

    register_uber_spv_library();
    register_effects_spv_library();

    let buckets: &[(&str, &[BuiltinSpvEntry], bool)] = &[
        ("flat", spv_table::FLAT_ENTRIES, true),
        ("uber", spv_table::UBER_ENTRIES, false),
        ("effects", spv_table::EFFECTS_ENTRIES, false),
    ];
    for &(bucket, entries, forbid_image_query) in buckets {
        for entry in entries {
            let words = lookup_builtin_spv_key(entry.key)
                .unwrap_or_else(|| panic!("{bucket} entry {:?} must resolve", entry.key));
            let mut pos = 5;
            while pos < words.len() {
                let head = words[pos];
                let wc = (head >> 16) as usize;
                let op = (head & 0xFFFF) as u16;
                assert!(
                    wc > 0 && pos + wc <= words.len(),
                    "{bucket} entry {:?}: malformed SPIR-V instruction at word {pos}",
                    entry.key
                );
                assert_ne!(
                    op, OP_IMAGE_QUERY_LEVELS,
                    "{bucket} entry {:?} must not contain injected OpImageQueryLevels",
                    entry.key
                );
                if op == OP_DECORATE && wc >= 4 && words[pos + 2] == DEC_BUILTIN {
                    assert_ne!(
                        words[pos + 3],
                        BUILTIN_POINT_SIZE,
                        "{bucket} entry {:?} must not emit unused BuiltIn PointSize",
                        entry.key
                    );
                }
                if forbid_image_query {
                    assert_ne!(
                        op, OP_IMAGE_QUERY_SIZE_LOD,
                        "{bucket} entry {:?} must not contain OpImageQuerySizeLod",
                        entry.key
                    );
                    if op == OP_CAPABILITY && wc >= 2 {
                        assert_ne!(
                            words[pos + 1],
                            CAP_IMAGE_QUERY,
                            "{bucket} entry {:?} must not require ImageQuery capability",
                            entry.key
                        );
                    }
                }
                pos += wc;
            }
        }
    }
}
