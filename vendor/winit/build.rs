use std::env;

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
    // The script doesn't depend on our code.
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let unix = env::var_os("CARGO_CFG_UNIX").is_some();

    // Systems.
    let android_platform = target_os == "android";
    let web_platform =
        cfg_list_has("CARGO_CFG_TARGET_FAMILY", "wasm") && target_os == "unknown";
    let macos_platform = target_os == "macos";
    let ios_platform = target_os == "ios";
    let windows_platform = target_os == "windows";
    let apple = ios_platform || macos_platform;
    let free_unix = unix && !apple && !android_platform && target_os != "emscripten";
    let redox = target_os == "redox";

    // Native displays.
    let x11_platform = feature("CARGO_FEATURE_X11") && free_unix && !redox;
    let wayland_platform = feature("CARGO_FEATURE_WAYLAND") && free_unix && !redox;
    let orbital_platform = redox;

    emit("android_platform", android_platform);
    emit("web_platform", web_platform);
    emit("macos_platform", macos_platform);
    emit("ios_platform", ios_platform);
    emit("windows_platform", windows_platform);
    emit("apple", apple);
    emit("free_unix", free_unix);
    emit("redox", redox);
    emit("x11_platform", x11_platform);
    emit("wayland_platform", wayland_platform);
    emit("orbital_platform", orbital_platform);

    // Winit defined cfgs.
    println!("cargo:rustc-check-cfg=cfg(unreleased_changelogs)");
}
