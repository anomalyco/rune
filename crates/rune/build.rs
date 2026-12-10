//! Emits build-time target cfgs (`desktop_embed`, `x11` / `wayland_only`) and `RUNE_BUILD_REV`.
//!
//! Built-in WGSL shader minification, assembly, and DXBC/metallib hash verification live in
//! `crates/rune-render/build.rs`; WGSL ABI constants live in `crates/rune-paint/build.rs`.

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    rune_build_rev();
    x11_cfg();
    desktop_embed_cfg();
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

    let manifest_dir =
        std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let rev = git_head_rev_with_watches(&manifest_dir)
        .or_else(|| cargo_git_checkout_rev(&manifest_dir))
        .unwrap_or_default();
    println!("cargo::rustc-env=RUNE_BUILD_REV={rev}");
}

fn is_valid_git_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn watch_git_path(dir: &Path, rel: &str) {
    let Some(raw) = git_stdout(dir, &["rev-parse", "--git-path", rel]) else {
        return;
    };
    let path = std::path::PathBuf::from(&raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        dir.join(path)
    };
    if resolved.is_file() {
        println!("cargo::rerun-if-changed={}", resolved.display());
    }
}

fn git_head_rev_with_watches(dir: &Path) -> Option<String> {
    let rev = git_stdout(dir, &["rev-parse", "HEAD"]).filter(|s| is_valid_git_sha(s))?;
    watch_git_path(dir, "HEAD");
    if let Some(symref) = git_stdout(dir, &["symbolic-ref", "-q", "HEAD"]) {
        watch_git_path(dir, &symref);
    }
    Some(rev)
}

fn cargo_git_checkout_rev(dir: &Path) -> Option<String> {
    let mut cur = Some(dir);
    for _ in 0..4 {
        let candidate = cur?;
        if candidate.join(".cargo-ok").is_file() {
            let rev = candidate.file_name().and_then(|n| n.to_str())?;
            let in_cargo_checkouts = candidate
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "checkouts");
            if in_cargo_checkouts && is_valid_git_sha(rev) {
                return Some(rev.to_ascii_lowercase());
            }
        }
        cur = candidate.parent();
    }
    None
}

/// `cfg(desktop_embed)`: Windows, Linux and the BSDs, where `embed::LayerHost` draws into a
/// native window by its raw handle (Apple and Android have their own layer and window paths).
fn desktop_embed_cfg() {
    println!("cargo::rustc-check-cfg=cfg(desktop_embed)");
    let os = std::env::var_os("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = std::env::var_os("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let unix = std::env::var_os("CARGO_CFG_UNIX").is_some();
    let apple_or_android = ["macos", "ios", "android"].iter().any(|o| os == *o);
    if arch != "wasm32" && (os == "windows" || (unix && !apple_or_android)) {
        println!("cargo::rustc-cfg=desktop_embed");
    }
}

/// `cfg(x11)`: a Linux or BSD build with the `x11` feature, where X11 windows, overlays,
/// shortcuts, pointer queries and arboard's clipboard are compiled in. `cfg(wayland_only)`: the
/// same targets without it, Wayland only, with the clipboard on wl-clipboard-rs (Cargo.toml, `x11`).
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
