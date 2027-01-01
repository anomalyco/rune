//! Pure Android APK build planning and external tool command-argument builders.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::android::config::ResolvedAndroidConfig;
use crate::android::manifest::{validate_android_activity_name, validate_android_package_id};
use crate::android::toolchain::NdkAbiTools;
use crate::android::{AndroidAbi, HostOs};
use crate::args::error_fmt;

/// One planned APK artifact produced by `rune android build`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApkOutputPlan {
    pub label: String,
    pub output_path: PathBuf,
    pub unaligned_path: PathBuf,
    pub aligned_path: PathBuf,
    pub abis: Vec<AndroidAbi>,
}

/// Summary returned by a completed (or dry-run) Android build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildResult {
    pub app_id: String,
    pub activity: String,
    pub apks: Vec<ApkOutputPlan>,
}

/// Computes planned APK output artifacts for single-ABI, universal multi-ABI, or `--split-per-abi`.
pub fn plan_apk_outputs(
    package: &str,
    abis: &[AndroidAbi],
    split_per_abi: bool,
    work_dir: &Path,
    out_dir: &Path,
) -> Vec<ApkOutputPlan> {
    if split_per_abi || abis.len() == 1 {
        abis.iter()
            .map(|&abi| {
                let label = abi.as_str().to_string();
                ApkOutputPlan {
                    output_path: out_dir.join(format!("{package}-{label}.apk")),
                    unaligned_path: work_dir.join(format!("unaligned-{label}.apk")),
                    aligned_path: work_dir.join(format!("aligned-{label}.apk")),
                    label,
                    abis: vec![abi],
                }
            })
            .collect()
    } else {
        vec![ApkOutputPlan {
            label: "universal".to_string(),
            output_path: out_dir.join(format!("{package}-universal.apk")),
            unaligned_path: work_dir.join("unaligned-universal.apk"),
            aligned_path: work_dir.join("aligned-universal.apk"),
            abis: abis.to_vec(),
        }]
    }
}

/// Selects the APK to install on a device from the set of built APKs.
pub fn select_apk_for_device(
    apks: &[ApkOutputPlan],
    device_abi: Option<AndroidAbi>,
) -> Result<&ApkOutputPlan, CliError> {
    if apks.len() == 1 {
        return Ok(&apks[0]);
    }
    if let Some(abi) = device_abi {
        if let Some(found) = apks.iter().find(|plan| plan.abis.contains(&abi)) {
            return Ok(found);
        }
        let built: Vec<&str> = apks.iter().map(|p| p.label.as_str()).collect();
        return Err(error_fmt(format_args!(
            "connected device ABI is `{abi}`, which was not built (built: {})",
            built.join(", ")
        )));
    }
    Err(CliError::new(
        "multiple split APKs were built and device ABI could not be determined; pass `--abi <abi>` or omit `--split-per-abi`",
    ))
}

/// Constructs `cargo build` arguments and NDK compiler/linker environment variables for one ABI.
pub fn build_cargo_command_spec(
    config: &ResolvedAndroidConfig,
    abi_tools: &NdkAbiTools,
) -> (Vec<OsString>, Vec<(String, OsString)>) {
    let mut args = vec![
        OsString::from("build"),
        OsString::from("--manifest-path"),
        config.manifest_path.as_os_str().to_os_string(),
        OsString::from("--target"),
        OsString::from(abi_tools.abi.rust_target()),
        OsString::from("-p"),
        OsString::from(&config.package),
    ];
    if config.release {
        args.push(OsString::from("--release"));
    }
    if config.no_default_features {
        args.push(OsString::from("--no-default-features"));
    }
    if !config.features.is_empty() {
        args.push(OsString::from("--features"));
        args.push(OsString::from(config.features.join(",")));
    }
    if let Some(target_dir) = &config.target_dir {
        args.push(OsString::from("--target-dir"));
        args.push(target_dir.as_os_str().to_os_string());
    }

    let cc_suffix = abi_tools.abi.cc_env_suffix();
    let cargo_suffix = abi_tools.abi.cargo_env_suffix();
    let env_vars = vec![
        (
            format!("CC_{cc_suffix}"),
            abi_tools.clang.as_os_str().to_os_string(),
        ),
        (
            format!("AR_{cc_suffix}"),
            abi_tools.ar.as_os_str().to_os_string(),
        ),
        (
            format!("CARGO_TARGET_{cargo_suffix}_LINKER"),
            abi_tools.clang.as_os_str().to_os_string(),
        ),
    ];

    (args, env_vars)
}

/// Constructs `aapt2 compile --dir <res_dir> -o <compiled_zip>` arguments.
pub fn build_aapt2_compile_args(res_dir: &Path, compiled_zip: &Path) -> Vec<OsString> {
    vec![
        OsString::from("compile"),
        OsString::from("--dir"),
        res_dir.as_os_str().to_os_string(),
        OsString::from("-o"),
        compiled_zip.as_os_str().to_os_string(),
    ]
}

/// Bundled R8/ProGuard keep rules matching `crates/rune/android/proguard-rules.pro`
/// used when building against an older pinned `rune` checkout that does not yet ship the file.
pub const DEFAULT_RUNE_PROGUARD_RULES: &str =
    include_str!("../../../rune/android/proguard-rules.pro");

/// Locates Rune's shipped `android/proguard-rules.pro`.
///
/// Prefers the pinned `rune` crate's metadata-resolved `android/proguard-rules.pro`. Only falls
/// back to the sibling `android/proguard-rules.pro` when `rune_kotlin_dir` matches Rune's
/// canonical `.../android/src/main/java/dev/rune` directory layout (never walking arbitrary
/// ancestor directories that could pick up an unrelated consumer `proguard-rules.pro`).
pub fn resolve_rune_proguard_rules(
    rune_kotlin_dir: &Path,
    metadata_rules: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(rules) = metadata_rules.filter(|p| p.is_file()) {
        return Some(rules.to_path_buf());
    }
    let expected_suffix = ["android", "src", "main", "java", "dev", "rune"];
    let components: Vec<&str> = rune_kotlin_dir
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if components.len() >= expected_suffix.len()
        && components[components.len() - expected_suffix.len()..] == expected_suffix
    {
        let android_dir = rune_kotlin_dir.ancestors().nth(5);
        if let Some(candidate) = android_dir.map(|d| d.join("proguard-rules.pro"))
            && candidate.is_file()
        {
            return Some(candidate);
        }
    }
    None
}

/// Optional `.aar` library inputs forwarded to `aapt2 link`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Aapt2LinkExtras<'a> {
    /// Compiled `.aar` resource archives in declared library order (earlier libraries take
    /// precedence over later ones; the app's own `compiled_res_zip` takes precedence over all).
    pub library_res_zips: &'a [PathBuf],
    /// Unpacked `.aar` `assets/` directories in declared library order (first wins in `aapt2`).
    pub asset_dirs: &'a [PathBuf],
    /// Additional Java package names for which `aapt2 link --extra-packages` emits `R.java`.
    pub extra_packages: &'a [String],
}

/// Constructs `aapt2 link` arguments, including `--min-sdk-version`, optional `--proguard`
/// manifest keep-rule generation, optional compiled resources, and `R.java` generation.
pub fn build_aapt2_link_args(
    android_jar: &Path,
    manifest: &Path,
    min_sdk: u32,
    compiled_res_zip: Option<&Path>,
    java_gen_dir: Option<&Path>,
    proguard_out: Option<&Path>,
    base_apk: &Path,
) -> Vec<OsString> {
    build_aapt2_link_args_with_libraries(
        android_jar,
        manifest,
        min_sdk,
        compiled_res_zip,
        java_gen_dir,
        proguard_out,
        Aapt2LinkExtras::default(),
        base_apk,
    )
}

/// Constructs `aapt2 link` arguments including optional `.aar` library resources, assets, and
/// `--extra-packages` `R.java` outputs.
///
/// When `extras` is empty, the argument list matches [`build_aapt2_link_args`] verbatim.
#[allow(clippy::too_many_arguments)]
pub fn build_aapt2_link_args_with_libraries(
    android_jar: &Path,
    manifest: &Path,
    min_sdk: u32,
    compiled_res_zip: Option<&Path>,
    java_gen_dir: Option<&Path>,
    proguard_out: Option<&Path>,
    extras: Aapt2LinkExtras<'_>,
    base_apk: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("link"),
        OsString::from("-I"),
        android_jar.as_os_str().to_os_string(),
        OsString::from("--manifest"),
        manifest.as_os_str().to_os_string(),
        OsString::from("--min-sdk-version"),
        OsString::from(min_sdk.to_string()),
    ];
    if let Some(pg_out) = proguard_out {
        args.push(OsString::from("--proguard"));
        args.push(pg_out.as_os_str().to_os_string());
    }
    let has_any_res = compiled_res_zip.is_some() || !extras.library_res_zips.is_empty();
    if has_any_res {
        args.push(OsString::from("--auto-add-overlay"));
        if let Some(gen_dir) = java_gen_dir {
            args.push(OsString::from("--java"));
            args.push(gen_dir.as_os_str().to_os_string());
            if !extras.extra_packages.is_empty() {
                args.push(OsString::from("--extra-packages"));
                args.push(OsString::from(extras.extra_packages.join(":")));
            }
        }
        if extras.library_res_zips.is_empty() {
            if let Some(res_zip) = compiled_res_zip {
                args.push(res_zip.as_os_str().to_os_string());
            }
        } else {
            // `aapt2 link -R` applies overlay semantics where the last conflicting resource wins:
            // emit libraries in reverse declared order, then the app's own resources last.
            for lib_zip in extras.library_res_zips.iter().rev() {
                args.push(OsString::from("-R"));
                args.push(lib_zip.as_os_str().to_os_string());
            }
            if let Some(res_zip) = compiled_res_zip {
                args.push(OsString::from("-R"));
                args.push(res_zip.as_os_str().to_os_string());
            }
        }
    }
    for asset_dir in extras.asset_dirs {
        args.push(OsString::from("-A"));
        args.push(asset_dir.as_os_str().to_os_string());
    }
    args.push(OsString::from("-o"));
    args.push(base_apk.as_os_str().to_os_string());
    args
}

/// Constructs `kotlinc` arguments for JVM 11 bytecode targeting Android.
pub fn build_kotlinc_args(
    android_jar: &Path,
    output: &Path,
    kotlin_files: &[PathBuf],
    java_files: &[PathBuf],
) -> Vec<OsString> {
    build_kotlinc_args_with_classpath(
        HostOs::Linux,
        android_jar,
        &[],
        output,
        kotlin_files,
        java_files,
    )
}

/// Constructs `kotlinc` arguments for JVM 11 bytecode targeting Android, appending any `.jar` /
/// `.aar` library JARs to `-cp` using the host platform's classpath separator.
pub fn build_kotlinc_args_with_classpath(
    host: HostOs,
    android_jar: &Path,
    extra_jars: &[PathBuf],
    output: &Path,
    kotlin_files: &[PathBuf],
    java_files: &[PathBuf],
) -> Vec<OsString> {
    let sep = host.classpath_separator();
    let mut classpath = android_jar.as_os_str().to_os_string();
    for jar in extra_jars {
        classpath.push(sep);
        classpath.push(jar.as_os_str());
    }
    let mut args = vec![
        OsString::from("-cp"),
        classpath,
        OsString::from("-jvm-target"),
        OsString::from("11"),
        OsString::from("-d"),
        output.as_os_str().to_os_string(),
    ];
    for file in kotlin_files {
        args.push(file.as_os_str().to_os_string());
    }
    for file in java_files {
        args.push(file.as_os_str().to_os_string());
    }
    args
}

/// Constructs `javac` arguments for compiling consumer `.java` sources and generated `R.java`
/// against `android.jar`, compiled Kotlin classes, and optional `kotlin-stdlib.jar`.
pub fn build_javac_args(
    host: HostOs,
    android_jar: &Path,
    kotlin_classes_dir: &Path,
    kotlin_stdlib: Option<&Path>,
    output_dir: &Path,
    java_files: &[PathBuf],
) -> Vec<OsString> {
    build_javac_args_with_classpath(
        host,
        android_jar,
        kotlin_classes_dir,
        kotlin_stdlib,
        &[],
        output_dir,
        java_files,
    )
}

/// Constructs `javac` arguments with additional `.jar` / `.aar` library JARs on `-cp`.
pub fn build_javac_args_with_classpath(
    host: HostOs,
    android_jar: &Path,
    kotlin_classes_dir: &Path,
    kotlin_stdlib: Option<&Path>,
    extra_jars: &[PathBuf],
    output_dir: &Path,
    java_files: &[PathBuf],
) -> Vec<OsString> {
    let sep = host.classpath_separator();
    let mut classpath = OsString::new();
    classpath.push(android_jar.as_os_str());
    classpath.push(sep);
    classpath.push(kotlin_classes_dir.as_os_str());
    if let Some(stdlib) = kotlin_stdlib {
        classpath.push(sep);
        classpath.push(stdlib.as_os_str());
    }
    for jar in extra_jars {
        classpath.push(sep);
        classpath.push(jar.as_os_str());
    }

    let mut args = vec![
        OsString::from("-source"),
        OsString::from("11"),
        OsString::from("-target"),
        OsString::from("11"),
        OsString::from("-cp"),
        classpath,
        OsString::from("-d"),
        output_dir.as_os_str().to_os_string(),
    ];
    for file in java_files {
        args.push(file.as_os_str().to_os_string());
    }
    args
}

/// Constructs `d8` arguments to convert JVM bytecode and `kotlin-stdlib.jar` into DEX files.
pub fn build_d8_args(
    android_jar: &Path,
    min_sdk: u32,
    dex_dir: &Path,
    classes_jar: &Path,
    kotlin_stdlib: &Path,
) -> Vec<OsString> {
    build_d8_args_with_libraries(android_jar, min_sdk, dex_dir, classes_jar, kotlin_stdlib, &[])
}

/// Constructs `d8` arguments including extra `.jar` / `.aar` library JARs as program inputs.
pub fn build_d8_args_with_libraries(
    android_jar: &Path,
    min_sdk: u32,
    dex_dir: &Path,
    classes_jar: &Path,
    kotlin_stdlib: &Path,
    library_jars: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--lib"),
        android_jar.as_os_str().to_os_string(),
        OsString::from("--min-api"),
        OsString::from(min_sdk.to_string()),
        OsString::from("--output"),
        dex_dir.as_os_str().to_os_string(),
        classes_jar.as_os_str().to_os_string(),
        kotlin_stdlib.as_os_str().to_os_string(),
    ];
    for jar in library_jars {
        args.push(jar.as_os_str().to_os_string());
    }
    args
}

/// Constructs `java -cp <d8.jar> com.android.tools.r8.R8 --version` probe arguments.
pub fn build_r8_version_probe_args(d8_jar: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-cp"),
        d8_jar.as_os_str().to_os_string(),
        OsString::from("com.android.tools.r8.R8"),
        OsString::from("--version"),
    ]
}

/// Constructs `java -cp <d8.jar> com.android.tools.r8.R8 ...` arguments to shrink and optimize
/// JVM bytecode and `kotlin-stdlib.jar` into DEX files.
pub fn build_r8_args(
    d8_jar: &Path,
    android_jar: &Path,
    min_sdk: u32,
    dex_dir: &Path,
    proguard_files: &[PathBuf],
    classes_jar: &Path,
    kotlin_stdlib: &Path,
) -> Vec<OsString> {
    build_r8_args_with_libraries(
        d8_jar,
        android_jar,
        min_sdk,
        dex_dir,
        proguard_files,
        classes_jar,
        kotlin_stdlib,
        &[],
    )
}

/// Constructs `java -cp <d8.jar> com.android.tools.r8.R8 ...` arguments including extra
/// `.jar` / `.aar` library JARs as program inputs.
#[allow(clippy::too_many_arguments)]
pub fn build_r8_args_with_libraries(
    d8_jar: &Path,
    android_jar: &Path,
    min_sdk: u32,
    dex_dir: &Path,
    proguard_files: &[PathBuf],
    classes_jar: &Path,
    kotlin_stdlib: &Path,
    library_jars: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-cp"),
        d8_jar.as_os_str().to_os_string(),
        OsString::from("com.android.tools.r8.R8"),
        OsString::from("--release"),
        OsString::from("--lib"),
        android_jar.as_os_str().to_os_string(),
        OsString::from("--min-api"),
        OsString::from(min_sdk.to_string()),
        OsString::from("--output"),
        dex_dir.as_os_str().to_os_string(),
    ];
    for rules in proguard_files {
        args.push(OsString::from("--pg-conf"));
        args.push(rules.as_os_str().to_os_string());
    }
    args.push(classes_jar.as_os_str().to_os_string());
    args.push(kotlin_stdlib.as_os_str().to_os_string());
    for jar in library_jars {
        args.push(jar.as_os_str().to_os_string());
    }
    args
}

/// Constructs `adb [-s <serial>] install -r <apk>` arguments.
pub fn build_adb_install_args(serial: Option<&str>, apk: &Path) -> Vec<OsString> {
    let mut args = Vec::new();
    if let Some(id) = serial {
        args.push(OsString::from("-s"));
        args.push(OsString::from(id));
    }
    args.push(OsString::from("install"));
    args.push(OsString::from("-r"));
    args.push(apk.as_os_str().to_os_string());
    args
}

/// Validates an `--inspect-socket` address passed to `adb shell am start`.
///
/// Accepts strict socket address characters (`localabstract:<name>`, `127.0.0.1:<port>`,
/// `[::1]:<port>`, or simple Unix paths) while rejecting empty values, leading dashes,
/// whitespace, control characters (including NUL/newlines), and shell metacharacters.
pub fn validate_inspect_socket(sock: &str) -> Result<(), CliError> {
    if sock.is_empty() || sock.starts_with('-') {
        return Err(error_fmt(format_args!(
            "invalid --inspect-socket value '{sock}': must be a non-empty socket address"
        )));
    }
    let valid = sock.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b'.' | b':' | b'/' | b'-' | b'[' | b']')
    });
    if !valid {
        return Err(error_fmt(format_args!(
            "invalid --inspect-socket value '{sock}': contains disallowed characters for adb shell"
        )));
    }
    Ok(())
}

/// Wraps a validated value in POSIX single quotes for safe passage through `adb shell`
/// (`/system/bin/sh`), preventing glob expansion (such as `[::1]`) and `$` variable expansion.
pub fn posix_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Constructs validated and shell-safe `adb [-s <serial>] shell am start -n '<app_id>/<activity>'` arguments.
pub fn build_adb_launch_args(
    serial: Option<&str>,
    app_id: &str,
    activity: &str,
    inspect_socket: Option<&str>,
) -> Result<Vec<OsString>, CliError> {
    validate_android_package_id(app_id)?;
    validate_android_activity_name(activity)?;
    if let Some(sock) = inspect_socket {
        validate_inspect_socket(sock)?;
    }

    let mut args = Vec::new();
    if let Some(id) = serial {
        args.push(OsString::from("-s"));
        args.push(OsString::from(id));
    }
    args.push(OsString::from("shell"));
    args.push(OsString::from("am"));
    args.push(OsString::from("start"));
    args.push(OsString::from("-n"));
    args.push(OsString::from(posix_single_quote(&format!(
        "{app_id}/{activity}"
    ))));
    if let Some(sock) = inspect_socket {
        args.push(OsString::from("--es"));
        args.push(OsString::from("dev.rune.INSPECT_SOCKET"));
        args.push(OsString::from(posix_single_quote(sock)));
    }
    Ok(args)
}

/// Recursively collects `.kt` and `.java` files from Rune's Kotlin host dir and extra consumer sources.
pub fn collect_source_files(
    rune_kotlin_dir: &Path,
    extra_sources: &[PathBuf],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), CliError> {
    if !rune_kotlin_dir.exists() {
        return Err(error_fmt(format_args!(
            "Rune Kotlin host directory does not exist: {} (pass `--rune-kotlin-dir <dir>` to override)",
            rune_kotlin_dir.display()
        )));
    }
    let mut kt_files = Vec::new();
    let mut java_files = Vec::new();
    walk_jvm_sources(rune_kotlin_dir, &mut kt_files, &mut java_files)?;
    if kt_files.is_empty() {
        return Err(error_fmt(format_args!(
            "no `.kt` files found in Rune Kotlin host directory {}",
            rune_kotlin_dir.display()
        )));
    }

    for src in extra_sources {
        if !src.exists() {
            return Err(error_fmt(format_args!(
                "extra Android source path does not exist: {}",
                src.display()
            )));
        }
        walk_jvm_sources(src, &mut kt_files, &mut java_files)?;
    }

    rune_core::sort::small_sort_unstable_by(&mut kt_files, |a, b| a < b);
    kt_files.dedup();
    rune_core::sort::small_sort_unstable_by(&mut java_files, |a, b| a < b);
    java_files.dedup();
    Ok((kt_files, java_files))
}

pub(crate) fn walk_jvm_sources(
    path: &Path,
    kt_files: &mut Vec<PathBuf>,
    java_files: &mut Vec<PathBuf>,
) -> Result<(), CliError> {
    crate::fs_safe::walk_regular_files(path, |file_path, _meta| {
        match file_path.extension().and_then(|e| e.to_str()) {
            Some("kt") => kt_files.push(file_path),
            Some("java") => java_files.push(file_path),
            _ => {}
        }
        Ok(std::ops::ControlFlow::Continue(()))
    })
}