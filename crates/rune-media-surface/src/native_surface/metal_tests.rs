//! Unit tests for `rune-media-surface`'s crate-local precompiled Metal shader library
//! (`video_native*.metallib`).

use super::metal;

#[test]
fn video_metallib_archives_and_table_are_valid_and_sorted() {
    for (name, bytes) in [
        (
            "video_native.metallib",
            include_bytes!("../../shaders/metal/video_native.metallib").as_slice(),
        ),
        (
            "video_native_ios.metallib",
            include_bytes!("../../shaders/metal/video_native_ios.metallib").as_slice(),
        ),
        (
            "video_native_ios_sim.metallib",
            include_bytes!("../../shaders/metal/video_native_ios_sim.metallib").as_slice(),
        ),
    ] {
        assert!(
            bytes.starts_with(b"MTLB") && bytes.len() > 1024,
            "crates/rune-media-surface/shaders/metal/{name} must be a valid Metal library binary",
        );
    }

    assert_eq!(
        metal::table::SOURCES.len(),
        1,
        "expected 1 precompiled rune-media-surface video shader"
    );
    assert_eq!(
        metal::table::FUNCTIONS.len(),
        2,
        "expected vs + fs entries for video.wgsl"
    );
    for pair in metal::table::FUNCTIONS.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "rune-media-surface FUNCTIONS must be strictly sorted by key"
        );
    }

    // Registration must be safe and idempotent on all platforms.
    metal::register_builtin_library();
    metal::register_builtin_library();
}

#[test]
fn video_metallib_target_selection_distinguishes_macos_ios_and_ios_simulator() {
    assert_eq!(metal::library_for_target("macos", ""), Some("video_native.metallib"));
    assert_eq!(metal::library_for_target("ios", ""), Some("video_native_ios.metallib"));
    assert_eq!(metal::library_for_target("ios", "sim"), Some("video_native_ios_sim.metallib"));
    assert_eq!(metal::library_for_target("linux", ""), None);
    assert_eq!(metal::library_for_target("windows", ""), None);

    #[cfg(target_os = "macos")]
    assert_eq!(
        metal::active_library(),
        include_bytes!("../../shaders/metal/video_native.metallib").as_slice(),
    );
    #[cfg(all(target_os = "ios", not(target_abi = "sim")))]
    assert_eq!(
        metal::active_library(),
        include_bytes!("../../shaders/metal/video_native_ios.metallib").as_slice(),
    );
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    assert_eq!(
        metal::active_library(),
        include_bytes!("../../shaders/metal/video_native_ios_sim.metallib").as_slice(),
    );
}
