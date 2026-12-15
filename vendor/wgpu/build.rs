use std::env;

fn cfg_eq(var: &str, expected: &str) -> bool {
    env::var(var).ok().as_deref() == Some(expected)
}

fn cfg_list_has(var: &str, expected: &str) -> bool {
    match env::var(var) {
        Ok(list) => list.split(',').any(|item| item == expected),
        Err(_) => false,
    }
}

fn feature(name: &str) -> bool {
    env::var_os(name).is_some()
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
    let windows = env::var_os("CARGO_CFG_WINDOWS").is_some();

    let native = target_arch != "wasm32";
    let emscripten = target_arch == "wasm32" && target_os == "emscripten";
    let web = target_arch == "wasm32" && !emscripten && feature("CARGO_FEATURE_WEB");

    let send_sync = native
        || (feature("CARGO_FEATURE_FRAGILE_SEND_SYNC_NON_ATOMIC_WASM")
            && !cfg_list_has("CARGO_CFG_TARGET_FEATURE", "atomics"));

    // Backends - keep this in sync with `wgpu-core/Cargo.toml` & docs in `wgpu/Cargo.toml`
    let webgpu = !native && !emscripten && feature("CARGO_FEATURE_WEBGPU");
    let webgl = !native && !emscripten && feature("CARGO_FEATURE_WEBGL");
    let dx12 = target_os == "windows" && feature("CARGO_FEATURE_DX12");
    let metal = target_vendor == "apple" && feature("CARGO_FEATURE_METAL");
    let vulkan = ((windows || matches!(target_os.as_str(), "linux" | "android" | "freebsd"))
        && feature("CARGO_FEATURE_VULKAN"))
        || (target_vendor == "apple" && feature("CARGO_FEATURE_VULKAN_PORTABILITY"));
    let drm = feature("CARGO_FEATURE_DRM")
        && matches!(target_os.as_str(), "linux" | "freebsd" | "netbsd" | "openbsd");
    let gles = ((windows
        || matches!(target_os.as_str(), "linux" | "android" | "freebsd")
        || emscripten)
        && feature("CARGO_FEATURE_GLES"))
        || (target_vendor == "apple" && feature("CARGO_FEATURE_ANGLE"));
    let noop = feature("CARGO_FEATURE_NOOP");

    // On non-Apple native targets (and Emscripten), wgpu_core is always enabled.
    // On Apple targets, wgpu_core is only enabled when a wgpu-core backend is enabled,
    // so `custom`-only Apple Metal builds can omit wgpu-core, wgpu-hal, and naga.
    let wgpu_core = (native && target_vendor != "apple")
        || emscripten
        || webgl
        || dx12
        || metal
        || vulkan
        || gles
        || noop;

    // This alias is _only_ if _we_ need naga in the wrapper. wgpu-core provides
    // its own re-export of naga, which can be used in other situations
    let naga = feature("CARGO_FEATURE_NAGA_IR")
        || feature("CARGO_FEATURE_SPIRV")
        || feature("CARGO_FEATURE_GLSL");
    // Keep in sync with target.cfg() definition in wgpu-hal/Cargo.toml and cfg_alias in `wgpu-hal` crate
    let static_dxc = target_os == "windows"
        && feature("CARGO_FEATURE_STATIC_DXC")
        && target_arch != "aarch64"
        && target_env == "msvc";
    let supports_64bit_atomics = cfg_list_has("CARGO_CFG_TARGET_HAS_ATOMIC", "64");
    let custom = feature("CARGO_FEATURE_CUSTOM");
    let std = feature("CARGO_FEATURE_STD") || send_sync || cfg_eq("CARGO_CFG_PANIC", "unwind");
    let no_std = !std;

    emit("native", native);
    emit("Emscripten", emscripten);
    emit("web", web);
    emit("send_sync", send_sync);
    emit("webgpu", webgpu);
    emit("webgl", webgl);
    emit("dx12", dx12);
    emit("metal", metal);
    emit("vulkan", vulkan);
    emit("drm", drm);
    emit("gles", gles);
    emit("noop", noop);
    emit("wgpu_core", wgpu_core);
    emit("naga", naga);
    emit("static_dxc", static_dxc);
    emit("supports_64bit_atomics", supports_64bit_atomics);
    emit("custom", custom);
    emit("std", std);
    emit("no_std", no_std);
}
