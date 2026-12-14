//! Startup fast-linker auto-detection for `rune dev --cdylib`.
//!
//! Probes once at `rune dev` startup (only when the user has not explicitly configured a linker
//! for the active host target in environment variables or `.cargo/config.toml`) and returns
//! per-crate `rustc` flags to forward via `cargo rustc -- <args>`, avoiding global `RUSTFLAGS`
//! dependency fingerprint pollution.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Discovered fast-linker availability on the current host (after verifying `cc` driver support
/// on Linux).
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

/// Returns the Rust target triple for the current host build of `rune-cli`.
pub const fn host_target_triple() -> &'static str {
    if cfg!(all(windows, target_env = "msvc")) {
        if cfg!(target_arch = "aarch64") {
            "aarch64-pc-windows-msvc"
        } else if cfg!(target_arch = "x86") {
            "i686-pc-windows-msvc"
        } else {
            "x86_64-pc-windows-msvc"
        }
    } else if cfg!(windows) {
        if cfg!(target_arch = "aarch64") {
            "aarch64-pc-windows-gnu"
        } else if cfg!(target_arch = "x86") {
            "i686-pc-windows-gnu"
        } else {
            "x86_64-pc-windows-gnu"
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        }
    } else if cfg!(target_os = "linux") {
        if cfg!(target_env = "musl") {
            if cfg!(target_arch = "aarch64") {
                "aarch64-unknown-linux-musl"
            } else {
                "x86_64-unknown-linux-musl"
            }
        } else if cfg!(target_arch = "aarch64") {
            "aarch64-unknown-linux-gnu"
        } else {
            "x86_64-unknown-linux-gnu"
        }
    } else {
        ""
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

/// Selects the highest-priority Linux fast linker present in `path_dirs` whose flag is accepted by
/// the active `cc` linker driver (`wild` -> `mold` -> `ld.lld`).
pub fn select_linux_linker_flag(
    path_dirs: &[PathBuf],
    mut cc_supports_flag: impl FnMut(&str) -> bool,
) -> FastLinkerProbe {
    let mut probe = FastLinkerProbe::default();
    if find_program_in_dirs("wild", path_dirs) && cc_supports_flag("--ld-path=wild") {
        probe.has_wild = true;
    } else if find_program_in_dirs("mold", path_dirs) && cc_supports_flag("-fuse-ld=mold") {
        probe.has_mold = true;
    } else if find_program_in_dirs("ld.lld", path_dirs) && cc_supports_flag("-fuse-ld=lld") {
        probe.has_ld_lld = true;
    }
    probe
}

/// Returns `true` if a Cargo config TOML document explicitly sets a linker or linker-selecting
/// rustflag in `[build]` or in a `[target.*]` table matching `active_triple`.
pub fn has_explicit_linker_in_cargo_config(toml_text: &str, active_triple: &str) -> bool {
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
        for (spec, item) in targets.iter() {
            if !cargo_target_spec_matches(spec, active_triple) {
                continue;
            }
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

/// Returns `true` if any environment variable in `vars` explicitly selects a linker for
/// `active_triple` or globally (`RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS`, `CARGO_BUILD_RUSTFLAGS`,
/// `CARGO_TARGET_<ACTIVE>_LINKER`, `CARGO_TARGET_<ACTIVE>_RUSTFLAGS`).
pub fn has_explicit_linker_in_env(vars: &[(String, String)], active_triple: &str) -> bool {
    let target_prefix = if active_triple.is_empty() {
        None
    } else {
        let norm = active_triple.to_ascii_uppercase().replace(['-', '.'], "_");
        Some(format!("CARGO_TARGET_{norm}_"))
    };
    for (key, val) in vars {
        if let Some(prefix) = &target_prefix {
            if key.strip_prefix(prefix.as_str()) == Some("LINKER") && !val.trim().is_empty() {
                return true;
            }
            if key.strip_prefix(prefix.as_str()) == Some("RUSTFLAGS")
                && rustflags_configure_linker(val)
            {
                return true;
            }
        }
        let is_global_rustflags = key == "RUSTFLAGS"
            || key == "CARGO_ENCODED_RUSTFLAGS"
            || key == "CARGO_BUILD_RUSTFLAGS";
        if is_global_rustflags && rustflags_configure_linker(val) {
            return true;
        }
    }
    false
}

fn cargo_target_spec_matches(spec: &str, active_triple: &str) -> bool {
    let trimmed = spec.trim();
    if active_triple.is_empty() {
        return true;
    }
    if trimmed == active_triple {
        return true;
    }
    let Some(inner) = trimmed
        .strip_prefix("cfg(")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return false;
    };
    let is_windows = active_triple.contains("-windows-");
    let os = if is_windows {
        "windows"
    } else if active_triple.contains("-apple-darwin") {
        "macos"
    } else if active_triple.contains("-linux-") {
        "linux"
    } else {
        ""
    };
    let is_unix = matches!(os, "linux" | "macos");
    let arch = active_triple.split('-').next().unwrap_or("");
    let env_abi = if active_triple.ends_with("-msvc") {
        "msvc"
    } else if active_triple.ends_with("-gnu") {
        "gnu"
    } else if active_triple.ends_with("-musl") {
        "musl"
    } else {
        ""
    };
    cfg_expr_matches(inner, os, arch, env_abi, is_unix, is_windows)
}

fn cfg_expr_matches(
    expr: &str,
    os: &str,
    arch: &str,
    env_abi: &str,
    is_unix: bool,
    is_windows: bool,
) -> bool {
    let e = expr.trim();
    if e.is_empty() {
        return true;
    }
    if let Some(inner) = e.strip_prefix("all(").and_then(|s| s.strip_suffix(')')) {
        return split_top_level_commas(inner)
            .into_iter()
            .all(|part| cfg_expr_matches(part, os, arch, env_abi, is_unix, is_windows));
    }
    if let Some(inner) = e.strip_prefix("any(").and_then(|s| s.strip_suffix(')')) {
        return split_top_level_commas(inner)
            .into_iter()
            .any(|part| cfg_expr_matches(part, os, arch, env_abi, is_unix, is_windows));
    }
    if let Some(inner) = e.strip_prefix("not(").and_then(|s| s.strip_suffix(')')) {
        return !cfg_expr_matches(inner, os, arch, env_abi, is_unix, is_windows);
    }
    match e {
        "unix" => return is_unix,
        "windows" => return is_windows,
        _ => {}
    }
    if let Some((k, v)) = e.split_once('=') {
        let key = k.trim();
        let val = v.trim().trim_matches('"');
        return match key {
            "target_os" => val == os,
            "target_arch" => val == arch,
            "target_env" => val == env_abi,
            "target_family" => (val == "unix" && is_unix) || (val == "windows" && is_windows),
            _ => true,
        };
    }
    true
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut in_quotes = false;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '(' if !in_quotes => depth += 1,
            ')' if !in_quotes => depth = depth.saturating_sub(1),
            ',' if !in_quotes && depth == 0 => {
                let slice = s[start..i].trim();
                if !slice.is_empty() {
                    parts.push(slice);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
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
/// configured a linker for the active target via environment variables or `.cargo/config.toml`.
pub fn detect_fast_linker(crate_dir: &Path) -> DetectedFastLinker {
    let active_triple = host_target_triple();
    if has_explicit_linker_configured(crate_dir, active_triple) {
        return DetectedFastLinker::default();
    }

    let platform = host_target_platform();
    let mut probe = FastLinkerProbe::default();
    let mut extra_path_dir = None;

    match platform {
        TargetPlatform::WindowsMsvc => {
            if let Some(sysroot) = probe_rustc_sysroot()
                && let Some(dir) = sysroot_rust_lld_dir(&sysroot, active_triple)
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
            probe = select_linux_linker_flag(&dirs, probe_cc_linker_flag);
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

fn has_explicit_linker_configured(crate_dir: &Path, active_triple: &str) -> bool {
    let env_vars: Vec<(String, String)> = env::vars_os()
        .filter_map(|(k, v)| {
            let ks = k.into_string().ok()?;
            let relevant = ks == "RUSTFLAGS"
                || ks == "CARGO_ENCODED_RUSTFLAGS"
                || ks == "CARGO_BUILD_RUSTFLAGS"
                || (ks.starts_with("CARGO_TARGET_")
                    && (ks.ends_with("_LINKER") || ks.ends_with("_RUSTFLAGS")));
            if !relevant {
                return None;
            }
            Some((ks, v.into_string().ok()?))
        })
        .collect();
    if has_explicit_linker_in_env(&env_vars, active_triple) {
        return true;
    }

    let mut dir = Some(crate_dir);
    while let Some(cur) = dir {
        for name in [".cargo/config.toml", ".cargo/config"] {
            let candidate = cur.join(name);
            if let Ok(text) = fs::read_to_string(&candidate)
                && has_explicit_linker_in_cargo_config(&text, active_triple)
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
                && has_explicit_linker_in_cargo_config(&text, active_triple)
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

/// Verifies once at startup that the host `cc` driver accepts `flag` when linking a shared library
/// (GCC rejects Clang's `--ld-path=wild`, and older GCC rejects `-fuse-ld=mold`).
fn probe_cc_linker_flag(flag: &str) -> bool {
    static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_out = env::temp_dir().join(format!(
        "rune-cc-linker-probe-{}-{seq}.so",
        std::process::id()
    ));
    let supported = Command::new("cc")
        .args([flag, "-shared", "-nostdlib", "-x", "c", "/dev/null", "-o"])
        .arg(&tmp_out)
        .output()
        .is_ok_and(|out| out.status.success());
    fs::remove_file(&tmp_out).ok();
    supported
}

fn env_path_dirs() -> Vec<PathBuf> {
    env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default()
}

fn find_program_in_dirs(name: &str, dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|dir| dir.join(name).is_file())
}
