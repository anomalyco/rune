//! Unit tests for `rune-media`'s crate-local precompiled SPIR-V 1.3 shader archive
//! (`video_vulkan.spv`: `video.wgsl`, `dmabuf_format`, and `grade/pass_*.wgsl`).

use super::{dmabuf_format, spv};

#[test]
fn video_spv_archive_and_table_are_valid_and_sorted() {
    let bytes = spv::LIBRARY.as_bytes();
    assert_eq!((bytes.as_ptr() as usize) % 4, 0, "video_vulkan.spv must be 4-byte aligned");
    assert_eq!(bytes.len() % 4, 0, "video_vulkan.spv length must be a multiple of 4");
    assert!(bytes.len() > 256, "video_vulkan.spv must not be empty");
    assert_eq!(spv::LIBRARY.as_words()[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
    assert_eq!(
        rune_core::blake3::hash(bytes).to_hex().as_str(),
        spv::table::ARCHIVE_BLAKE3,
        "video_vulkan.spv payload hash must match ARCHIVE_BLAKE3"
    );

    assert_eq!(
        spv::table::ENTRIES.len(),
        7,
        "expected 7 precompiled rune-media SPIR-V shaders (video + 2 dmabuf + 4 grade)"
    );
    for pair in spv::table::ENTRIES.windows(2) {
        assert!(pair[0].key < pair[1].key, "rune-media SPV ENTRIES must be strictly sorted");
    }
    for entry in spv::table::ENTRIES {
        let words = spv::LIBRARY
            .slice_entry(*entry)
            .unwrap_or_else(|| panic!("invalid rune-media SPV entry {:?}", entry.key));
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
        assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);
    }

    // Registration must be safe and idempotent on all platforms.
    spv::register_builtin_library();
    spv::register_builtin_library();
    rune_gpu::register_builtin_spv_library(spv::LIBRARY, spv::table::ENTRIES);
    for (label, wgsl) in [
        ("video.wgsl", include_str!("video.wgsl")),
        ("dmabuf ALPHA_FILL_WGSL", dmabuf_format::ALPHA_FILL_WGSL),
        ("dmabuf SWAP_RB_WGSL", dmabuf_format::SWAP_RB_WGSL),
        ("grade pass_single.wgsl", include_str!("../grade/pass_single.wgsl")),
        ("grade pass_lut.wgsl", include_str!("../grade/pass_lut.wgsl")),
        ("grade pass_dual.wgsl", include_str!("../grade/pass_dual.wgsl")),
        ("grade pass_external.wgsl", include_str!("../grade/pass_external.wgsl")),
    ] {
        assert!(
            rune_gpu::lookup_builtin_spv(wgsl).is_some(),
            "{label} must resolve via lookup_builtin_spv after registration"
        );
    }
}