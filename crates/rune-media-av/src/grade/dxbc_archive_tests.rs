//! Unit tests for `rune-media-av`'s precompiled color-grading DXBC SM 5.1 shader archive
//! (`grade_dx12.dxbc`: `grade/pass_*.wgsl`).

use super::dxbc_archive;
use super::shader::{PASS_DUAL_WGSL, PASS_EXTERNAL_WGSL, PASS_LUT_WGSL, PASS_SINGLE_WGSL};

#[test]
fn grade_dxbc_archive_and_table_are_valid_and_sorted() {
    let bytes = dxbc_archive::LIBRARY;
    assert!(bytes.len() > 1024, "grade_dx12.dxbc must not be empty");
    assert_eq!(&bytes[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    assert_eq!(
        rune_core::blake3::hash(bytes).to_hex().as_str(),
        dxbc_archive::table::ARCHIVE_BLAKE3,
        "grade_dx12.dxbc payload hash must match ARCHIVE_BLAKE3"
    );

    assert_eq!(
        dxbc_archive::table::ENTRIES.len(),
        14,
        "expected 14 precompiled grade DXBC SM 5.1 stage entries across 4 pass shaders"
    );
    for pair in dxbc_archive::table::ENTRIES.windows(2) {
        assert!(
            pair[0].key < pair[1].key,
            "grade DXBC ENTRIES must be strictly sorted"
        );
    }
    for entry in dxbc_archive::table::ENTRIES {
        let blob = entry
            .slice_from(bytes)
            .unwrap_or_else(|| panic!("invalid grade DXBC entry {:?}", entry.key));
        assert_eq!(&blob[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
    }

    dxbc_archive::register_builtin_library();
    dxbc_archive::register_builtin_library();
    rune_gpu::register_builtin_dxbc_library(dxbc_archive::LIBRARY, dxbc_archive::table::ENTRIES);
    for entry in dxbc_archive::table::ENTRIES {
        assert!(
            rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(entry.key).is_some(),
            "grade DXBC key {:?} must resolve after registration",
            entry.key
        );
    }
    for (label, wgsl, entry) in [
        ("pass_single.wgsl", PASS_SINGLE_WGSL, "fs_primary"),
        ("pass_lut.wgsl", PASS_LUT_WGSL, "fs_lut_tetrahedral"),
        ("pass_dual.wgsl", PASS_DUAL_WGSL, "fs_ingest"),
        ("pass_external.wgsl", PASS_EXTERNAL_WGSL, "fs_external"),
    ] {
        assert!(
            rune_gpu::lookup_builtin_dxbc(wgsl, entry).is_some(),
            "{label}::{entry} must resolve via lookup_builtin_dxbc after registration"
        );
    }
}

#[test]
fn grade_wgsl_gen_sentinels_match_sources() {
    let gen_src = include_str!("wgsl_gen.rs.inc").replace("\r\n", "\n");
    rune_gpu::register_builtin_dxbc_library(dxbc_archive::LIBRARY, dxbc_archive::table::ENTRIES);
    for (name, raw, entry) in [
        ("PASS_SINGLE_WGSL", include_str!("pass_single.wgsl"), "fs_primary"),
        ("PASS_LUT_WGSL", include_str!("pass_lut.wgsl"), "fs_lut_tetrahedral"),
        ("PASS_DUAL_WGSL", include_str!("pass_dual.wgsl"), "fs_ingest"),
        ("PASS_EXTERNAL_WGSL", include_str!("pass_external.wgsl"), "fs_external"),
    ] {
        let lf = raw.replace("\r\n", "\n");
        let hex = rune_core::blake3::hash(lf.as_bytes()).to_hex();
        let sentinel = format!("b3:{hex}");
        let needle = format!("pub(crate) const {name}: &str = \"{sentinel}\";");
        assert!(
            gen_src.contains(&needle),
            "grade/wgsl_gen.rs.inc sentinel drifted for {name}; expected {needle}"
        );
        assert!(
            rune_gpu::lookup_builtin_dxbc(&sentinel, entry).is_some(),
            "grade sentinel {name} ({sentinel}::{entry}) must resolve in grade_dx12.dxbc"
        );
    }
}
