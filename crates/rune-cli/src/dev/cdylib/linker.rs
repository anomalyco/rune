//! Startup fast-linker auto-detection for `rune dev --cdylib`.
//!
//! Probes once at `rune dev` startup (only when the user has not explicitly configured a linker in
//! environment variables or `.cargo/config.toml`) and returns per-crate `rustc` flags to forward
//! via `cargo rustc -- <args>`, avoiding global `RUSTFLAGS` dependency fingerprint pollution.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use toml_edit::{DocumentMut, Item};

/// Host target platform category used to select fast-linker flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    WindowsMsvc,
    WindowsGnu,
    Linux,
    MacOs,
    Other,
}

/// Discovered fast-linker availability on the current host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FastLinkerProbe {
    pub has_rust_lld: bool,
    pub has_lld_link: bool,
    pub has_wild: bool,
    pub has_mold: bool,
    pub has_ld_lld: bool,
}

/// Result of the one-time startup fast-linker probe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetectedFastLinker {
    /// Extra `rustc` arguments forwarded after `--` in `cargo rustc -- <args>`.
    pub rustc_args: Vec<String>,
    /// Optional directory to prepend to `PATH` for `cargo rustc` (used on Windows MSVC so
    /// `-C linker=rust-lld` resolves the toolchain's bundled `rust-lld.exe`).
    pub extra_path_dir: Option<PathBuf>,
}

/// Returns the [`TargetPlatform`] for the current host build of `rune-cli`.
pub const fn host_target_platform() -> TargetPlatform {
    if cfg!(all(windows, target_env = "msvc")) {
        TargetPlatform::WindowsMsvc
    } else if cfg!(windows) {
        TargetPlatform::WindowsGnu
    } else if cfg!(target_os = "linux") {
        TargetPlatform::Linux
    } else if cfg!(target_os = "macos") {
        TargetPlatform::MacOs
    } else {
        TargetPlatform::Other
    }
}

/// Builds the `rustc` arguments (passed after `--` in `cargo rustc -- <args>`) for the given
/// platform and probe results. Returns an empty `Vec` when `explicit_linker` is `true` so
/// user-configured linkers are never overridden.
pub fn fast_linker_rustc_args(
    platform: TargetPlatform,
    probe: FastLinkerProbe,
    explicit_linker: bool,
) -> Vec<String> {
    if explicit_linker {
        return Vec::new();
    }
    let mut args = Vec::with_capacity(4);
    match platform {
        TargetPlatform::WindowsMsvc => {
            if probe.has_rust_lld {
                args.push("-C".to_string());
                args.push("linker=rust-lld".to_string());
            } else if probe.has_lld_link {
                args.push("-C".to_string());
                args.push("linker=lld-link".to_string());
            }
            args.push("-C".to_string());
            args.push("link-arg=/DEBUG:NONE".to_string());
        }
        TargetPlatform::Linux => {
            if probe.has_wild {
                args.push("-C".to_string());
                args.push("link-arg=--ld-path=wild".to_string());
            } else if probe.has_mold {
                args.push("-C".to_string());
                args.push("link-arg=-fuse-ld=mold".to_string());
            } else if probe.has_ld_lld {
                args.push("-C".to_string());
                args.push("link-arg=-fuse-ld=lld".to_string());
            }
        }
        TargetPlatform::MacOs => {
            args.push("-C".to_string());
            args.push("split-debuginfo=off".to_string());
        }
        TargetPlatform::WindowsGnu | TargetPlatform::Other => {}
    }
    args
}

/// Returns `true` if a Cargo config TOML document explicitly sets a linker or linker-selecting
/// rustflag under `[target.*]` or `[build]`.
pub fn has_explicit_linker_in_cargo_config(toml_text: &str) -> bool {
    let Ok(doc) = toml_text.parse::<DocumentMut>() else {
        return false;
    };
    if let Some(build) = doc.get("build").and_then(Item::as_table_like)
        && let Some(flags) = build.get("rustflags")
        && rustflags_item_configures_linker(flags)
    {
        return true;
    }
    if let Some(targets) = doc.get("target").and_then(Item::as_table_like) {
        for (_, item) in targets.iter() {
            let Some(tbl) = item.as_table_like() else {
                continue;
            };
            if tbl
                .get("linker")
                .and_then(Item::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                return true;
            }
            if let Some(flags) = tbl.get("rustflags")
                && rustflags_item_configures_linker(flags)
            {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if any environment variable in `vars` explicitly selects a linker.
pub fn has_explicit_linker_in_env(vars: &[(String, String)]) -> bool {
    for (key, val) in vars {
        if key.starts_with("CARGO_TARGET_") && key.ends_with("_LINKER") && !val.trim().is_empty() {
            return true;
        }
        let is_rustflags = key == "RUSTFLAGS"
            || key == "CARGO_ENCODED_RUSTFLAGS"
            || (key.starts_with("CARGO_TARGET_") && key.ends_with("_RUSTFLAGS"));
        if is_rustflags && rustflags_configure_linker(val) {
            return true;
        }
    }
    false
}

fn rustflags_item_configures_linker(item: &Item) -> bool {
    if let Some(s) = item.as_str() {
        return rustflags_configure_linker(s);
    }
    if let Some(arr) = item.as_array() {
        return arr
            .iter()
            .filter_map(|v| v.as_str())
            .any(rustflags_configure_linker);
    }
    false
}

fn rustflags_configure_linker(raw: &str) -> bool {
    raw.split(|c: char| c.is_whitespace() || c == '\x1f')
        .any(|tok| {
            tok.contains("linker=") || tok.contains("-fuse-ld=") || tok.contains("--ld-path=")
        })
}

/// Returns `<sysroot>/lib/rustlib/<host_triple>/bin` when bundled `rust-lld.exe` exists there.
pub fn sysroot_rust_lld_dir(sysroot: &Path, host_triple: &str) -> Option<PathBuf> {
    let bin_dir = sysroot
        .join("lib")
        .join("rustlib")
        .join(host_triple)
        .join("bin");
    bin_dir.join("rust-lld.exe").is_file().then_some(bin_dir)
}

/// Probes the host once at `rune dev` startup for a fast linker unless the user explicitly
/// configured a linker via environment variables or `.cargo/config.toml`.
pub fn detect_fast_linker(crate_dir: &Path) -> DetectedFastLinker {
    if has_explicit_linker_configured(crate_dir) {
        return DetectedFastLinker::default();
    }

    let platform = host_target_platform();
    let mut probe = FastLinkerProbe::default();
    let mut extra_path_dir = None;

    match platform {
        TargetPlatform::WindowsMsvc => {
            if let Some(sysroot) = probe_rustc_sysroot()
                && let Some(dir) = sysroot_rust_lld_dir(&sysroot, host_msvc_triple())
            {
                probe.has_rust_lld = true;
                extra_path_dir = Some(dir);
            }
            if !probe.has_rust_lld {
                let dirs = env_path_dirs();
                probe.has_lld_link = find_program_in_dirs("lld-link.exe", &dirs);
            }
        }
        TargetPlatform::Linux => {
            let dirs = env_path_dirs();
            if find_program_in_dirs("wild", &dirs) {
                probe.has_wild = true;
            } else if find_program_in_dirs("mold", &dirs) {
                probe.has_mold = true;
            } else if find_program_in_dirs("ld.lld", &dirs) {
                probe.has_ld_lld = true;
            }
        }
        TargetPlatform::MacOs | TargetPlatform::WindowsGnu | TargetPlatform::Other => {}
    }

    let rustc_args = fast_linker_rustc_args(platform, probe, false);
    DetectedFastLinker {
        rustc_args,
        extra_path_dir,
    }
}

/// Prepends `extra_path_dir` to `cmd`'s `PATH` when present so bundled `rust-lld.exe` resolves
/// cleanly without mutating process-global environment variables.
pub(crate) fn apply_extra_path(cmd: &mut Command, extra_path_dir: Option<&Path>) {
    let Some(extra) = extra_path_dir else {
        return;
    };
    let mut paths: Vec<PathBuf> = vec![extra.to_path_buf()];
    if let Some(existing) = env::var_os("PATH") {
        paths.extend(env::split_paths(&existing));
    }
    if let Ok(joined) = env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
}

fn has_explicit_linker_configured(crate_dir: &Path) -> bool {
    let env_vars: Vec<(String, String)> = env::vars_os()
        .filter_map(|(k, v)| {
            let ks = k.into_string().ok()?;
            let relevant = ks == "RUSTFLAGS"
                || ks == "CARGO_ENCODED_RUSTFLAGS"
                || (ks.starts_with("CARGO_TARGET_")
                    && (ks.ends_with("_LINKER") || ks.ends_with("_RUSTFLAGS")));
            if !relevant {
                return None;
            }
            Some((ks, v.into_string().ok()?))
        })
        .collect();
    if has_explicit_linker_in_env(&env_vars) {
        return true;
    }

    let mut dir = Some(crate_dir);
    while let Some(cur) = dir {
        for name in [".cargo/config.toml", ".cargo/config"] {
            let candidate = cur.join(name);
            if let Ok(text) = fs::read_to_string(&candidate)
                && has_explicit_linker_in_cargo_config(&text)
            {
                return true;
            }
        }
        dir = cur.parent();
    }

    let cargo_home = env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::dx::home_dir().map(|h| h.join(".cargo")));
    if let Some(home) = cargo_home {
        for name in ["config.toml", "config"] {
            let candidate = home.join(name);
            if let Ok(text) = fs::read_to_string(&candidate)
                && has_explicit_linker_in_cargo_config(&text)
            {
                return true;
            }
        }
    }
    false
}

fn probe_rustc_sysroot() -> Option<PathBuf> {
    let rustc = env::var_os("RUSTC")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from("rustc"));
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

const fn host_msvc_triple() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64-pc-windows-msvc"
    } else if cfg!(target_arch = "x86") {
        "i686-pc-windows-msvc"
    } else {
        "x86_64-pc-windows-msvc"
    }
}

fn env_path_dirs() -> Vec<PathBuf> {
    env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default()
}

fn find_program_in_dirs(name: &str, dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|dir| dir.join(name).is_file())
}
