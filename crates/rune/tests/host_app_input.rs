//! Split facade integration test harness: `app`, `frame`, `input`, `el`, `memo`, `text`, and `quit`.

include!("facade_shim/root.rs");

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[allow(dead_code)]
    #[path = "test_alloc.rs"]
    pub(crate) mod test_alloc;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
pub mod runtime {
    include!("facade_shim/runtime_reexports.rs");
}

include!("facade_shim/host_app_input_1.rs");
include!("facade_shim/host_app_input_2.rs");
