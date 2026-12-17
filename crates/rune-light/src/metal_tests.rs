//! Unit tests for `rune-light`'s crate-local precompiled Metal shader library
//! (`light_native*.metallib`).

#![forbid(unsafe_code)]

use super::metal;

#[test]
fn light_metallib_archives_and_table_are_valid_and_sorted() {
    for (name, bytes) in [
        (
            "light_native.metallib",
            include_bytes!("shaders/light_native.metallib").as_slice(),
        ),
        (
            "light_native_ios.metallib",
            include_bytes!("shaders/light_native_ios.metallib").as_slice(),
        ),
        (
            "light_native_ios_sim.metallib",
            include_bytes!("shaders/light_native_ios_sim.metallib").as_slice(),
        ),
    ] {
        assert!(
            bytes.starts_with(b"MTLB") && bytes.len() > 1024,
            "crates/rune-light/src/shaders/{name} must be a valid Metal library binary",
        );
    }

    assert_eq!(
        metal::table::SOURCES.len(),
        10,
        "expected 10 precompiled rune-light shaders"
    );
    for pair in metal::table::SOURCES.windows(2) {
        assert!(
            pair[0] < pair[1],
            "rune-light SOURCES must be strictly sorted"
        );
    }
    assert!(
        !metal::table::FUNCTIONS.is_empty(),
        "rune-light FUNCTIONS must not be empty"
    );
    for pair in metal::table::FUNCTIONS.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "rune-light FUNCTIONS must be strictly sorted by key"
        );
    }

    // Registration must be safe and idempotent on all platforms.
    metal::register_builtin_library();
    metal::register_builtin_library();
}
