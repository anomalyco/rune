//! Discovery, validation, extraction, and staging for `.jar` and `.aar` Android libraries
//! supplied via `--library <path>` / `libraries = [...]`.
//!
//! Follows the standard Android Library Archive (`.aar`) and JAR packaging layout:
//! - `.jar` files and `.aar` `classes.jar` + `libs/*.jar` go on `kotlinc`/`javac` classpaths
//!   and into `d8`/`R8` (detecting user-supplied `kotlin-stdlib` via `kotlin/Unit.class` to avoid
//!   duplicate-class failures with `kotlinc`'s bundled stdlib);
//! - `.aar` `res/` directories compile via `aapt2 compile --dir` and link via `aapt2 link` with
//!   `--auto-add-overlay` and `--extra-packages` so each library gets its own `R` class;
//! - `.aar` `assets/` directories pass via `aapt2 link -A`;
//! - `.aar` `AndroidManifest.xml` files merge into the app's manifest via `manifest_merge`;
//! - `.aar` `proguard.txt` and JAR `META-INF/proguard/*` consumer rules feed R8 when minifying;
//! - `.aar` `jni/<abi>/*.so` libraries stage alongside `jni_libs` for verification, stripping,
//!   and APK packaging;
//! - non-class Java classpath resources (e.g. `okhttp3/internal/publicsuffix/publicsuffixes.gz`,
//!   merged `META-INF/services/*`) pack into the APK while excluding JAR signatures and metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::android::AndroidAbi;
use crate::android::manifest::{ExtractNativeLibsPatch, ensure_extract_native_libs_true};
use crate::android::manifest_merge::{merge_android_manifests, parse_aar_manifest_package};
use crate::android::zip::{ApkZipEntry, MAX_ZIP_ARCHIVE_BYTES, ZipArchive, ZipCompression};
use crate::args::error_fmt;

/// Supported Android JVM/library archive formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryKind {
    Jar,
    Aar,
}

/// One validated, deduplicated library archive path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredLibrary {
    pub path: PathBuf,
    pub kind: LibraryKind,
}

/// Unpacked and indexed contents of all configured `.jar` and `.aar` libraries.
#[derive(Debug, Clone, Default)]
pub struct PreparedAndroidLibraries {
    /// All JAR files (standalone `.jar` + AAR `classes.jar` / `libs/*.jar`) in classpath order.
    pub compile_jars: Vec<PathBuf>,
    /// Display label of the first library JAR that already bundles `kotlin-stdlib`
    /// (`kotlin/Unit.class`), when present.
    pub kotlin_stdlib_provider: Option<String>,
    /// Extracted non-empty AAR `res/` directories in library priority order.
    pub aar_res_dirs: Vec<PathBuf>,
    /// Extracted non-empty AAR `assets/` directories in library priority order.
    pub aar_asset_dirs: Vec<PathBuf>,
    /// Distinct AAR manifest `package` identifiers in library priority order.
    pub aar_packages: Vec<String>,
    /// `(display_label, AndroidManifest.xml text)` for each AAR shipping a manifest.
    pub aar_manifests: Vec<(String, String)>,
    /// Extracted AAR `jni/` root directories (`<dir>/<abi>/*.so`) with at least one `.so`.
    pub jni_lib_dirs: Vec<PathBuf>,
    /// Extracted consumer R8/ProGuard rule files (`proguard.txt` and `META-INF/proguard/*`).
    pub proguard_files: Vec<PathBuf>,
    /// Non-class Java classpath resources to pack into the APK (sorted by entry name).
    pub java_resources: Vec<(String, Vec<u8>)>,
}

/// Validates and expands configured `--library` / `libraries` paths into an ordered, deduplicated
/// list of `.jar` and `.aar` files.
///
/// Accepts individual `.jar`/`.aar` files as well as directories containing `.jar`/`.aar` files
/// (walked safely without following in-tree symlinks, sorted lexically per directory).
pub fn discover_android_libraries(paths: &[PathBuf]) -> Result<Vec<DiscoveredLibrary>, CliError> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();

    for path in paths {
        if path.as_os_str().is_empty() {
            return Err(CliError::usage(
                "--library requires a `.jar`, `.aar`, or directory path",
            ));
        }
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(error_fmt(format_args!(
                        "Android library path is a broken symlink: {} ({err})",
                        path.display()
                    )));
                }
                if err.kind() == io::ErrorKind::NotFound {
                    return Err(error_fmt(format_args!(
                        "Android library path does not exist: {}",
                        path.display()
                    )));
                }
                return Err(error_fmt(format_args!(
                    "failed to inspect Android library path {}: {err}",
                    path.display()
                )));
            }
        };

        if meta.is_file() {
            let Some(kind) = classify_library_path(path) else {
                return Err(error_fmt(format_args!(
                    "unsupported Android library file {}: expected `.jar` or `.aar`",
                    path.display()
                )));
            };
            push_dedup_library(&mut out, &mut seen, path.clone(), kind);
        } else if meta.is_dir() {
            let mut found_in_dir = Vec::new();
            crate::fs_safe::walk_dir_regular_files(path, |file_path, _file_meta| {
                if let Some(kind) = classify_library_path(&file_path) {
                    found_in_dir.push((file_path, kind));
                }
                Ok(ControlFlow::Continue(()))
            })?;
            if found_in_dir.is_empty() {
                return Err(error_fmt(format_args!(
                    "no `.jar` or `.aar` libraries found in Android library directory: {}",
                    path.display()
                )));
            }
            for (file_path, kind) in found_in_dir {
                push_dedup_library(&mut out, &mut seen, file_path, kind);
            }
        } else {
            return Err(error_fmt(format_args!(
                "Android library path is not a regular file or directory: {}",
                path.display()
            )));
        }
    }

    Ok(out)
}

/// Unpacks `.aar` archives and inspects `.jar` archives into `staging_root`, producing all
/// classpath, resource, manifest, ProGuard, native library, and Java resource inputs.
pub fn prepare_android_libraries(
    libraries: &[DiscoveredLibrary],
    staging_root: &Path,
) -> Result<PreparedAndroidLibraries, CliError> {
    let mut prepared = PreparedAndroidLibraries::default();
    if libraries.is_empty() {
        return Ok(prepared);
    }

    let mut seen_packages: BTreeSet<String> = BTreeSet::new();
    let mut services: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut resources: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for (idx, lib) in libraries.iter().enumerate() {
        let stem = sanitize_stage_stem(lib.path.file_stem().and_then(|s| s.to_str()));
        let lib_stage_dir = staging_root.join(format!("{idx:03}-{stem}"));

        match lib.kind {
            LibraryKind::Jar => {
                let bytes = fs::read(&lib.path).map_err(|err| {
                    error_fmt(format_args!(
                        "failed to read Android JAR library {}: {err}",
                        lib.path.display()
                    ))
                })?;
                prepared.compile_jars.push(lib.path.clone());
                inspect_jar_bytes(
                    &bytes,
                    &lib.path.display().to_string(),
                    &lib_stage_dir.join("proguard"),
                    &mut prepared.kotlin_stdlib_provider,
                    &mut prepared.proguard_files,
                    &mut services,
                    &mut resources,
                )?;
            }
            LibraryKind::Aar => {
                prepare_aar(
                    &lib.path,
                    &lib_stage_dir,
                    &mut prepared,
                    &mut seen_packages,
                    &mut services,
                    &mut resources,
                )?;
            }
        }
    }

    for (service_path, providers) in services {
        if !providers.is_empty() {
            let mut body = providers.join("\n");
            body.push('\n');
            resources.insert(service_path, body.into_bytes());
        }
    }
    prepared.java_resources = resources.into_iter().collect();

    Ok(prepared)
}

/// Filters AAR packages for `aapt2 link --extra-packages`, omitting the app's own `package`.
pub fn filter_extra_packages(aar_packages: &[String], app_package: &str) -> Vec<String> {
    let mut out = Vec::new();
    for pkg in aar_packages {
        if pkg != app_package && !out.contains(pkg) {
            out.push(pkg.clone());
        }
    }
    out
}

/// Orders compiled resource archives for `aapt2 link --auto-add-overlay`:
/// lowest-priority library first (positional), higher-priority libraries next (`-R`),
/// and the app's own compiled resources last (`-R`, highest priority).
pub fn order_compiled_res_zips(
    app_res_zip: Option<&Path>,
    aar_res_zips: &[PathBuf],
) -> Vec<PathBuf> {
    let mut ordered = Vec::with_capacity(aar_res_zips.len() + usize::from(app_res_zip.is_some()));
    for zip in aar_res_zips.iter().rev() {
        ordered.push(zip.clone());
    }
    if let Some(app_zip) = app_res_zip {
        ordered.push(app_zip.to_path_buf());
    }
    ordered
}

/// Produces the effective `AndroidManifest.xml` path handed to `aapt2 link`, merging any AAR
/// manifests and applying `android:extractNativeLibs="true"` when `compress_native_libs` is set.
pub fn stage_effective_manifest(
    app_manifest_path: &Path,
    app_package: &str,
    min_sdk: u32,
    compress_native_libs: bool,
    manifest_patch: Option<&ExtractNativeLibsPatch>,
    aar_manifests: &[(String, String)],
    work_dir: &Path,
) -> Result<PathBuf, CliError> {
    if !aar_manifests.is_empty() {
        let app_xml = fs::read_to_string(app_manifest_path).map_err(|err| {
            error_fmt(format_args!(
                "failed to read AndroidManifest.xml at {}: {err}",
                app_manifest_path.display()
            ))
        })?;
        let mut merged = merge_android_manifests(&app_xml, app_package, min_sdk, aar_manifests)?;
        if compress_native_libs
            && let ExtractNativeLibsPatch::Patched(patched) =
                ensure_extract_native_libs_true(&merged)?
        {
            merged = patched;
        }
        let staged = work_dir.join("AndroidManifest.xml");
        fs::write(&staged, merged).map_err(|err| {
            error_fmt(format_args!(
                "failed to write staged manifest {}: {err}",
                staged.display()
            ))
        })?;
        return Ok(staged);
    }

    match manifest_patch {
        Some(ExtractNativeLibsPatch::Patched(patched_xml)) => {
            let staged = work_dir.join("AndroidManifest.xml");
            fs::write(&staged, patched_xml).map_err(|err| {
                error_fmt(format_args!(
                    "failed to write staged manifest {}: {err}",
                    staged.display()
                ))
            })?;
            Ok(staged)
        }
        Some(ExtractNativeLibsPatch::AlreadyEnabled) | None => Ok(app_manifest_path.to_path_buf()),
    }
}

/// Compiles all AAR `res/` directories and the optional app `res/` directory via `aapt2 compile`,
/// returning compiled resource ZIPs ordered from lowest to highest overlay priority.
pub fn compile_all_resources<F>(
    aapt2: &Path,
    work_dir: &Path,
    app_res_dir: Option<&Path>,
    aar_res_dirs: &[PathBuf],
    run_checked: F,
) -> Result<Vec<PathBuf>, CliError>
where
    F: Fn(&Path, &[std::ffi::OsString], &str) -> Result<(), CliError>,
{
    let mut aar_zips = Vec::with_capacity(aar_res_dirs.len());
    for (idx, aar_res_dir) in aar_res_dirs.iter().enumerate() {
        let out_zip = work_dir.join(format!("compiled-res-lib-{idx:03}.zip"));
        let args = crate::android::plan::build_aapt2_compile_args(aar_res_dir, &out_zip);
        run_checked(aapt2, &args, "aapt2 compile")?;
        aar_zips.push(out_zip);
    }
    let app_zip = if let Some(res_dir) = app_res_dir {
        println!("Compiling Android resources from {}...", res_dir.display());
        let out_zip = work_dir.join("compiled-res.zip");
        let args = crate::android::plan::build_aapt2_compile_args(res_dir, &out_zip);
        run_checked(aapt2, &args, "aapt2 compile")?;
        Some(out_zip)
    } else {
        None
    };
    Ok(order_compiled_res_zips(app_zip.as_deref(), &aar_zips))
}

/// Appends non-class Java classpath resources extracted from library JARs to the APK ZIP entries.
pub fn append_java_resource_entries<'a>(
    entries: &mut Vec<ApkZipEntry<'a>>,
    java_resources: &'a [(String, Vec<u8>)],
) {
    entries.reserve(java_resources.len());
    for (name, data) in java_resources {
        entries.push(ApkZipEntry {
            name: name.clone(),
            data,
            compression: ZipCompression::DeflateLevel9,
        });
    }
}

fn prepare_aar(
    aar_path: &Path,
    stage_dir: &Path,
    prepared: &mut PreparedAndroidLibraries,
    seen_packages: &mut BTreeSet<String>,
    services: &mut BTreeMap<String, Vec<String>>,
    resources: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), CliError> {
    let label = aar_path.display().to_string();
    let bytes = fs::read(aar_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read Android AAR library {label}: {err}"
        ))
    })?;
    let archive = ZipArchive::parse(&bytes).map_err(|err| {
        error_fmt(format_args!(
            "invalid Android AAR archive {label}: {}",
            err.message
        ))
    })?;

    let mut total_extracted: u64 = 0;
    let mut classes_jar_path: Option<PathBuf> = None;
    let mut classes_jar_bytes: Option<Vec<u8>> = None;
    let mut embedded_jars: Vec<(String, PathBuf, Vec<u8>)> = Vec::new();
    let mut has_res = false;
    let mut has_assets = false;
    let mut has_jni = false;
    let mut proguard_path: Option<PathBuf> = None;

    for entry in archive.entries() {
        if entry.is_dir {
            continue;
        }
        let name = entry.name.as_str();

        if name == "AndroidManifest.xml" {
            let data = read_bounded_entry(entry, &label, &mut total_extracted)?;
            let xml = String::from_utf8(data).map_err(|_| {
                error_fmt(format_args!(
                    "AndroidManifest.xml in AAR {label} is not valid UTF-8"
                ))
            })?;
            if let Some(pkg) = parse_aar_manifest_package(&xml).map_err(|err| {
                error_fmt(format_args!(
                    "invalid AndroidManifest.xml in AAR {label}: {}",
                    err.message
                ))
            })? && seen_packages.insert(pkg.clone())
            {
                prepared.aar_packages.push(pkg);
            }
            prepared.aar_manifests.push((label.clone(), xml));
            continue;
        }

        if name == "classes.jar" {
            let data = read_bounded_entry(entry, &label, &mut total_extracted)?;
            let dst = stage_dir.join("classes.jar");
            write_staged_file(&dst, &data)?;
            classes_jar_path = Some(dst);
            classes_jar_bytes = Some(data);
            continue;
        }

        if let Some(rest) = name.strip_prefix("libs/")
            && has_ascii_extension(rest, "jar")
        {
            let data = read_bounded_entry(entry, &label, &mut total_extracted)?;
            let rel = relative_path_from_zip(rest, &label, name)?;
            let dst = stage_dir.join("libs").join(rel);
            write_staged_file(&dst, &data)?;
            embedded_jars.push((name.to_string(), dst, data));
            continue;
        }

        if let Some(rest) = name.strip_prefix("res/")
            && !rest.is_empty()
        {
            let data = read_bounded_entry(entry, &label, &mut total_extracted)?;
            let rel = relative_path_from_zip(rest, &label, name)?;
            let dst = stage_dir.join("res").join(rel);
            write_staged_file(&dst, &data)?;
            has_res = true;
            continue;
        }

        if let Some(rest) = name.strip_prefix("assets/")
            && !rest.is_empty()
        {
            let data = read_bounded_entry(entry, &label, &mut total_extracted)?;
            let rel = relative_path_from_zip(rest, &label, name)?;
            let dst = stage_dir.join("assets").join(rel);
            write_staged_file(&dst, &data)?;
            has_assets = true;
            continue;
        }

        if let Some(rest) = name.strip_prefix("jni/")
            && let Some((abi_str, file_name)) = rest.split_once('/')
            && !file_name.contains('/')
            && file_name.len() > ".so".len()
            && file_name.ends_with(".so")
            && AndroidAbi::parse(abi_str).is_ok()
        {
            let data = read_bounded_entry(entry, &label, &mut total_extracted)?;
            let safe_name = relative_path_from_zip(file_name, &label, name)?;
            let dst = stage_dir.join("jni").join(abi_str).join(safe_name);
            write_staged_file(&dst, &data)?;
            has_jni = true;
            continue;
        }

        if name == "proguard.txt" {
            let data = read_bounded_entry(entry, &label, &mut total_extracted)?;
            if !data.iter().all(|b| b.is_ascii_whitespace()) {
                let dst = stage_dir.join("proguard.txt");
                write_staged_file(&dst, &data)?;
                proguard_path = Some(dst);
            }
        }
    }

    if let Some(pg) = proguard_path {
        prepared.proguard_files.push(pg);
    }

    if let (Some(jar_path), Some(jar_bytes)) = (classes_jar_path, classes_jar_bytes) {
        prepared.compile_jars.push(jar_path);
        inspect_jar_bytes(
            &jar_bytes,
            &format!("{label}!classes.jar"),
            &stage_dir.join("proguard-classes"),
            &mut prepared.kotlin_stdlib_provider,
            &mut prepared.proguard_files,
            services,
            resources,
        )?;
    }

    rune_core::sort::small_sort_unstable_by(&mut embedded_jars, |a, b| a.0 < b.0);
    for (jar_idx, (entry_name, jar_path, jar_bytes)) in embedded_jars.into_iter().enumerate() {
        prepared.compile_jars.push(jar_path);
        inspect_jar_bytes(
            &jar_bytes,
            &format!("{label}!{entry_name}"),
            &stage_dir.join(format!("proguard-lib-{jar_idx}")),
            &mut prepared.kotlin_stdlib_provider,
            &mut prepared.proguard_files,
            services,
            resources,
        )?;
    }

    if has_res {
        prepared.aar_res_dirs.push(stage_dir.join("res"));
    }
    if has_assets {
        prepared.aar_asset_dirs.push(stage_dir.join("assets"));
    }
    if has_jni {
        prepared.jni_lib_dirs.push(stage_dir.join("jni"));
    }

    Ok(())
}

fn inspect_jar_bytes(
    bytes: &[u8],
    label: &str,
    proguard_stage_dir: &Path,
    kotlin_stdlib_provider: &mut Option<String>,
    proguard_files: &mut Vec<PathBuf>,
    services: &mut BTreeMap<String, Vec<String>>,
    resources: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), CliError> {
    let archive = ZipArchive::parse(bytes).map_err(|err| {
        error_fmt(format_args!(
            "invalid Android JAR archive {label}: {}",
            err.message
        ))
    })?;

    let mut total_read: u64 = 0;
    let mut jar_proguard: Vec<(String, Vec<u8>)> = Vec::new();

    for entry in archive.entries() {
        if entry.is_dir {
            continue;
        }
        let name = entry.name.as_str();
        if name == "kotlin/Unit.class" {
            if kotlin_stdlib_provider.is_none() {
                *kotlin_stdlib_provider = Some(label.to_string());
            }
            continue;
        }
        if let Some(pg_rel) = name.strip_prefix("META-INF/proguard/")
            && !pg_rel.is_empty()
        {
            let data = read_bounded_entry(entry, label, &mut total_read)?;
            if !data.iter().all(|b| b.is_ascii_whitespace()) {
                jar_proguard.push((pg_rel.to_string(), data));
            }
            continue;
        }
        if let Some(service_name) = name.strip_prefix("META-INF/services/")
            && !service_name.is_empty()
            && !service_name.contains('/')
        {
            let data = read_bounded_entry(entry, label, &mut total_read)?;
            if let Ok(raw_text) = std::str::from_utf8(&data) {
                let text = raw_text.strip_prefix('\u{feff}').unwrap_or(raw_text);
                let list = services.entry(name.to_string()).or_default();
                for raw_line in text.lines() {
                    let provider = raw_line.split('#').next().unwrap_or("").trim();
                    if provider.is_empty() {
                        continue;
                    }
                    if !list.iter().any(|existing| existing == provider) {
                        list.push(provider.to_string());
                    }
                }
            }
            continue;
        }
        if should_package_jar_resource(name) && !resources.contains_key(name) {
            let data = read_bounded_entry(entry, label, &mut total_read)?;
            resources.insert(name.to_string(), data);
        }
    }

    rune_core::sort::small_sort_unstable_by(&mut jar_proguard, |a, b| a.0 < b.0);
    for (pg_rel, data) in jar_proguard {
        let rel = relative_path_from_zip(&pg_rel, label, &format!("META-INF/proguard/{pg_rel}"))?;
        let dst = proguard_stage_dir.join(rel);
        write_staged_file(&dst, &data)?;
        proguard_files.push(dst);
    }

    Ok(())
}

/// Returns `true` if a non-`META-INF/services/` JAR entry should be copied into the APK root
/// (matching standard Android Gradle Plugin Java resource packaging exclusions).
pub fn should_package_jar_resource(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if has_ascii_extension(name, "class") || has_ascii_extension(name, "dex") {
        return false;
    }
    if matches!(name, "AndroidManifest.xml" | "resources.arsc") {
        return false;
    }
    if name.starts_with("res/") || name.starts_with("assets/") || name.starts_with("lib/") {
        return false;
    }
    if let Some(meta_rel) = name.strip_prefix("META-INF/") {
        let upper = meta_rel.to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "MANIFEST.MF"
                | "INDEX.LIST"
                | "DEPENDENCIES"
                | "AL2.0"
                | "LGPL2.1"
                | "LICENSE"
                | "NOTICE"
        ) {
            return false;
        }
        if upper.starts_with("LICENSE.")
            || upper.starts_with("LICENSE-")
            || upper.starts_with("NOTICE.")
            || upper.starts_with("NOTICE-")
            || upper.starts_with("SIG-")
            || upper.starts_with("MAVEN/")
            || upper.starts_with("PROGUARD/")
            || upper.starts_with("COM.ANDROID.TOOLS/")
            || upper.starts_with("VERSIONS/")
            || upper.starts_with("NATIVE-IMAGE/")
            || upper.starts_with("LICENSES/")
        {
            return false;
        }
        if has_ascii_extension(meta_rel, "sf")
            || has_ascii_extension(meta_rel, "dsa")
            || has_ascii_extension(meta_rel, "rsa")
            || has_ascii_extension(meta_rel, "ec")
            || has_ascii_extension(meta_rel, "kotlin_module")
            || has_ascii_extension(meta_rel, "version")
            || has_ascii_extension(meta_rel, "txt")
            || has_ascii_extension(meta_rel, "md")
        {
            return false;
        }
    }
    true
}

fn read_bounded_entry(
    entry: &crate::android::zip::ZipArchiveEntry<'_>,
    label: &str,
    total_extracted: &mut u64,
) -> Result<Vec<u8>, CliError> {
    let next_total = total_extracted
        .checked_add(u64::from(entry.uncompressed_size))
        .ok_or_else(|| {
            error_fmt(format_args!(
                "Android library archive {label} uncompressed size overflow"
            ))
        })?;
    if next_total > MAX_ZIP_ARCHIVE_BYTES {
        return Err(error_fmt(format_args!(
            "Android library archive {label} exceeds maximum extracted size ({next_total} > {MAX_ZIP_ARCHIVE_BYTES} bytes)"
        )));
    }
    let data = entry.read_data().map_err(|err| {
        error_fmt(format_args!(
            "failed to extract `{}` from {label}: {}",
            entry.name, err.message
        ))
    })?;
    *total_extracted = next_total;
    Ok(data)
}

fn write_staged_file(dst: &Path, bytes: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            error_fmt(format_args!(
                "failed to create {}: {err}",
                parent.display()
            ))
        })?;
    }
    fs::write(dst, bytes)
        .map_err(|err| error_fmt(format_args!("failed to write {}: {err}", dst.display())))
}

fn relative_path_from_zip(rel: &str, label: &str, full_entry: &str) -> Result<PathBuf, CliError> {
    let mut out = PathBuf::new();
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(error_fmt(format_args!(
                "unsafe archive entry path `{full_entry}` in {label}"
            )));
        }
        if seg.contains(':') || seg.contains('\\') || seg.chars().any(char::is_control) {
            return Err(error_fmt(format_args!(
                "unsafe archive entry path `{full_entry}` in {label}: segment `{seg}` contains disallowed characters"
            )));
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty()
        || !out
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(error_fmt(format_args!(
            "unsafe archive entry path `{full_entry}` in {label}"
        )));
    }
    Ok(out)
}

fn sanitize_stage_stem(raw: Option<&str>) -> String {
    let stem = raw.unwrap_or("lib");
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "lib".to_string()
    } else {
        cleaned
    }
}

fn classify_library_path(path: &Path) -> Option<LibraryKind> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("jar") {
        Some(LibraryKind::Jar)
    } else if ext.eq_ignore_ascii_case("aar") {
        Some(LibraryKind::Aar)
    } else {
        None
    }
}

fn has_ascii_extension(name: &str, ext: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case(ext))
}

fn push_dedup_library(
    out: &mut Vec<DiscoveredLibrary>,
    seen: &mut BTreeSet<PathBuf>,
    path: PathBuf,
    kind: LibraryKind,
) {
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if seen.insert(key) {
        out.push(DiscoveredLibrary { path, kind });
    }
}
