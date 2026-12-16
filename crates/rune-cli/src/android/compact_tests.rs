use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::CliError;
use crate::android::config::{SigningConfig, SigningEnv, resolve_android_config_with_env};
use crate::android::dex::{assemble_r8_proguard_files, run_dex_compiler};
use crate::android::manifest::{
    ExtractNativeLibsPatch, ensure_extract_native_libs_true, parse_android_manifest,
    prepare_manifest_for_compressed_libs,
};
use crate::android::metadata::parse_cargo_metadata;
use crate::android::pipeline::format_dry_run_plan;
use crate::android::plan::{
    DEFAULT_RUNE_PROGUARD_RULES, build_aapt2_link_args, build_r8_args,
    build_r8_version_probe_args, plan_apk_outputs, resolve_rune_proguard_rules,
};
use crate::android::so::{
    OVERSIZED_UNSTRIPPED_SO_BYTES, oversized_unstripped_so_note, stage_packaged_so_with,
};
use crate::android::toolchain::{ToolEnv, discover_toolchain};
use crate::android::zip::{
    ApkZipEntry, METHOD_DEFLATED, METHOD_STORED, StoredEntry, ZipCompression, crc32,
    merge_apk_zip_with_compression, read_zip_entries, read_zip_entry_data, write_stored_zip,
};
use crate::android::{AndroidBuildArgs, AndroidCommand, HostOs};
use crate::args::{Command, parse};
use crate::config::canonical_or_self;

static COMPACT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = COMPACT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-android-compact-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        // Config resolution canonicalizes the manifest directory, so compare against the same
        // form (macOS's temp dir sits behind the `/var` -> `/private/var` symlink).
        Self(canonical_or_self(&dir).expect("canonicalize temp dir"))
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
fn cli_parses_compact_compress_minify_and_proguard_rules() {
    let cmd = parse(&svec(&[
        "rune",
        "android",
        "build",
        "--release",
        "--compress-native-libs",
        "--minify",
        "--proguard-rules",
        "rules/app.pro",
        "--proguard-rules=rules/extra.pro",
    ]))
    .unwrap();
    match cmd {
        Command::Android(AndroidCommand::Build(args)) => {
            assert!(args.release);
            assert!(args.compress_native_libs);
            assert!(args.minify);
            assert!(!args.compact);
            assert_eq!(
                args.proguard_rules,
                vec![PathBuf::from("rules/app.pro"), PathBuf::from("rules/extra.pro")]
            );
        }
        other => panic!("expected Android Build, got {other:?}"),
    }

    let compact_cmd = parse(&svec(&["rune", "android", "run", "--compact"])).unwrap();
    match compact_cmd {
        Command::Android(AndroidCommand::Run(args)) => {
            assert!(args.build.compact);
            assert!(!args.build.compress_native_libs);
            assert!(!args.build.minify);
        }
        other => panic!("expected Android Run, got {other:?}"),
    }

    assert!(parse(&svec(&["rune", "android", "build", "--compact=true"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--minify=true"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--compress-native-libs=true"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--proguard-rules"])).is_err());
}

#[test]
fn config_resolves_compact_flags_and_proguard_rules_precedence() {
    let tmp = TempDir::new("config");
    let dir = tmp.path();

    fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2024"

[package.metadata.rune.android]
compact = true
proguard_rules = ["meta.pro"]
"#,
    )
    .unwrap();

    // Cargo.toml `compact = true` enables both compress_native_libs and minify.
    let cfg1 =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap();
    assert!(cfg1.compress_native_libs);
    assert!(cfg1.minify);
    assert_eq!(cfg1.proguard_rules, vec![dir.join("meta.pro")]);

    // rune.toml can selectively disable one knob while keeping the other from Cargo.toml,
    // and replaces file-level proguard_rules while CLI appends its own rules.
    fs::write(
        dir.join("rune.toml"),
        r#"[android]
compress_native_libs = false
proguard_rules = ["rune-a.pro"]
"#,
    )
    .unwrap();

    let cfg2 = resolve_android_config_with_env(
        &AndroidBuildArgs {
            proguard_rules: vec![PathBuf::from("cli.pro"), PathBuf::from("rune-a.pro")],
            ..AndroidBuildArgs::default()
        },
        dir,
        &SigningEnv::default(),
    )
    .unwrap();
    assert!(!cfg2.compress_native_libs);
    assert!(cfg2.minify);
    assert_eq!(
        cfg2.proguard_rules,
        vec![dir.join("rune-a.pro"), dir.join("cli.pro")]
    );

    // rune.toml `compact = false` overrides Cargo.toml `compact = true`, while CLI `--compact` wins.
    fs::write(dir.join("rune.toml"), "[android]\ncompact = false\n").unwrap();
    let cfg3 =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap();
    assert!(!cfg3.compress_native_libs);
    assert!(!cfg3.minify);

    let cfg4 = resolve_android_config_with_env(
        &AndroidBuildArgs {
            compact: true,
            ..AndroidBuildArgs::default()
        },
        dir,
        &SigningEnv::default(),
    )
    .unwrap();
    assert!(cfg4.compress_native_libs);
    assert!(cfg4.minify);
}

#[test]
fn manifest_patching_injects_extract_native_libs_and_rejects_explicit_false() {
    // Omitted attribute -> staged copy injects android:extractNativeLibs="true".
    let omitted = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.rune.cafe_test">
    <!-- <application android:extractNativeLibs="false"> ignored comment -->
    <application
        android:label="Café Rune"
        android:hasCode="true">
        <activity android:name="dev.rune.RuneActivity" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
    </application>
</manifest>"#;
    let patched = match ensure_extract_native_libs_true(omitted).unwrap() {
        ExtractNativeLibsPatch::Patched(xml) => xml,
        other => panic!("expected Patched, got {other:?}"),
    };
    assert!(patched.contains(r#"android:extractNativeLibs="true""#));
    assert!(patched.contains("Café Rune"));
    assert_eq!(parse_android_manifest(&patched).unwrap().package, "dev.rune.cafe_test");
    // Re-running on patched XML reports AlreadyEnabled.
    assert_eq!(
        ensure_extract_native_libs_true(&patched).unwrap(),
        ExtractNativeLibsPatch::AlreadyEnabled
    );

    // Self-closing <application/> tag with declared xmlns:android injects only the attribute.
    let self_closing = r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.rune.demo"><application android:label="App" /></manifest>"#;
    let patched_sc = match ensure_extract_native_libs_true(self_closing).unwrap() {
        ExtractNativeLibsPatch::Patched(xml) => xml,
        other => panic!("expected Patched, got {other:?}"),
    };
    assert_eq!(
        patched_sc,
        r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.rune.demo"><application android:label="App" android:extractNativeLibs="true" /></manifest>"#
    );
    assert_eq!(
        parse_android_manifest(&patched_sc).unwrap().package,
        "dev.rune.demo"
    );

    // Missing Android namespace declaration injects xmlns:android cleanly on <application>.
    let no_ns = r#"<manifest package="dev.rune.demo"><application /></manifest>"#;
    let patched_no_ns = match ensure_extract_native_libs_true(no_ns).unwrap() {
        ExtractNativeLibsPatch::Patched(xml) => xml,
        other => panic!("expected Patched, got {other:?}"),
    };
    assert_eq!(
        patched_no_ns,
        r#"<manifest package="dev.rune.demo"><application xmlns:android="http://schemas.android.com/apk/res/android" android:extractNativeLibs="true" /></manifest>"#
    );

    // Custom Android namespace prefix (`xmlns:a=...`) is resolved for both injection and conflict checks.
    let custom_prefix = r#"<manifest xmlns:a="http://schemas.android.com/apk/res/android" package="dev.rune.demo"><application a:label='Example a:extractNativeLibs="false"' /></manifest>"#;
    let patched_custom = match ensure_extract_native_libs_true(custom_prefix).unwrap() {
        ExtractNativeLibsPatch::Patched(xml) => xml,
        other => panic!("expected Patched, got {other:?}"),
    };
    assert!(patched_custom.contains(r#"a:extractNativeLibs="true""#));
    assert!(!patched_custom.contains("xmlns:android"));
    assert_eq!(
        ensure_extract_native_libs_true(&patched_custom).unwrap(),
        ExtractNativeLibsPatch::AlreadyEnabled
    );

    let custom_false = r#"<manifest xmlns:a="http://schemas.android.com/apk/res/android" package="dev.rune.demo"><application a:extractNativeLibs="false" /></manifest>"#;
    let custom_err = ensure_extract_native_libs_true(custom_false).unwrap_err();
    assert!(custom_err.message.contains(r#"a:extractNativeLibs="false""#));

    // Attribute value containing android:extractNativeLibs="false" must NOT trigger a false conflict.
    let attr_substring = r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.rune.demo"><application android:label='Example android:extractNativeLibs="false"' /></manifest>"#;
    let patched_sub = match ensure_extract_native_libs_true(attr_substring).unwrap() {
        ExtractNativeLibsPatch::Patched(xml) => xml,
        other => panic!("expected Patched, got {other:?}"),
    };
    assert!(patched_sub.contains(r#"android:extractNativeLibs="true""#));

    // When `xmlns:android` is bound to a non-Android URI, use an unused fallback prefix.
    let other_ns = r#"<manifest xmlns:android="https://example.com/other" package="dev.rune.demo"><application /></manifest>"#;
    let patched_other = match ensure_extract_native_libs_true(other_ns).unwrap() {
        ExtractNativeLibsPatch::Patched(xml) => xml,
        other => panic!("expected Patched, got {other:?}"),
    };
    assert!(patched_other.contains(r#"xmlns:rune_android="http://schemas.android.com/apk/res/android" rune_android:extractNativeLibs="true""#));

    // Explicit android:extractNativeLibs="false" fails with a clear conflict error.
    let explicit_false = r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.rune.demo"><application android:extractNativeLibs="false" /></manifest>"#;
    let err = ensure_extract_native_libs_true(explicit_false).unwrap_err();
    assert!(err.message.contains("extractNativeLibs"));
    assert!(err.message.contains("false"));
    assert!(err.message.contains("--compress-native-libs"));

    // File helper surfaces path + conflict cleanly.
    let tmp = TempDir::new("manifest");
    let manifest_path = tmp.path().join("AndroidManifest.xml");
    fs::write(&manifest_path, explicit_false).unwrap();
    let file_err = prepare_manifest_for_compressed_libs(&manifest_path).unwrap_err();
    assert!(file_err.message.contains("AndroidManifest.xml"));
    assert!(file_err.message.contains("--compress-native-libs"));

    // Missing <application> fails cleanly.
    assert!(ensure_extract_native_libs_true(r#"<manifest package="dev.rune.demo"></manifest>"#).is_err());
}

#[test]
fn zip_deflates_native_libs_and_dex_at_level_9_and_roundtrips_bit_exact() {
    let base = write_stored_zip(&[
        StoredEntry {
            name: "AndroidManifest.xml".to_string(),
            data: b"binary-manifest",
        },
        StoredEntry {
            name: "resources.arsc".to_string(),
            data: b"resources-table",
        },
    ])
    .unwrap();

    // Repetitive ELF-like and DEX-like payloads should deflate dramatically smaller.
    let mut fake_so = Vec::with_capacity(64 * 1024);
    fake_so.extend_from_slice(b"\x7fELF");
    for i in 0..16_000u32 {
        fake_so.extend_from_slice(&(i % 16).to_le_bytes());
    }
    let mut fake_dex = Vec::with_capacity(16 * 1024);
    fake_dex.extend_from_slice(b"dex\n039\0");
    fake_dex.resize(16 * 1024, 0x42);

    let compressed_apk = merge_apk_zip_with_compression(
        &base,
        &[
            ApkZipEntry {
                name: "classes.dex".to_string(),
                data: &fake_dex,
                compression: ZipCompression::DeflateLevel9,
            },
            ApkZipEntry {
                name: "lib/arm64-v8a/libdemo.so".to_string(),
                data: &fake_so,
                compression: ZipCompression::DeflateLevel9,
            },
        ],
    )
    .unwrap();

    let entries = read_zip_entries(&compressed_apk).unwrap();
    let dex = entries.iter().find(|e| e.name == "classes.dex").unwrap();
    assert_eq!(dex.compression_method, METHOD_DEFLATED);
    assert_eq!(dex.uncompressed_size as usize, fake_dex.len());
    assert!(dex.compressed_size < dex.uncompressed_size);
    assert_eq!(dex.crc32, crc32(&fake_dex));

    let so = entries
        .iter()
        .find(|e| e.name == "lib/arm64-v8a/libdemo.so")
        .unwrap();
    assert_eq!(so.compression_method, METHOD_DEFLATED);
    assert_eq!(so.uncompressed_size as usize, fake_so.len());
    assert!(so.compressed_size < so.uncompressed_size);
    assert_eq!(so.crc32, crc32(&fake_so));

    // Base entries remain untouched (STORED here).
    let manifest = entries
        .iter()
        .find(|e| e.name == "AndroidManifest.xml")
        .unwrap();
    assert_eq!(manifest.compression_method, METHOD_STORED);

    // Inflating and verifying CRC-32 reproduces exact original bytes.
    assert_eq!(
        read_zip_entry_data(&compressed_apk, "classes.dex").unwrap(),
        fake_dex
    );
    assert_eq!(
        read_zip_entry_data(&compressed_apk, "lib/arm64-v8a/libdemo.so").unwrap(),
        fake_so
    );
}

#[test]
fn r8_args_aapt2_proguard_metadata_and_d8_fallback() {
    let link_args = build_aapt2_link_args(
        Path::new("android.jar"),
        Path::new("staged/AndroidManifest.xml"),
        26,
        None,
        None,
        Some(Path::new("work/aapt2-proguard-rules.pro")),
        Path::new("work/base.apk"),
    );
    let pg_idx = link_args
        .iter()
        .position(|a| a == &OsString::from("--proguard"))
        .expect("missing --proguard");
    assert_eq!(
        link_args[pg_idx + 1],
        OsString::from("work/aapt2-proguard-rules.pro")
    );

    let probe = build_r8_version_probe_args(Path::new("/sdk/build-tools/35.0.0/lib/d8.jar"));
    assert_eq!(
        probe,
        vec![
            OsString::from("-cp"),
            OsString::from("/sdk/build-tools/35.0.0/lib/d8.jar"),
            OsString::from("com.android.tools.r8.R8"),
            OsString::from("--version"),
        ]
    );

    let r8 = build_r8_args(
        Path::new("/sdk/build-tools/35.0.0/lib/d8.jar"),
        Path::new("/sdk/platforms/android-35/android.jar"),
        26,
        Path::new("work/dex"),
        &[
            PathBuf::from("work/aapt2-proguard-rules.pro"),
            PathBuf::from("crates/rune/android/proguard-rules.pro"),
            PathBuf::from("consumer.pro"),
        ],
        Path::new("work/classes.jar"),
        Path::new("/kotlin/lib/kotlin-stdlib.jar"),
    );
    assert_eq!(r8[0], OsString::from("-cp"));
    assert_eq!(r8[2], OsString::from("com.android.tools.r8.R8"));
    assert!(r8.contains(&OsString::from("--release")));
    let pg_confs: Vec<&OsString> = r8
        .windows(2)
        .filter(|w| w[0] == "--pg-conf")
        .map(|w| &w[1])
        .collect();
    assert_eq!(
        pg_confs,
        vec![
            &OsString::from("work/aapt2-proguard-rules.pro"),
            &OsString::from("crates/rune/android/proguard-rules.pro"),
            &OsString::from("consumer.pro"),
        ]
    );
    assert_eq!(r8[r8.len() - 2], OsString::from("work/classes.jar"));
    assert_eq!(
        r8[r8.len() - 1],
        OsString::from("/kotlin/lib/kotlin-stdlib.jar")
    );

    // Metadata resolves both Kotlin dir and shipped proguard-rules.pro from the pinned rune crate.
    let meta_json = br#"{
      "target_directory": "/work/target",
      "packages": [
        {
          "id": "app#0.1.0",
          "name": "app",
          "manifest_path": "/work/Cargo.toml",
          "targets": [{ "name": "app", "kind": ["cdylib"] }]
        },
        {
          "id": "rune#0.0.1",
          "name": "rune",
          "manifest_path": "/vendor/rune/crates/rune/Cargo.toml",
          "targets": [{ "name": "rune", "kind": ["lib"] }]
        }
      ],
      "resolve": {
        "nodes": [
          { "id": "app#0.1.0", "dependencies": ["rune#0.0.1"] },
          { "id": "rune#0.0.1", "dependencies": [] }
        ]
      }
    }"#;
    let info = parse_cargo_metadata(meta_json, "app", true).unwrap();
    assert_eq!(
        info.rune_proguard_rules,
        Some(Path::new("/vendor/rune/crates/rune").join("android/proguard-rules.pro"))
    );

    // resolve_rune_proguard_rules finds android/proguard-rules.pro relative to rune_kotlin_dir,
    // and assemble_r8_proguard_files stages fallback rules when absent.
    let tmp = TempDir::new("r8-rules");
    let kt_dir = tmp.path().join("rune/android/src/main/java/dev/rune");
    touch(&kt_dir.join("RuneActivity.kt"));
    assert_eq!(resolve_rune_proguard_rules(&kt_dir, None), None);
    let aapt_rules = tmp.path().join("work/aapt2.pro");
    touch(&aapt_rules);
    let user_rules = tmp.path().join("custom.pro");
    touch(&user_rules);
    let assembled_fallback = assemble_r8_proguard_files(
        &tmp.path().join("work"),
        Some(&aapt_rules),
        None,
        &[user_rules.clone()],
    )
    .unwrap();
    assert_eq!(assembled_fallback.len(), 3);
    let fallback_text = fs::read_to_string(&assembled_fallback[1]).unwrap();
    assert_eq!(fallback_text, DEFAULT_RUNE_PROGUARD_RULES);
    assert!(fallback_text.contains("-keep class dev.rune.** { *; }"));
    assert!(fallback_text.contains("-dontwarn org.jetbrains.annotations.**"));

    let shipped_rules = tmp.path().join("rune/android/proguard-rules.pro");
    touch(&shipped_rules);
    assert_eq!(
        resolve_rune_proguard_rules(&kt_dir, None),
        Some(shipped_rules.clone())
    );

    // Metadata-resolved rules take precedence over rune_kotlin_dir sibling lookup.
    let pinned_rules = tmp.path().join("pinned-rune/android/proguard-rules.pro");
    touch(&pinned_rules);
    assert_eq!(
        resolve_rune_proguard_rules(&kt_dir, Some(&pinned_rules)),
        Some(pinned_rules)
    );

    // Custom `--rune-kotlin-dir` must NEVER walk arbitrary ancestors to pick up unrelated rules.
    let custom_repo = tmp.path().join("consumer-repo");
    let unrelated_rules = custom_repo.join("proguard-rules.pro");
    let custom_kt = custom_repo.join("vendor/kotlin/dev/rune");
    touch(&unrelated_rules);
    touch(&custom_kt.join("RuneActivity.kt"));
    assert_eq!(resolve_rune_proguard_rules(&custom_kt, None), None);

    // Toolchain discovers `java` and `build-tools/<ver>/lib/d8.jar` when present,
    // and `run_dex_compiler` falls back to `d8` when `java` or `d8.jar` is unavailable.
    let sdk = tmp.path().join("sdk");
    let ndk = sdk.join("ndk/27.0.0");
    let jdk = tmp.path().join("jdk");
    let kotlin = tmp.path().join("kotlin");
    let host = HostOs::Linux;
    touch(&sdk.join("platforms/android-35/android.jar"));
    for tool in ["aapt2", "d8", "zipalign", "apksigner"] {
        touch(&sdk.join("build-tools/35.0.0").join(tool));
    }
    let ndk_bin = ndk.join("toolchains/llvm/prebuilt/linux-x86_64/bin");
    for tool in ["llvm-ar", "llvm-nm", "llvm-readelf"] {
        touch(&ndk_bin.join(tool));
    }
    touch(&kotlin.join("bin/kotlinc"));
    touch(&kotlin.join("lib/kotlin-stdlib.jar"));

    let env = ToolEnv {
        android_home: Some(sdk.clone()),
        java_home: Some(jdk.clone()),
        kotlin_home: Some(kotlin.clone()),
        ..ToolEnv::default()
    };
    let tc_no_r8 = discover_toolchain(host, None, None, None, &env).unwrap();
    assert!(tc_no_r8.java.is_none());
    assert!(tc_no_r8.d8_jar.is_none());

    // Build a minimal ResolvedAndroidConfig with minify = true and verify fallback calls `d8`.
    let app_dir = tmp.path().join("app");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(
        app_dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let cfg = resolve_android_config_with_env(
        &AndroidBuildArgs {
            minify: true,
            ..AndroidBuildArgs::default()
        },
        &app_dir,
        &SigningEnv::default(),
    )
    .unwrap();

    let called = RefCell::new(Vec::<String>::new());
    let dex_tool = run_dex_compiler(
        &cfg,
        &tc_no_r8,
        26,
        &tmp.path().join("work"),
        &tmp.path().join("work/dex"),
        &tmp.path().join("work/classes.jar"),
        Some(&aapt_rules),
        Some(&shipped_rules),
        |_prog, _args, label| {
            called.borrow_mut().push(label.to_string());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(dex_tool, "d8");
    assert_eq!(*called.borrow(), vec!["d8".to_string()]);

    // Adding java + lib/d8.jar makes discover_toolchain report both.
    touch(&jdk.join("bin/java"));
    touch(&sdk.join("build-tools/35.0.0/lib/d8.jar"));
    let tc_with_r8 = discover_toolchain(host, None, None, None, &env).unwrap();
    assert!(tc_with_r8.java.is_some());
    assert!(tc_with_r8.d8_jar.is_some());
    assert!(tc_with_r8.llvm_strip.is_none());

    // Adding llvm-strip makes discover_toolchain report it while keeping it optional.
    touch(&ndk_bin.join("llvm-strip"));
    let tc_with_strip = discover_toolchain(host, None, None, None, &env).unwrap();
    assert_eq!(tc_with_strip.llvm_strip, Some(ndk_bin.join("llvm-strip")));
}

#[test]
fn cli_parses_keep_debug_symbols_and_rejects_inline_values() {
    let build_default = parse(&svec(&["rune", "android", "build"])).unwrap();
    match build_default {
        Command::Android(AndroidCommand::Build(args)) => assert!(!args.keep_debug_symbols),
        other => panic!("expected Android Build, got {other:?}"),
    }

    let build_keep =
        parse(&svec(&["rune", "android", "build", "--keep-debug-symbols"])).unwrap();
    match build_keep {
        Command::Android(AndroidCommand::Build(args)) => {
            assert!(args.keep_debug_symbols);
            assert!(!args.compact);
        }
        other => panic!("expected Android Build, got {other:?}"),
    }

    let run_keep = parse(&svec(&[
        "rune",
        "android",
        "run",
        "--compact",
        "--keep-debug-symbols",
    ]))
    .unwrap();
    match run_keep {
        Command::Android(AndroidCommand::Run(args)) => {
            assert!(args.build.keep_debug_symbols);
            assert!(args.build.compact);
        }
        other => panic!("expected Android Run, got {other:?}"),
    }

    assert!(parse(&svec(&["rune", "android", "build", "--keep-debug-symbols=true"])).is_err());
    assert!(parse(&svec(&["rune", "android", "run", "--keep-debug-symbols=false"])).is_err());
}

#[test]
fn config_resolves_keep_debug_symbols_precedence_independently_of_compact() {
    let tmp = TempDir::new("keep-debug-config");
    let dir = tmp.path();

    // Built-in default is false.
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"demo-app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let cfg_default =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap();
    assert!(!cfg_default.keep_debug_symbols);

    // Cargo.toml `keep_debug_symbols = true` alone does not toggle compact/minify/compress.
    fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2024"

[package.metadata.rune.android]
keep_debug_symbols = true
"#,
    )
    .unwrap();
    let cfg_keep_only =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap();
    assert!(cfg_keep_only.keep_debug_symbols);
    assert!(!cfg_keep_only.compress_native_libs);
    assert!(!cfg_keep_only.minify);

    // Cargo.toml `keep_debug_symbols = true` + `compact = true` can be combined independently.
    fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "demo-app"
version = "0.1.0"
edition = "2024"

[package.metadata.rune.android]
keep_debug_symbols = true
compact = true
"#,
    )
    .unwrap();
    let cfg_cargo =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap();
    assert!(cfg_cargo.keep_debug_symbols);
    assert!(cfg_cargo.compress_native_libs);
    assert!(cfg_cargo.minify);

    // rune.toml `keep_debug_symbols = false` overrides Cargo.toml while leaving compact enabled.
    fs::write(
        dir.join("rune.toml"),
        "[android]\nkeep_debug_symbols = false\n",
    )
    .unwrap();
    let cfg_rune =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap();
    assert!(!cfg_rune.keep_debug_symbols);
    assert!(cfg_rune.compress_native_libs);
    assert!(cfg_rune.minify);

    // CLI `--keep-debug-symbols` overrides rune.toml `false`; CLI `--compact` does not change it.
    let cfg_compact_only = resolve_android_config_with_env(
        &AndroidBuildArgs {
            compact: true,
            ..AndroidBuildArgs::default()
        },
        dir,
        &SigningEnv::default(),
    )
    .unwrap();
    assert!(!cfg_compact_only.keep_debug_symbols);

    let cfg_cli = resolve_android_config_with_env(
        &AndroidBuildArgs {
            keep_debug_symbols: true,
            ..AndroidBuildArgs::default()
        },
        dir,
        &SigningEnv::default(),
    )
    .unwrap();
    assert!(cfg_cli.keep_debug_symbols);
}

#[test]
fn stage_packaged_so_strips_staged_copy_leaves_target_untouched_and_falls_back_cleanly() {
    let tmp = TempDir::new("stage-so");
    let target_so = tmp.path().join("target/x86_64-linux-android/debug/libdemo.so");
    let staged_so = tmp.path().join("work/stripped/x86_64/libdemo.so");
    let strip_bin = tmp.path().join("ndk/bin/llvm-strip");

    let original_bytes = b"\x7fELF-full-binary-with-dwarf-debug-info-payload".to_vec();
    let stripped_bytes = b"\x7fELF-stripped".to_vec();
    fs::create_dir_all(target_so.parent().unwrap()).unwrap();
    fs::write(&target_so, &original_bytes).unwrap();

    // 1. Default mode runs `llvm-strip --strip-debug -o <staged> <src>` and keeps target/ untouched.
    let mut seen_calls: Vec<(PathBuf, Vec<OsString>)> = Vec::new();
    let staged = stage_packaged_so_with(
        &target_so,
        &staged_so,
        false,
        Some(&strip_bin),
        &mut |prog, args| {
            seen_calls.push((prog.to_path_buf(), args.to_vec()));
            fs::write(&staged_so, &stripped_bytes).unwrap();
            Ok(String::new())
        },
    )
    .unwrap();
    assert!(staged.stripped);
    assert_eq!(staged.packaged_path, staged_so);
    assert_eq!(staged.unstripped_bytes, original_bytes.len() as u64);
    assert_eq!(staged.packaged_bytes, stripped_bytes.len() as u64);
    assert!(staged.warning.is_none());
    assert!(staged.oversized_note.is_none());
    assert_eq!(fs::read(&target_so).unwrap(), original_bytes);
    assert_eq!(fs::read(&staged_so).unwrap(), stripped_bytes);
    assert_eq!(seen_calls.len(), 1);
    assert_eq!(seen_calls[0].0, strip_bin);
    assert_eq!(
        seen_calls[0].1,
        vec![
            OsString::from("--strip-debug"),
            OsString::from("-o"),
            staged_so.as_os_str().to_os_string(),
            target_so.as_os_str().to_os_string(),
        ]
    );

    // 2. keep_debug_symbols = true skips llvm-strip completely and packages source directly.
    let mut called_when_kept = false;
    let kept = stage_packaged_so_with(
        &target_so,
        &staged_so,
        true,
        Some(&strip_bin),
        &mut |_, _| {
            called_when_kept = true;
            Ok(String::new())
        },
    )
    .unwrap();
    assert!(!called_when_kept);
    assert!(!kept.stripped);
    assert_eq!(kept.packaged_path, target_so);
    assert_eq!(kept.packaged_bytes, original_bytes.len() as u64);
    assert!(kept.warning.is_none());
    assert!(kept.oversized_note.is_none());

    // 3. Missing llvm-strip (`None`) warns and falls back to packaging the unstripped .so.
    let missing = stage_packaged_so_with(
        &target_so,
        &staged_so,
        false,
        None,
        &mut |_, _| panic!("runner must not be called when llvm_strip is None"),
    )
    .unwrap();
    assert!(!missing.stripped);
    assert_eq!(missing.packaged_path, target_so);
    let miss_warn = missing.warning.expect("missing llvm-strip should warn");
    assert!(miss_warn.contains("warning:"));
    assert!(miss_warn.contains("packaging unstripped"));

    // 4. Failing llvm-strip removes any partial staged output, warns, and falls back to source.
    let failed = stage_packaged_so_with(
        &target_so,
        &staged_so,
        false,
        Some(&strip_bin),
        &mut |_, _| {
            fs::write(&staged_so, b"partial-corrupt-output").unwrap();
            Err(CliError::new("mock llvm-strip exit 1"))
        },
    )
    .unwrap();
    assert!(!failed.stripped);
    assert_eq!(failed.packaged_path, target_so);
    assert!(!staged_so.exists(), "partial staged file must be removed on failure");
    assert_eq!(fs::read(&target_so).unwrap(), original_bytes);
    let fail_warn = failed.warning.expect("failing llvm-strip should warn");
    assert!(fail_warn.contains("warning:"));
    assert!(fail_warn.contains("packaging unstripped"));

    // 5. Refuses in-place stripping if staged_path equals or aliases so_path (dot/parent/symlink)
    //    without touching or deleting the original target/ library.
    let dot_alias = target_so.parent().unwrap().join(".").join("libdemo.so");
    let parent_alias = target_so.parent().unwrap().join("../debug/libdemo.so");
    for alias in [&target_so, &dot_alias, &parent_alias] {
        assert!(
            stage_packaged_so_with(&target_so, alias, false, Some(&strip_bin), &mut |_, _| {
                panic!("runner must not run when staged_path aliases source")
            })
            .is_err()
        );
        assert_eq!(fs::read(&target_so).unwrap(), original_bytes);
    }
    #[cfg(unix)]
    {
        let symlink_so = tmp.path().join("work/stripped/x86_64/link-to-target.so");
        fs::create_dir_all(symlink_so.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target_so, &symlink_so).unwrap();
        assert!(
            stage_packaged_so_with(&target_so, &symlink_so, false, Some(&strip_bin), &mut |_, _| {
                panic!("runner must not run when staged_path symlinks to source")
            })
            .is_err()
        );
        assert_eq!(fs::read(&target_so).unwrap(), original_bytes);
    }
}

#[test]
fn oversized_unstripped_so_note_triggers_above_250_mib_and_respects_keep_debug_symbols() {
    let so = Path::new("target/x86_64-linux-android/debug/libdemo.so");
    assert_eq!(OVERSIZED_UNSTRIPPED_SO_BYTES, 250 * 1024 * 1024);

    assert!(oversized_unstripped_so_note(so, OVERSIZED_UNSTRIPPED_SO_BYTES, false, true).is_none());
    assert!(oversized_unstripped_so_note(so, OVERSIZED_UNSTRIPPED_SO_BYTES, false, false).is_none());
    assert!(
        oversized_unstripped_so_note(so, OVERSIZED_UNSTRIPPED_SO_BYTES + 1, true, true).is_none()
    );
    assert!(
        oversized_unstripped_so_note(so, OVERSIZED_UNSTRIPPED_SO_BYTES + 1, true, false).is_none()
    );

    let stripped_note =
        oversized_unstripped_so_note(so, OVERSIZED_UNSTRIPPED_SO_BYTES + 1, false, true)
            .expect("expected oversized .so note above 250 MiB when stripped");
    assert!(stripped_note.starts_with("note:"));
    assert!(stripped_note.contains("stripped from the packaged APK"));
    assert!(stripped_note.contains("[profile.dev]"));
    assert!(stripped_note.contains(r#"debug = "line-tables-only""#));
    assert!(stripped_note.contains(r#"[profile.dev.package."*"]"#));
    assert!(stripped_note.contains("debug = false"));

    let fallback_note =
        oversized_unstripped_so_note(so, OVERSIZED_UNSTRIPPED_SO_BYTES + 1, false, false)
            .expect("expected oversized .so note above 250 MiB on unstripped fallback");
    assert!(fallback_note.starts_with("note:"));
    assert!(fallback_note.contains("packaged unstripped"));
    assert!(!fallback_note.contains("stripped from the packaged APK"));
    assert!(fallback_note.contains("[profile.dev]"));
    assert!(fallback_note.contains(r#"debug = "line-tables-only""#));
    assert!(fallback_note.contains(r#"[profile.dev.package."*"]"#));
    assert!(fallback_note.contains("debug = false"));
}

#[test]
fn dry_run_plan_reports_keep_debug_symbols_on_packaging_line() {
    let tmp = TempDir::new("dry-run-plan");
    let sdk = tmp.path().join("sdk");
    let ndk = sdk.join("ndk/27.0.0");
    let kotlin = tmp.path().join("kotlin");
    let host = HostOs::Linux;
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

    let env = ToolEnv {
        android_home: Some(sdk),
        kotlin_home: Some(kotlin),
        ..ToolEnv::default()
    };
    let tc = discover_toolchain(host, None, None, None, &env).unwrap();

    let app_dir = tmp.path().join("app");
    fs::create_dir_all(&app_dir).unwrap();
    fs::write(
        app_dir.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();

    let signing = SigningConfig::Debug {
        keystore: tmp.path().join("debug.keystore"),
    };
    let cfg_default =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app_dir, &SigningEnv::default())
            .unwrap();
    let apks = plan_apk_outputs(
        &cfg_default.package,
        &cfg_default.abis,
        cfg_default.split_per_abi,
        &tmp.path().join("work"),
        &tmp.path().join("out"),
    );
    let plan_default = format_dry_run_plan(
        &cfg_default,
        &tc,
        "dev.rune.demo",
        "dev.rune.RuneActivity",
        26,
        "demo",
        &tmp.path().join("rune-kt"),
        None,
        &signing,
        &apks,
    );
    assert!(plan_default.contains(
        "packaging:      keep_debug_symbols=false, compress_native_libs=false, minify=false"
    ));

    let cfg_keep = resolve_android_config_with_env(
        &AndroidBuildArgs {
            keep_debug_symbols: true,
            ..AndroidBuildArgs::default()
        },
        &app_dir,
        &SigningEnv::default(),
    )
    .unwrap();
    let plan_keep = format_dry_run_plan(
        &cfg_keep,
        &tc,
        "dev.rune.demo",
        "dev.rune.RuneActivity",
        26,
        "demo",
        &tmp.path().join("rune-kt"),
        None,
        &signing,
        &apks,
    );
    assert!(plan_keep.contains(
        "packaging:      keep_debug_symbols=true, compress_native_libs=false, minify=false"
    ));
}
