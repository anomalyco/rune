//! Unit tests for `rune-media`'s crate-local precompiled DXBC SM 5.1 shader archive
//! (`media_dx12.dxbc`).

use super::dxbc_archive;

#[test]
fn media_dxbc_archive_and_table_are_valid_and_sorted() {
    let bytes = dxbc_archive::LIBRARY;
    assert!(bytes.len() > 1024, "media_dx12.dxbc must not be empty");
    assert_eq!(&bytes[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    assert_eq!(
        rune_core::blake3::hash(bytes).to_hex().as_str(),
        dxbc_archive::table::ARCHIVE_BLAKE3,
        "media_dx12.dxbc payload hash must match ARCHIVE_BLAKE3"
    );

    assert!(!dxbc_archive::table::ENTRIES.is_empty());
    for pair in dxbc_archive::table::ENTRIES.windows(2) {
        assert!(pair[0].key < pair[1].key, "rune-media DXBC ENTRIES must be strictly sorted");
    }
    for entry in dxbc_archive::table::ENTRIES {
        let blob = entry
            .slice_from(bytes)
            .unwrap_or_else(|| panic!("invalid rune-media DXBC entry {:?}", entry.key));
        assert_eq!(&blob[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    }

    dxbc_archive::register_builtin_library();
    dxbc_archive::register_builtin_library();
    rune_gpu::register_builtin_dxbc_library(dxbc_archive::LIBRARY, dxbc_archive::table::ENTRIES);
    assert!(
        rune_gpu::lookup_builtin_dxbc(include_str!("native_surface/video.wgsl"), "vs").is_some(),
        "video.wgsl::vs must resolve via lookup_builtin_dxbc after registration"
    );
    assert!(
        rune_gpu::lookup_builtin_dxbc(include_str!("native_surface/video.wgsl"), "fs").is_some(),
        "video.wgsl::fs must resolve via lookup_builtin_dxbc after registration"
    );
    assert!(
        rune_gpu::lookup_builtin_dxbc(include_str!("grade/pass_single.wgsl"), "fs_primary").is_some(),
        "pass_single.wgsl::fs_primary must resolve via lookup_builtin_dxbc"
    );
    assert!(
        rune_gpu::lookup_builtin_dxbc(include_str!("grade/pass_external.wgsl"), "fs_external").is_some(),
        "pass_external.wgsl::fs_external must resolve via lookup_builtin_dxbc"
    );
}