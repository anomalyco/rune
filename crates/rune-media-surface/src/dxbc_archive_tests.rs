//! Unit tests for `rune-media-surface`'s crate-local precompiled native-surface DXBC SM 5.1 shader archive
//! (`surface_dx12.dxbc`: `video.wgsl` and `dmabuf_format`).

use super::dxbc_archive;

#[test]
fn surface_dxbc_archive_and_table_are_valid_and_sorted() {
    let bytes = dxbc_archive::LIBRARY;
    assert!(bytes.len() > 1024, "surface_dx12.dxbc must not be empty");
    assert_eq!(&bytes[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    assert_eq!(
        rune_core::blake3::hash(bytes).to_hex().as_str(),
        dxbc_archive::table::ARCHIVE_BLAKE3,
        "surface_dx12.dxbc payload hash must match ARCHIVE_BLAKE3"
    );

    assert_eq!(
        dxbc_archive::table::ENTRIES.len(),
        7,
        "expected 7 precompiled surface DXBC SM 5.1 stage entries (video + 2 dmabuf)"
    );
    for pair in dxbc_archive::table::ENTRIES.windows(2) {
        assert!(pair[0].key < pair[1].key, "surface DXBC ENTRIES must be strictly sorted");
    }
    for entry in dxbc_archive::table::ENTRIES {
        let blob = entry
            .slice_from(bytes)
            .unwrap_or_else(|| panic!("invalid surface DXBC entry {:?}", entry.key));
        assert_eq!(&blob[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    }

    dxbc_archive::register_builtin_library();
    dxbc_archive::register_builtin_library();
    rune_gpu::register_builtin_dxbc_library(dxbc_archive::LIBRARY, dxbc_archive::table::ENTRIES);
    for entry in dxbc_archive::table::ENTRIES {
        assert!(
            rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(entry.key).is_some(),
            "surface DXBC key {:?} must resolve after registration",
            entry.key
        );
    }
    assert!(
        rune_gpu::lookup_builtin_dxbc(include_str!("native_surface/video.wgsl"), "vs").is_some(),
        "video.wgsl::vs must resolve via lookup_builtin_dxbc after registration"
    );
    assert!(
        rune_gpu::lookup_builtin_dxbc(include_str!("native_surface/video.wgsl"), "fs").is_some(),
        "video.wgsl::fs must resolve via lookup_builtin_dxbc after registration"
    );
}

#[test]
fn video_wgsl_gen_sentinel_matches_source_and_dxbc_hash() {
    let video = include_str!("native_surface/video.wgsl").replace("\r\n", "\n");
    let hex = rune_core::blake3::hash(video.as_bytes()).to_hex();
    let sentinel = format!("b3:{hex}");
    let gen_src = include_str!("native_surface/wgsl_gen.rs.inc").replace("\r\n", "\n");
    let needle = format!("pub(super) const WGSL: &str = \"{sentinel}\";");
    assert!(
        gen_src.contains(&needle),
        "native_surface/wgsl_gen.rs.inc sentinel drifted from video.wgsl; expected {needle}"
    );
    let dxbc_hash = include_str!("native_surface/dxbc_hash.rs");
    assert!(
        dxbc_hash.contains(&format!("\"{hex}\"")),
        "native_surface/dxbc_hash.rs drifted from video.wgsl (expected {hex})"
    );
    rune_gpu::register_builtin_dxbc_library(dxbc_archive::LIBRARY, dxbc_archive::table::ENTRIES);
    for entry in ["vs", "fs"] {
        assert!(
            rune_gpu::lookup_builtin_dxbc(&sentinel, entry).is_some(),
            "video.wgsl sentinel {sentinel}::{entry} must resolve in surface_dx12.dxbc"
        );
    }
}