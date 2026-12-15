//! Unit tests for `rune-media`'s crate-local precompiled SPIR-V 1.3 shader archive
//! (`video_vulkan.spv`).

use super::spv;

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

    assert_eq!(spv::table::ENTRIES.len(), 1, "expected 1 precompiled rune-media video SPIR-V shader");
    let words = spv::LIBRARY
        .slice_entry(spv::table::ENTRIES[0])
        .expect("video_vulkan.spv entry must be valid SPIR-V");
    assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
    assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);

    // Registration must be safe and idempotent on all platforms.
    spv::register_builtin_library();
    spv::register_builtin_library();
    rune_gpu::register_builtin_spv_library(spv::LIBRARY, spv::table::ENTRIES);
    assert!(
        rune_gpu::lookup_builtin_spv(include_str!("video.wgsl")).is_some(),
        "video.wgsl must resolve via lookup_builtin_spv after registration"
    );
}