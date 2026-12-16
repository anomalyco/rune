//! Emits build-time target cfgs (`desktop_embed`, `x11` / `wayland_only`), `RUNE_BUILD_REV`, and
//! `RUNE_DYLIB_ABI_FINGERPRINT`.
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
    println!("cargo::rustc-check-cfg=cfg(rune_wasm_split)");
}

fn env(key: &str) -> OsString {
    std::env::var_os(key).unwrap_or_default()
}

/// Emits `RUNE_BUILD_REV` so `inspect_socket` `hello` reports the server's Rune git revision
/// across local checkouts, worktrees, and Cargo git-pinned dependencies.
///
/// Local dev builds resolve `.git/HEAD` (including worktree `gitdir`/`commondir` and
/// `packed-refs`) directly via `std::fs` so they never spawn `git` subprocesses. CI, release, and
/// `RUNE_TRACK_GIT_HEAD=1` builds emit `rerun-if-changed` watches and fall back to `git` only if
/// the checkout uses a non-files ref backend (such as reftable).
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
    let rev = read_git_head_rev(&manifest_dir, track_git_head)
        .or_else(|| track_git_head.then(|| git_head_rev(&manifest_dir, true)).flatten())
        .or_else(|| cargo_git_checkout_rev(&manifest_dir))
        .unwrap_or_default();
    println!("cargo::rustc-env=RUNE_BUILD_REV={rev}");
}

/// Emits a non-empty compile-time compiler, target, and profile fingerprint for
/// `rune::hot::RUNE_DYLIB_ABI_HASH` so host binaries and hot-reloaded `cdylib` modules verify
/// exact toolchain and build-flag identity even when `RUNE_DYLIB_RUSTC_TAG` is unset.
///
/// Skips spawning `rustc -Vv` when `feature = "hot"` is disabled (or on `wasm32`, where
/// `hot::slot` is not compiled).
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
    if std::env::var_os("CARGO_FEATURE_HOT").is_none() || env("CARGO_CFG_TARGET_ARCH") == "wasm32" {
        println!("cargo::rustc-env=RUNE_DYLIB_ABI_FINGERPRINT=hot-disabled");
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

fn read_git_head_rev(dir: &Path, watch_head: bool) -> Option<String> {
    let git_dir = locate_git_dir(dir)?;
    let common_dir = std::fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map_or_else(|| git_dir.clone(), |rel| git_dir.join(rel));

    let head_path = git_dir.join("HEAD");
    let head = std::fs::read_to_string(&head_path).ok()?;
    if watch_head && head_path.is_file() {
        println!("cargo::rerun-if-changed={}", head_path.display());
    }
    let head = head.trim();
    if is_valid_git_sha(head) {
        return Some(head.to_owned());
    }
    let symref = head.strip_prefix("ref:")?.trim();
    if symref.is_empty()
        || symref.starts_with('/')
        || symref.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }

    // Always watch `<common_dir>/<symref>` when tracking HEAD—even when the loose file does not
    // exist yet because the branch currently lives in `packed-refs`—so Cargo re-runs `build.rs`
    // the instant the next commit creates that loose ref file.
    let common_ref_path = common_dir.join(symref);
    if watch_head {
        println!("cargo::rerun-if-changed={}", common_ref_path.display());
    }

    for base in [&git_dir, &common_dir] {
        let ref_path = base.join(symref);
        if let Ok(raw) = std::fs::read_to_string(&ref_path) {
            let sha = raw.trim();
            if is_valid_git_sha(sha) {
                if watch_head && ref_path != common_ref_path {
                    println!("cargo::rerun-if-changed={}", ref_path.display());
                }
                return Some(sha.to_owned());
            }
        }
    }

    let packed_path = common_dir.join("packed-refs");
    let packed = std::fs::read_to_string(&packed_path).ok()?;
    for line in packed.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        if let Some((sha, name)) = line.split_once(' ')
            && name.trim() == symref
            && is_valid_git_sha(sha)
        {
            if watch_head {
                println!("cargo::rerun-if-changed={}", packed_path.display());
            }
            return Some(sha.to_owned());
        }
    }
    None
}

fn locate_git_dir(dir: &Path) -> Option<PathBuf> {
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let rel = content.trim().strip_prefix("gitdir:")?.trim();
            if !rel.is_empty() {
                return Some(ancestor.join(rel));
            }
            return None;
        }
    }
    None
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
