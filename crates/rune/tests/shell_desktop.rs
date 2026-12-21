//! Split facade integration test harness: desktop shell and OS-integration facades.

include!("facade_shim/root.rs");

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/platform"]
pub mod platform {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::platform::*;
    #[doc(hidden)]
    #[path = "."]
    pub mod wayland {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::platform::wayland::*;
        #[allow(dead_code, unsafe_code)]
        #[path = "wayland/wire_test_support.rs"]
        pub(crate) mod wire_test_support;
    }
}

include!("facade_shim/shell_desktop_1.rs");
include!("facade_shim/shell_desktop_2.rs");
include!("facade_shim/shell_desktop_3.rs");
