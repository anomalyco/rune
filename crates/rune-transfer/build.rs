//! Emits `cfg(x11)` and `cfg(wayland_only)` for Linux/BSD clipboard and drag-out transports.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    x11_cfg();
}

/// `cfg(x11)`: a Linux or BSD build with the `x11` feature, where the native `libxcb` X11
/// clipboard and primary-selection backend is compiled in. `cfg(wayland_only)`: the same targets
/// without it, Wayland only, with the
/// primary-selection fallback on Wayland data-control (`ext_data_control_v1` / `zwlr_data_control_v1`).
fn x11_cfg() {
    println!("cargo::rustc-check-cfg=cfg(x11)");
    println!("cargo::rustc-check-cfg=cfg(wayland_only)");
    let os = std::env::var_os("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let unix = std::env::var_os("CARGO_CFG_UNIX").is_some();
    if !unix
        || ["macos", "ios", "android"]
            .iter()
            .any(|apple_or_android| os == *apple_or_android)
    {
        return;
    }
    if std::env::var_os("CARGO_FEATURE_X11").is_some() {
        println!("cargo::rustc-cfg=x11");
    } else {
        println!("cargo::rustc-cfg=wayland_only");
    }
}
