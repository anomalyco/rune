use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::android::config::{
    RawSigningInputs, SigningConfig, SigningEnv, resolve_android_config_with_env,
};
use crate::android::manifest::{parse_android_manifest, resolve_activity_name};
use crate::android::metadata::parse_cargo_metadata;
use crate::android::plan::{
    build_aapt2_compile_args, build_aapt2_link_args, build_adb_install_args,
    build_adb_launch_args, build_cargo_command_spec, build_d8_args, build_javac_args,
    build_kotlinc_args, collect_source_files, plan_apk_outputs, select_apk_for_device,
};
use crate::android::so::{
    parse_dt_needed, parse_nm_defined, parse_nm_undefined, strip_symbol_version, verify_so_with,
};
use crate::android::toolchain::{
    ToolEnv, cmp_version_str, discover_toolchain, resolve_kotlin_stdlib,
};
use crate::android::{AndroidAbi, AndroidBuildArgs, HostOs};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-android-test-{tag}-{}-{id}",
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

fn build_mock_sdk(root: &Path, host: HostOs) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let sdk = root.join("sdk");
    let ndk = sdk.join("ndk").join("27.2.12479018");
    let jdk = root.join("jdk");
    let kotlin = root.join("kotlin");

    touch(&sdk.join("platforms/android-9/android.jar"));
    touch(&sdk.join("platforms/android-35/android.jar"));

    for ver in ["34.0.0", "35.0.0-rc3", "35.0.0"] {
        let bt = sdk.join("build-tools").join(ver);
        let (aapt2, d8, zipalign, apksigner) = match host {
            HostOs::Windows => ("aapt2.exe", "d8.bat", "zipalign.exe", "apksigner.bat"),
            HostOs::Linux | HostOs::MacOs => ("aapt2", "d8", "zipalign", "apksigner"),
        };
        touch(&bt.join(aapt2));
        touch(&bt.join(d8));
        touch(&bt.join(zipalign));
        touch(&bt.join(apksigner));
    }

    let adb_name = match host {
        HostOs::Windows => "adb.exe",
        HostOs::Linux | HostOs::MacOs => "adb",
    };
    touch(&sdk.join("platform-tools").join(adb_name));

    let tag = host.ndk_prebuilt_tags()[0];
    let ndk_bin = ndk.join("toolchains/llvm/prebuilt").join(tag).join("bin");
    match host {
        HostOs::Windows => {
            touch(&ndk_bin.join("llvm-ar.exe"));
            touch(&ndk_bin.join("llvm-nm.exe"));
            touch(&ndk_bin.join("llvm-readelf.exe"));
            touch(&ndk_bin.join("aarch64-linux-android24-clang.cmd"));
            touch(&ndk_bin.join("aarch64-linux-android26-clang.cmd"));
            touch(&ndk_bin.join("aarch64-linux-android35-clang.cmd"));
            touch(&ndk_bin.join("aarch64-linux-android26-clang++.cmd"));
            touch(&ndk_bin.join("armv7a-linux-androideabi26-clang.cmd"));
            touch(&ndk_bin.join("x86_64-linux-android26-clang.cmd"));
            touch(&ndk_bin.join("i686-linux-android26-clang.cmd"));
        }
        HostOs::Linux | HostOs::MacOs => {
            touch(&ndk_bin.join("llvm-ar"));
            touch(&ndk_bin.join("llvm-nm"));
            touch(&ndk_bin.join("llvm-readelf"));
            touch(&ndk_bin.join("aarch64-linux-android24-clang"));
            touch(&ndk_bin.join("aarch64-linux-android26-clang"));
            touch(&ndk_bin.join("aarch64-linux-android35-clang"));
            touch(&ndk_bin.join("aarch64-linux-android26-clang++"));
            touch(&ndk_bin.join("armv7a-linux-androideabi26-clang"));
            touch(&ndk_bin.join("x86_64-linux-android26-clang"));
            touch(&ndk_bin.join("i686-linux-android26-clang"));
        }
    }

    match host {
        HostOs::Windows => {
            touch(&jdk.join("bin/javac.exe"));
            touch(&jdk.join("bin/keytool.exe"));
            touch(&kotlin.join("bin/kotlinc.bat"));
            touch(&kotlin.join("lib/kotlin-stdlib.jar"));
        }
        HostOs::MacOs => {
            touch(&jdk.join("bin/javac"));
            touch(&jdk.join("bin/keytool"));
            touch(&kotlin.join("bin/kotlinc"));
            touch(&kotlin.join("libexec/lib/kotlin-stdlib.jar"));
        }
        HostOs::Linux => {
            touch(&jdk.join("bin/javac"));
            touch(&jdk.join("bin/keytool"));
            touch(&kotlin.join("bin/kotlinc"));
            touch(&kotlin.join("lib/kotlin-stdlib.jar"));
        }
    }

    (sdk, ndk, jdk, kotlin)
}

#[test]
fn config_merges_cargo_metadata_rune_toml_env_and_cli_with_precedence() {
    let tmp = TempDir::new("config");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("res")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "ordo-mobile"
version = "0.1.0"
edition = "2024"

[package.metadata.rune.android]
abis = ["arm64-v8a", "x86_64"]
min_sdk = 28
features = ["meta-feat"]
manifest = "android/AndroidManifest.xml"
sources = ["android/kotlin"]
keystore = "meta.jks"
key_alias = "meta-alias"
"#,
    )
    .unwrap();

    let empty_env = SigningEnv::default();
    let cfg1 = resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &empty_env).unwrap();
    assert_eq!(cfg1.package, "ordo-mobile");
    assert_eq!(cfg1.abis, vec![AndroidAbi::Arm64V8a, AndroidAbi::X86_64]);
    assert!(cfg1.abis_explicit);
    assert_eq!(cfg1.min_sdk, Some(28));
    assert_eq!(cfg1.features, svec(&["meta-feat"]));
    assert!(cfg1.android_manifest.ends_with(Path::new("android/AndroidManifest.xml")));
    assert_eq!(cfg1.res_dir, Some(cfg1.crate_dir.join("res")));
    assert!(!cfg1.res_explicit);
    assert_eq!(cfg1.sources.len(), 1);
    assert_eq!(cfg1.signing.key_alias.as_deref(), Some("meta-alias"));

    fs::write(
        dir.join("rune.toml"),
        r#"[android]
min_sdk = 29
split_per_abi = true
key_alias = "toml-alias"
"#,
    )
    .unwrap();
    let env_signing = SigningEnv {
        keystore: Some(PathBuf::from("env.jks")),
        store_pass: Some("env-store".to_string()),
        key_alias: Some("env-alias".to_string()),
        key_pass: None,
    };
    let cfg2 = resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &env_signing).unwrap();
    assert_eq!(cfg2.min_sdk, Some(29));
    assert!(cfg2.split_per_abi);
    assert_eq!(cfg2.signing.keystore, Some(dir.join("env.jks")));
    assert_eq!(cfg2.signing.key_alias.as_deref(), Some("env-alias"));
    assert_eq!(cfg2.signing.store_pass.as_deref(), Some("env-store"));

    let cli = AndroidBuildArgs {
        min_sdk: Some(30),
        features: svec(&["cli-feat"]),
        key_alias: Some("cli-alias".to_string()),
        ..AndroidBuildArgs::default()
    };
    let cfg3 = resolve_android_config_with_env(&cli, dir, &env_signing).unwrap();
    assert_eq!(cfg3.min_sdk, Some(30));
    assert_eq!(cfg3.features, svec(&["meta-feat", "cli-feat"]));
    assert_eq!(cfg3.signing.key_alias.as_deref(), Some("cli-alias"));
}

#[test]
fn virtual_workspace_resolves_member_package_with_p_flag() {
    let tmp = TempDir::new("virtual-ws");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"apps/*\"]\n",
    )
    .unwrap();

    let mobile = root.join("apps/mobile");
    let desktop = root.join("apps/desktop");
    fs::create_dir_all(mobile.join("res")).unwrap();
    fs::create_dir_all(&desktop).unwrap();
    fs::write(
        mobile.join("Cargo.toml"),
        r#"[package]
name = "ordo-mobile"
version = "0.1.0"
edition = "2024"

[package.metadata.rune.android]
abis = ["arm64-v8a"]
min_sdk = 29
"#,
    )
    .unwrap();
    fs::write(
        desktop.join("Cargo.toml"),
        "[package]\nname = \"ordo-desktop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();

    let args = AndroidBuildArgs {
        package: Some("ordo-mobile".to_string()),
        ..AndroidBuildArgs::default()
    };
    let cfg = resolve_android_config_with_env(&args, root, &SigningEnv::default()).unwrap();
    assert_eq!(cfg.package, "ordo-mobile");
    assert_eq!(cfg.abis, vec![AndroidAbi::Arm64V8a]);
    assert_eq!(cfg.min_sdk, Some(29));
    assert!(cfg.manifest_path.ends_with(Path::new("apps/mobile/Cargo.toml")));
    assert_eq!(cfg.res_dir, Some(cfg.crate_dir.join("res")));

    // Omitting -p in a multi-member virtual workspace fails with an actionable member list.
    let ambig = resolve_android_config_with_env(
        &AndroidBuildArgs::default(),
        root,
        &SigningEnv::default(),
    )
    .unwrap_err();
    assert!(ambig.message.contains("virtual workspace"));
    assert!(ambig.message.contains("ordo-mobile"));
    assert!(ambig.message.contains("ordo-desktop"));

    // Unknown -p reports available members.
    let unknown = resolve_android_config_with_env(
        &AndroidBuildArgs {
            package: Some("missing-pkg".to_string()),
            ..AndroidBuildArgs::default()
        },
        root,
        &SigningEnv::default(),
    )
    .unwrap_err();
    assert!(unknown.message.contains("missing-pkg"));
    assert!(unknown.message.contains("ordo-mobile"));
}

#[test]
fn signing_resolution_handles_debug_release_and_missing_credentials() {
    let debug_ks = PathBuf::from("/tmp/debug.keystore");
    let debug = RawSigningInputs::default().resolve(debug_ks.clone()).unwrap();
    assert_eq!(debug, SigningConfig::Debug { keystore: debug_ks.clone() });

    let orphan_pass = RawSigningInputs {
        store_pass: Some("pw".to_string()),
        ..RawSigningInputs::default()
    };
    assert!(
        orphan_pass
            .resolve(debug_ks.clone())
            .unwrap_err()
            .message
            .contains("RUNE_ANDROID_KEYSTORE")
    );

    let no_pass = RawSigningInputs {
        keystore: Some(PathBuf::from("rel.jks")),
        key_alias: Some("prod".to_string()),
        ..RawSigningInputs::default()
    };
    assert!(
        no_pass
            .resolve(debug_ks.clone())
            .unwrap_err()
            .message
            .contains("RUNE_ANDROID_STORE_PASS")
    );

    let no_alias = RawSigningInputs {
        keystore: Some(PathBuf::from("rel.jks")),
        store_pass: Some("storepw".to_string()),
        ..RawSigningInputs::default()
    };
    assert!(
        no_alias
            .resolve(debug_ks.clone())
            .unwrap_err()
            .message
            .contains("RUNE_ANDROID_KEY_ALIAS")
    );

    let release = RawSigningInputs {
        keystore: Some(PathBuf::from("rel.jks")),
        store_pass: Some("storepw".to_string()),
        key_alias: Some("prod".to_string()),
        key_pass: None,
    }
    .resolve(debug_ks)
    .unwrap();
    assert_eq!(
        release,
        SigningConfig::Release {
            keystore: PathBuf::from("rel.jks"),
            store_pass: "storepw".to_string(),
            key_alias: "prod".to_string(),
            key_pass: "storepw".to_string(),
        }
    );
}

#[test]
fn manifest_parser_extracts_package_min_sdk_and_launcher_activity() {
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<!-- <manifest package="com.commented.out"> -->
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="com.ordo.app"
    android:versionCode="4">
    <uses-sdk android:minSdkVersion="28" android:targetSdkVersion="35" />
    <application android:label="Ordo">
        <activity android:name=".SplashOnly" android:exported="false" />
        <activity android:name=".MainActivity" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
    </application>
</manifest>
"#;
    let parsed = parse_android_manifest(xml).unwrap();
    assert_eq!(parsed.package, "com.ordo.app");
    assert_eq!(parsed.min_sdk, Some(28));
    assert_eq!(
        parsed.launcher_activity.as_deref(),
        Some("com.ordo.app.MainActivity")
    );
    assert_eq!(
        resolve_activity_name("com.ordo.app", "dev.rune.RuneActivity"),
        "dev.rune.RuneActivity"
    );
    assert_eq!(
        resolve_activity_name("com.ordo.app", "BareActivity"),
        "com.ordo.app.BareActivity"
    );

    assert!(parse_android_manifest("<application/>").is_err());
    assert!(parse_android_manifest("<manifest android:versionCode=\"1\"></manifest>").is_err());
}

#[test]
fn cargo_metadata_resolves_external_consumer_cdylib_and_pinned_rune_kotlin() {
    let json = br#"{
      "target_directory": "/work/ordo/target",
      "packages": [
        {
          "id": "path+file:///work/ordo#ordo-android@0.1.0",
          "name": "ordo-android",
          "manifest_path": "/work/ordo/Cargo.toml",
          "targets": [
            { "name": "ordo-android", "kind": ["cdylib", "rlib"] }
          ]
        },
        {
          "id": "git+https://github.com/anomalyco/rune?rev=abc123#rune@0.0.1",
          "name": "rune",
          "manifest_path": "/home/user/.cargo/git/checkouts/rune-1234/abc123/crates/rune/Cargo.toml",
          "targets": [
            { "name": "rune", "kind": ["lib"] }
          ]
        }
      ],
      "resolve": {
        "nodes": [
          {
            "id": "path+file:///work/ordo#ordo-android@0.1.0",
            "dependencies": [
              "git+https://github.com/anomalyco/rune?rev=abc123#rune@0.0.1"
            ]
          },
          {
            "id": "git+https://github.com/anomalyco/rune?rev=abc123#rune@0.0.1",
            "dependencies": []
          }
        ]
      }
    }"#;

    let info = parse_cargo_metadata(json, "ordo-android", true).unwrap();
    assert_eq!(info.target_directory, PathBuf::from("/work/ordo/target"));
    assert_eq!(info.lib_stem, "ordo_android");
    assert_eq!(
        info.rune_kotlin_dir,
        Some(
            Path::new("/home/user/.cargo/git/checkouts/rune-1234/abc123/crates/rune")
                .join("android/src/main/java/dev/rune")
        )
    );

    let no_cdylib = br#"{
      "target_directory": "/work/app/target",
      "packages": [
        {
          "id": "app#0.1.0",
          "name": "app",
          "manifest_path": "/work/app/Cargo.toml",
          "targets": [{ "name": "app", "kind": ["bin"] }]
        }
      ]
    }"#;
    let err = parse_cargo_metadata(no_cdylib, "app", false).unwrap_err();
    assert!(err.message.contains("cdylib"));
}

#[test]
fn toolchain_discovery_works_across_windows_macos_and_linux_hosts() {
    for host in [HostOs::Windows, HostOs::MacOs, HostOs::Linux] {
        let tmp = TempDir::new(host.as_str());
        let (sdk, _ndk, jdk, kotlin) = build_mock_sdk(tmp.path(), host);
        let env = ToolEnv {
            android_home: Some(sdk),
            java_home: Some(jdk),
            kotlin_home: Some(kotlin),
            ..ToolEnv::default()
        };

        let tc = discover_toolchain(host, None, None, None, &env).unwrap();
        assert_eq!(tc.platform_api, 35);
        assert_eq!(tc.build_tools_version, "35.0.0");
        assert!(tc.kotlin_stdlib_jar.is_file(), "missing stdlib for {host:?}");
        assert!(tc.adb.is_some());
        assert!(tc.javac.is_some());
        assert!(tc.keytool.is_some());

        match host {
            HostOs::Windows => {
                assert!(tc.aapt2.ends_with("aapt2.exe"));
                assert!(tc.d8.ends_with("d8.bat"));
                assert!(tc.zipalign.ends_with("zipalign.exe"));
                assert!(tc.apksigner.ends_with("apksigner.bat"));
                assert!(tc.kotlinc.ends_with("kotlinc.bat"));
                assert!(tc.llvm_ar.ends_with("llvm-ar.exe"));
            }
            HostOs::MacOs | HostOs::Linux => {
                assert!(tc.aapt2.ends_with("aapt2"));
                assert!(tc.d8.ends_with("d8"));
                assert!(tc.zipalign.ends_with("zipalign"));
                assert!(tc.apksigner.ends_with("apksigner"));
                assert!(tc.kotlinc.ends_with("kotlinc"));
                assert!(tc.llvm_ar.ends_with("llvm-ar"));
            }
        }

        let arm64 = tc.resolve_ndk_abi_tools(AndroidAbi::Arm64V8a, 26).unwrap();
        assert_eq!(arm64.clang_api, 26);
        assert!(!arm64.clang.to_string_lossy().contains("clang++"));

        let arm64_25 = tc.resolve_ndk_abi_tools(AndroidAbi::Arm64V8a, 25).unwrap();
        assert_eq!(arm64_25.clang_api, 24);

        let arm64_21 = tc.resolve_ndk_abi_tools(AndroidAbi::Arm64V8a, 21).unwrap();
        assert_eq!(arm64_21.clang_api, 24);

        let armv7 = tc.resolve_ndk_abi_tools(AndroidAbi::ArmeabiV7a, 26).unwrap();
        assert_eq!(armv7.clang_api, 26);
        assert!(armv7.clang.to_string_lossy().contains("armv7a-linux-androideabi26-clang"));
    }

    assert!(cmp_version_str("35.0.0", "35.0.0-rc3").is_gt());
    assert!(cmp_version_str("35.0.0", "9.0.0").is_gt());
    assert!(cmp_version_str("27.2.12479018", "27.1.12297006").is_gt());

    let err = discover_toolchain(HostOs::Windows, None, None, None, &ToolEnv::default()).unwrap_err();
    assert!(err.message.contains("ANDROID_HOME"));

    let tmp = TempDir::new("brew-kotlin");
    let kotlinc = tmp.path().join("bin/kotlinc");
    let stdlib = tmp.path().join("libexec/lib/kotlin-stdlib.jar");
    touch(&kotlinc);
    touch(&stdlib);
    assert_eq!(
        resolve_kotlin_stdlib(&kotlinc, &ToolEnv::default()),
        Some(stdlib)
    );

    // Missing kotlin-stdlib.jar must fail fast during toolchain discovery.
    let missing_stdlib_tmp = TempDir::new("missing-stdlib");
    let (sdk, _ndk, jdk, kotlin) = build_mock_sdk(missing_stdlib_tmp.path(), HostOs::Linux);
    fs::remove_file(kotlin.join("lib/kotlin-stdlib.jar")).unwrap();
    let missing_err = discover_toolchain(
        HostOs::Linux,
        None,
        None,
        None,
        &ToolEnv {
            android_home: Some(sdk),
            java_home: Some(jdk),
            kotlin_home: Some(kotlin),
            ..ToolEnv::default()
        },
    )
    .unwrap_err();
    assert!(
        missing_err.message.contains("kotlin-stdlib.jar"),
        "expected kotlin-stdlib.jar diagnostic, got: {}",
        missing_err.message
    );
    assert!(missing_err.message.contains("KOTLIN_HOME"));
}

#[test]
fn abi_matrix_and_command_builders_cover_universal_split_and_cross_platform_cp() {
    let work = Path::new("/tmp/work");
    let out = Path::new("/tmp/out");

    let universal = plan_apk_outputs(
        "ordo",
        &[AndroidAbi::Arm64V8a, AndroidAbi::X86_64],
        false,
        work,
        out,
    );
    assert_eq!(universal.len(), 1);
    assert_eq!(universal[0].output_path, out.join("ordo-universal.apk"));
    assert_eq!(
        universal[0].abis,
        vec![AndroidAbi::Arm64V8a, AndroidAbi::X86_64]
    );
    assert_eq!(select_apk_for_device(&universal, None).unwrap().label, "universal");

    let split = plan_apk_outputs(
        "ordo",
        &[AndroidAbi::Arm64V8a, AndroidAbi::X86_64],
        true,
        work,
        out,
    );
    assert_eq!(split.len(), 2);
    assert_eq!(split[0].output_path, out.join("ordo-arm64-v8a.apk"));
    assert_eq!(split[1].output_path, out.join("ordo-x86_64.apk"));
    assert_eq!(
        select_apk_for_device(&split, Some(AndroidAbi::Arm64V8a)).unwrap().label,
        "arm64-v8a"
    );
    assert!(select_apk_for_device(&split, Some(AndroidAbi::X86)).is_err());
    assert!(select_apk_for_device(&split, None).is_err());

    let single = plan_apk_outputs("ordo", &[AndroidAbi::Arm64V8a], false, work, out);
    assert_eq!(single[0].output_path, out.join("ordo-arm64-v8a.apk"));

    let tmp = TempDir::new("cmd-builders");
    let (sdk, _ndk, jdk, kotlin) = build_mock_sdk(tmp.path(), HostOs::Windows);
    let tc = discover_toolchain(
        HostOs::Windows,
        None,
        None,
        None,
        &ToolEnv {
            android_home: Some(sdk),
            java_home: Some(jdk),
            kotlin_home: Some(kotlin),
            ..ToolEnv::default()
        },
    )
    .unwrap();
    let abi_tools = tc.resolve_ndk_abi_tools(AndroidAbi::ArmeabiV7a, 26).unwrap();

    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let cfg = resolve_android_config_with_env(
        &AndroidBuildArgs {
            release: true,
            no_default_features: true,
            features: svec(&["svg"]),
            ..AndroidBuildArgs::default()
        },
        tmp.path(),
        &SigningEnv::default(),
    )
    .unwrap();

    let (cargo_args, cargo_env) = build_cargo_command_spec(&cfg, &abi_tools);
    assert!(cargo_args.contains(&OsString::from("armv7-linux-androideabi")));
    assert!(cargo_args.contains(&OsString::from("--release")));
    assert!(cargo_args.contains(&OsString::from("--no-default-features")));
    assert!(cargo_env.iter().any(|(k, _)| k == "CC_armv7_linux_androideabi"));
    assert!(cargo_env.iter().any(|(k, _)| k == "AR_armv7_linux_androideabi"));
    assert!(
        cargo_env
            .iter()
            .any(|(k, _)| k == "CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER")
    );

    let compile = build_aapt2_compile_args(Path::new("res"), Path::new("compiled.zip"));
    assert_eq!(compile[0], OsString::from("compile"));
    assert_eq!(compile[1], OsString::from("--dir"));

    let link = build_aapt2_link_args(
        Path::new("android.jar"),
        Path::new("AndroidManifest.xml"),
        28,
        &[PathBuf::from("compiled.zip")],
        &[],
        &[],
        Some(Path::new("gen")),
        None,
        Path::new("base.apk"),
    );
    assert!(link.contains(&OsString::from("--min-sdk-version")));
    assert!(link.contains(&OsString::from("28")));
    assert!(link.contains(&OsString::from("--auto-add-overlay")));
    assert!(link.contains(&OsString::from("--java")));

    let javac_win = build_javac_args(
        HostOs::Windows,
        Path::new("android.jar"),
        Path::new("classes"),
        Some(Path::new("kotlin-stdlib.jar")),
        &[],
        Path::new("classes"),
        &[PathBuf::from("R.java")],
    );
    assert_eq!(javac_win[5], OsString::from("android.jar;classes;kotlin-stdlib.jar"));

    let javac_unix = build_javac_args(
        HostOs::Linux,
        Path::new("android.jar"),
        Path::new("classes"),
        None,
        &[],
        Path::new("classes"),
        &[PathBuf::from("R.java")],
    );
    assert_eq!(javac_unix[5], OsString::from("android.jar:classes"));

    let kt_args = build_kotlinc_args(
        HostOs::Linux,
        Path::new("android.jar"),
        &[],
        false,
        Path::new("classes.jar"),
        &[PathBuf::from("RuneActivity.kt")],
        &[],
    );
    assert!(kt_args.contains(&OsString::from("11")));

    let d8_args = build_d8_args(
        Path::new("android.jar"),
        28,
        Path::new("dex"),
        Path::new("classes.jar"),
        Some(Path::new("kotlin-stdlib.jar")),
        &[],
    );
    assert!(d8_args.contains(&OsString::from("28")));
    assert!(d8_args.contains(&OsString::from("kotlin-stdlib.jar")));

    let install = build_adb_install_args(Some("emu-1"), Path::new("app.apk"));
    assert_eq!(install[0], OsString::from("-s"));
    assert_eq!(install[3], OsString::from("-r"));

    let launch = build_adb_launch_args(
        Some("emu-1"),
        "com.ordo.app",
        "com.ordo.app.MainActivity",
        Some("localabstract:rune-inspect"),
    )
    .unwrap();
    assert!(launch.contains(&OsString::from("'com.ordo.app/com.ordo.app.MainActivity'")));
    assert!(launch.contains(&OsString::from("dev.rune.INSPECT_SOCKET")));
    assert!(launch.contains(&OsString::from("'localabstract:rune-inspect'")));

    // IPv6 loopback and inner-class `$` activity names are safely POSIX single-quoted.
    let ipv6_launch = build_adb_launch_args(
        None,
        "com.ordo.app",
        "com.ordo.app.Outer$Inner",
        Some("[::1]:9222"),
    )
    .unwrap();
    assert!(ipv6_launch.contains(&OsString::from("'com.ordo.app/com.ordo.app.Outer$Inner'")));
    assert!(ipv6_launch.contains(&OsString::from("'[::1]:9222'")));

    // Malicious app_id, activity, and inspect_socket values must be rejected before adb shell.
    for bad_pkg in [
        "",
        "singleword",
        "-evil.pkg",
        "com.app;id",
        "com.app$(whoami)",
        "com.app`id`",
        "com.app/evil",
        "com.app\nrm -rf /",
        "com..app",
    ] {
        assert!(
            build_adb_launch_args(None, bad_pkg, "dev.rune.RuneActivity", None).is_err(),
            "expected bad app_id to be rejected: {bad_pkg:?}"
        );
    }
    for bad_act in [
        "",
        ".",
        "-n",
        "dev.rune.Act;reboot",
        "dev.rune.Act|id",
        "dev.rune.Act $(id)",
        "dev.rune..Act",
        "dev.rune.Act'quote",
    ] {
        assert!(
            build_adb_launch_args(None, "com.ordo.app", bad_act, None).is_err(),
            "expected bad activity to be rejected: {bad_act:?}"
        );
    }
    for bad_sock in [
        "",
        "-evil",
        "localabstract:sock;id",
        "localabstract:sock|cat /etc/hosts",
        "localabstract:sock$(id)",
        "localabstract:sock`id`",
        "localabstract:sock with space",
        "localabstract:sock\nid",
        "localabstract:sock\0null",
        "localabstract:sock'quote",
    ] {
        assert!(
            build_adb_launch_args(None, "com.ordo.app", "dev.rune.RuneActivity", Some(bad_sock))
                .is_err(),
            "expected bad inspect_socket to be rejected: {bad_sock:?}"
        );
    }

    let rune_kt = tmp.path().join("rune-kt");
    let extra = tmp.path().join("extra");
    touch(&rune_kt.join("RuneActivity.kt"));
    touch(&extra.join("CustomActivity.kt"));
    touch(&extra.join("Helper.java"));
    let (kts, javas) = collect_source_files(&rune_kt, &[extra]).unwrap();
    assert_eq!(kts.len(), 2);
    assert_eq!(javas.len(), 1);
    assert!(collect_source_files(&rune_kt, &[tmp.path().join("missing")]).is_err());
}

#[test]
fn native_so_checker_verifies_exports_transitive_dt_needed_and_weak_symbols() {
    assert_eq!(strip_symbol_version("malloc@@LIBC"), "malloc");
    assert_eq!(strip_symbol_version("plain"), "plain");

    let dt = parse_dt_needed(
        " 0x0000000000000001 (NEEDED)             Shared library: [libc.so]\n\
          0x0000000000000001 (NEEDED)             Shared library: [liblog.so]\n\
          0x0000000000000001 (NEEDED)             Shared library: [libc.so]\n",
    );
    assert_eq!(dt, svec(&["libc.so", "liblog.so"]));

    let undef = parse_nm_undefined("                 U malloc@LIBC\n                 w weak_sym\n");
    assert!(undef.contains("malloc"));
    assert!(!undef.contains("weak_sym"));

    let def = parse_nm_defined(
        "0000000000001234 T JNI_OnLoad\n0000000000002000 W opt_sym\n                 U ext\n",
    );
    assert!(def.contains("JNI_OnLoad"));
    assert!(def.contains("opt_sym"));
    assert!(!def.contains("ext"));

    let mut outputs: BTreeMap<String, String> = BTreeMap::new();
    outputs.insert("nm:--defined-only:app.so".to_string(), "0001 T JNI_OnLoad\n".to_string());
    outputs.insert(
        "nm:--undefined-only:app.so".to_string(),
        "     U malloc@LIBC\n     U __android_log_write\n     w __cxa_weak\n".to_string(),
    );
    outputs.insert(
        "readelf:app.so".to_string(),
        "(NEEDED) Shared library: [liblog.so]\n".to_string(),
    );
    outputs.insert(
        "nm:--defined-only:/ndk/liblog.so".to_string(),
        "0002 T __android_log_write\n".to_string(),
    );
    outputs.insert(
        "readelf:/ndk/liblog.so".to_string(),
        "(NEEDED) Shared library: [libc.so]\n".to_string(),
    );
    outputs.insert(
        "nm:--defined-only:/ndk/libc.so".to_string(),
        "0003 T malloc@@LIBC\n".to_string(),
    );
    outputs.insert("readelf:/ndk/libc.so".to_string(), String::new());

    let report = verify_so_with(
        Path::new("app.so"),
        Path::new("llvm-nm"),
        Path::new("llvm-readelf"),
        &svec(&["JNI_OnLoad"]),
        &mut |tool, args| {
            let key = if tool == Path::new("llvm-nm") {
                format!("nm:{}:{}", args[1].to_string_lossy(), args[2].to_string_lossy())
            } else {
                format!("readelf:{}", args[1].to_string_lossy())
            };
            Ok(outputs.get(&key).cloned().unwrap_or_default())
        },
        &mut |lib| Ok(Some(PathBuf::from(format!("/ndk/{lib}")))),
    )
    .unwrap();
    assert!(report.errors.is_empty(), "unexpected errors: {:?}", report.errors);
    assert_eq!(report.undefined_count, 2);
    assert_eq!(report.resolved_libs, 2);

    let fail = verify_so_with(
        Path::new("bad.so"),
        Path::new("llvm-nm"),
        Path::new("llvm-readelf"),
        &svec(&["JNI_OnLoad"]),
        &mut |tool, args| {
            if tool == Path::new("llvm-nm") && args[1] == "--undefined-only" {
                Ok("     U missing_fn\n".to_string())
            } else {
                Ok(String::new())
            }
        },
        &mut |_| Ok(None),
    )
    .unwrap();
    assert_eq!(fail.errors.len(), 2);
    assert!(fail.errors[0].contains("JNI_OnLoad"));
    assert!(fail.errors[1].contains("missing_fn"));
}

#[test]
fn universal_arm64_and_armeabi_v7a_plan_and_cargo_specs() {
    let tmp = TempDir::new("universal-arm");
    let (sdk, _ndk, jdk, kotlin) = build_mock_sdk(tmp.path(), HostOs::Linux);
    let tc = discover_toolchain(
        HostOs::Linux,
        None,
        None,
        None,
        &ToolEnv {
            android_home: Some(sdk),
            java_home: Some(jdk),
            kotlin_home: Some(kotlin),
            ..ToolEnv::default()
        },
    )
    .unwrap();

    fs::write(
        tmp.path().join("Cargo.toml"),
        r#"[package]
name = "tv-app"
version = "0.1.0"
edition = "2024"
"#,
    )
    .unwrap();
    let cfg = resolve_android_config_with_env(
        &AndroidBuildArgs {
            release: true,
            abis: vec![AndroidAbi::Arm64V8a, AndroidAbi::ArmeabiV7a],
            ..AndroidBuildArgs::default()
        },
        tmp.path(),
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(cfg.abis, vec![AndroidAbi::Arm64V8a, AndroidAbi::ArmeabiV7a]);

    let work = tmp.path().join("work");
    let out = tmp.path().join("out");
    let universal = plan_apk_outputs(&cfg.package, &cfg.abis, false, &work, &out);
    assert_eq!(universal.len(), 1);
    assert_eq!(universal[0].label, "universal");
    assert_eq!(universal[0].output_path, out.join("tv-app-universal.apk"));
    assert_eq!(universal[0].abis, vec![AndroidAbi::Arm64V8a, AndroidAbi::ArmeabiV7a]);
    assert_eq!(select_apk_for_device(&universal, Some(AndroidAbi::ArmeabiV7a)).unwrap().label, "universal");

    let arm64_tools = tc.resolve_ndk_abi_tools(AndroidAbi::Arm64V8a, 26).unwrap();
    let armv7_tools = tc.resolve_ndk_abi_tools(AndroidAbi::ArmeabiV7a, 26).unwrap();
    let (arm64_args, arm64_env) = build_cargo_command_spec(&cfg, &arm64_tools);
    let (armv7_args, armv7_env) = build_cargo_command_spec(&cfg, &armv7_tools);
    assert!(arm64_args.contains(&OsString::from("aarch64-linux-android")));
    assert!(armv7_args.contains(&OsString::from("armv7-linux-androideabi")));
    assert!(arm64_env.iter().any(|(k, v)| k == "CC_aarch64_linux_android" && v.to_string_lossy().contains("aarch64-linux-android26-clang")));
    assert!(armv7_env.iter().any(|(k, v)| k == "CC_armv7_linux_androideabi" && v.to_string_lossy().contains("armv7a-linux-androideabi26-clang")));
}