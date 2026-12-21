// Shared crate-root re-exports so split `src/runtime/` integration harnesses resolve `crate::...`
// identically to `rune --lib` with zero edits to the individual test files.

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

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune::*;
#[allow(unused_imports)]
pub use rune_core::cold;
#[allow(unused_imports)]
pub use rune_el::{flight, states};
#[allow(unused_imports)]
pub use rune_host::input::cursor;
#[allow(unused_imports)]
pub use rune_host::window::titlebar;
#[allow(unused_imports)]
pub use rune_host::{app, frame, input, overlay, platform, window};
#[allow(unused_imports)]
pub use rune_image::pixels;
#[allow(unused_imports)]
pub use rune_media_av::{recorder, video};
#[allow(unused_imports)]
pub use rune_shell::{native_menu, open_url, popup_menu, shortcuts, system_material};
