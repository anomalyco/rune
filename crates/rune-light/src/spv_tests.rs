//! Unit tests for `rune-light`'s crate-local precompiled SPIR-V 1.3 shader archive
//! (`light_vulkan.spv`).

#![forbid(unsafe_code)]

use super::spv;

#[test]
fn light_spv_archive_and_table_are_valid_and_sorted() {
    let bytes = spv::LIBRARY.as_bytes();
    assert_eq!((bytes.as_ptr() as usize) % 4, 0, "light_vulkan.spv must be 4-byte aligned");
    assert_eq!(bytes.len() % 4, 0, "light_vulkan.spv length must be a multiple of 4");
    assert!(bytes.len() > 1024, "light_vulkan.spv must not be empty");
    assert_eq!(spv::LIBRARY.as_words()[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
    assert_eq!(
        rune_core::blake3::hash(bytes).to_hex().as_str(),
        spv::table::ARCHIVE_BLAKE3,
        "light_vulkan.spv payload hash must match ARCHIVE_BLAKE3"
    );

    assert_eq!(spv::table::ENTRIES.len(), 10, "expected 10 precompiled rune-light SPIR-V shaders");
    for pair in spv::table::ENTRIES.windows(2) {
        assert!(pair[0].key < pair[1].key, "rune-light SPV ENTRIES must be strictly sorted");
    }
    for entry in spv::table::ENTRIES {
        let words = spv::LIBRARY
            .slice_entry(*entry)
            .unwrap_or_else(|| panic!("invalid rune-light SPV entry {:?}", entry.key));
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
        assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);
    }

    // Registration must be safe and idempotent on all platforms.
    spv::register_builtin_library();
    spv::register_builtin_library();
    rune_gpu::register_builtin_spv_library(spv::LIBRARY, spv::table::ENTRIES);
    for entry in spv::table::ENTRIES {
        assert!(rune_gpu::builtin_spv::lookup_builtin_spv_key(entry.key).is_some());
    }
}