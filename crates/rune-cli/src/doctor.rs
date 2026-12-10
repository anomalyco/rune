//! Environment and project health diagnostics for `rune doctor`.

use std::env;
#[cfg(any(target_os = "linux", test))]
use std::ffi::CStr;
use std::fs;
use std::path::Path;
#[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
use std::path::PathBuf;
use std::process::Command;

use crate::args::DoctorArgs;
use crate::config::{find_manifest, load_crate_meta, load_rune_toml};
use crate::dx::{self, DxStatus};
use crate::pins::{
    check_pins, combine_workspace_and_crate_if_needed, resolve_required_patches,
};
use crate::{CliError, REQUIRED_DX_VERSION};

pub fn run(opts: &DoctorArgs) -> Result<(), CliError> {
    let mut errors = 0usize;

    match tool_version("rustc", &["--version"]) {
        Some(ver) => println!("[ok]   rustc: {ver}"),
        None => {
            println!("[err]  rustc: not found on PATH");
            errors += 1;
        }
    }
    match tool_version("cargo", &["--version"]) {
        Some(ver) => println!("[ok]   cargo: {ver}"),
        None => {
            println!("[err]  cargo: not found on PATH");
            errors += 1;
        }
    }

    if let Some(host) = rustc_host_triple() {
        println!("[ok]   host target: {host}");
        check_platform_prereqs(&host);
    }

    match dx::detect() {
        DxStatus::Ready { path, version } => {
            let unpinned_tag = if dx::is_required_dioxus_version(&version) {
                ""
            } else {
                " [unpinned; default pin is 0.7.10]"
            };
            if cfg!(windows) {
                println!(
                    "[warn] dx: {version} ({}){unpinned_tag} — stock upstream dx {REQUIRED_DX_VERSION} has known Windows patching bugs; `rune dev` defaults to watch-and-restart (pass `--mode hot` with a patched/newer dx via RUNE_DX or RUNE_DX_UNPINNED=1 to opt in)",
                    path.display()
                );
            } else {
                println!("[ok]   dx: {version} ({}){unpinned_tag}", path.display());
            }
        }
        DxStatus::WrongVersion { path, version } => {
            println!(
                "[warn] dx: found '{}' at {}, expected dioxus-cli {REQUIRED_DX_VERSION} (the Deno `dx` command is unrelated). Install with: {} (or set RUNE_DX / RUNE_DX_UNPINNED=1)",
                version,
                path.display(),
                DxStatus::install_hint()
            );
        }
        DxStatus::Missing => {
            println!(
                "[warn] dx: not found. `rune dev` will use watch-and-restart mode. For live fn-body patching, install: {}",
                DxStatus::install_hint()
            );
        }
    }

    let cwd = env::current_dir()
        .map_err(|err| CliError::new(format!("cannot read current directory: {err}")))?;
    match find_manifest(opts.manifest_path.as_deref(), &cwd) {
        Ok(manifest) => {
            errors += check_project(&manifest, opts.rune_manifest.as_deref());
        }
        Err(err) => {
            if opts.manifest_path.is_some() {
                return Err(err);
            }
            println!("[info] project: no Cargo.toml found in current directory");
        }
    }

    if errors > 0 {
        Err(CliError::new(format!(
            "doctor reported {errors} error(s)"
        )))
    } else {
        Ok(())
    }
}

fn check_project(manifest: &Path, rune_manifest: Option<&Path>) -> usize {
    let mut errors = 0usize;
    let meta = match load_crate_meta(manifest) {
        Ok(m) => m,
        Err(err) => {
            println!("[info] project: {} ({})", manifest.display(), err.message);
            return 0;
        }
    };

    println!(
        "[ok]   project: {} ({})",
        meta.package_name,
        meta.manifest_path.display()
    );

    if meta.has_hot_feature {
        println!("[ok]   hot feature: [features] hot is defined");
    } else {
        println!(
            "[warn] hot feature: missing in {} — add `hot = [\"rune/hot\"]` under [features] for live patching",
            meta.manifest_path.display()
        );
    }

    if meta.has_hot_profile {
        println!("[ok]   hot profile: [profile.rune-hot] is defined");
    } else {
        println!(
            "[info] hot profile: not in Cargo.toml (`rune dev` supplies one automatically when needed)"
        );
    }

    match load_rune_toml(&meta.crate_dir, &meta.workspace_root) {
        Ok(Some((path, _))) => println!("[ok]   config: {}", path.display()),
        Ok(None) => println!("[info] config: no rune.toml (using Cargo.toml metadata / defaults)"),
        Err(err) => {
            println!("[err]  config: {}", err.message);
            errors += 1;
        }
    }

    let ws_manifest = meta.workspace_root.join("Cargo.toml");
    let required = match resolve_required_patches(rune_manifest) {
        Ok(r) => r,
        Err(err) => {
            println!("[err]  rune manifest: {}", err.message);
            return errors + 1;
        }
    };
    if let (Ok(ws_text), Ok(crate_text)) = (
        fs::read_to_string(&ws_manifest),
        fs::read_to_string(&meta.manifest_path),
    ) {
        let lock_path = meta.workspace_root.join("Cargo.lock");
        let lock_text = fs::read_to_string(&lock_path).ok();
        if lock_text.is_none() {
            println!(
                "[info] lockfile: no Cargo.lock yet (run `cargo generate-lockfile` or `rune dev` to generate one)"
            );
        }
        match combine_workspace_and_crate_if_needed(
            &ws_manifest,
            &ws_text,
            &meta.manifest_path,
            &crate_text,
        )
        .and_then(|combined| {
            check_pins(&combined, &required, lock_text.as_deref(), None).map_err(CliError::new)
        }) {
            Ok(problems) if problems.is_empty() => {
                println!("[ok]   Rune pins: URL, rev, and [patch.crates-io] agree");
            }
            Ok(problems) => {
                for p in problems {
                    println!("[warn] Rune pins: {p}");
                }
            }
            Err(err) => {
                println!("[err]  Rune pins: {}", err.message);
                errors += 1;
            }
        }
    }

    errors
}

fn check_platform_prereqs(host: &str) {
    if host.contains("windows-gnu") {
        let has_dlltool = tool_version("dlltool", &["--version"]).is_some();
        let has_as = tool_version("as", &["--version"]).is_some();
        if has_dlltool && has_as {
            println!("[ok]   windows-gnu binutils: dlltool and as found on PATH");
        } else {
            println!(
                "[warn] windows-gnu binutils: missing dlltool/as on PATH (install MSYS2 mingw-w64-ucrt-x86_64-binutils or switch to x86_64-pc-windows-msvc)"
            );
        }
    }

    #[cfg(target_os = "linux")]
    {
        for lib in LINUX_RUNTIME_LIBS {
            let probe = probe_linux_runtime_lib(lib);
            println!("{}", format_linux_lib_status(lib, probe));
        }
        if let Some(notice) = musl_dlopen_notice(host) {
            println!("{notice}");
        }
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LinuxRuntimeLib {
    name: &'static str,
    /// Candidate SONAMEs in the exact search order used by `xkbcommon-dl`,
    /// `rune::platform::layer_shell::xkb`, and `wayland-sys`.
    sonames: &'static [&'static CStr],
    debian_pkg: &'static str,
    fedora_pkg: &'static str,
    arch_pkg: &'static str,
}

#[cfg(any(target_os = "linux", test))]
const LINUX_RUNTIME_LIBS: &[LinuxRuntimeLib] = &[
    LinuxRuntimeLib {
        name: "libxkbcommon",
        sonames: &[c"libxkbcommon.so.0", c"libxkbcommon.so"],
        debian_pkg: "libxkbcommon0",
        fedora_pkg: "libxkbcommon",
        arch_pkg: "libxkbcommon",
    },
    LinuxRuntimeLib {
        name: "libwayland-client",
        sonames: &[c"libwayland-client.so.0", c"libwayland-client.so"],
        debian_pkg: "libwayland-client0",
        fedora_pkg: "wayland-client",
        arch_pkg: "wayland",
    },
];

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinuxLibProbe<'a> {
    #[cfg(any(all(target_os = "linux", not(target_feature = "crt-static")), test))]
    Dlopen(&'a str),
    #[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
    SearchPath(&'a str),
    #[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
    Ldconfig(&'a str),
    Missing,
}

#[cfg(any(target_os = "linux", test))]
fn probe_sonames<'a>(
    sonames: &[&'a CStr],
    mut try_load: impl FnMut(&CStr) -> bool,
) -> Option<&'a str> {
    sonames
        .iter()
        .find(|&&soname| try_load(soname))
        .and_then(|soname| soname.to_str().ok())
}

#[cfg(all(target_os = "linux", not(target_feature = "crt-static")))]
#[allow(unsafe_code)]
fn dlopen_probe(soname: &CStr) -> bool {
    // SAFETY: `soname` is a static NUL-terminated C string naming a system shared library.
    // `RTLD_LAZY | RTLD_LOCAL` avoids eager symbol resolution and keeps symbols out of the global
    // namespace. Any non-null handle is closed immediately with `dlclose`.
    let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: `handle` was returned non-null by `libc::dlopen` above and is not used afterward.
    let _closed = unsafe { libc::dlclose(handle) };
    true
}

#[cfg(all(target_os = "linux", not(target_feature = "crt-static")))]
fn probe_linux_runtime_lib(lib: &LinuxRuntimeLib) -> LinuxLibProbe<'static> {
    match probe_sonames(lib.sonames, dlopen_probe) {
        Some(soname) => LinuxLibProbe::Dlopen(soname),
        None => LinuxLibProbe::Missing,
    }
}

#[cfg(all(target_os = "linux", target_feature = "crt-static"))]
fn probe_linux_runtime_lib(lib: &LinuxRuntimeLib) -> LinuxLibProbe<'static> {
    let dirs = linux_static_lib_dirs();
    if let Some(soname) = probe_sonames(lib.sonames, |c| {
        c.to_str().is_ok_and(|name| find_soname_in_dirs(name, &dirs))
    }) {
        return LinuxLibProbe::SearchPath(soname);
    }
    if let Some(cache) = read_ldconfig_cache()
        && let Some(soname) = probe_sonames(lib.sonames, |c| {
            c.to_str()
                .is_ok_and(|name| parse_ldconfig_has_soname(&cache, name))
        })
    {
        return LinuxLibProbe::Ldconfig(soname);
    }
    LinuxLibProbe::Missing
}

#[cfg(all(target_os = "linux", target_feature = "crt-static"))]
fn linux_static_lib_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(ld_path) = env::var_os("LD_LIBRARY_PATH") {
        dirs.extend(env::split_paths(&ld_path).filter(|p| !p.as_os_str().is_empty()));
    }
    let arch = env::consts::ARCH;
    let musl_path_file = ["/etc/ld-musl-", arch, ".path"].concat();
    if let Ok(contents) = fs::read_to_string(&musl_path_file) {
        dirs.extend(parse_musl_ld_path(&contents));
    }
    for multiarch in [
        ["/lib/", arch, "-linux-gnu"].concat(),
        ["/usr/lib/", arch, "-linux-gnu"].concat(),
    ] {
        dirs.push(PathBuf::from(multiarch));
    }
    for std_dir in [
        "/lib64",
        "/usr/lib64",
        "/lib",
        "/usr/local/lib",
        "/usr/lib",
    ] {
        dirs.push(PathBuf::from(std_dir));
    }
    dirs
}

#[cfg(all(target_os = "linux", target_feature = "crt-static"))]
fn read_ldconfig_cache() -> Option<String> {
    for bin in ["ldconfig", "/sbin/ldconfig", "/usr/sbin/ldconfig"] {
        if let Ok(out) = Command::new(bin).arg("-p").output()
            && out.status.success()
        {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    None
}

#[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
fn parse_musl_ld_path(contents: &str) -> Vec<PathBuf> {
    contents
        .split([':', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
fn find_soname_in_dirs(soname: &str, dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|dir| dir.join(soname).is_file())
}

#[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
fn parse_ldconfig_has_soname(cache_output: &str, soname: &str) -> bool {
    cache_output.lines().any(|line| {
        line.contains("=>") && line.split_whitespace().next() == Some(soname)
    })
}

#[cfg(any(target_os = "linux", test))]
fn format_linux_lib_status(lib: &LinuxRuntimeLib, probe: LinuxLibProbe<'_>) -> String {
    match probe {
        #[cfg(any(all(target_os = "linux", not(target_feature = "crt-static")), test))]
        LinuxLibProbe::Dlopen(soname) => {
            format!(
                "[ok]   linux runtime library: {} ({soname} loaded via dlopen)",
                lib.name
            )
        }
        #[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
        LinuxLibProbe::SearchPath(soname) => {
            format!(
                "[ok]   linux runtime library: {} ({soname} found in library search path)",
                lib.name
            )
        }
        #[cfg(any(all(target_os = "linux", target_feature = "crt-static"), test))]
        LinuxLibProbe::Ldconfig(soname) => {
            format!(
                "[ok]   linux runtime library: {} ({soname} found via ldconfig)",
                lib.name
            )
        }
        LinuxLibProbe::Missing => {
            let primary = lib
                .sonames
                .first()
                .and_then(|s| s.to_str().ok())
                .unwrap_or(lib.name);
            format!(
                "[warn] linux runtime library: {} ({primary}) not found — needed only at runtime for windowed apps (not required to build or run headless; install Debian/Ubuntu: {}, Fedora: {}, Arch: {})",
                lib.name, lib.debian_pkg, lib.fedora_pkg, lib.arch_pkg
            )
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn musl_dlopen_notice(host: &str) -> Option<&'static str> {
    host.contains("musl").then_some(
        "[info] linux musl: windowed binaries need `RUSTFLAGS=\"-C target-feature=-crt-static\"` so `dlopen` can load shared libraries (headless builds work with default static linking)",
    )
}

fn tool_version(bin: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(bin).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if line.is_empty() { None } else { Some(line) }
}

fn rustc_host_triple() -> Option<String> {
    let out = Command::new("rustc").arg("-vV").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find_map(|line| line.strip_prefix("host:").map(|v| v.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!(
                "rune-cli-doctor-test-{tag}-{}-{id}",
                std::process::id()
            ));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn probe_sonames_prefers_versioned_runtime_soname_then_falls_back() {
        let xkb = &LINUX_RUNTIME_LIBS[0];
        let wayland = &LINUX_RUNTIME_LIBS[1];
        assert_eq!(xkb.sonames, &[c"libxkbcommon.so.0", c"libxkbcommon.so"]);
        assert_eq!(
            wayland.sonames,
            &[c"libwayland-client.so.0", c"libwayland-client.so"]
        );

        let mut seen = Vec::new();
        let found = probe_sonames(xkb.sonames, |c| {
            seen.push(c.to_str().unwrap().to_string());
            c == c"libxkbcommon.so.0"
        });
        assert_eq!(found, Some("libxkbcommon.so.0"));
        assert_eq!(seen, vec!["libxkbcommon.so.0"]);

        let fallback = probe_sonames(wayland.sonames, |c| c == c"libwayland-client.so");
        assert_eq!(fallback, Some("libwayland-client.so"));

        assert_eq!(probe_sonames(xkb.sonames, |_| false), None);
    }

    #[test]
    fn linux_runtime_lib_messages_point_at_runtime_packages_never_dev_or_pkg_config() {
        for lib in LINUX_RUNTIME_LIBS {
            let primary = lib.sonames[0].to_str().unwrap();
            let lines = [
                format_linux_lib_status(lib, LinuxLibProbe::Dlopen(primary)),
                format_linux_lib_status(lib, LinuxLibProbe::SearchPath(primary)),
                format_linux_lib_status(lib, LinuxLibProbe::Ldconfig(primary)),
                format_linux_lib_status(lib, LinuxLibProbe::Missing),
            ];
            for line in &lines {
                assert!(!line.contains("pkg-config"), "unexpected pkg-config: {line}");
                assert!(!line.contains("-dev"), "unexpected -dev package: {line}");
                assert!(!line.contains("-devel"), "unexpected -devel package: {line}");
                assert!(line.contains(lib.name), "missing lib name: {line}");
                assert!(line.contains(primary), "missing soname: {line}");
            }
            assert!(lines[0].starts_with("[ok]   "));
            assert!(lines[0].contains("loaded via dlopen"));
            assert!(lines[1].starts_with("[ok]   "));
            assert!(lines[1].contains("library search path"));
            assert!(lines[2].starts_with("[ok]   "));
            assert!(lines[2].contains("ldconfig"));
            assert!(lines[3].starts_with("[warn] "));
            assert!(lines[3].contains("not required to build or run headless"));
            assert!(lines[3].contains(lib.debian_pkg));
            assert!(lines[3].contains(lib.fedora_pkg));
            assert!(lines[3].contains(lib.arch_pkg));
        }

        let xkb_warn = format_linux_lib_status(&LINUX_RUNTIME_LIBS[0], LinuxLibProbe::Missing);
        assert!(xkb_warn.contains("libxkbcommon0"));
        let wl_warn = format_linux_lib_status(&LINUX_RUNTIME_LIBS[1], LinuxLibProbe::Missing);
        assert!(wl_warn.contains("libwayland-client0"));
        assert!(wl_warn.contains("wayland-client"));
    }

    #[test]
    fn static_fallback_helpers_match_exact_sonames_and_musl_paths() {
        let cache = "\
2 libs found in cache `/etc/ld.so.cache'
\tlibxkbcommon-x11.so.0 (libc6,x86-64) => /lib/x86_64-linux-gnu/libxkbcommon-x11.so.0
\tlibwayland-client.so.0 (libc6,x86-64) => /lib/x86_64-linux-gnu/libwayland-client.so.0
Cache generated by: ldconfig
";
        assert!(!parse_ldconfig_has_soname(cache, "libxkbcommon.so.0"));
        assert!(parse_ldconfig_has_soname(cache, "libxkbcommon-x11.so.0"));
        assert!(parse_ldconfig_has_soname(cache, "libwayland-client.so.0"));
        assert!(!parse_ldconfig_has_soname(cache, "Cache"));

        let parsed = parse_musl_ld_path("/lib:/usr/local/lib\n/usr/lib\r\n:/opt/extra/lib:");
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/lib"),
                PathBuf::from("/usr/local/lib"),
                PathBuf::from("/usr/lib"),
                PathBuf::from("/opt/extra/lib"),
            ]
        );

        let tmp = TempDir::new("soname-dirs");
        let missing_dir = tmp.0.join("empty");
        let populated_dir = tmp.0.join("libs");
        fs::create_dir_all(&missing_dir).unwrap();
        fs::create_dir_all(&populated_dir).unwrap();
        fs::write(populated_dir.join("libxkbcommon.so.0"), b"").unwrap();
        let dirs = vec![missing_dir, populated_dir];
        assert!(find_soname_in_dirs("libxkbcommon.so.0", &dirs));
        assert!(!find_soname_in_dirs("libwayland-client.so.0", &dirs));
    }

    #[test]
    fn musl_dlopen_notice_only_fires_on_musl_hosts() {
        let notice = musl_dlopen_notice("x86_64-unknown-linux-musl").expect("musl notice");
        assert!(notice.starts_with("[info] "));
        assert!(notice.contains("-crt-static"));
        assert!(musl_dlopen_notice("aarch64-unknown-linux-musl").is_some());
        assert!(musl_dlopen_notice("x86_64-unknown-linux-gnu").is_none());
        assert!(musl_dlopen_notice("x86_64-pc-windows-msvc").is_none());
    }

    #[cfg(all(target_os = "linux", not(target_feature = "crt-static")))]
    #[test]
    fn dlopen_probe_rejects_nonexistent_library() {
        assert!(!dlopen_probe(c"lib__rune_nonexistent_test_probe__.so.99"));
    }
}
