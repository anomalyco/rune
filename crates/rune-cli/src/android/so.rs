//! Native Rust verification and staged debug-symbol stripping for Android shared libraries (`.so`).
//!
//! Replaces `python3 scripts/check_android_so.py` with zero external runtime dependencies beyond
//! the NDK's own `clang`, `llvm-nm`, `llvm-readelf`, and optional `llvm-strip`.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::CliError;
use crate::args::error_fmt;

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
pub fn oversized_unstripped_so_note(
    so_path: &Path,
    unstripped_bytes: u64,
    keep_debug_symbols: bool,
) -> Option<String> {
    if keep_debug_symbols || unstripped_bytes <= OVERSIZED_UNSTRIPPED_SO_BYTES {
        return None;
    }
    let mib = unstripped_bytes as f64 / (1024.0 * 1024.0);
    Some(format!(
        "note: {} is {:.1} MiB before stripping (debug symbols are stripped from the packaged APK \
while the unstripped copy stays in target/ for lldb/ndk-stack). To cut target/ disk usage \
and link time while keeping app file:line host symbolication, add to Cargo.toml:\n\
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
/// Never modifies `so_path` in-place: when `keep_debug_symbols` is `false` and `llvm_strip` is
/// available, runs `llvm-strip --strip-debug -o <staged_path> <so_path>`, leaving `target/`
/// untouched for `lldb`, `ndk-stack`, and `llvm-symbolizer`. Falls back with a warning to
/// packaging `so_path` unstripped if `llvm-strip` is unavailable or fails.
pub fn stage_packaged_so(
    so_path: &Path,
    staged_path: &Path,
    keep_debug_symbols: bool,
    llvm_strip: Option<&Path>,
) -> Result<StagedSo, CliError> {
    let mut tool_runner = run_tool;
    stage_packaged_so_with(
        so_path,
        staged_path,
        keep_debug_symbols,
        llvm_strip,
        &mut tool_runner,
    )
}

/// Prepares `so_path` for APK packaging using a pluggable command runner (unit-testable).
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

    if keep_debug_symbols {
        return Ok(StagedSo {
            packaged_path: so_path.to_path_buf(),
            unstripped_bytes,
            packaged_bytes: unstripped_bytes,
            stripped: false,
            warning: None,
            oversized_note: None,
        });
    }

    let oversized_note =
        oversized_unstripped_so_note(so_path, unstripped_bytes, keep_debug_symbols);

    if so_path == staged_path {
        return Err(error_fmt(format_args!(
            "refusing to strip {} in-place; staged output path must differ from source",
            so_path.display()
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
            oversized_note,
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
    fs::remove_file(staged_path).ok();

    let args = [
        OsString::from("--strip-debug"),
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
                oversized_note,
            }),
            Ok(_) | Err(_) => {
                fs::remove_file(staged_path).ok();
                Ok(StagedSo {
                    packaged_path: so_path.to_path_buf(),
                    unstripped_bytes,
                    packaged_bytes: unstripped_bytes,
                    stripped: false,
                    warning: Some(format!(
                        "warning: `llvm-strip --strip-debug` did not produce {}; packaging unstripped {}",
                        staged_path.display(),
                        so_path.display()
                    )),
                    oversized_note,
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
                    "warning: `llvm-strip --strip-debug` failed for {} ({err}); packaging unstripped {}",
                    so_path.display(),
                    so_path.display()
                )),
                oversized_note,
            })
        }
    }
}

fn resolve_ndk_lib<R>(
    clang: &Path,
    lib_name: &str,
    runner: &mut R,
) -> Result<Option<PathBuf>, CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
{
    let arg = OsString::from(format!("-print-file-name={lib_name}"));
    let out = runner(clang, &[arg])?;
    let trimmed = out.trim();
    if trimmed.is_empty() || trimmed == lib_name {
        return Ok(None);
    }
    let path = PathBuf::from(trimmed);
    Ok(path.is_file().then_some(path))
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