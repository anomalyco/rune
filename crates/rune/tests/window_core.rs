//! Split facade integration test harness: `window` (excluding `host`, `surface`, `retire`, and `session_lock`).

include!("facade_shim/root.rs");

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

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/window"]
pub mod window {
    include!("facade_shim/window_uses.rs");
    include!("facade_shim/window_core_1.rs");
    include!("facade_shim/window_core_2.rs");
}
