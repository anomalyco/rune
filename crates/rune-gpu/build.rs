//! Selects the active GPU API surface compiled into `rune-gpu`.
//!
//! Emits custom cfg declarations (`direct_metal`, `direct_dx12`, `direct_webgpu`, `wgpu_backend`,
//! `apple_stub`) so every target compiles cleanly with `-D warnings` and `unexpected_cfgs` enabled.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(direct_metal)");
    println!("cargo::rustc-check-cfg=cfg(direct_dx12)");
    println!("cargo::rustc-check-cfg=cfg(direct_webgpu)");
    println!("cargo::rustc-check-cfg=cfg(wgpu_backend)");
    println!("cargo::rustc-check-cfg=cfg(apple_stub)");
    println!("cargo::rerun-if-changed=build.rs");

    if std::env::var_os("CARGO_CFG_TARGET_OS").is_some_and(|v| v == "windows")
        && std::env::var_os("CARGO_FEATURE_DIRECT_DX12").is_some()
    {
        println!("cargo::rustc-cfg=direct_dx12");
    }

    let is_wasm32_unknown = std::env::var_os("CARGO_CFG_TARGET_ARCH").is_some_and(|v| v == "wasm32")
        && std::env::var_os("CARGO_CFG_TARGET_OS").is_some_and(|v| v == "unknown");
    let direct_webgpu = std::env::var_os("CARGO_FEATURE_DIRECT_WEBGPU").is_some();
    let wgpu_webgpu = std::env::var_os("CARGO_FEATURE_WGPU_WEBGPU").is_some();

    if is_wasm32_unknown && (direct_webgpu || !wgpu_webgpu) {
        println!("cargo::rustc-cfg=direct_webgpu");
    } else {
        // Keep the `wgpu` pass-through surface active by default across all platforms until
        // downstream crates finish migrating off `wgpu`.
        println!("cargo::rustc-cfg=wgpu_backend");
    }
}