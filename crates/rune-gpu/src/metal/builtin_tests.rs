//! Unit tests for core `builtin_native*.metallib` sizing and extensible crate-local `.metallib`
//! registration (`builtin::register_builtin_library`).

use super::builtin;
use super::shader::source_hash;
use crate::BuiltinMetalFunction;

#[test]
fn core_metallibs_are_valid_and_macos_core_stays_under_460_kb() {
    let macos = include_bytes!("../shaders/builtin_native.metallib");
    let ios = include_bytes!("../shaders/builtin_native_ios.metallib");
    let ios_sim = include_bytes!("../shaders/builtin_native_ios_sim.metallib");

    for (name, bytes) in [
        ("builtin_native.metallib", macos.as_slice()),
        ("builtin_native_ios.metallib", ios.as_slice()),
        ("builtin_native_ios_sim.metallib", ios_sim.as_slice()),
    ] {
        assert!(
            bytes.starts_with(b"MTLB") && bytes.len() > 1024,
            "{name} must be a valid Metal library binary"
        );
    }

    // Splitting rune-fx, rune-light, rune-media, and duplicate macOS uber out of core trims
    // builtin_native.metallib from ~966 KB down to ~426 KB; lock a strict < 460 KB ceiling.
    assert!(
        macos.len() < 460 * 1024,
        "core builtin_native.metallib grew to {} bytes (ceiling: {} bytes)",
        macos.len(),
        460 * 1024,
    );
    // iOS keeps uber (classic + windfoil) since iOS ships no separate uber_native.metallib,
    // while still excluding rune-fx, rune-light, and rune-media.
    assert!(
        ios.len() < 560 * 1024 && ios_sim.len() < 560 * 1024,
        "iOS core metallibs should exclude fx/light/media (ios={}, ios_sim={})",
        ios.len(),
        ios_sim.len(),
    );
    assert!(
        !builtin::library_bytes().is_empty(),
        "active target core builtin metallib must be non-empty on Apple"
    );
}

#[test]
fn core_macos_and_ios_tables_are_sorted_unique_and_split_uber_cleanly() {
    let macos_sources = builtin::macos_source_hashes();
    let ios_sources = builtin::ios_source_hashes();
    let macos_fns = builtin::macos_functions();
    let ios_fns = builtin::ios_functions();

    assert_eq!(
        macos_sources.len(),
        22,
        "expected 22 core macOS shaders (no fx/light/media/uber)"
    );
    assert_eq!(
        ios_sources.len(),
        24,
        "expected 24 core iOS shaders (22 core + 2 uber)"
    );

    for pair in macos_sources.windows(2) {
        assert!(
            pair[0] < pair[1],
            "MACOS_SOURCES must be strictly sorted: {:?} >= {:?}",
            pair[0],
            pair[1]
        );
    }
    for pair in ios_sources.windows(2) {
        assert!(
            pair[0] < pair[1],
            "IOS_SOURCES must be strictly sorted: {:?} >= {:?}",
            pair[0],
            pair[1]
        );
    }
    for pair in macos_fns.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "MACOS_FUNCTIONS must be strictly sorted by key"
        );
    }
    for pair in ios_fns.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "IOS_FUNCTIONS must be strictly sorted by key"
        );
    }

    // Every macOS core source/function must also exist in iOS, and iOS adds only the uber entries.
    for h in macos_sources {
        assert!(
            ios_sources.binary_search(h).is_ok(),
            "core shader {h} missing from IOS_SOURCES"
        );
    }
    for f in macos_fns {
        assert!(
            ios_fns.binary_search_by(|cand| cand.0.cmp(f.0)).is_ok(),
            "core function {} missing from IOS_FUNCTIONS",
            f.0
        );
    }
    assert!(
        ios_fns.len() > macos_fns.len(),
        "IOS_FUNCTIONS ({}) must include uber stages excluded from MACOS_FUNCTIONS ({})",
        ios_fns.len(),
        macos_fns.len()
    );

    let mipmap_hash = source_hash(crate::mipmap::DOWNSAMPLE_WGSL);
    let short = builtin::short_hash(&mipmap_hash);
    assert!(
        macos_sources.binary_search(&short.as_str()).is_ok(),
        "DOWNSAMPLE_WGSL hash {short} missing from MACOS_SOURCES"
    );
}

#[test]
fn register_builtin_library_is_idempotent_and_resolves_registered_entries() {
    static DUMMY_METALLIB: &[u8] = b"MTLBdummy-test-library";
    static DUMMY_SOURCES: &[&str] = &["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"];
    static DUMMY_FUNCTIONS: &[BuiltinMetalFunction] = &[(
        "kffffffffffffffffffffffffffffffff",
        "m0000::fs_dummy",
        &[],
        [0, 0, 0],
        &[],
    )];

    let before = builtin::registered_count();
    // Empty metallib or empty function table is ignored.
    builtin::register_builtin_library(&[], DUMMY_SOURCES, DUMMY_FUNCTIONS);
    builtin::register_builtin_library(DUMMY_METALLIB, DUMMY_SOURCES, &[]);
    assert_eq!(builtin::registered_count(), before);

    builtin::register_builtin_library(DUMMY_METALLIB, DUMMY_SOURCES, DUMMY_FUNCTIONS);
    let after_first = builtin::registered_count();
    assert!(after_first >= before);

    // Registering the same static slices again must be a no-op.
    builtin::register_builtin_library(DUMMY_METALLIB, DUMMY_SOURCES, DUMMY_FUNCTIONS);
    assert_eq!(builtin::registered_count(), after_first);

    let (slot, bytes, entry) = builtin::lookup_key("kffffffffffffffffffffffffffffffff")
        .expect("registered key must resolve through lookup_key");
    assert!(
        slot >= 1,
        "registered crate-local library must occupy a non-core slot"
    );
    assert!(std::ptr::eq(bytes, DUMMY_METALLIB));
    assert_eq!(entry.1, "m0000::fs_dummy");
}
