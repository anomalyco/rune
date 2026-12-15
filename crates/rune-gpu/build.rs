//! Selects the active GPU API surface compiled into `rune-gpu`.
//!
//! Emits custom cfg declarations (`direct_metal`, `wgpu_backend`, `apple_stub`) so every
//! target compiles cleanly with `-D warnings` and `unexpected_cfgs` enabled.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(direct_metal)");
    println!("cargo::rustc-check-cfg=cfg(direct_dx12)");
    println!("cargo::rustc-check-cfg=cfg(wgpu_backend)");
    println!("cargo::rustc-check-cfg=cfg(apple_stub)");
    println!("cargo::rerun-if-changed=build.rs");

    if std::env::var_os("CARGO_CFG_TARGET_OS").is_some_and(|v| v == "windows")
        && std::env::var_os("CARGO_FEATURE_DIRECT_DX12").is_some()
    {
        println!("cargo::rustc-cfg=direct_dx12");
    }

    // Keep the `wgpu` pass-through surface active across all platforms until downstream
    // crates finish migrating off `wgpu`.
    println!("cargo::rustc-cfg=wgpu_backend");
}
