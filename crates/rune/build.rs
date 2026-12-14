//! Emits build-time target cfgs (`desktop_embed`, `x11` / `wayland_only`), `RUNE_BUILD_REV`,
//! and macOS release binary `__LINKEDIT` strip flags.
//!
//! Built-in WGSL shader minification, assembly, and DXBC/metallib hash verification live in
//! `crates/rune-render/build.rs`; WGSL ABI constants live in `crates/rune-paint/build.rs`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    rune_build_rev();
    rune_dylib_abi_fingerprint();
    x11_cfg();
    desktop_embed_cfg();
    apple_linkedit_strip();
}

fn env(key: &str) -> OsString {
    std::env::var_os(key).unwrap_or_default()
}

/// Emits `RUNE_BUILD_REV` so `inspect_socket` `hello` reports the server's Rune git revision
/// across local checkouts, worktrees, and Cargo git-pinned dependencies.
fn rune_build_rev() {
    println!("cargo::rerun-if-env-changed=RUNE_BUILD_REV");
    if let Some(rev) = std::env::var_os("RUNE_BUILD_REV")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        println!("cargo::rustc-env=RUNE_BUILD_REV={rev}");
        return;
    }

    println!("cargo::rerun-if-env-changed=RUNE_TRACK_GIT_HEAD");
    println!("cargo::rerun-if-env-changed=CI");
    let track_git_head = std::env::var_os("RUNE_TRACK_GIT_HEAD").is_some_and(|v| v == "1")
        || std::env::var_os("CI").is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
        || env("PROFILE") == "release";

    let manifest_dir = PathBuf::from(env("CARGO_MANIFEST_DIR"));
    let rev = git_head_rev(&manifest_dir, track_git_head)
        .or_else(|| cargo_git_checkout_rev(&manifest_dir))
        .unwrap_or_default();
    println!("cargo::rustc-env=RUNE_BUILD_REV={rev}");
}

/// Emits a non-empty compile-time compiler, target, and profile fingerprint for
/// `rune::hot::RUNE_DYLIB_ABI_HASH` so host binaries and hot-reloaded `cdylib` modules verify
/// exact toolchain and build-flag identity even when `RUNE_DYLIB_RUSTC_TAG` is unset.
fn rune_dylib_abi_fingerprint() {
    println!("cargo::rerun-if-env-changed=RUNE_DYLIB_RUSTC_TAG");
    if let Some(tag) = std::env::var_os("RUNE_DYLIB_RUSTC_TAG")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().replace(['\r', '\n'], " "))
        .filter(|s| !s.is_empty())
    {
        println!("cargo::rustc-env=RUNE_DYLIB_ABI_FINGERPRINT={tag}");
        return;
    }
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    let rustc_vv = std::process::Command::new(&rustc)
        .arg("-Vv")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().replace(['\r', '\n'], " "))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "rustc-unknown".to_owned());
    let target = env("TARGET").to_string_lossy().into_owned();
    let profile = env("PROFILE").to_string_lossy().into_owned();
    let opt_level = env("OPT_LEVEL").to_string_lossy().into_owned();
    let debug = env("DEBUG").to_string_lossy().into_owned();
    println!(
        "cargo::rustc-env=RUNE_DYLIB_ABI_FINGERPRINT={rustc_vv}|target={target}|profile={profile}|opt={opt_level}|debug={debug}"
    );
}

fn is_valid_git_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let mut git = std::process::Command::new("git");
    let out = git.args(args).current_dir(dir).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn watch_git_path(dir: &Path, rel: &str) {
    // `join` keeps an absolute `--git-path` as it is.
    let path = git_stdout(dir, &["rev-parse", "--git-path", rel]).map(|raw| dir.join(raw));
    if let Some(path) = path.filter(|p| p.is_file()) {
        println!("cargo::rerun-if-changed={}", path.display());
    }
}

fn git_head_rev(dir: &Path, watch_head: bool) -> Option<String> {
    let rev = git_stdout(dir, &["rev-parse", "HEAD"]).filter(|s| is_valid_git_sha(s))?;
    if watch_head {
        watch_git_path(dir, "HEAD");
        if let Some(symref) = git_stdout(dir, &["symbolic-ref", "-q", "HEAD"]) {
            watch_git_path(dir, &symref);
        }
    }
    Some(rev)
}

fn cargo_git_checkout_rev(dir: &Path) -> Option<String> {
    for candidate in dir.ancestors().take(4) {
        if candidate.join(".cargo-ok").is_file() {
            let rev = candidate.file_name().and_then(|n| n.to_str())?;
            let checkouts = candidate.ancestors().nth(2).and_then(Path::file_name);
            if checkouts.is_some_and(|n| n == "checkouts") && is_valid_git_sha(rev) {
                return Some(rev.to_ascii_lowercase());
            }
        }
    }
    None
}

/// Linux and the BSDs: a Unix target that is neither Apple's nor Android.
fn unix_desktop() -> bool {
    let os = env("CARGO_CFG_TARGET_OS");
    std::env::var_os("CARGO_CFG_UNIX").is_some()
        && !["macos", "ios", "android"].iter().any(|o| os == *o)
}

/// `cfg(desktop_embed)`: Windows, Linux and the BSDs, where `embed::LayerHost` draws into a
/// native window by its raw handle (Apple and Android have their own layer and window paths).
fn desktop_embed_cfg() {
    println!("cargo::rustc-check-cfg=cfg(desktop_embed)");
    let windows = env("CARGO_CFG_TARGET_OS") == "windows";
    if env("CARGO_CFG_TARGET_ARCH") != "wasm32" && (windows || unix_desktop()) {
        println!("cargo::rustc-cfg=desktop_embed");
    }
}

/// `cfg(x11)`: a Linux or BSD build with the `x11` feature, where X11 windows, overlays,
/// shortcuts, pointer queries and arboard's clipboard are compiled in. `cfg(wayland_only)`: the
/// same targets without it, Wayland only, with the clipboard on Wayland data-control (Cargo.toml, `x11`).
fn x11_cfg() {
    println!("cargo::rustc-check-cfg=cfg(x11)");
    println!("cargo::rustc-check-cfg=cfg(wayland_only)");
    if unix_desktop() {
        let x11 = std::env::var_os("CARGO_FEATURE_X11").is_some();
        let cfg = if x11 { "x11" } else { "wayland_only" };
        println!("cargo::rustc-cfg={cfg}");
    }
}

/// Strips unused exported symbol tables and local symbols from macOS release binaries when
/// `hot` is disabled, reclaiming Mach-O `__LINKEDIT` size while leaving debug, test, iOS,
/// `cdylib`, and hot-reload builds untouched.
fn apple_linkedit_strip() {
    if env("CARGO_CFG_TARGET_OS") == "macos"
        && env("PROFILE") == "release"
        && std::env::var_os("CARGO_FEATURE_HOT").is_none()
    {
        println!("cargo::rustc-link-arg-bins=-Wl,-no_exported_symbols");
        println!("cargo::rustc-link-arg-bins=-Wl,-x");
    }
}
