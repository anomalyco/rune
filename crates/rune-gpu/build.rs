//! Selects the active GPU API surface compiled into `rune-gpu`.
//!
//! Emits custom cfg declarations (`direct_metal`, `wgpu_backend`, `apple_stub`) so every
//! target compiles cleanly with `-D warnings` and `unexpected_cfgs` enabled.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(direct_metal)");
    println!("cargo::rustc-check-cfg=cfg(wgpu_backend)");
    println!("cargo::rustc-check-cfg=cfg(apple_stub)");
    println!("cargo::rerun-if-changed=build.rs");

    // M2-A keeps the `wgpu` pass-through surface active unconditionally across all platforms
    // so runtime behavior is unchanged while callers migrate to `rune_gpu::*`.
    println!("cargo::rustc-cfg=wgpu_backend");
}
