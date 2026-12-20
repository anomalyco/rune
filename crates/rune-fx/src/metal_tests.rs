//! Unit tests for `rune-fx`'s crate-local precompiled Metal shader library (`fx_native*.metallib`).

use super::metal;

#[test]
fn fx_metallib_archives_and_table_are_valid_and_sorted() {
    for (name, bytes) in [
        (
            "fx_native.metallib",
            include_bytes!("shaders/fx_native.metallib").as_slice(),
        ),
        (
            "fx_native_ios.metallib",
            include_bytes!("shaders/fx_native_ios.metallib").as_slice(),
        ),
        (
            "fx_native_ios_sim.metallib",
            include_bytes!("shaders/fx_native_ios_sim.metallib").as_slice(),
        ),
    ] {
        assert!(
            bytes.starts_with(b"MTLB") && bytes.len() > 1024,
            "crates/rune-fx/src/shaders/{name} must be a valid Metal library binary",
        );
    }

    assert_eq!(
        metal::table::SOURCES.len(),
        11,
        "expected 11 precompiled rune-fx shaders"
    );
    for pair in metal::table::SOURCES.windows(2) {
        assert!(pair[0] < pair[1], "rune-fx SOURCES must be strictly sorted");
    }
    assert!(
        !metal::table::FUNCTIONS.is_empty(),
        "rune-fx FUNCTIONS must not be empty"
    );
    for pair in metal::table::FUNCTIONS.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "rune-fx FUNCTIONS must be strictly sorted by key"
        );
    }

    // Registration must be safe and idempotent on all platforms.
    metal::register_builtin_library();
    metal::register_builtin_library();

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        #[cfg(target_os = "macos")]
        let expected = include_bytes!("shaders/fx_native.metallib").as_slice();
        #[cfg(all(target_os = "ios", not(target_abi = "sim")))]
        let expected = include_bytes!("shaders/fx_native_ios.metallib").as_slice();
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        let expected = include_bytes!("shaders/fx_native_ios_sim.metallib").as_slice();
        let first = metal::LIBRARY;
        assert_eq!(first, expected);
        assert!(std::ptr::eq(first, metal::LIBRARY));
        rune_gpu::register_builtin_metal_library(
            metal::LIBRARY,
            metal::table::SOURCES,
            metal::table::FUNCTIONS,
        );
    }
}
