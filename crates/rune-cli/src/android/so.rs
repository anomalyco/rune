//! Native Rust verification and staged debug-symbol stripping for Android shared libraries (`.so`).
//!
//! Replaces `python3 scripts/check_android_so.py` with zero external runtime dependencies beyond
//! the NDK's own `clang`, `llvm-nm`, `llvm-readelf`, and optional `llvm-strip`.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};

/// Native `.so` stripping mode applied to the staged APK copy.
///
/// The compiled `.so` in `target/` is never modified in-place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StripMode {
    /// Package the `.so` unstripped (equivalent to `--keep-debug-symbols`).
    None,
    /// Strip DWARF debug sections with `llvm-strip --strip-debug` (default).
    #[default]
    Debuginfo,
    /// Strip debug sections and non-dynamic `.symtab`/`.strtab` symbols with
    /// `llvm-strip --strip-all`, preserving all `SHF_ALLOC` sections (`.dynsym`,
    /// `.eh_frame`, `.ARM.exidx`, `.note.gnu.build-id`).
    Symbols,
}

impl StripMode {
    pub fn parse(value: &str) -> Result<Self, CliError> {
        match value.trim() {
            "none" => Ok(Self::None),
            "debuginfo" => Ok(Self::Debuginfo),
            "symbols" => Ok(Self::Symbols),
            other => Err(usage_fmt(format_args!(
                "invalid --strip '{other}'; expected one of: none, debuginfo, symbols"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Debuginfo => "debuginfo",
            Self::Symbols => "symbols",
        }
    }

    /// Returns the `llvm-strip` flag for this mode, or `None` when stripping is disabled.
    pub const fn llvm_strip_flag(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Debuginfo => Some("--strip-debug"),
            Self::Symbols => Some("--strip-all"),
        }
    }
}

impl fmt::Display for StripMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result of verifying an Android `.so` against NDK `DT_NEEDED` libraries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoCheckReport {
    pub errors: Vec<String>,
    pub undefined_count: usize,
    pub resolved_libs: usize,
}

/// Strips ELF symbol version suffixes such as `@LIBC` or `@@LIBC`.
pub fn strip_symbol_version(symbol: &str) -> &str {
    match symbol.find('@') {
        Some(idx) => &symbol[..idx],
        None => symbol,
    }
}

/// Extracts all `DT_NEEDED` shared library basenames from `llvm-readelf -d` output in encounter order.
pub fn parse_dt_needed(readelf_output: &str) -> Vec<String> {
    let mut libs = Vec::new();
    let mut seen = BTreeSet::new();
    for line in readelf_output.lines() {
        let Some(needed_pos) = line.find("(NEEDED)") else {
            continue;
        };
        let rest = &line[needed_pos + "(NEEDED)".len()..];
        let Some(shared_pos) = rest.find("Shared library:") else {
            continue;
        };
        let after = &rest[shared_pos + "Shared library:".len()..];
        let Some(open) = after.find('[') else {
            continue;
        };
        let inside = &after[open + 1..];
        let Some(close) = inside.find(']') else {
            continue;
        };
        let lib = inside[..close].trim();
        if !lib.is_empty() && seen.insert(lib.to_string()) {
            libs.push(lib.to_string());
        }
    }
    libs
}

/// Parses strong undefined dynamic symbols (`U`) from `llvm-nm -D --undefined-only`.
pub fn parse_nm_undefined(nm_output: &str) -> BTreeSet<String> {
    let mut symbols = BTreeSet::new();
    for line in nm_output.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let (kind, name) = if parts.len() == 2 {
            (parts[0], parts[1])
        } else if parts.len() >= 3 {
            (parts[1], parts[2])
        } else {
            continue;
        };
        if kind == "U" {
            symbols.insert(strip_symbol_version(name).to_string());
        }
    }
    symbols
}

/// Parses defined dynamic symbols from `llvm-nm -D --defined-only`.
pub fn parse_nm_defined(nm_output: &str) -> BTreeSet<String> {
    let mut symbols = BTreeSet::new();
    for line in nm_output.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let (kind, name) = if parts.len() >= 3 {
            (parts[1], parts[2])
        } else if parts.len() == 2 {
            (parts[0], parts[1])
        } else {
            continue;
        };
        if !matches!(kind, "U" | "u" | "w" | "v") {
            symbols.insert(strip_symbol_version(name).to_string());
        }
    }
    symbols
}

/// Verifies `so_path` using real NDK tools on disk.
pub fn verify_so(
    so_path: &Path,
    clang: &Path,
    nm: &Path,
    readelf: &Path,
    require_symbols: &[String],
) -> Result<SoCheckReport, CliError> {
    if !so_path.is_file() {
        return Err(error_fmt(format_args!(
            "shared library not found: {}",
            so_path.display()
        )));
    }
    let clang_owned = clang.to_path_buf();
    let mut tool_runner = run_tool;
    verify_so_with(
        so_path,
        nm,
        readelf,
        require_symbols,
        &mut tool_runner,
        &mut |lib| {
            let mut clang_runner = run_tool;
            resolve_ndk_lib(&clang_owned, lib, &mut clang_runner)
        },
    )
}

/// Verifies `so_path` using pluggable command execution and library resolution callbacks (unit-testable).
pub fn verify_so_with<R, L>(
    so_path: &Path,
    nm: &Path,
    readelf: &Path,
    require_symbols: &[String],
    runner: &mut R,
    resolve_lib: &mut L,
) -> Result<SoCheckReport, CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
    L: FnMut(&str) -> Result<Option<PathBuf>, CliError>,
{
    let mut errors = Vec::new();
    let so_name = so_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("library.so");

    let defined_out = runner(
        nm,
        &[
            OsString::from("-D"),
            OsString::from("--defined-only"),
            so_path.as_os_str().to_os_string(),
        ],
    )?;
    let defined_in_so = parse_nm_defined(&defined_out);

    for req in require_symbols {
        if !defined_in_so.contains(req) {
            errors.push(format!(
                "required exported symbol missing from {so_name}: {req}"
            ));
        }
    }

    let undef_out = runner(
        nm,
        &[
            OsString::from("-D"),
            OsString::from("--undefined-only"),
            so_path.as_os_str().to_os_string(),
        ],
    )?;
    let mut undefined = parse_nm_undefined(&undef_out);
    for sym in &defined_in_so {
        undefined.remove(sym);
    }

    let readelf_out = runner(
        readelf,
        &[OsString::from("-d"), so_path.as_os_str().to_os_string()],
    )?;
    let mut needed_queue: VecDeque<String> = parse_dt_needed(&readelf_out).into_iter().collect();
    let mut visited_libs: BTreeSet<String> = BTreeSet::new();
    let mut provided: BTreeSet<String> = BTreeSet::new();
    let mut resolved_libs = 0usize;

    while let Some(lib) = needed_queue.pop_front() {
        if !visited_libs.insert(lib.clone()) {
            continue;
        }
        let Some(lib_path) = resolve_lib(&lib)? else {
            errors.push(format!("DT_NEEDED library not found in NDK sysroot: {lib}"));
            continue;
        };
        resolved_libs += 1;

        let lib_defined = runner(
            nm,
            &[
                OsString::from("-D"),
                OsString::from("--defined-only"),
                lib_path.as_os_str().to_os_string(),
            ],
        )?;
        provided.extend(parse_nm_defined(&lib_defined));

        let lib_needed = runner(
            readelf,
            &[OsString::from("-d"), lib_path.as_os_str().to_os_string()],
        )?;
        for transitive in parse_dt_needed(&lib_needed) {
            if !visited_libs.contains(&transitive) {
                needed_queue.push_back(transitive);
            }
        }
    }

    for sym in undefined.difference(&provided) {
        errors.push(format!(
            "unresolved strong undefined symbol in {so_name}: {sym}"
        ));
    }

    Ok(SoCheckReport {
        errors,
        undefined_count: undefined.len(),
        resolved_libs,
    })
}

/// Unstripped `.so` size threshold (250 MiB) above which `rune android` prints a Cargo profile
/// hint to cut `target/` disk usage and link time while keeping app `file:line` host symbolication.
pub const OVERSIZED_UNSTRIPPED_SO_BYTES: u64 = 250 * 1024 * 1024;

/// Outcome of staging a compiled `.so` for APK packaging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSo {
    /// Path packaged into the APK (`<work_dir>/stripped/<abi>/lib<stem>.so` when stripped, else `so_path`).
    pub packaged_path: PathBuf,
    /// Size of the unstripped `.so` produced in `target/`.
    pub unstripped_bytes: u64,
    /// Size of the `.so` packaged into the APK.
    pub packaged_bytes: u64,
    /// Whether DWARF debug sections were stripped into a staged copy.
    pub stripped: bool,
    /// Non-fatal warning to print to `stderr` when `llvm-strip` is missing or fails.
    pub warning: Option<String>,
    /// Optional profile note when the unstripped `.so` exceeds [`OVERSIZED_UNSTRIPPED_SO_BYTES`].
    pub oversized_note: Option<String>,
}

/// Returns a build note when an unstripped `.so` exceeds [`OVERSIZED_UNSTRIPPED_SO_BYTES`]
/// and `keep_debug_symbols` is `false`.
///
/// `was_stripped` reflects whether DWARF sections were actually stripped from the staged APK copy
/// (as opposed to falling back to packaging the unstripped `.so` when `llvm-strip` is unavailable
/// or fails).
pub fn oversized_unstripped_so_note(
    so_path: &Path,
    unstripped_bytes: u64,
    keep_debug_symbols: bool,
    was_stripped: bool,
) -> Option<String> {
    if keep_debug_symbols || unstripped_bytes <= OVERSIZED_UNSTRIPPED_SO_BYTES {
        return None;
    }
    let mib = unstripped_bytes as f64 / (1024.0 * 1024.0);
    let summary = if was_stripped {
        "before stripping (debug symbols were stripped from the packaged APK while the unstripped copy stays in target/ for lldb/ndk-stack). To cut target/ disk usage and link time while keeping app file:line host symbolication"
    } else {
        "and was packaged unstripped because `llvm-strip` was unavailable or failed. To shrink both target/ and the packaged APK while keeping app file:line host symbolication"
    };
    Some(format!(
        "note: {} is {:.1} MiB {summary}, add to Cargo.toml:\n\
\n\
[profile.dev]\n\
debug = \"line-tables-only\"\n\
\n\
[profile.dev.package.\"*\"]\n\
debug = false",
        so_path.display(),
        mib,
    ))
}

/// Prepares `so_path` for APK packaging using the real NDK `llvm-strip` binary on disk.
///
/// Thin wrapper around [`stage_packaged_so_mode`] mapping `keep_debug_symbols = true` to
/// [`StripMode::None`] and `false` to [`StripMode::Debuginfo`].
pub fn stage_packaged_so(
    so_path: &Path,
    staged_path: &Path,
    keep_debug_symbols: bool,
    llvm_strip: Option<&Path>,
) -> Result<StagedSo, CliError> {
    let strip = if keep_debug_symbols {
        StripMode::None
    } else {
        StripMode::Debuginfo
    };
    stage_packaged_so_mode(so_path, staged_path, strip, llvm_strip)
}

/// Prepares `so_path` for APK packaging with an explicit [`StripMode`] using the real NDK
/// `llvm-strip` binary on disk.
///
/// Never modifies `so_path` in-place: when `strip` is [`StripMode::Debuginfo`] or
/// [`StripMode::Symbols`] and `llvm_strip` is available, runs `llvm-strip <flag> -o <staged_path>
/// <so_path>`, leaving `target/` untouched for `lldb`, `ndk-stack`, and `llvm-symbolizer`.
/// Falls back with a warning to packaging `so_path` unstripped if `llvm-strip` is unavailable or fails.
pub fn stage_packaged_so_mode(
    so_path: &Path,
    staged_path: &Path,
    strip: StripMode,
    llvm_strip: Option<&Path>,
) -> Result<StagedSo, CliError> {
    let mut tool_runner = run_tool;
    stage_packaged_so_mode_with(so_path, staged_path, strip, llvm_strip, &mut tool_runner)
}

/// Prepares `so_path` for APK packaging using a pluggable command runner (unit-testable).
///
/// Thin wrapper around [`stage_packaged_so_mode_with`] mapping `keep_debug_symbols = true` to
/// [`StripMode::None`] and `false` to [`StripMode::Debuginfo`].
pub fn stage_packaged_so_with<R>(
    so_path: &Path,
    staged_path: &Path,
    keep_debug_symbols: bool,
    llvm_strip: Option<&Path>,
    runner: &mut R,
) -> Result<StagedSo, CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
{
    let strip = if keep_debug_symbols {
        StripMode::None
    } else {
        StripMode::Debuginfo
    };
    stage_packaged_so_mode_with(so_path, staged_path, strip, llvm_strip, runner)
}

/// Prepares `so_path` for APK packaging with an explicit [`StripMode`] and pluggable command runner.
pub fn stage_packaged_so_mode_with<R>(
    so_path: &Path,
    staged_path: &Path,
    strip: StripMode,
    llvm_strip: Option<&Path>,
    runner: &mut R,
) -> Result<StagedSo, CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
{
    let meta = fs::metadata(so_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to inspect shared library {}: {err}",
            so_path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(error_fmt(format_args!(
            "shared library not found: {}",
            so_path.display()
        )));
    }
    let unstripped_bytes = meta.len();

    let Some(strip_flag) = strip.llvm_strip_flag() else {
        return Ok(StagedSo {
            packaged_path: so_path.to_path_buf(),
            unstripped_bytes,
            packaged_bytes: unstripped_bytes,
            stripped: false,
            warning: None,
            oversized_note: None,
        });
    };

    if paths_alias_same_file(so_path, staged_path) {
        return Err(error_fmt(format_args!(
            "refusing to strip {} in-place; staged output path {} aliases source",
            so_path.display(),
            staged_path.display()
        )));
    }

    let Some(strip_bin) = llvm_strip else {
        return Ok(StagedSo {
            packaged_path: so_path.to_path_buf(),
            unstripped_bytes,
            packaged_bytes: unstripped_bytes,
            stripped: false,
            warning: Some(format!(
                "warning: `llvm-strip` not found in Android NDK toolchain; packaging unstripped {}",
                so_path.display()
            )),
            oversized_note: oversized_unstripped_so_note(so_path, unstripped_bytes, false, false),
        });
    };

    if let Some(parent) = staged_path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            error_fmt(format_args!(
                "failed to create {}: {err}",
                parent.display()
            ))
        })?;
    }
    if paths_alias_same_file(so_path, staged_path) {
        return Err(error_fmt(format_args!(
            "refusing to strip {} in-place; staged output path {} aliases source",
            so_path.display(),
            staged_path.display()
        )));
    }
    fs::remove_file(staged_path).ok();

    let args = [
        OsString::from(strip_flag),
        OsString::from("-o"),
        staged_path.as_os_str().to_os_string(),
        so_path.as_os_str().to_os_string(),
    ];
    match runner(strip_bin, &args) {
        Ok(_) => match fs::metadata(staged_path) {
            Ok(staged_meta) if staged_meta.is_file() => Ok(StagedSo {
                packaged_path: staged_path.to_path_buf(),
                unstripped_bytes,
                packaged_bytes: staged_meta.len(),
                stripped: true,
                warning: None,
                oversized_note: oversized_unstripped_so_note(so_path, unstripped_bytes, false, true),
            }),
            Ok(_) | Err(_) => {
                fs::remove_file(staged_path).ok();
                Ok(StagedSo {
                    packaged_path: so_path.to_path_buf(),
                    unstripped_bytes,
                    packaged_bytes: unstripped_bytes,
                    stripped: false,
                    warning: Some(format!(
                        "warning: `llvm-strip {strip_flag}` did not produce {}; packaging unstripped {}",
                        staged_path.display(),
                        so_path.display()
                    )),
                    oversized_note: oversized_unstripped_so_note(
                        so_path,
                        unstripped_bytes,
                        false,
                        false,
                    ),
                })
            }
        },
        Err(err) => {
            fs::remove_file(staged_path).ok();
            Ok(StagedSo {
                packaged_path: so_path.to_path_buf(),
                unstripped_bytes,
                packaged_bytes: unstripped_bytes,
                stripped: false,
                warning: Some(format!(
                    "warning: `llvm-strip {strip_flag}` failed for {} ({err}); packaging unstripped {}",
                    so_path.display(),
                    so_path.display()
                )),
                oversized_note: oversized_unstripped_so_note(
                    so_path,
                    unstripped_bytes,
                    false,
                    false,
                ),
            })
        }
    }
}

/// Resolves `path` to a canonicalized path even when the leaf file (or trailing directories)
/// does not exist yet: canonicalizes `path` directly if it exists, otherwise folds `.`/`..`
/// against the current directory and canonicalizes the deepest existing ancestor.
fn resolve_path_for_alias_check(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Some(canon);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if let Ok(canon) = fs::canonicalize(&normalized) {
        return Some(canon);
    }
    let mut cur = normalized.as_path();
    let mut tail: Vec<&OsStr> = Vec::new();
    while let Some(name) = cur.file_name() {
        let Some(parent) = cur.parent() else {
            break;
        };
        tail.push(name);
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let mut out = canon_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return Some(out);
        }
        cur = parent;
    }
    None
}

fn paths_alias_same_file(so_path: &Path, staged_path: &Path) -> bool {
    if so_path == staged_path {
        return true;
    }
    let Ok(canon_so) = fs::canonicalize(so_path) else {
        return false;
    };
    resolve_path_for_alias_check(staged_path).is_some_and(|canon_staged| canon_staged == canon_so)
}

struct WindowsClangWrapper {
    target: String,
    sysroot_triple: String,
    api_level: Option<String>,
}

fn resolve_windows_clang_wrapper(clang: &Path) -> Option<WindowsClangWrapper> {
    let file_name = clang.file_name()?.to_str()?;
    let lower = file_name.to_ascii_lowercase();
    if !lower.ends_with(".cmd") && !lower.ends_with(".bat") {
        return None;
    }
    let stem = &file_name[..file_name.len() - 4];
    let lower_stem = &lower[..lower.len() - 4];
    if !lower_stem.ends_with("-clang") {
        return None;
    }
    let target = &stem[..stem.len() - "-clang".len()];
    let raw_triple = target.trim_end_matches(|c: char| c.is_ascii_digit());
    if raw_triple.is_empty() {
        return None;
    }
    let api_digits = &target[raw_triple.len()..];
    let sysroot_triple = if raw_triple.eq_ignore_ascii_case("armv7a-linux-androideabi") {
        "arm-linux-androideabi".to_string()
    } else {
        raw_triple.to_string()
    };
    Some(WindowsClangWrapper {
        target: target.to_string(),
        sysroot_triple,
        api_level: (!api_digits.is_empty()).then(|| api_digits.to_string()),
    })
}

fn resolve_ndk_sysroot_lib(
    clang: &Path,
    wrapper: &WindowsClangWrapper,
    lib_name: &str,
) -> Option<PathBuf> {
    if lib_name.is_empty() || lib_name == "." || lib_name == ".." || lib_name.contains(['/', '\\']) {
        return None;
    }
    let prebuilt_dir = clang.parent()?.parent()?;
    let triple_dir = prebuilt_dir
        .join("sysroot")
        .join("usr")
        .join("lib")
        .join(&wrapper.sysroot_triple);
    if let Some(api) = &wrapper.api_level {
        let api_lib = triple_dir.join(api).join(lib_name);
        if api_lib.is_file() {
            return Some(api_lib);
        }
    }
    let base_lib = triple_dir.join(lib_name);
    base_lib.is_file().then_some(base_lib)
}

fn parse_print_file_name(out: &str, lib_name: &str) -> Option<PathBuf> {
    let trimmed = out.trim();
    if trimmed.is_empty() || trimmed == lib_name {
        return None;
    }
    let path = PathBuf::from(trimmed);
    path.is_file().then_some(path)
}

pub(crate) fn resolve_ndk_lib<R>(
    clang: &Path,
    lib_name: &str,
    runner: &mut R,
) -> Result<Option<PathBuf>, CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
{
    let print_arg = OsString::from(format!("-print-file-name={lib_name}"));
    if let Some(wrapper) = resolve_windows_clang_wrapper(clang) {
        let target_args = [
            OsString::from("-target"),
            OsString::from(&wrapper.target),
            print_arg,
        ];
        let native_clang = clang.with_file_name("clang.exe");
        if native_clang.is_file()
            && let Ok(out) = runner(&native_clang, &target_args)
            && let Some(found) = parse_print_file_name(&out, lib_name)
        {
            return Ok(Some(found));
        }
        if let Some(found) = resolve_ndk_sysroot_lib(clang, &wrapper, lib_name) {
            return Ok(Some(found));
        }
        let out = runner(clang, &target_args)?;
        return Ok(parse_print_file_name(&out, lib_name));
    }
    let out = runner(clang, &[print_arg])?;
    Ok(parse_print_file_name(&out, lib_name))
}

fn run_tool(program: &Path, args: &[OsString]) -> Result<String, CliError> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            error_fmt(format_args!(
                "failed to execute {}: {err}",
                program.display()
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else if !stdout.trim().is_empty() {
            stdout.trim()
        } else {
            "non-zero exit status"
        };
        return Err(error_fmt(format_args!(
            "command failed ({}): {detail}",
            program.display()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}