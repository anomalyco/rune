//! End-to-end Android build, packaging, alignment, signing, and device launch execution.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::CliError;
use crate::android::config::{ResolvedAndroidConfig, SigningConfig, resolve_android_config};
use crate::android::dex::{collect_dex_files, run_dex_compiler};
use crate::android::jni_libs::{
    build_apk_zip_entries, collect_jni_libs, collect_jni_libs_for_abi, stage_abi_native_libs,
    validate_jni_lib_dirs,
};
use crate::android::libraries::{
    append_java_resource_entries, compile_all_resources, discover_android_libraries,
    filter_extra_packages, prepare_android_libraries, stage_effective_manifest,
};
use crate::android::manifest::{
    DEFAULT_ACTIVITY, DEFAULT_MIN_SDK, load_android_manifest,
    prepare_manifest_for_compressed_libs, resolve_activity_name, validate_android_activity_name,
};
use crate::android::metadata::query_cargo_metadata;
use crate::android::plan::{
    ApkOutputPlan, BuildResult, build_aapt2_link_args, build_adb_install_args,
    build_adb_launch_args, build_cargo_command_spec, build_javac_args, build_kotlinc_args,
    collect_source_files, plan_apk_outputs, resolve_rune_proguard_rules, select_apk_for_device,
    walk_jvm_sources,
};
use crate::android::sign::{
    build_apksigner_invocation, diagnose_zipalign_failure, keytool_debug_keystore_args,
    zipalign_args,
};
use crate::android::so::{StripMode, verify_so_set};
use crate::android::toolchain::{AndroidToolchain, ToolEnv, discover_toolchain};
use crate::android::zip::{
    StoredEntry, ZipCompression, merge_apk_zip_with_compression, write_stored_zip,
};
use crate::android::{AndroidAbi, AndroidBuildArgs, AndroidRunArgs, HostOs};
use crate::args::error_fmt;
use crate::cargo_program;

/// Executes `rune android build`.
pub fn run_build(args: &AndroidBuildArgs) -> Result<Vec<PathBuf>, CliError> {
    let cwd = current_dir()?;
    let config = resolve_android_config(args, &cwd)?;
    let host = HostOs::current()?;
    let toolchain = discover_toolchain(
        host,
        config.sdk_dir.as_deref(),
        config.ndk_dir.as_deref(),
        config.compile_sdk,
        &ToolEnv::from_env(),
    )?;
    let result = execute_build(&config, &toolchain, None)?;
    Ok(result.apks.into_iter().map(|a| a.output_path).collect())
}

/// Executes `rune android run` (build, install via `adb install -r`, and launch via `am start`).
pub fn run_install_and_launch(args: &AndroidRunArgs) -> Result<(), CliError> {
    let cwd = current_dir()?;
    let mut config = resolve_android_config(&args.build, &cwd)?;
    let host = HostOs::current()?;
    let toolchain = discover_toolchain(
        host,
        config.sdk_dir.as_deref(),
        config.ndk_dir.as_deref(),
        config.compile_sdk,
        &ToolEnv::from_env(),
    )?;

    let mut detected_device_abi: Option<AndroidAbi> = None;
    if !config.dry_run {
        let adb = toolchain.require_adb()?;
        if !config.abis_explicit || config.split_per_abi {
            detected_device_abi = query_device_abi(adb, args.serial.as_deref())?;
            if !config.abis_explicit
                && let Some(abi) = detected_device_abi
            {
                config.abis = vec![abi];
            }
        }
    }

    let result = execute_build(&config, &toolchain, args.activity.as_deref())?;

    if config.dry_run {
        let install_target = if result.apks.len() == 1 {
            result.apks[0].output_path.display().to_string()
        } else {
            format!("device-matching split APK from {} outputs", result.apks.len())
        };
        println!(
            "dry-run: would install {install_target} and {}",
            if args.no_launch {
                "skip launch (--no-launch)".to_string()
            } else {
                format!("launch {}/{}", result.app_id, result.activity)
            }
        );
        return Ok(());
    }

    let chosen = select_apk_for_device(&result.apks, detected_device_abi)?;
    let adb = toolchain.require_adb()?;
    println!("Installing {}...", chosen.output_path.display());
    let install_args = build_adb_install_args(args.serial.as_deref(), &chosen.output_path);
    run_checked_command(adb, &install_args, &[], "adb install")?;

    if !args.no_launch {
        println!("Launching {}/{}...", result.app_id, result.activity);
        let launch_args = build_adb_launch_args(
            args.serial.as_deref(),
            &result.app_id,
            &result.activity,
            args.inspect_socket.as_deref(),
        )?;
        run_checked_command(adb, &launch_args, &[], "adb shell am start")?;
        println!(
            "Launched {}/{} (view logs: adb logcat -s Rune)",
            result.app_id, result.activity
        );
    }

    Ok(())
}

fn execute_build(
    config: &ResolvedAndroidConfig,
    toolchain: &AndroidToolchain,
    activity_override: Option<&str>,
) -> Result<BuildResult, CliError> {
    let manifest_info = load_android_manifest(&config.android_manifest)?;
    let min_sdk = config
        .min_sdk
        .or(manifest_info.min_sdk)
        .unwrap_or(DEFAULT_MIN_SDK);
    let activity = activity_override
        .or(config.activity.as_deref())
        .map(|raw| resolve_activity_name(&manifest_info.package, raw))
        .or(manifest_info.launcher_activity)
        .unwrap_or_else(|| DEFAULT_ACTIVITY.to_string());
    validate_android_activity_name(&activity)?;

    let manifest_patch = if config.compress_native_libs {
        Some(prepare_manifest_for_compressed_libs(&config.android_manifest)?)
    } else {
        None
    };
    for rules in &config.proguard_rules {
        if !rules.is_file() {
            return Err(error_fmt(format_args!(
                "ProGuard/R8 rules file not found: {}",
                rules.display()
            )));
        }
    }
    validate_jni_lib_dirs(&config.jni_libs)?;
    let discovered_libraries = discover_android_libraries(&config.libraries)?;

    let cargo = cargo_program();
    let cargo_info = query_cargo_metadata(
        &cargo,
        &config.manifest_path,
        &config.package,
        config.rune_kotlin_dir.is_none() || config.minify,
    )?;

    let lib_stem = config
        .lib_name
        .clone()
        .unwrap_or(cargo_info.lib_stem)
        .replace('-', "_");
    let main_lib_filename = format!("lib{lib_stem}.so");
    let target_dir = config
        .target_dir
        .clone()
        .unwrap_or(cargo_info.target_directory);
    let rune_kotlin_dir = config
        .rune_kotlin_dir
        .clone()
        .or(cargo_info.rune_kotlin_dir)
        .ok_or_else(|| {
            CliError::new(
                "could not locate Rune's Kotlin host sources (`crates/rune/android/src/main/java/dev/rune`) via `cargo metadata`; pass `--rune-kotlin-dir <dir>`",
            )
        })?;
    let rune_proguard_rules =
        resolve_rune_proguard_rules(&rune_kotlin_dir, cargo_info.rune_proguard_rules.as_deref());

    let (mut kt_files, mut java_files) = collect_source_files(&rune_kotlin_dir, &config.sources)?;
    let active_res_dir = resolve_active_res_dir(config)?;
    let default_debug_ks = target_dir.join("android").join("debug.keystore");
    let signing = config.signing.resolve(default_debug_ks)?;
    if let SigningConfig::Release { keystore, .. } = &signing
        && !keystore.is_file()
    {
        return Err(error_fmt(format_args!(
            "release signing keystore not found: {}",
            keystore.display()
        )));
    }

    let mut abi_tools_list = Vec::with_capacity(config.abis.len());
    for &abi in &config.abis {
        abi_tools_list.push(toolchain.resolve_ndk_abi_tools(abi, min_sdk)?);
    }

    let work_dir = target_dir.join("android").join(&config.package).join("work");
    let out_dir = config
        .out_dir
        .clone()
        .unwrap_or_else(|| target_dir.join("android").join(&config.package));
    let apks = plan_apk_outputs(
        &config.package,
        &config.abis,
        config.split_per_abi,
        &work_dir,
        &out_dir,
    );

    if config.dry_run {
        let _ = collect_jni_libs(&config.jni_libs, &config.abis, &main_lib_filename)?;
        print!(
            "{}",
            format_dry_run_plan(
                config,
                toolchain,
                &manifest_info.package,
                &activity,
                min_sdk,
                &lib_stem,
                &rune_kotlin_dir,
                active_res_dir.as_deref(),
                &signing,
                &apks,
            )
        );
        return Ok(BuildResult {
            app_id: manifest_info.package,
            activity,
            apks,
        });
    }

    if work_dir.exists() {
        fs::remove_dir_all(&work_dir).map_err(|err| {
            error_fmt(format_args!(
                "failed to clean work directory {}: {err}",
                work_dir.display()
            ))
        })?;
    }
    let dex_dir = work_dir.join("dex");
    let gen_dir = work_dir.join("gen");
    fs::create_dir_all(&dex_dir).map_err(|err| {
        error_fmt(format_args!("failed to create {}: {err}", dex_dir.display()))
    })?;
    fs::create_dir_all(&out_dir).map_err(|err| {
        error_fmt(format_args!("failed to create {}: {err}", out_dir.display()))
    })?;

    let prepared_libs = prepare_android_libraries(&discovered_libraries, &work_dir.join("libs"))?;
    let mut effective_jni_lib_dirs = config.jni_libs.clone();
    effective_jni_lib_dirs.extend(prepared_libs.jni_lib_dirs.iter().cloned());

    let profile_dir = if config.release { "release" } else { "debug" };
    let mut built_sos: BTreeMap<AndroidAbi, PathBuf> = BTreeMap::new();
    let mut extra_sos_by_abi: BTreeMap<AndroidAbi, BTreeMap<String, PathBuf>> = BTreeMap::new();
    for abi_tools in &abi_tools_list {
        let abi = abi_tools.abi;
        println!(
            "Building {} for {} ({}, {profile_dir})...",
            config.package,
            abi,
            abi.rust_target()
        );
        let (cargo_args, cargo_env) = build_cargo_command_spec(config, abi_tools);
        run_checked_command(&cargo, &cargo_args, &cargo_env, "cargo build")?;

        let so_path = target_dir
            .join(abi.rust_target())
            .join(profile_dir)
            .join(&main_lib_filename);
        if !so_path.is_file() {
            return Err(error_fmt(format_args!(
                "expected shared library not found after cargo build: {}",
                so_path.display()
            )));
        }

        let extra_sos =
            collect_jni_libs_for_abi(&effective_jni_lib_dirs, abi, &main_lib_filename)?;
        if !config.skip_so_check {
            let report = verify_so_set(
                &so_path,
                &extra_sos,
                !effective_jni_lib_dirs.is_empty(),
                &abi_tools.clang,
                &toolchain.llvm_nm,
                &toolchain.llvm_readelf,
                &config.require_symbols,
            )?;
            if !report.errors.is_empty() {
                return Err(error_fmt(format_args!(
                    "Android .so verification failed for {}:\n  - {}",
                    so_path.display(),
                    report.errors.join("\n  - ")
                )));
            }
            if extra_sos.is_empty() {
                println!(
                    "Verified {}: {} strong undefined symbols resolved across {} NDK libraries",
                    so_path.display(),
                    report.undefined_count,
                    report.resolved_libs
                );
            } else {
                println!(
                    "Verified {} (+ {} jni-libs): {} strong undefined symbols resolved across {} libraries",
                    so_path.display(),
                    extra_sos.len(),
                    report.undefined_count,
                    report.resolved_libs
                );
            }
        }
        built_sos.insert(abi, so_path);
        if !extra_sos.is_empty() {
            extra_sos_by_abi.insert(abi, extra_sos);
        }
    }

    let compiled_res_zips = compile_all_resources(
        &toolchain.aapt2,
        &work_dir,
        active_res_dir.as_deref(),
        &prepared_libs.aar_res_dirs,
        |program, args, label| run_checked_command(program, args, &[], label),
    )?;
    if !compiled_res_zips.is_empty() {
        fs::create_dir_all(&gen_dir).map_err(|err| {
            error_fmt(format_args!("failed to create {}: {err}", gen_dir.display()))
        })?;
    }

    let effective_manifest = stage_effective_manifest(
        &config.android_manifest,
        &manifest_info.package,
        min_sdk,
        config.compress_native_libs,
        manifest_patch.as_ref(),
        &prepared_libs.aar_manifests,
        &work_dir,
    )?;
    let aapt2_proguard_path = config.minify.then(|| work_dir.join("aapt2-proguard-rules.pro"));
    let extra_packages = filter_extra_packages(&prepared_libs.aar_packages, &manifest_info.package);

    let base_apk_path = work_dir.join("base.apk");
    let link_args = build_aapt2_link_args(
        &toolchain.android_jar,
        &effective_manifest,
        min_sdk,
        &compiled_res_zips,
        &extra_packages,
        &prepared_libs.aar_asset_dirs,
        (!compiled_res_zips.is_empty()).then_some(gen_dir.as_path()),
        aapt2_proguard_path.as_deref(),
        &base_apk_path,
    );
    run_checked_command(&toolchain.aapt2, &link_args, &[], "aapt2 link")?;

    if crate::fs_safe::is_real_dir(&gen_dir) {
        walk_jvm_sources(&gen_dir, &mut kt_files, &mut java_files)?;
        rune_core::sort::small_sort_unstable_by(&mut java_files, |a, b| a < b);
        java_files.dedup();
    }

    let library_provides_stdlib = prepared_libs.kotlin_stdlib_provider.is_some();
    if let Some(provider) = &prepared_libs.kotlin_stdlib_provider {
        println!(
            "Using kotlin-stdlib from {provider} (passing -no-stdlib to kotlinc and omitting bundled {})",
            toolchain.kotlin_stdlib_jar.display()
        );
    }
    println!(
        "Compiling Kotlin/Java host ({} .kt, {} .java, {} library jar(s))...",
        kt_files.len(),
        java_files.len(),
        prepared_libs.compile_jars.len()
    );
    let classes_jar = work_dir.join("classes.jar");
    let javac = (!java_files.is_empty())
        .then(|| toolchain.require_javac())
        .transpose()?;
    let kotlin_out = if javac.is_none() {
        classes_jar.clone()
    } else {
        let dir = work_dir.join("classes");
        fs::create_dir_all(&dir)
            .map_err(|err| error_fmt(format_args!("failed to create {}: {err}", dir.display())))?;
        dir
    };
    let kotlin_args = build_kotlinc_args(
        toolchain.host,
        &toolchain.android_jar,
        &prepared_libs.compile_jars,
        library_provides_stdlib,
        &kotlin_out,
        &kt_files,
        &java_files,
    );
    run_checked_command(&toolchain.kotlinc, &kotlin_args, &[], "kotlinc")?;
    if let Some(javac) = javac {
        let javac_stdlib =
            (!library_provides_stdlib).then_some(toolchain.kotlin_stdlib_jar.as_path());
        let javac_args = build_javac_args(
            toolchain.host,
            &toolchain.android_jar,
            &kotlin_out,
            javac_stdlib,
            &prepared_libs.compile_jars,
            &kotlin_out,
            &java_files,
        );
        run_checked_command(javac, &javac_args, &[], "javac")?;
        bundle_dir_to_jar(&kotlin_out, &classes_jar)?;
    }

    let dex_tool = run_dex_compiler(
        config,
        toolchain,
        min_sdk,
        &work_dir,
        &dex_dir,
        &classes_jar,
        &prepared_libs.compile_jars,
        library_provides_stdlib,
        aapt2_proguard_path.as_deref(),
        rune_proguard_rules.as_deref(),
        &prepared_libs.proguard_files,
        |program, args, label| run_checked_command(program, args, &[], label),
    )?;

    let dex_files = collect_dex_files(&dex_dir, dex_tool)?;
    let dex_bytes: Vec<(String, Vec<u8>)> = dex_files
        .iter()
        .map(|p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("classes.dex")
                .to_string();
            let data = fs::read(p).map_err(|err| {
                error_fmt(format_args!("failed to read {}: {err}", p.display()))
            })?;
            Ok((name, data))
        })
        .collect::<Result<Vec<_>, CliError>>()?;

    let base_apk_bytes = fs::read(&base_apk_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read base APK {}: {err}",
            base_apk_path.display()
        ))
    })?;

    if let SigningConfig::Debug { keystore } = &signing
        && !keystore.is_file()
    {
        if let Some(parent) = keystore.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                error_fmt(format_args!(
                    "failed to create {}: {err}",
                    parent.display()
                ))
            })?;
        }
        let keytool = toolchain.require_keytool()?;
        let kt_args = keytool_debug_keystore_args(keystore);
        run_checked_command(keytool, &kt_args, &[], "keytool")?;
    }

    let empty_extras = BTreeMap::new();
    let mut abi_libs_map: BTreeMap<AndroidAbi, Vec<(String, Vec<u8>)>> = BTreeMap::new();
    let mut printed_oversized_note = false;
    let strip_what = if config.strip == StripMode::Symbols { "symbols" } else { "debug symbols" };
    for (&abi, so_path) in &built_sos {
        let extra_sos = extra_sos_by_abi.get(&abi).unwrap_or(&empty_extras);
        let staged_abi = stage_abi_native_libs(
            abi,
            so_path,
            &main_lib_filename,
            extra_sos,
            &work_dir,
            config.strip,
            toolchain.llvm_strip.as_deref(),
        )?;
        if let Some(warning) = &staged_abi.main.warning {
            eprintln!("{warning}");
        }
        if staged_abi.main.stripped {
            println!(
                "Stripped {strip_what} for {} ({:.1} MiB -> {:.1} MiB; unstripped copy kept at {})",
                abi,
                staged_abi.main.unstripped_bytes as f64 / (1024.0 * 1024.0),
                staged_abi.main.packaged_bytes as f64 / (1024.0 * 1024.0),
                so_path.display()
            );
        }
        if !printed_oversized_note
            && let Some(note) = &staged_abi.main.oversized_note
        {
            eprintln!("{note}");
            printed_oversized_note = true;
        }
        for (file_name, src_path, staged) in &staged_abi.extras {
            if let Some(warning) = &staged.warning {
                eprintln!("{warning}");
            }
            if staged.stripped {
                println!(
                    "Stripped {strip_what} for {abi} ({file_name}: {:.1} MiB -> {:.1} MiB; original kept at {})",
                    staged.unstripped_bytes as f64 / (1024.0 * 1024.0),
                    staged.packaged_bytes as f64 / (1024.0 * 1024.0),
                    src_path.display()
                );
            }
        }
        abi_libs_map.insert(abi, staged_abi.entries);
    }

    let entry_compression = if config.compress_native_libs {
        ZipCompression::DeflateLevel9
    } else {
        ZipCompression::Stored
    };
    for plan in &apks {
        let mut entries =
            build_apk_zip_entries(&dex_bytes, &abi_libs_map, &plan.abis, entry_compression)?;
        append_java_resource_entries(&mut entries, &prepared_libs.java_resources);
        let merged = merge_apk_zip_with_compression(&base_apk_bytes, &entries)?;
        fs::write(&plan.unaligned_path, merged).map_err(|err| {
            error_fmt(format_args!(
                "failed to write {}: {err}",
                plan.unaligned_path.display()
            ))
        })?;

        let align_args = zipalign_args(&plan.unaligned_path, &plan.aligned_path);
        let align_out = Command::new(&toolchain.zipalign)
            .args(&align_args)
            .stdin(Stdio::null())
            .output()
            .map_err(|err| {
                error_fmt(format_args!(
                    "failed to execute {}: {err}",
                    toolchain.zipalign.display()
                ))
            })?;
        if !align_out.status.success() {
            return Err(diagnose_zipalign_failure(
                &String::from_utf8_lossy(&align_out.stderr),
                &String::from_utf8_lossy(&align_out.stdout),
                &toolchain.build_tools_version,
            ));
        }

        let sign_inv = build_apksigner_invocation(&signing, &plan.aligned_path, &plan.output_path);
        let sign_env: Vec<(String, OsString)> = sign_inv
            .env
            .into_iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        run_checked_command(&toolchain.apksigner, &sign_inv.args, &sign_env, "apksigner")?;
        println!("Built APK: {}", plan.output_path.display());
    }

    Ok(BuildResult {
        app_id: manifest_info.package,
        activity,
        apks,
    })
}

fn resolve_active_res_dir(config: &ResolvedAndroidConfig) -> Result<Option<PathBuf>, CliError> {
    resolve_active_res_dir_path(config.res_dir.as_deref(), config.res_explicit)
}

pub(crate) fn resolve_active_res_dir_path(
    res_dir: Option<&Path>,
    res_explicit: bool,
) -> Result<Option<PathBuf>, CliError> {
    let Some(res_dir) = res_dir else {
        return Ok(None);
    };
    if !res_dir.is_dir() {
        return Err(error_fmt(format_args!(
            "Android resources directory does not exist: {}",
            res_dir.display()
        )));
    }
    // Always walk the full tree, even when explicit, so in-tree symlinks and over-deep subtrees
    // are rejected before handing `res_dir` to `aapt2 compile`.
    let has_files = dir_contains_any_file(res_dir)?;
    if !res_explicit && !has_files {
        return Ok(None);
    }
    Ok(Some(res_dir.to_path_buf()))
}

pub(crate) fn dir_contains_any_file(dir: &Path) -> Result<bool, CliError> {
    let mut found = false;
    crate::fs_safe::walk_dir_regular_files(dir, |_path, _meta| {
        found = true;
        Ok(std::ops::ControlFlow::Continue(()))
    })?;
    Ok(found)
}

pub(crate) fn bundle_dir_to_jar(dir: &Path, jar_path: &Path) -> Result<(), CliError> {
    let mut files = Vec::new();
    collect_all_files(dir, &mut files)?;
    rune_core::sort::small_sort_unstable_by(&mut files, |a, b| a < b);

    let mut owned: Vec<(String, Vec<u8>)> = Vec::with_capacity(files.len());
    for file in files {
        let rel = file.strip_prefix(dir).unwrap_or(&file);
        let name = rel.to_string_lossy().replace('\\', "/");
        let bytes = fs::read(&file)
            .map_err(|err| error_fmt(format_args!("failed to read {}: {err}", file.display())))?;
        owned.push((name, bytes));
    }

    let entries: Vec<StoredEntry<'_>> = owned
        .iter()
        .map(|(name, bytes)| StoredEntry {
            name: name.clone(),
            data: bytes,
        })
        .collect();
    let jar_bytes = write_stored_zip(&entries)?;
    fs::write(jar_path, jar_bytes)
        .map_err(|err| error_fmt(format_args!("failed to write {}: {err}", jar_path.display())))
}

pub(crate) fn collect_all_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), CliError> {
    crate::fs_safe::walk_dir_regular_files(dir, |path, _meta| {
        out.push(path);
        Ok(std::ops::ControlFlow::Continue(()))
    })
}

fn query_device_abi(adb: &Path, serial: Option<&str>) -> Result<Option<AndroidAbi>, CliError> {
    let mut args: Vec<OsString> = Vec::new();
    if let Some(id) = serial {
        args.push(OsString::from("-s"));
        args.push(OsString::from(id));
    }
    args.extend([
        OsString::from("shell"),
        OsString::from("getprop"),
        OsString::from("ro.product.cpu.abi"),
    ]);

    let out = Command::new(adb)
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| error_fmt(format_args!("failed to execute {}: {err}", adb.display())))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("more than one device") {
            return Err(CliError::new(
                "adb detected multiple devices/emulators; pass `--serial <id>` (see `adb devices`)",
            ));
        }
        if stderr.contains("no devices") || stderr.contains("device offline") {
            return Err(CliError::new(
                "no online Android device or emulator found by `adb`; start an emulator or connect a device",
            ));
        }
        return Ok(None);
    }

    let raw = String::from_utf8_lossy(&out.stdout);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(AndroidAbi::parse(trimmed).ok())
}

fn run_checked_command<P: AsRef<std::ffi::OsStr>>(
    program: P,
    args: &[OsString],
    env_vars: &[(String, OsString)],
    label: &str,
) -> Result<(), CliError> {
    let mut cmd = Command::new(program.as_ref());
    cmd.args(args).stdin(Stdio::null());
    for (k, v) in env_vars {
        cmd.env(k, v);
    }
    let status = cmd.status().map_err(|err| {
        error_fmt(format_args!(
            "failed to run `{label}` ({}): {err}",
            Path::new(program.as_ref()).display()
        ))
    })?;
    if !status.success() {
        return Err(error_fmt(format_args!(
            "`{label}` failed with exit status {}",
            status.code().unwrap_or(-1)
        )));
    }
    Ok(())
}

pub(crate) fn format_dry_run_plan(
    config: &ResolvedAndroidConfig,
    toolchain: &AndroidToolchain,
    app_id: &str,
    activity: &str,
    min_sdk: u32,
    lib_stem: &str,
    rune_kotlin_dir: &Path,
    res_dir: Option<&Path>,
    signing: &SigningConfig,
    apks: &[ApkOutputPlan],
) -> String {
    let abis: Vec<&str> = config.abis.iter().map(|a| a.as_str()).collect();
    let sign_kind = match signing {
        SigningConfig::Debug { keystore } => format!("debug ({})", keystore.display()),
        SigningConfig::Release { keystore, key_alias, .. } => {
            format!("release ({}, alias `{key_alias}`)", keystore.display())
        }
    };
    let mut lines = vec![
        "rune android dry-run plan:".to_string(),
        format!("  package:        {} (lib{lib_stem}.so)", config.package),
        format!("  app_id:         {app_id} (activity: {activity})"),
        format!(
            "  min_sdk:        {min_sdk} (platform android-{}, build-tools {})",
            toolchain.platform_api, toolchain.build_tools_version
        ),
        format!(
            "  abis:           {} (split_per_abi: {})",
            abis.join(", "),
            config.split_per_abi
        ),
        format!("  rune_kotlin:    {}", rune_kotlin_dir.display()),
        format!(
            "  resources:      {}",
            res_dir
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "none".to_string())
        ),
        format!(
            "  packaging:      keep_debug_symbols={}, compress_native_libs={}, minify={} (proguard_rules: {}), strip={}",
            config.keep_debug_symbols,
            config.compress_native_libs,
            config.minify,
            config.proguard_rules.len(),
            config.strip.as_str()
        ),
        format!("  signing:        {sign_kind}"),
    ];
    if !config.jni_libs.is_empty() {
        let dirs: Vec<_> = config.jni_libs.iter().map(|p| p.display().to_string()).collect();
        lines.insert(7, format!("  jni_libs:       {}", dirs.join(", ")));
    }
    if !config.libraries.is_empty() {
        let libs: Vec<_> = config.libraries.iter().map(|p| p.display().to_string()).collect();
        lines.insert(7, format!("  libraries:      {}", libs.join(", ")));
    }
    for apk in apks {
        let apk_abis: Vec<&str> = apk.abis.iter().map(|a| a.as_str()).collect();
        lines.push(format!(
            "  apk [{}]: {} (ABIs: {})",
            apk.label,
            apk.output_path.display(),
            apk_abis.join(", ")
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

fn current_dir() -> Result<PathBuf, CliError> {
    env::current_dir().map_err(|err| error_fmt(format_args!("cannot read current directory: {err}")))
}