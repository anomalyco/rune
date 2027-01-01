//! Validation, safe `.aar` unpacking, and resource/manifest staging for local `.jar` and `.aar`
//! Android libraries supplied via `--library` or `[android] libraries = [...]`.

pub mod extract;
pub mod manifest_merge;

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::android::manifest::ExtractNativeLibsPatch;
use crate::android::pipeline::dir_contains_any_file;
use crate::android::plan::{
    Aapt2LinkExtras, build_aapt2_compile_args, build_aapt2_link_args_with_libraries,
};
use crate::android::toolchain::AndroidToolchain;
use crate::android::zip::{ZipExtractLimits, extract_zip_to_dir};
use crate::args::error_fmt;
use crate::fs_safe::{is_real_dir, non_symlink_metadata};

pub use manifest_merge::{LibraryManifest, merge_library_manifests, parse_library_manifest};

/// Maximum compressed `.aar` archive file size read into memory before extraction (256 MiB).
pub const MAX_AAR_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

/// Supported local Android library archive formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryKind {
    Jar,
    Aar,
}

/// Resolved inputs collected from all configured `.jar` and `.aar` libraries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreparedLibraries {
    /// `.jar` files (standalone `.jar`s plus each `.aar`'s `classes.jar` and `libs/*.jar`).
    pub jars: Vec<PathBuf>,
    /// Non-empty unpacked `.aar` `res/` directories in declared library order.
    pub res_dirs: Vec<PathBuf>,
    /// Non-empty unpacked `.aar` `assets/` directories in declared library order.
    pub asset_dirs: Vec<PathBuf>,
    /// Unpacked `.aar` `jni/` directories (`<dir>/<abi>/*.so`) in declared library order.
    pub jni_dirs: Vec<PathBuf>,
    /// Unpacked `.aar` `proguard.txt` consumer rule files in declared library order.
    pub proguard_files: Vec<PathBuf>,
    /// Deduplicated `.aar` package names needing generated `R.java` (excluding the app's package).
    pub extra_packages: Vec<String>,
    /// Parsed `.aar` `AndroidManifest.xml` documents in declared library order.
    pub manifests: Vec<LibraryManifest>,
}

/// Validates that every configured library path exists, is a regular file (not a directory or
/// broken symlink), and ends with `.jar` or `.aar` (case-insensitive).
pub fn validate_library_paths(libraries: &[PathBuf]) -> Result<Vec<LibraryKind>, CliError> {
    let mut kinds = Vec::with_capacity(libraries.len());
    for path in libraries {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                if let Ok(sym) = fs::symlink_metadata(path)
                    && sym.file_type().is_symlink()
                {
                    return Err(error_fmt(format_args!(
                        "Android library is a broken symlink: {} ({err})",
                        path.display()
                    )));
                }
                if err.kind() == io::ErrorKind::NotFound {
                    return Err(error_fmt(format_args!(
                        "Android library does not exist: {}",
                        path.display()
                    )));
                }
                return Err(error_fmt(format_args!(
                    "failed to inspect Android library {}: {err}",
                    path.display()
                )));
            }
        };
        if !meta.is_file() {
            return Err(error_fmt(format_args!(
                "Android library path is not a regular file: {}",
                path.display()
            )));
        }
        let kind = classify_library_extension(path)?;
        if kind == LibraryKind::Aar && meta.len() > MAX_AAR_ARCHIVE_BYTES {
            return Err(error_fmt(format_args!(
                "Android .aar library {} exceeds maximum archive size ({} > {MAX_AAR_ARCHIVE_BYTES} bytes)",
                path.display(),
                meta.len()
            )));
        }
        kinds.push(kind);
    }
    Ok(kinds)
}

fn classify_library_extension(path: &Path) -> Result<LibraryKind, CliError> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("jar") {
        Ok(LibraryKind::Jar)
    } else if ext.eq_ignore_ascii_case("aar") {
        Ok(LibraryKind::Aar)
    } else {
        Err(error_fmt(format_args!(
            "unsupported Android library {}: expected a `.jar` or `.aar` file",
            path.display()
        )))
    }
}

/// Validates configured `.jar`/`.aar` libraries and unpacks `.aar` archives under `work_dir/aar`
/// using default [`ZipExtractLimits`].
///
/// Returns an empty [`PreparedLibraries`] without touching the filesystem when `libraries` is
/// empty.
pub fn prepare_libraries(
    libraries: &[PathBuf],
    work_dir: &Path,
    app_package: &str,
    app_min_sdk: u32,
) -> Result<PreparedLibraries, CliError> {
    prepare_libraries_with_limits(
        libraries,
        work_dir,
        app_package,
        app_min_sdk,
        ZipExtractLimits::default(),
    )
}

/// Same as [`prepare_libraries`], with explicit [`ZipExtractLimits`] (used for testing).
pub fn prepare_libraries_with_limits(
    libraries: &[PathBuf],
    work_dir: &Path,
    app_package: &str,
    app_min_sdk: u32,
    limits: ZipExtractLimits,
) -> Result<PreparedLibraries, CliError> {
    if libraries.is_empty() {
        return Ok(PreparedLibraries::default());
    }
    let kinds = validate_library_paths(libraries)?;
    let mut prepared = PreparedLibraries::default();
    let mut seen = BTreeSet::new();
    let aar_root = work_dir.join("aar");

    for (idx, (path, kind)) in libraries.iter().zip(kinds).enumerate() {
        let dedup_key = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if !seen.insert(dedup_key) {
            continue;
        }
        match kind {
            LibraryKind::Jar => prepared.jars.push(path.clone()),
            LibraryKind::Aar => {
                let label = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("library.aar")
                    .to_string();
                let stem = sanitize_stem(path.file_stem().and_then(|s| s.to_str()).unwrap_or("lib"));
                let dest = aar_root.join(format!("{idx:03}-{stem}"));
                let bytes = fs::read(path).map_err(|err| {
                    error_fmt(format_args!(
                        "failed to read Android .aar library {}: {err}",
                        path.display()
                    ))
                })?;
                extract_zip_to_dir(&bytes, &dest, limits).map_err(|err| {
                    error_fmt(format_args!(
                        "failed to unpack Android .aar library {}: {}",
                        path.display(),
                        err.message
                    ))
                })?;
                collect_unpacked_aar(&dest, &label, app_package, app_min_sdk, &mut prepared)?;
            }
        }
    }

    Ok(prepared)
}

fn collect_unpacked_aar(
    aar_dir: &Path,
    label: &str,
    app_package: &str,
    app_min_sdk: u32,
    out: &mut PreparedLibraries,
) -> Result<(), CliError> {
    let mut lib_package: Option<String> = None;
    let manifest_path = aar_dir.join("AndroidManifest.xml");
    if is_regular_non_symlink(&manifest_path)? {
        let text = fs::read_to_string(&manifest_path).map_err(|err| {
            error_fmt(format_args!(
                "failed to read AndroidManifest.xml in `{label}`: {err}"
            ))
        })?;
        let parsed = parse_library_manifest(label, &text)?;
        if let Some(lib_min) = parsed.min_sdk
            && lib_min > app_min_sdk
        {
            return Err(error_fmt(format_args!(
                "Android library `{label}` requires minSdkVersion {lib_min}, which is higher than the app's minSdkVersion {app_min_sdk}; pass `--min-sdk {lib_min}` or raise `android:minSdkVersion` in AndroidManifest.xml"
            )));
        }
        lib_package.clone_from(&parsed.package);
        out.manifests.push(parsed);
    }

    let classes_jar = aar_dir.join("classes.jar");
    if is_regular_non_symlink(&classes_jar)? {
        out.jars.push(classes_jar);
    }

    let libs_dir = aar_dir.join("libs");
    if is_real_dir(&libs_dir) {
        let mut embedded_jars = Vec::new();
        for entry in fs::read_dir(&libs_dir).map_err(|err| {
            error_fmt(format_args!("failed to read {}: {err}", libs_dir.display()))
        })? {
            let entry = entry.map_err(|err| {
                error_fmt(format_args!("failed to read {}: {err}", libs_dir.display()))
            })?;
            let path = entry.path();
            let meta = non_symlink_metadata(&path)?;
            if meta.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
            {
                embedded_jars.push(path);
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut embedded_jars, |a, b| a < b);
        out.jars.extend(embedded_jars);
    }

    let mut has_res = false;
    let res_dir = aar_dir.join("res");
    if is_real_dir(&res_dir) && dir_contains_any_file(&res_dir)? {
        out.res_dirs.push(res_dir);
        has_res = true;
    }

    let mut has_r_txt = false;
    let r_txt = aar_dir.join("R.txt");
    if is_regular_non_symlink(&r_txt)? {
        let text = fs::read_to_string(&r_txt).map_err(|err| {
            error_fmt(format_args!("failed to read R.txt in `{label}`: {err}"))
        })?;
        has_r_txt = !text.trim().is_empty();
    }

    if (has_res || has_r_txt)
        && let Some(pkg) = lib_package
        && pkg != app_package
        && !out.extra_packages.contains(&pkg)
    {
        out.extra_packages.push(pkg);
    }

    let assets_dir = aar_dir.join("assets");
    if is_real_dir(&assets_dir) && dir_contains_any_file(&assets_dir)? {
        out.asset_dirs.push(assets_dir);
    }

    let jni_dir = aar_dir.join("jni");
    if is_real_dir(&jni_dir) {
        out.jni_dirs.push(jni_dir);
    }

    let proguard_txt = aar_dir.join("proguard.txt");
    if is_regular_non_symlink(&proguard_txt)? {
        out.proguard_files.push(proguard_txt);
    }

    Ok(())
}

fn is_regular_non_symlink(path: &Path) -> Result<bool, CliError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(error_fmt(format_args!(
                    "refusing symlink at {}",
                    path.display()
                )));
            }
            Ok(meta.is_file())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(error_fmt(format_args!(
            "failed to stat {}: {err}",
            path.display()
        ))),
    }
}

fn sanitize_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(48));
    for ch in raw.chars().take(48) {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out == "." || out == ".." {
        "lib".to_string()
    } else {
        out
    }
}

/// Stages `work_dir/AndroidManifest.xml` when `--compress-native-libs` patched `<application>`
/// and/or `.aar` library manifests contributed new elements. Returns `app_manifest` unchanged when
/// neither modification applies.
pub(crate) fn stage_effective_manifest(
    app_manifest: &Path,
    app_package: &str,
    manifest_patch: Option<&ExtractNativeLibsPatch>,
    library_manifests: &[LibraryManifest],
    work_dir: &Path,
) -> Result<PathBuf, CliError> {
    let patched_xml = match manifest_patch {
        Some(ExtractNativeLibsPatch::Patched(xml)) => Some(xml.as_str()),
        Some(ExtractNativeLibsPatch::AlreadyEnabled) | None => None,
    };
    if patched_xml.is_none() && library_manifests.is_empty() {
        return Ok(app_manifest.to_path_buf());
    }

    let owned_base: String;
    let base_xml = match patched_xml {
        Some(xml) => xml,
        None => {
            owned_base = fs::read_to_string(app_manifest).map_err(|err| {
                error_fmt(format_args!(
                    "failed to read AndroidManifest.xml at {}: {err}",
                    app_manifest.display()
                ))
            })?;
            &owned_base
        }
    };

    let merged = merge_library_manifests(base_xml, app_package, library_manifests)?;
    let final_xml = match (merged.as_deref(), patched_xml) {
        (Some(xml), _) => xml,
        (None, Some(xml)) => xml,
        (None, None) => return Ok(app_manifest.to_path_buf()),
    };

    let staged = work_dir.join("AndroidManifest.xml");
    fs::write(&staged, final_xml).map_err(|err| {
        error_fmt(format_args!(
            "failed to write staged manifest {}: {err}",
            staged.display()
        ))
    })?;
    Ok(staged)
}

/// Compiles optional `.aar` and app `res/` directories with `aapt2 compile` and links `base.apk`
/// with `aapt2 link` (generating `R.java` into `gen_dir` when any resources are present).
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_and_link_resources<F>(
    toolchain: &AndroidToolchain,
    effective_manifest: &Path,
    min_sdk: u32,
    active_res_dir: Option<&Path>,
    prepared_libs: &PreparedLibraries,
    aapt2_proguard_path: Option<&Path>,
    work_dir: &Path,
    gen_dir: &Path,
    run_checked: F,
) -> Result<PathBuf, CliError>
where
    F: Fn(&Path, &[OsString], &str) -> Result<(), CliError>,
{
    let mut lib_res_zips = Vec::with_capacity(prepared_libs.res_dirs.len());
    for (idx, res_dir) in prepared_libs.res_dirs.iter().enumerate() {
        let out_zip = work_dir.join(format!("compiled-aar-res-{idx:03}.zip"));
        let args = build_aapt2_compile_args(res_dir, &out_zip);
        run_checked(&toolchain.aapt2, &args, "aapt2 compile")?;
        lib_res_zips.push(out_zip);
    }

    let compiled_res_zip = if let Some(res_dir) = active_res_dir {
        println!("Compiling Android resources from {}...", res_dir.display());
        let out_zip = work_dir.join("compiled-res.zip");
        let args = build_aapt2_compile_args(res_dir, &out_zip);
        run_checked(&toolchain.aapt2, &args, "aapt2 compile")?;
        Some(out_zip)
    } else {
        None
    };

    let has_any_res = compiled_res_zip.is_some() || !lib_res_zips.is_empty();
    if has_any_res {
        fs::create_dir_all(gen_dir).map_err(|err| {
            error_fmt(format_args!("failed to create {}: {err}", gen_dir.display()))
        })?;
    }

    let base_apk_path = work_dir.join("base.apk");
    let link_args = build_aapt2_link_args_with_libraries(
        &toolchain.android_jar,
        effective_manifest,
        min_sdk,
        compiled_res_zip.as_deref(),
        has_any_res.then_some(gen_dir),
        aapt2_proguard_path,
        Aapt2LinkExtras {
            library_res_zips: &lib_res_zips,
            asset_dirs: &prepared_libs.asset_dirs,
            extra_packages: &prepared_libs.extra_packages,
        },
        &base_apk_path,
    );
    run_checked(&toolchain.aapt2, &link_args, "aapt2 link")?;
    Ok(base_apk_path)
}
