use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::CliError;
use crate::android::config::{SigningConfig, SigningEnv, resolve_android_config_with_env};
use crate::android::pipeline::format_dry_run_plan;
use crate::android::plan::plan_apk_outputs;
use crate::android::so::{StripMode, resolve_ndk_lib, stage_packaged_so_mode_with};
use crate::android::toolchain::{ToolEnv, discover_toolchain};
use crate::android::{AndroidAbi, AndroidBuildArgs, AndroidCommand, HostOs};
use crate::args::{Command, parse};

static SO_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = SO_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-android-so-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn touch(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, b"stub").unwrap();
}

#[test]
fn resolve_ndk_lib_bypasses_windows_cmd_wrappers_and_falls_back_to_sysroot() {
    let tmp = TempDir::new("win-ndk-wrapper");
    let prebuilt = tmp.path().join("ndk/toolchains/llvm/prebuilt/windows-x86_64");
    let bin = prebuilt.join("bin");
    let clang_exe = bin.join("clang.exe");
    let arm64_cmd = bin.join("aarch64-linux-android26-clang.cmd");
    let armv7_cmd = bin.join("armv7a-linux-androideabi26-clang.CMD");
    let x86_64_bat = bin.join("x86_64-linux-android26-clang.bat");
    touch(&clang_exe);
    touch(&arm64_cmd);
    touch(&armv7_cmd);
    touch(&x86_64_bat);

    let armv7_api_log = prebuilt.join("sysroot/usr/lib/arm-linux-androideabi/26/liblog.so");
    let armv7_base_z = prebuilt.join("sysroot/usr/lib/arm-linux-androideabi/libz.so");
    let arm64_api_log = prebuilt.join("sysroot/usr/lib/aarch64-linux-android/26/liblog.so");
    let x86_64_api_log = prebuilt.join("sysroot/usr/lib/x86_64-linux-android/26/liblog.so");
    touch(&armv7_api_log);
    touch(&armv7_base_z);
    touch(&arm64_api_log);
    touch(&x86_64_api_log);

    // 1. With sibling clang.exe present, invoke clang.exe directly with `-target <target>`.
    let mut calls: Vec<(PathBuf, Vec<OsString>)> = Vec::new();
    let got_armv7 = resolve_ndk_lib(&armv7_cmd, "liblog.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        Ok(format!("{}\n", armv7_api_log.display()))
    })
    .unwrap();
    assert_eq!(got_armv7.as_deref(), Some(armv7_api_log.as_path()));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, clang_exe);
    assert_eq!(
        calls[0].1,
        vec![
            OsString::from("-target"),
            OsString::from("armv7a-linux-androideabi26"),
            OsString::from("-print-file-name=liblog.so"),
        ]
    );

    calls.clear();
    let got_arm64 = resolve_ndk_lib(&arm64_cmd, "liblog.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        Ok(format!("{}\n", arm64_api_log.display()))
    })
    .unwrap();
    assert_eq!(got_arm64.as_deref(), Some(arm64_api_log.as_path()));
    assert_eq!(calls[0].0, clang_exe);
    assert_eq!(
        calls[0].1,
        vec![
            OsString::from("-target"),
            OsString::from("aarch64-linux-android26"),
            OsString::from("-print-file-name=liblog.so"),
        ]
    );

    calls.clear();
    let got_x86_64 = resolve_ndk_lib(&x86_64_bat, "liblog.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        Ok(format!("{}\n", x86_64_api_log.display()))
    })
    .unwrap();
    assert_eq!(got_x86_64.as_deref(), Some(x86_64_api_log.as_path()));
    assert_eq!(calls[0].0, clang_exe);
    assert_eq!(
        calls[0].1,
        vec![
            OsString::from("-target"),
            OsString::from("x86_64-linux-android26"),
            OsString::from("-print-file-name=liblog.so"),
        ]
    );

    // 1b. If sibling clang.exe returns an unresolved bare filename or exits non-zero, fall through to sysroot.
    calls.clear();
    let unresolved_fallback = resolve_ndk_lib(&armv7_cmd, "liblog.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        Ok("liblog.so\n".to_string())
    })
    .unwrap();
    assert_eq!(unresolved_fallback.as_deref(), Some(armv7_api_log.as_path()));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, clang_exe);

    calls.clear();
    let failed_clang_fallback = resolve_ndk_lib(&armv7_cmd, "liblog.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        Err(CliError::new("mock clang.exe exit 1"))
    })
    .unwrap();
    assert_eq!(failed_clang_fallback.as_deref(), Some(armv7_api_log.as_path()));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, clang_exe);

    // 1c. If clang.exe fails and sysroot misses, fall through to wrapper with `-target` as %1.
    let extra_lib = tmp.path().join("extra/libextra.so");
    touch(&extra_lib);
    calls.clear();
    let failed_clang_wrapper = resolve_ndk_lib(&armv7_cmd, "libextra.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        if prog == clang_exe {
            Err(CliError::new("mock clang.exe exit 1"))
        } else {
            Ok(format!("{}\n", extra_lib.display()))
        }
    })
    .unwrap();
    assert_eq!(failed_clang_wrapper.as_deref(), Some(extra_lib.as_path()));
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, clang_exe);
    assert_eq!(calls[1].0, armv7_cmd);
    assert_eq!(calls[1].1[0], OsString::from("-target"));

    // 2. Without sibling clang.exe, resolve directly from sysroot (including armv7a -> arm mapping).
    fs::remove_file(&clang_exe).unwrap();
    let from_api_sysroot = resolve_ndk_lib(&armv7_cmd, "liblog.so", &mut |_, _| {
        panic!("sysroot hit must not invoke .cmd wrapper")
    })
    .unwrap();
    assert_eq!(from_api_sysroot.as_deref(), Some(armv7_api_log.as_path()));

    let from_base_sysroot = resolve_ndk_lib(&armv7_cmd, "libz.so", &mut |_, _| {
        panic!("sysroot hit must not invoke .cmd wrapper")
    })
    .unwrap();
    assert_eq!(from_base_sysroot.as_deref(), Some(armv7_base_z.as_path()));

    // 3. When both clang.exe and sysroot miss, fall back to wrapper with `-target` as %1 (no `=`).
    let custom_lib = tmp.path().join("custom/libcustom.so");
    touch(&custom_lib);
    calls.clear();
    let from_wrapper = resolve_ndk_lib(&armv7_cmd, "libcustom.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        Ok(format!("{}\n", custom_lib.display()))
    })
    .unwrap();
    assert_eq!(from_wrapper.as_deref(), Some(custom_lib.as_path()));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, armv7_cmd);
    assert_eq!(
        calls[0].1,
        vec![
            OsString::from("-target"),
            OsString::from("armv7a-linux-androideabi26"),
            OsString::from("-print-file-name=libcustom.so"),
        ]
    );

    // 4. Unix clang wrappers keep the unchanged single-argument invocation.
    let unix_clang = tmp
        .path()
        .join("ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android26-clang");
    touch(&unix_clang);
    calls.clear();
    let from_unix = resolve_ndk_lib(&unix_clang, "liblog.so", &mut |prog, args| {
        calls.push((prog.to_path_buf(), args.to_vec()));
        Ok(format!("{}\n", arm64_api_log.display()))
    })
    .unwrap();
    assert_eq!(from_unix.as_deref(), Some(arm64_api_log.as_path()));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, unix_clang);
    assert_eq!(calls[0].1, vec![OsString::from("-print-file-name=liblog.so")]);
}

#[test]
fn windows_ndk_clang_discovery_matches_uppercase_cmd_and_bat() {
    assert_eq!(
        HostOs::Windows.parse_ndk_clang_filename(
            "armv7a-linux-androideabi26-clang.CMD",
            "armv7a-linux-androideabi"
        ),
        Some((26, 0))
    );
    assert_eq!(
        HostOs::Windows.parse_ndk_clang_filename(
            "x86_64-linux-android28-clang.BAT",
            "x86_64-linux-android"
        ),
        Some((28, 2))
    );
    assert_eq!(
        HostOs::Windows.parse_ndk_clang_filename(
            "aarch64-linux-android26-clang.EXE",
            "aarch64-linux-android"
        ),
        Some((26, 1))
    );

    let tmp = TempDir::new("win-discovery-case");
    let sdk = tmp.path().join("sdk");
    let ndk = sdk.join("ndk/27.0.0");
    let kotlin = tmp.path().join("kotlin");
    touch(&sdk.join("platforms/android-35/android.jar"));
    for tool in ["aapt2.exe", "d8.bat", "zipalign.exe", "apksigner.bat"] {
        touch(&sdk.join("build-tools/35.0.0").join(tool));
    }
    let ndk_bin = ndk.join("toolchains/llvm/prebuilt/windows-x86_64/bin");
    for tool in ["llvm-ar.exe", "llvm-nm.exe", "llvm-readelf.exe"] {
        touch(&ndk_bin.join(tool));
    }
    let armv7_upper_cmd = ndk_bin.join("armv7a-linux-androideabi26-clang.CMD");
    let x86_64_upper_bat = ndk_bin.join("x86_64-linux-android26-clang.BAT");
    touch(&armv7_upper_cmd);
    touch(&x86_64_upper_bat);
    touch(&kotlin.join("bin/kotlinc.bat"));
    touch(&kotlin.join("lib/kotlin-stdlib.jar"));

    let tc = discover_toolchain(
        HostOs::Windows,
        None,
        None,
        None,
        &ToolEnv {
            android_home: Some(sdk),
            kotlin_home: Some(kotlin),
            ..ToolEnv::default()
        },
    )
    .unwrap();
    let armv7 = tc.resolve_ndk_abi_tools(AndroidAbi::ArmeabiV7a, 26).unwrap();
    assert_eq!(armv7.clang, armv7_upper_cmd);
    assert_eq!(armv7.clang_api, 26);
    let x86_64 = tc.resolve_ndk_abi_tools(AndroidAbi::X86_64, 26).unwrap();
    assert_eq!(x86_64.clang, x86_64_upper_bat);
    assert_eq!(x86_64.clang_api, 26);
}

#[test]
fn cli_parses_strip_modes_and_rejects_conflicts() {
    assert_eq!(StripMode::default(), StripMode::Debuginfo);
    assert_eq!(StripMode::None.llvm_strip_flag(), None);
    assert_eq!(StripMode::Debuginfo.llvm_strip_flag(), Some("--strip-debug"));
    assert_eq!(StripMode::Symbols.llvm_strip_flag(), Some("--strip-all"));

    match parse(&svec(&["rune", "android", "build", "--strip", "symbols"])).unwrap() {
        Command::Android(AndroidCommand::Build(args)) => {
            assert_eq!(args.strip, Some(StripMode::Symbols));
            assert!(!args.keep_debug_symbols);
        }
        other => panic!("expected Android Build, got {other:?}"),
    }
    match parse(&svec(&["rune", "android", "run", "--strip=debuginfo"])).unwrap() {
        Command::Android(AndroidCommand::Run(args)) => {
            assert_eq!(args.build.strip, Some(StripMode::Debuginfo));
        }
        other => panic!("expected Android Run, got {other:?}"),
    }
    match parse(&svec(&[
        "rune",
        "android",
        "build",
        "--keep-debug-symbols",
        "--strip",
        "none",
    ]))
    .unwrap()
    {
        Command::Android(AndroidCommand::Build(args)) => {
            assert!(args.keep_debug_symbols);
            assert_eq!(args.strip, Some(StripMode::None));
        }
        other => panic!("expected Android Build, got {other:?}"),
    }

    for bad in [
        &["rune", "android", "build", "--strip"][..],
        &["rune", "android", "build", "--strip", "all"][..],
        &["rune", "android", "build", "--keep-debug-symbols", "--strip", "debuginfo"][..],
        &["rune", "android", "build", "--keep-debug-symbols", "--strip", "symbols"][..],
        &["rune", "android", "run", "--strip=symbols", "--keep-debug-symbols"][..],
    ] {
        assert!(parse(&svec(bad)).is_err(), "expected error for {bad:?}");
    }
}

#[test]
fn config_resolves_strip_precedence_conflicts_and_compact_orthogonality() {
    let tmp = TempDir::new("strip-config");
    let app = tmp.path().join("app");
    fs::create_dir_all(&app).unwrap();
    let base_cargo = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";

    // Default -> Debuginfo, keep_debug_symbols = false.
    fs::write(app.join("Cargo.toml"), base_cargo).unwrap();
    let cfg = resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
        .unwrap();
    assert_eq!(cfg.strip, StripMode::Debuginfo);
    assert!(!cfg.keep_debug_symbols);

    // `--compact` defaults `strip` to `Symbols` when not explicitly set, while explicit `--strip` wins.
    let cfg_compact_default = resolve_android_config_with_env(
        &AndroidBuildArgs { compact: true, ..AndroidBuildArgs::default() },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(cfg_compact_default.strip, StripMode::Symbols);
    assert!(!cfg_compact_default.keep_debug_symbols);
    let cfg_compact_dbg = resolve_android_config_with_env(
        &AndroidBuildArgs { compact: true, strip: Some(StripMode::Debuginfo), ..AndroidBuildArgs::default() },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(cfg_compact_dbg.strip, StripMode::Debuginfo);

    // Cargo.toml `keep_debug_symbols = true` overridden by rune.toml `strip = "symbols"`.
    fs::write(
        app.join("Cargo.toml"),
        format!("{base_cargo}\n[package.metadata.rune.android]\nkeep_debug_symbols = true\n"),
    )
    .unwrap();
    fs::write(app.join("rune.toml"), "[android]\nstrip = \"symbols\"\n").unwrap();
    let cfg = resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
        .unwrap();
    assert_eq!(cfg.strip, StripMode::Symbols);
    assert!(!cfg.keep_debug_symbols);

    // `--compact` stays orthogonal to `strip = "symbols"`.
    let cfg_compact = resolve_android_config_with_env(
        &AndroidBuildArgs {
            compact: true,
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(cfg_compact.strip, StripMode::Symbols);
    assert!(cfg_compact.compress_native_libs && cfg_compact.minify);

    // CLI `--keep-debug-symbols` overrides rune.toml `strip = "symbols"`.
    let cfg_cli_keep = resolve_android_config_with_env(
        &AndroidBuildArgs {
            keep_debug_symbols: true,
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(cfg_cli_keep.strip, StripMode::None);
    assert!(cfg_cli_keep.keep_debug_symbols);

    // Cargo.toml `strip = "symbols"` overridden by rune.toml `keep_debug_symbols = true`,
    // then overridden by CLI `--strip debuginfo`.
    fs::write(
        app.join("Cargo.toml"),
        format!("{base_cargo}\n[package.metadata.rune.android]\nstrip = \"symbols\"\n"),
    )
    .unwrap();
    fs::write(app.join("rune.toml"), "[android]\nkeep_debug_symbols = true\n").unwrap();
    let cfg_rune_keep =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    assert_eq!(cfg_rune_keep.strip, StripMode::None);
    assert!(cfg_rune_keep.keep_debug_symbols);

    let cfg_cli_debuginfo = resolve_android_config_with_env(
        &AndroidBuildArgs {
            strip: Some(StripMode::Debuginfo),
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(cfg_cli_debuginfo.strip, StripMode::Debuginfo);
    assert!(!cfg_cli_debuginfo.keep_debug_symbols);

    // Cargo.toml `strip = "none"` overridden by rune.toml `keep_debug_symbols = false`.
    fs::write(
        app.join("Cargo.toml"),
        format!("{base_cargo}\n[package.metadata.rune.android]\nstrip = \"none\"\n"),
    )
    .unwrap();
    fs::write(app.join("rune.toml"), "[android]\nkeep_debug_symbols = false\n").unwrap();
    let cfg_override =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    assert_eq!(cfg_override.strip, StripMode::Debuginfo);
    assert!(!cfg_override.keep_debug_symbols);

    // Direct CLI struct conflict is rejected even without going through `parse`.
    assert!(
        resolve_android_config_with_env(
            &AndroidBuildArgs {
                keep_debug_symbols: true,
                strip: Some(StripMode::Symbols),
                ..AndroidBuildArgs::default()
            },
            &app,
            &SigningEnv::default(),
        )
        .is_err()
    );

    // Invalid TOML `strip` value is rejected.
    fs::write(app.join("rune.toml"), "[android]\nstrip = \"all\"\n").unwrap();
    assert!(
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .is_err()
    );

    // Same-table conflicts in rune.toml and Cargo.toml are rejected.
    fs::write(
        app.join("rune.toml"),
        "[android]\nkeep_debug_symbols = true\nstrip = \"symbols\"\n",
    )
    .unwrap();
    assert!(
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .is_err()
    );
    fs::write(
        app.join("rune.toml"),
        "[android]\nkeep_debug_symbols = false\nstrip = \"none\"\n",
    )
    .unwrap();
    assert!(
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .is_err()
    );
    fs::remove_file(app.join("rune.toml")).unwrap();
    fs::write(
        app.join("Cargo.toml"),
        format!(
            "{base_cargo}\n[package.metadata.rune.android]\nkeep_debug_symbols = true\nstrip = \"debuginfo\"\n"
        ),
    )
    .unwrap();
    assert!(
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .is_err()
    );
}

#[test]
fn stage_packaged_so_mode_and_dry_run_support_all_strip_modes() {
    let tmp = TempDir::new("stage-strip-modes");
    let src_so = tmp.path().join("target/aarch64-linux-android/release/libdemo.so");
    let staged_so = tmp.path().join("work/stripped/arm64-v8a/libdemo.so");
    let strip_bin = tmp.path().join("ndk/bin/llvm-strip");
    let original = b"\x7fELF-unstripped-with-symtab-and-debug".to_vec();
    let stripped = b"\x7fELF-symbols-stripped".to_vec();
    fs::create_dir_all(src_so.parent().unwrap()).unwrap();
    fs::write(&src_so, &original).unwrap();

    // None skips llvm-strip completely.
    let none = stage_packaged_so_mode_with(
        &src_so,
        &staged_so,
        StripMode::None,
        Some(&strip_bin),
        &mut |_, _| panic!("StripMode::None must not invoke llvm-strip"),
    )
    .unwrap();
    assert!(!none.stripped);
    assert_eq!(none.packaged_path, src_so);

    // Debuginfo invokes `--strip-debug`; Symbols invokes `--strip-all` without mutating src_so.
    for (mode, expected_flag) in [
        (StripMode::Debuginfo, "--strip-debug"),
        (StripMode::Symbols, "--strip-all"),
    ] {
        let mut seen = Vec::new();
        let res = stage_packaged_so_mode_with(
            &src_so,
            &staged_so,
            mode,
            Some(&strip_bin),
            &mut |prog, args| {
                seen.push((prog.to_path_buf(), args.to_vec()));
                fs::write(&staged_so, &stripped).unwrap();
                Ok(String::new())
            },
        )
        .unwrap();
        assert!(res.stripped);
        assert_eq!(res.packaged_path, staged_so);
        assert_eq!(fs::read(&src_so).unwrap(), original);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, strip_bin);
        assert_eq!(
            seen[0].1,
            vec![
                OsString::from(expected_flag),
                OsString::from("-o"),
                staged_so.as_os_str().to_os_string(),
                src_so.as_os_str().to_os_string(),
            ]
        );
    }

    // Failure in Symbols mode reports `--strip-all` in warning and falls back to source .so.
    let failed = stage_packaged_so_mode_with(
        &src_so,
        &staged_so,
        StripMode::Symbols,
        Some(&strip_bin),
        &mut |_, _| Err(CliError::new("mock failure")),
    )
    .unwrap();
    assert!(!failed.stripped);
    assert_eq!(failed.packaged_path, src_so);
    let warn = failed.warning.expect("expected fallback warning");
    assert!(warn.contains("--strip-all"));
    assert!(warn.contains("packaging unstripped"));
    assert_eq!(fs::read(&src_so).unwrap(), original);

    // Dry-run plan keeps the existing packaging prefix and appends `, strip=<mode>`.
    let sdk = tmp.path().join("sdk");
    let ndk = sdk.join("ndk/27.0.0");
    let kotlin = tmp.path().join("kotlin");
    touch(&sdk.join("platforms/android-35/android.jar"));
    for tool in ["aapt2", "d8", "zipalign", "apksigner"] {
        touch(&sdk.join("build-tools/35.0.0").join(tool));
    }
    let ndk_bin = ndk.join("toolchains/llvm/prebuilt/linux-x86_64/bin");
    for tool in ["llvm-ar", "llvm-nm", "llvm-readelf", "llvm-strip"] {
        touch(&ndk_bin.join(tool));
    }
    touch(&kotlin.join("bin/kotlinc"));
    touch(&kotlin.join("lib/kotlin-stdlib.jar"));
    let tc = discover_toolchain(
        HostOs::Linux,
        None,
        None,
        None,
        &ToolEnv {
            android_home: Some(sdk),
            kotlin_home: Some(kotlin),
            ..ToolEnv::default()
        },
    )
    .unwrap();

    let app = tmp.path().join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let cfg = resolve_android_config_with_env(
        &AndroidBuildArgs {
            strip: Some(StripMode::Symbols),
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    let apks = plan_apk_outputs(
        &cfg.package,
        &cfg.abis,
        cfg.split_per_abi,
        &tmp.path().join("work"),
        &tmp.path().join("out"),
    );
    let plan = format_dry_run_plan(
        &cfg,
        &tc,
        "dev.rune.demo",
        "dev.rune.RuneActivity",
        26,
        "demo",
        &tmp.path().join("rune-kt"),
        None,
        &SigningConfig::Debug {
            keystore: tmp.path().join("debug.keystore"),
        },
        &apks,
    );
    assert!(plan.contains(
        "packaging:      keep_debug_symbols=false, compress_native_libs=false, minify=false (proguard_rules: 0), strip=symbols"
    ));
}
