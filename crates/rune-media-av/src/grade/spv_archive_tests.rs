//! Unit tests for `rune-media-av`'s precompiled color-grading SPIR-V 1.3 shader archive
//! (`grade_vulkan.spv`: `grade/pass_*.wgsl`).

use super::shader::{PASS_DUAL_WGSL, PASS_EXTERNAL_WGSL, PASS_LUT_WGSL, PASS_SINGLE_WGSL};
use super::spv_archive;

#[test]
fn grade_spv_archive_and_table_are_valid_and_sorted() {
    let bytes = spv_archive::LIBRARY.as_bytes();
    assert_eq!(
        bytes.as_ptr().addr() % 4,
        0,
        "grade_vulkan.spv must be 4-byte aligned"
    );
    assert_eq!(
        bytes.len() % 4,
        0,
        "grade_vulkan.spv length must be a multiple of 4"
    );
    assert!(bytes.len() > 256, "grade_vulkan.spv must not be empty");
    assert_eq!(
        spv_archive::LIBRARY.as_words()[0],
        rune_gpu::builtin_spv::SPIRV_MAGIC
    );
    assert_eq!(
        rune_core::blake3::hash(bytes).to_hex().as_str(),
        spv_archive::table::ARCHIVE_BLAKE3,
        "grade_vulkan.spv payload hash must match ARCHIVE_BLAKE3"
    );

    assert_eq!(
        spv_archive::table::ENTRIES.len(),
        4,
        "expected 4 precompiled grade SPIR-V shaders (pass_single, pass_lut, pass_dual, pass_external)"
    );
    for pair in spv_archive::table::ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "grade SPV ENTRIES must be strictly sorted"
        );
    }
    for entry in spv_archive::table::ENTRIES {
        let words = spv_archive::LIBRARY
            .slice_entry(*entry)
            .unwrap_or_else(|| panic!("invalid grade SPV entry {:?}", entry.key));
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
        assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);
    }

    // Registration must be safe and idempotent on all platforms.
    spv_archive::register_builtin_library();
    spv_archive::register_builtin_library();
    rune_gpu::register_builtin_spv_library(spv_archive::LIBRARY, spv_archive::table::ENTRIES);
    for (label, wgsl) in [
        ("grade pass_single.wgsl", PASS_SINGLE_WGSL),
        ("grade pass_lut.wgsl", PASS_LUT_WGSL),
        ("grade pass_dual.wgsl", PASS_DUAL_WGSL),
        ("grade pass_external.wgsl", PASS_EXTERNAL_WGSL),
    ] {
        assert!(
            rune_gpu::lookup_builtin_spv(wgsl).is_some(),
            "{label} must resolve via lookup_builtin_spv after registration"
        );
    }
}
