// Shared crate-root re-exports so split facade integration harnesses resolve `crate::...`
// identically to `rune --lib` with zero edits to the individual test files.
//
// `runtime_shim/root.rs` is reused verbatim inside `_facade_prelude` so its explicit
// `pub use rune_host::{app, frame, input, overlay, platform, window};` and shell re-exports
// enter the test crate root via a glob and can be cleanly shadowed when a harness declares
// its own `pub mod <facade> { ... }`. It also pins `_KEEP_HOST_HOOK_BOOTSTRAPS`.

#[allow(unused_extern_crates)]
extern crate rune;

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    target_arch = "wasm32",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android")),
    ),
))]
#[allow(unused_extern_crates)]
extern crate rune_window as winit;

mod _facade_prelude {
    include!("../runtime_shim/root.rs");

    #[allow(unused_imports)]
    pub use rune_devtools::tooling::virtual_desktop as desktop;
    #[cfg(not(feature = "test-support"))]
    #[allow(unused_imports)]
    pub use rune_el::el::{
        FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest,
    };
    #[allow(unused_imports)]
    pub use rune_el::look_up;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    pub use rune_host::quit::relaunch;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    pub use rune_host::window::spec::downcast_scene_windows;
    #[allow(unused_imports)]
    pub use rune_host::{a11y_host, haptics, quit, web_image};
    #[cfg(feature = "media")]
    #[allow(unused_imports)]
    pub use rune_media_av::audio;
    #[allow(unused_imports)]
    pub use rune_runtime::runtime::{
        SceneSetup, with_scene_clock, with_scene_setup, with_scene_setup_windows,
    };
    #[allow(unused_imports)]
    pub use rune_shell::{open_path, session_lock};
}

#[allow(unused_imports, ambiguous_glob_reexports, hidden_glob_reexports)]
pub(crate) use _facade_prelude::*;

#[cfg(target_os = "macos")]
#[allow(dead_code, unused_macros, unused_imports)]
#[path = "../src/testing.rs"]
pub(crate) mod testing;
