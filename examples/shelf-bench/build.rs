//! Strips unused exported symbol tables and local symbols from macOS release binaries when
//! `hot` is disabled, reclaiming Mach-O `__LINKEDIT` size while leaving debug, test, iOS,
//! `cdylib`, and hot-reload builds untouched.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_CFG_TARGET_OS").is_some_and(|os| os == "macos")
        && std::env::var_os("PROFILE").is_some_and(|p| p == "release")
        && std::env::var_os("CARGO_FEATURE_HOT").is_none()
    {
        println!("cargo::rustc-link-arg-bins=-Wl,-no_exported_symbols");
        println!("cargo::rustc-link-arg-bins=-Wl,-x");
    }
}
