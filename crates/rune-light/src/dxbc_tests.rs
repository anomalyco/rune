//! Unit tests for `rune-light`'s crate-local precompiled DXBC SM 5.1 shader archive
//! (`light_dx12.dxbc`).

#![forbid(unsafe_code)]

use super::dxbc;

#[test]
fn light_dxbc_archive_and_table_are_valid_and_sorted() {
    let bytes = dxbc::LIBRARY;
    assert!(bytes.len() > 1024, "light_dx12.dxbc must not be empty");
    assert_eq!(&bytes[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    assert_eq!(
        rune_core::blake3::hash(bytes).to_hex().as_str(),
        dxbc::table::ARCHIVE_BLAKE3,
        "light_dx12.dxbc payload hash must match ARCHIVE_BLAKE3"
    );

    assert!(!dxbc::table::ENTRIES.is_empty());
    for pair in dxbc::table::ENTRIES.windows(2) {
        assert!(pair[0].key < pair[1].key, "rune-light DXBC ENTRIES must be strictly sorted");
    }
    for entry in dxbc::table::ENTRIES {
        let blob = entry
            .slice_from(bytes)
            .unwrap_or_else(|| panic!("invalid rune-light DXBC entry {:?}", entry.key));
        assert_eq!(&blob[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    }

    dxbc::register_builtin_library();
    dxbc::register_builtin_library();
    rune_gpu::register_builtin_dxbc_library(dxbc::LIBRARY, dxbc::table::ENTRIES);
    for entry in dxbc::table::ENTRIES {
        assert!(rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(entry.key).is_some());
    }
}