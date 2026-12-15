//! Selects the active GPU API surface compiled into `rune-gpu`.
//!
//! Default builds route straight to zero-vtable concrete `exports`:
//! - Apple (`macos` / `ios` with `metal-backend`): `direct_metal` (`metal::exports`)
//! - Windows: `direct_dx12` (`dx12::exports`)
//! - Linux / Android: `direct_vulkan` (`vulkan::exports`)
//! - `wasm32-unknown-unknown` (non-`webgl`): `direct_webgpu` (`webgpu::exports`)
//! - `wasm32-wasip2`, `test-gpu-noop`, and headless targets: `direct_noop` (`noop::exports`)
//! - Opt-in `wasm32-unknown-unknown` + `webgl`: `wgpu_backend` (`wgpu_backend.rs`, deleted in M2-G2)

fn main() {
    println!("cargo::rustc-check-cfg=cfg(direct_metal)");
    println!("cargo::rustc-check-cfg=cfg(direct_dx12)");
    println!("cargo::rustc-check-cfg=cfg(direct_vulkan)");
    println!("cargo::rustc-check-cfg=cfg(direct_webgpu)");
    println!("cargo::rustc-check-cfg=cfg(direct_noop)");
    println!("cargo::rustc-check-cfg=cfg(wgpu_backend)");
    println!("cargo::rustc-check-cfg=cfg(apple_stub)");
    println!("cargo::rerun-if-changed=build.rs");

    let target_os = std::env::var_os("CARGO_CFG_TARGET_OS");
    let target_vendor = std::env::var_os("CARGO_CFG_TARGET_VENDOR");
    let target_arch = std::env::var_os("CARGO_CFG_TARGET_ARCH");

    let is_wasm32_unknown = target_arch.as_deref().is_some_and(|v| v == "wasm32")
        && target_os.as_deref().is_some_and(|v| v == "unknown");
    let has_webgl = std::env::var_os("CARGO_FEATURE_WEBGL").is_some();
    let has_test_gpu_noop = std::env::var_os("CARGO_FEATURE_TEST_GPU_NOOP").is_some();
    let has_metal_backend = std::env::var_os("CARGO_FEATURE_METAL_BACKEND").is_some();
    let has_wgpu_metal_fallback = std::env::var_os("CARGO_FEATURE_WGPU_METAL_FALLBACK").is_some();

    if is_wasm32_unknown {
        if has_webgl {
            println!("cargo::rustc-cfg=wgpu_backend");
        } else {
            println!("cargo::rustc-cfg=direct_webgpu");
        }
    } else if has_test_gpu_noop {
        println!("cargo::rustc-cfg=direct_noop");
    } else if target_vendor.as_deref().is_some_and(|v| v == "apple") {
        if has_metal_backend {
            println!("cargo::rustc-cfg=direct_metal");
        } else if has_wgpu_metal_fallback {
            println!("cargo::rustc-cfg=wgpu_backend");
        } else {
            println!("cargo::rustc-cfg=direct_noop");
        }
    } else if target_os.as_deref().is_some_and(|v| v == "windows") {
        println!("cargo::rustc-cfg=direct_dx12");
    } else if target_os
        .as_deref()
        .is_some_and(|v| v == "linux" || v == "android")
    {
        println!("cargo::rustc-cfg=direct_vulkan");
    } else {
        println!("cargo::rustc-cfg=direct_noop");
    }
}