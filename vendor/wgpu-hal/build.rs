use std::env;

fn cfg_list_has(var: &str, expected: &str) -> bool {
    match env::var(var) {
        Ok(list) => list.split(',').any(|item| item == expected),
        Err(_) => false,
    }
}

fn feature(name: &str) -> bool {
    env::var(name).as_deref() == Ok("1")
}

fn emit(alias: &str, enabled: bool) {
    println!("cargo:rustc-check-cfg=cfg({alias})");
    if enabled {
        println!("cargo:rustc-cfg={alias}");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_vendor = env::var("CARGO_CFG_TARGET_VENDOR").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    let native = target_arch != "wasm32";
    let send_sync = native
        || (feature("CARGO_FEATURE_FRAGILE_SEND_SYNC_NON_ATOMIC_WASM")
            && !cfg_list_has("CARGO_CFG_TARGET_FEATURE", "atomics"));
    let gles = feature("CARGO_FEATURE_GLES");
    let webgl = target_arch == "wasm32" && target_os != "emscripten" && gles;
    let emscripten = target_os == "emscripten" && gles;
    let dx12 = target_os == "windows" && feature("CARGO_FEATURE_DX12");
    // Within the GL ES backend, use `std` and be Send + Sync only if we are using a target
    // that, among the ones where the GL ES backend is supported, has `std`.
    let gles_with_std = gles
        && (native
            || (target_vendor == "unknown" && target_os == "unknown")
            || target_os == "emscripten");
    let metal = target_vendor == "apple" && feature("CARGO_FEATURE_METAL");
    let vulkan = native && feature("CARGO_FEATURE_VULKAN");
    let drm = feature("CARGO_FEATURE_DRM")
        && matches!(
            target_os.as_str(),
            "linux" | "freebsd" | "netbsd" | "openbsd"
        );
    let any_backend = dx12 || metal || vulkan || gles;
    // Keep in sync with target.cfg() definition in Cargo.toml and cfg_alias in `wgpu` crate
    let static_dxc = target_os == "windows"
        && feature("CARGO_FEATURE_STATIC_DXC")
        && target_arch != "aarch64"
        && target_env == "msvc";
    let supports_64bit_atomics = cfg_list_has("CARGO_CFG_TARGET_HAS_ATOMIC", "64");
    let supports_ptr_atomics = cfg_list_has("CARGO_CFG_TARGET_HAS_ATOMIC", "ptr");

    emit("native", native);
    emit("send_sync", send_sync);
    emit("webgl", webgl);
    emit("Emscripten", emscripten);
    emit("dx12", dx12);
    emit("gles", gles);
    emit("gles_with_std", gles_with_std);
    emit("metal", metal);
    emit("vulkan", vulkan);
    emit("drm", drm);
    emit("any_backend", any_backend);
    emit("static_dxc", static_dxc);
    emit("supports_64bit_atomics", supports_64bit_atomics);
    emit("supports_ptr_atomics", supports_ptr_atomics);
}
