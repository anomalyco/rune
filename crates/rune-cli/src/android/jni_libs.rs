//! Discovery, validation, staging, and APK entry assembly for extra Android shared libraries
//! supplied via Gradle-style `jniLibs` directories (`<dir>/<abi>/*.so`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::android::AndroidAbi;
use crate::android::so::{
    SoCheckReport, StagedSo, StripMode, parse_dt_needed, parse_nm_defined, parse_nm_undefined,
    resolve_ndk_lib, run_tool, stage_packaged_so_mode_with,
};
use crate::android::zip::{ApkZipEntry, ZipCompression};
use crate::args::error_fmt;

/// Result of staging the main Cargo-built `.so` and any extra `jniLibs` `.so` files for one ABI.
#[derive(Debug, Clone)]
pub struct StagedAbiNativeLibs {
    /// Main native library staging outcome (includes optional Cargo `[profile.dev]` oversized note).
    pub main: StagedSo,
    /// Extra `jniLibs` staging outcomes in deterministic filename order: `(file_name, source_path, staged)`.
    pub extras: Vec<(String, PathBuf, StagedSo)>,
    /// Packaged `(file_name, bytes)` entries for `lib/<abi>/<file_name>`, main library first
    /// followed by extra `jniLibs` entries in sorted filename order.
    pub entries: Vec<(String, Vec<u8>)>,
}

/// Validates that every configured `jni_libs` directory exists, is a directory, and does not
/// place `.so` files directly at its root instead of under `<dir>/<abi>/*.so`.
pub fn validate_jni_lib_dirs(jni_lib_dirs: &[PathBuf]) -> Result<(), CliError> {
    for dir in jni_lib_dirs {
        let dir_meta = match fs::metadata(dir) {
            Ok(meta) => meta,
            Err(err) => {
                if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(error_fmt(format_args!(
                        "Android jni-libs directory is a broken symlink: {} ({err})",
                        dir.display()
                    )));
                }
                if err.kind() == io::ErrorKind::NotFound {
                    return Err(error_fmt(format_args!(
                        "Android jni-libs directory does not exist: {}",
                        dir.display()
                    )));
                }
                return Err(error_fmt(format_args!(
                    "failed to inspect Android jni-libs directory {}: {err}",
                    dir.display()
                )));
            }
        };
        if !dir_meta.is_dir() {
            return Err(error_fmt(format_args!(
                "Android jni-libs path is not a directory: {}",
                dir.display()
            )));
        }

        let mut top_level_sos = Vec::new();
        for entry in fs::read_dir(dir)
            .map_err(|err| error_fmt(format_args!("failed to read {}: {err}", dir.display())))?
        {
            let entry = entry.map_err(|err| {
                error_fmt(format_args!("failed to read {}: {err}", dir.display()))
            })?;
            let path = entry.path();
            let file_name = entry.file_name();
            if !looks_like_so_os_name(&file_name) {
                continue;
            }
            let ft = entry.file_type().map_err(|err| {
                error_fmt(format_args!("failed to inspect {}: {err}", path.display()))
            })?;
            let is_file = if ft.is_symlink() {
                let target_meta = fs::metadata(&path).map_err(|err| {
                    error_fmt(format_args!(
                        "broken symlink in Android jni-libs directory {}: {err}",
                        path.display()
                    ))
                })?;
                target_meta.is_file()
            } else {
                ft.is_file()
            };
            if !is_file {
                continue;
            }
            let name = validate_so_filename(&file_name, &path)?;
            top_level_sos.push(name);
        }
        if !top_level_sos.is_empty() {
            rune_core::sort::small_sort_unstable_by(&mut top_level_sos, |a, b| a < b);
            let sample = &top_level_sos[0];
            return Err(error_fmt(format_args!(
                "found `{sample}` directly in Android jni-libs directory {}; expected Gradle jniLibs layout `<dir>/<abi>/*.so` (for example `{}/arm64-v8a/{sample}`)",
                dir.display(),
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Discovers extra `.so` files for one `abi` across `jni_lib_dirs` (`<dir>/<abi>/*.so`).
///
/// Rejects collisions with `main_lib_filename` (e.g. `libmy_app.so`) and duplicate filenames
/// across distinct `jni_lib_dirs` for the same ABI. Identical canonicalized directories listed
/// more than once are deduplicated cleanly.
pub fn collect_jni_libs_for_abi(
    jni_lib_dirs: &[PathBuf],
    abi: AndroidAbi,
    main_lib_filename: &str,
) -> Result<BTreeMap<String, PathBuf>, CliError> {
    if jni_lib_dirs.is_empty() {
        return Ok(BTreeMap::new());
    }
    validate_jni_lib_dirs(jni_lib_dirs)?;
    collect_jni_libs_for_abi_validated(jni_lib_dirs, abi, main_lib_filename)
}

/// Discovers extra `.so` files for all requested `abis` across `jni_lib_dirs`.
pub fn collect_jni_libs(
    jni_lib_dirs: &[PathBuf],
    abis: &[AndroidAbi],
    main_lib_filename: &str,
) -> Result<BTreeMap<AndroidAbi, BTreeMap<String, PathBuf>>, CliError> {
    if jni_lib_dirs.is_empty() {
        return Ok(BTreeMap::new());
    }
    validate_jni_lib_dirs(jni_lib_dirs)?;
    let mut out = BTreeMap::new();
    for &abi in abis {
        let libs = collect_jni_libs_for_abi_validated(jni_lib_dirs, abi, main_lib_filename)?;
        if !libs.is_empty() {
            out.insert(abi, libs);
        }
    }
    Ok(out)
}

fn collect_jni_libs_for_abi_validated(
    jni_lib_dirs: &[PathBuf],
    abi: AndroidAbi,
    main_lib_filename: &str,
) -> Result<BTreeMap<String, PathBuf>, CliError> {
    let mut seen_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut out: BTreeMap<String, PathBuf> = BTreeMap::new();

    for dir in jni_lib_dirs {
        let dedup_key = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if !seen_dirs.insert(dedup_key) {
            continue;
        }

        let abi_dir = dir.join(abi.as_str());
        let abi_sym_meta = match fs::symlink_metadata(&abi_dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(error_fmt(format_args!(
                    "failed to inspect Android jni-libs ABI path {}: {err}",
                    abi_dir.display()
                )));
            }
        };
        let abi_meta = match fs::metadata(&abi_dir) {
            Ok(meta) => meta,
            Err(err) => {
                if abi_sym_meta.file_type().is_symlink() {
                    return Err(error_fmt(format_args!(
                        "Android jni-libs ABI path is a broken symlink: {} ({err})",
                        abi_dir.display()
                    )));
                }
                return Err(error_fmt(format_args!(
                    "failed to inspect Android jni-libs ABI path {}: {err}",
                    abi_dir.display()
                )));
            }
        };
        if !abi_meta.is_dir() {
            return Err(error_fmt(format_args!(
                "Android jni-libs ABI path is not a directory: {}",
                abi_dir.display()
            )));
        }

        let mut found: Vec<(String, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&abi_dir).map_err(|err| {
            error_fmt(format_args!("failed to read {}: {err}", abi_dir.display()))
        })? {
            let entry = entry.map_err(|err| {
                error_fmt(format_args!("failed to read {}: {err}", abi_dir.display()))
            })?;
            let path = entry.path();
            let file_name = entry.file_name();
            let ft = entry.file_type().map_err(|err| {
                error_fmt(format_args!("failed to inspect {}: {err}", path.display()))
            })?;
            let target_is_file = if ft.is_symlink() {
                let target_meta = fs::metadata(&path).map_err(|err| {
                    error_fmt(format_args!(
                        "broken symlink in Android jni-libs ABI directory {}: {err}",
                        path.display()
                    ))
                })?;
                target_meta.is_file()
            } else {
                ft.is_file()
            };
            if !looks_like_so_os_name(&file_name) {
                continue;
            }
            if !target_is_file {
                return Err(error_fmt(format_args!(
                    "Android jni-libs .so entry is not a regular file: {}",
                    path.display()
                )));
            }
            let name = validate_so_filename(&file_name, &path)?;
            found.push((name, path));
        }

        rune_core::sort::small_sort_unstable_by(&mut found, |a, b| a.0 < b.0);
        for (name, path) in found {
            if name == main_lib_filename {
                return Err(error_fmt(format_args!(
                    "jni-libs entry {} collides with built native library lib/{}/{main_lib_filename}",
                    path.display(),
                    abi.as_str()
                )));
            }
            if let Some(prev) = out.get(&name) {
                return Err(error_fmt(format_args!(
                    "duplicate jni-libs library `{name}` for ABI {abi}: found in both {} and {}",
                    prev.display(),
                    path.display()
                )));
            }
            out.insert(name, path);
        }
    }

    Ok(out)
}

fn looks_like_so_os_name(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    bytes.len() > ".so".len() && bytes.ends_with(b".so")
}

fn validate_so_filename(file_name: &OsStr, path: &Path) -> Result<String, CliError> {
    let Some(name) = file_name.to_str() else {
        return Err(error_fmt(format_args!(
            "Android jni-libs .so entry has a non-UTF-8 filename: {}",
            path.display()
        )));
    };
    if name.contains(['\\', '/']) || name.chars().any(char::is_control) {
        return Err(error_fmt(format_args!(
            "invalid Android jni-libs .so filename {:?} at {}: filename cannot contain path separators or control characters",
            name,
            path.display()
        )));
    }
    Ok(name.to_string())
}

/// Stages and reads the main native `.so` and all extra `jniLibs` `.so` files for one ABI
/// using the real NDK `llvm-strip` binary on disk.
pub fn stage_abi_native_libs(
    abi: AndroidAbi,
    main_so: &Path,
    main_lib_filename: &str,
    extra_sos: &BTreeMap<String, PathBuf>,
    work_dir: &Path,
    strip: StripMode,
    llvm_strip: Option<&Path>,
) -> Result<StagedAbiNativeLibs, CliError> {
    let mut tool_runner = run_tool;
    stage_abi_native_libs_with(
        abi,
        main_so,
        main_lib_filename,
        extra_sos,
        work_dir,
        strip,
        llvm_strip,
        &mut tool_runner,
    )
}

/// Stages and reads the main native `.so` and all extra `jniLibs` `.so` files for one ABI
/// using a pluggable command runner (unit-testable).
#[allow(clippy::too_many_arguments)]
pub fn stage_abi_native_libs_with<R>(
    abi: AndroidAbi,
    main_so: &Path,
    main_lib_filename: &str,
    extra_sos: &BTreeMap<String, PathBuf>,
    work_dir: &Path,
    strip: StripMode,
    llvm_strip: Option<&Path>,
    runner: &mut R,
) -> Result<StagedAbiNativeLibs, CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
{
    let strip_dir = work_dir.join("stripped").join(abi.as_str());
    let main_staged = stage_packaged_so_mode_with(
        main_so,
        &strip_dir.join(main_lib_filename),
        strip,
        llvm_strip,
        runner,
    )?;
    let main_bytes = fs::read(&main_staged.packaged_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read {}: {err}",
            main_staged.packaged_path.display()
        ))
    })?;

    let mut entries = Vec::with_capacity(1 + extra_sos.len());
    entries.push((main_lib_filename.to_string(), main_bytes));

    let mut extras = Vec::with_capacity(extra_sos.len());
    for (file_name, src_path) in extra_sos {
        let mut staged = stage_packaged_so_mode_with(
            src_path,
            &strip_dir.join(file_name),
            strip,
            llvm_strip,
            runner,
        )?;
        staged.oversized_note = None;
        let bytes = fs::read(&staged.packaged_path).map_err(|err| {
            error_fmt(format_args!(
                "failed to read {}: {err}",
                staged.packaged_path.display()
            ))
        })?;
        entries.push((file_name.clone(), bytes));
        extras.push((file_name.clone(), src_path.clone(), staged));
    }

    Ok(StagedAbiNativeLibs {
        main: main_staged,
        extras,
        entries,
    })
}

/// Assembles `classes*.dex` and `lib/<abi>/*.so` ZIP entries for one planned APK, applying the
/// same compression mode to both the main library and any extra `jniLibs` libraries.
pub fn build_apk_zip_entries<'a>(
    dex_bytes: &'a [(String, Vec<u8>)],
    abi_libs: &'a BTreeMap<AndroidAbi, Vec<(String, Vec<u8>)>>,
    plan_abis: &[AndroidAbi],
    compression: ZipCompression,
) -> Result<Vec<ApkZipEntry<'a>>, CliError> {
    let lib_count: usize = plan_abis
        .iter()
        .filter_map(|abi| abi_libs.get(abi).map(Vec::len))
        .sum();
    let mut entries = Vec::with_capacity(dex_bytes.len() + lib_count);
    for (name, bytes) in dex_bytes {
        entries.push(ApkZipEntry {
            name: name.clone(),
            data: bytes,
            compression,
        });
    }
    for &abi in plan_abis {
        let libs = abi_libs.get(&abi).ok_or_else(|| {
            error_fmt(format_args!("missing built native library for ABI {abi}"))
        })?;
        for (file_name, bytes) in libs {
            entries.push(ApkZipEntry {
                name: format!("lib/{}/{file_name}", abi.as_str()),
                data: bytes,
                compression,
            });
        }
    }
    Ok(entries)
}

/// Verifies `main_so` and any extra packaged `jniLibs` `.so` files for the same ABI using real
/// NDK tools on disk.
///
/// `DT_NEEDED` entries resolve against `extra_sos` (filename -> path on disk) before falling
/// back to the NDK sysroot, matching Android's runtime lookup order.
pub fn verify_so_set(
    main_so: &Path,
    extra_sos: &BTreeMap<String, PathBuf>,
    has_jni_libs: bool,
    clang: &Path,
    nm: &Path,
    readelf: &Path,
    require_symbols: &[String],
) -> Result<SoCheckReport, CliError> {
    if !main_so.is_file() {
        return Err(error_fmt(format_args!(
            "shared library not found: {}",
            main_so.display()
        )));
    }
    for extra_path in extra_sos.values() {
        if !extra_path.is_file() {
            return Err(error_fmt(format_args!(
                "shared library not found: {}",
                extra_path.display()
            )));
        }
    }
    let clang_owned = clang.to_path_buf();
    let mut tool_runner = run_tool;
    verify_so_set_with(
        main_so,
        extra_sos,
        has_jni_libs,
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

#[derive(Default)]
struct SoInspectCache {
    defined: BTreeMap<PathBuf, BTreeSet<String>>,
    needed: BTreeMap<PathBuf, Vec<String>>,
}

impl SoInspectCache {
    fn defined_symbols<R>(
        &mut self,
        nm: &Path,
        so_path: &Path,
        runner: &mut R,
    ) -> Result<&BTreeSet<String>, CliError>
    where
        R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
    {
        if !self.defined.contains_key(so_path) {
            let out = runner(
                nm,
                &[
                    OsString::from("-D"),
                    OsString::from("--defined-only"),
                    so_path.as_os_str().to_os_string(),
                ],
            )?;
            self.defined
                .insert(so_path.to_path_buf(), parse_nm_defined(&out));
        }
        Ok(&self.defined[so_path])
    }

    fn dt_needed<R>(
        &mut self,
        readelf: &Path,
        so_path: &Path,
        runner: &mut R,
    ) -> Result<&[String], CliError>
    where
        R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
    {
        if !self.needed.contains_key(so_path) {
            let out = runner(
                readelf,
                &[OsString::from("-d"), so_path.as_os_str().to_os_string()],
            )?;
            self.needed
                .insert(so_path.to_path_buf(), parse_dt_needed(&out));
        }
        Ok(self.needed[so_path].as_slice())
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_dt_needed_closure<R, L>(
    root_name: &str,
    initial_needed: &[String],
    nm: &Path,
    readelf: &Path,
    cache: &mut SoInspectCache,
    resolved_paths: &mut BTreeSet<PathBuf>,
    runner: &mut R,
    resolve_lib: &mut L,
) -> Result<(BTreeSet<String>, Vec<String>), CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
    L: FnMut(&str) -> Result<Option<PathBuf>, CliError>,
{
    let mut needed_queue: VecDeque<String> = initial_needed.iter().cloned().collect();
    let mut visited_libs: BTreeSet<String> = BTreeSet::new();
    visited_libs.insert(root_name.to_string());
    let mut provided: BTreeSet<String> = BTreeSet::new();
    let mut missing = Vec::new();

    while let Some(lib) = needed_queue.pop_front() {
        if !visited_libs.insert(lib.clone()) {
            continue;
        }
        let Some(lib_path) = resolve_lib(&lib)? else {
            missing.push(lib);
            continue;
        };
        resolved_paths.insert(lib_path.clone());

        provided.extend(cache.defined_symbols(nm, &lib_path, runner)?.iter().cloned());
        let transitive: Vec<String> = cache.dt_needed(readelf, &lib_path, runner)?.to_vec();
        for dep in transitive {
            if !visited_libs.contains(&dep) {
                needed_queue.push_back(dep);
            }
        }
    }

    Ok((provided, missing))
}

/// Verifies `main_so` and any extra packaged `jniLibs` `.so` files using pluggable command
/// execution and NDK library resolution callbacks (unit-testable).
#[allow(clippy::too_many_arguments)]
pub fn verify_so_set_with<R, L>(
    main_so: &Path,
    extra_sos: &BTreeMap<String, PathBuf>,
    has_jni_libs: bool,
    nm: &Path,
    readelf: &Path,
    require_symbols: &[String],
    runner: &mut R,
    resolve_ndk: &mut L,
) -> Result<SoCheckReport, CliError>
where
    R: FnMut(&Path, &[OsString]) -> Result<String, CliError>,
    L: FnMut(&str) -> Result<Option<PathBuf>, CliError>,
{
    let mut errors = Vec::new();
    let mut cache = SoInspectCache::default();
    let has_jni_libs = has_jni_libs || !extra_sos.is_empty();
    let missing_where = if has_jni_libs {
        "NDK sysroot or jni-libs"
    } else {
        "NDK sysroot"
    };

    let main_name = main_so
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("library.so");
    let defined_in_main = cache.defined_symbols(nm, main_so, runner)?.clone();
    for req in require_symbols {
        if !defined_in_main.contains(req) {
            errors.push(format!(
                "required exported symbol missing from {main_name}: {req}"
            ));
        }
    }

    let undef_out = runner(
        nm,
        &[
            OsString::from("-D"),
            OsString::from("--undefined-only"),
            main_so.as_os_str().to_os_string(),
        ],
    )?;
    let mut main_undefined = parse_nm_undefined(&undef_out);
    for sym in &defined_in_main {
        main_undefined.remove(sym);
    }

    let main_needed = cache.dt_needed(readelf, main_so, runner)?.to_vec();
    let mut resolved_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let (main_provided, main_missing) = resolve_dt_needed_closure(
        main_name,
        &main_needed,
        nm,
        readelf,
        &mut cache,
        &mut resolved_paths,
        runner,
        &mut |lib| match extra_sos.get(lib) {
            Some(path) => Ok(Some(path.clone())),
            None => resolve_ndk(lib),
        },
    )?;

    let mut reported_missing = BTreeSet::new();
    for lib in main_missing {
        reported_missing.insert(lib.clone());
        errors.push(format!("DT_NEEDED library not found in {missing_where}: {lib}"));
    }
    for sym in main_undefined.difference(&main_provided) {
        errors.push(format!(
            "unresolved strong undefined symbol in {main_name}: {sym}"
        ));
    }

    let mut undefined_count = main_undefined.len();
    for (extra_name, extra_path) in extra_sos {
        let defined_in_extra = cache.defined_symbols(nm, extra_path, runner)?.clone();
        let extra_undef_out = runner(
            nm,
            &[
                OsString::from("-D"),
                OsString::from("--undefined-only"),
                extra_path.as_os_str().to_os_string(),
            ],
        )?;
        let mut extra_undefined = parse_nm_undefined(&extra_undef_out);
        for sym in &defined_in_extra {
            extra_undefined.remove(sym);
        }
        undefined_count += extra_undefined.len();

        let extra_needed = cache.dt_needed(readelf, extra_path, runner)?.to_vec();
        let (extra_provided, extra_missing) = resolve_dt_needed_closure(
            extra_name,
            &extra_needed,
            nm,
            readelf,
            &mut cache,
            &mut resolved_paths,
            runner,
            &mut |lib| {
                if lib == main_name {
                    Ok(Some(main_so.to_path_buf()))
                } else if let Some(path) = extra_sos.get(lib) {
                    Ok(Some(path.clone()))
                } else {
                    resolve_ndk(lib)
                }
            },
        )?;
        for lib in extra_missing {
            if reported_missing.insert(lib.clone()) {
                errors.push(format!(
                    "DT_NEEDED library of {extra_name} not found in {missing_where}: {lib}"
                ));
            }
        }
        for sym in &extra_undefined {
            if !extra_provided.contains(sym)
                && !defined_in_main.contains(sym)
                && !main_provided.contains(sym)
            {
                errors.push(format!(
                    "unresolved strong undefined symbol in {extra_name}: {sym}"
                ));
            }
        }
    }

    Ok(SoCheckReport {
        errors,
        undefined_count,
        resolved_libs: resolved_paths.len(),
    })
}
