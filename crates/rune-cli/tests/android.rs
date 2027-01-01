use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rune_cli::android::config::SigningConfig;
use rune_cli::android::sign::{
    APKSIGNER_KEY_PASS_ENV, APKSIGNER_KS_PASS_ENV, DEBUG_KEY_ALIAS, build_apksigner_invocation,
    diagnose_zipalign_failure, keytool_debug_keystore_args, zipalign_args,
};
use rune_cli::android::zip::{
    StoredEntry, crc32, merge_apk_zip, normalize_zip_path, read_zip_entries, write_stored_zip,
};
use rune_cli::android::{AndroidAbi, AndroidCommand};
use rune_cli::args::{Command, parse};

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn cli_parses_android_build_run_and_rejects_invalid_args() {
    let build_cmd = parse(&svec(&[
        "rune",
        "android",
        "build",
        "--manifest-path",
        "apps/mobile/Cargo.toml",
        "-p",
        "mobile-app",
        "-F",
        "svg,avif",
        "--release",
        "--abi",
        "arm64-v8a,x86_64",
        "--abi",
        "armeabi-v7a",
        "--split-per-abi",
        "--android-manifest",
        "apps/mobile/AndroidManifest.xml",
        "--res",
        "apps/mobile/res",
        "--source",
        "apps/mobile/kotlin",
        "--source",
        "apps/mobile/java",
        "--jni-libs",
        "apps/mobile/jniLibs",
        "--jni-libs=vendor/jniLibs",
        "--library",
        "libs/okhttp.jar",
        "--library=libs/kit.aar",
        "--rune-kotlin-dir",
        "vendor/rune-kt",
        "--min-sdk",
        "28",
        "--compile-sdk",
        "35",
        "-o",
        "dist/apk",
        "--keystore",
        "release.jks",
        "--keystore-pass",
        "s3cr3t",
        "--key-alias",
        "prod",
        "--key-pass",
        "k3yp4ss",
        "--require-symbol",
        "custom_entry",
        "--dry-run",
    ]))
    .unwrap();

    match build_cmd {
        Command::Android(AndroidCommand::Build(args)) => {
            assert_eq!(args.manifest_path, Some(PathBuf::from("apps/mobile/Cargo.toml")));
            assert_eq!(args.package.as_deref(), Some("mobile-app"));
            assert_eq!(args.features, svec(&["svg", "avif"]));
            assert!(args.release);
            assert_eq!(
                args.abis,
                vec![
                    AndroidAbi::Arm64V8a,
                    AndroidAbi::X86_64,
                    AndroidAbi::ArmeabiV7a
                ]
            );
            assert!(args.split_per_abi);
            assert_eq!(args.res_dir, Some(PathBuf::from("apps/mobile/res")));
            assert_eq!(
                args.sources,
                vec![
                    PathBuf::from("apps/mobile/kotlin"),
                    PathBuf::from("apps/mobile/java")
                ]
            );
            assert_eq!(
                args.jni_libs,
                vec![
                    PathBuf::from("apps/mobile/jniLibs"),
                    PathBuf::from("vendor/jniLibs")
                ]
            );
            assert_eq!(
                args.libraries,
                vec![
                    PathBuf::from("libs/okhttp.jar"),
                    PathBuf::from("libs/kit.aar"),
                ]
            );
            assert_eq!(args.rune_kotlin_dir, Some(PathBuf::from("vendor/rune-kt")));
            assert_eq!(args.min_sdk, Some(28));
            assert_eq!(args.compile_sdk, Some(35));
            assert_eq!(args.out_dir, Some(PathBuf::from("dist/apk")));
            assert_eq!(args.keystore, Some(PathBuf::from("release.jks")));
            assert_eq!(args.store_pass.as_deref(), Some("s3cr3t"));
            assert_eq!(args.key_alias.as_deref(), Some("prod"));
            assert_eq!(args.key_pass.as_deref(), Some("k3yp4ss"));
            assert_eq!(args.require_symbols, svec(&["custom_entry"]));
            assert!(args.dry_run);
        }
        other => panic!("expected Android Build, got {other:?}"),
    }

    let run_cmd = parse(&svec(&[
        "rune",
        "android",
        "run",
        "--abi=arm64-v8a",
        "-s",
        "emulator-5554",
        "--activity",
        ".CustomActivity",
        "--inspect-socket",
        "localabstract:rune-inspect",
        "--no-launch",
    ]))
    .unwrap();
    match run_cmd {
        Command::Android(AndroidCommand::Run(args)) => {
            assert_eq!(args.build.abis, vec![AndroidAbi::Arm64V8a]);
            assert_eq!(args.serial.as_deref(), Some("emulator-5554"));
            assert_eq!(args.activity.as_deref(), Some(".CustomActivity"));
            assert_eq!(
                args.inspect_socket.as_deref(),
                Some("localabstract:rune-inspect")
            );
            assert!(args.no_launch);
        }
        other => panic!("expected Android Run, got {other:?}"),
    }

    assert_eq!(
        parse(&svec(&["rune", "android"])).unwrap(),
        Command::Help(Some("android".to_string()))
    );
    assert_eq!(
        parse(&svec(&["rune", "android", "build", "--help"])).unwrap(),
        Command::Help(Some("android".to_string()))
    );
    assert!(parse(&svec(&["rune", "android", "deploy"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--abi", "mips64"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--min-sdk", "0"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--serial", "abc"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--no-launch"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--release=true"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--keep-debug-symbols=true"])).is_err());
    assert!(parse(&svec(&["rune", "android", "run", "--keep-debug-symbols=false"])).is_err());

    let keep_build = parse(&svec(&["rune", "android", "build", "--keep-debug-symbols"])).unwrap();
    match keep_build {
        Command::Android(AndroidCommand::Build(args)) => assert!(args.keep_debug_symbols),
        other => panic!("expected Android Build, got {other:?}"),
    }
    let keep_run = parse(&svec(&["rune", "android", "run", "--keep-debug-symbols"])).unwrap();
    match keep_run {
        Command::Android(AndroidCommand::Run(args)) => assert!(args.build.keep_debug_symbols),
        other => panic!("expected Android Run, got {other:?}"),
    }
}

#[test]
fn pure_rust_apk_zip_preserves_base_entries_and_appends_uncompressed_multi_abi_libs() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(
        normalize_zip_path(r"lib\arm64-v8a\libapp.so").unwrap(),
        "lib/arm64-v8a/libapp.so"
    );
    assert!(normalize_zip_path("../escape.so").is_err());

    let base = write_stored_zip(&[
        StoredEntry {
            name: "AndroidManifest.xml".to_string(),
            data: b"binary-xml-manifest",
        },
        StoredEntry {
            name: "resources.arsc".to_string(),
            data: b"compiled-resources-table",
        },
        StoredEntry {
            name: "classes.dex".to_string(),
            data: b"old-dex",
        },
    ])
    .unwrap();

    let merged = merge_apk_zip(
        &base,
        &[
            StoredEntry {
                name: "classes.dex".to_string(),
                data: b"new-dex-payload",
            },
            StoredEntry {
                name: "lib/arm64-v8a/libordo.so".to_string(),
                data: b"\x7fELF-arm64",
            },
            StoredEntry {
                name: "lib/x86_64/libordo.so".to_string(),
                data: b"\x7fELF-x86_64",
            },
        ],
    )
    .unwrap();

    let entries = read_zip_entries(&merged).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "AndroidManifest.xml",
            "resources.arsc",
            "classes.dex",
            "lib/arm64-v8a/libordo.so",
            "lib/x86_64/libordo.so",
        ]
    );
    let dex = entries.iter().find(|e| e.name == "classes.dex").unwrap();
    assert_eq!(dex.crc32, crc32(b"new-dex-payload"));
    for so in entries.iter().filter(|e| e.name.ends_with(".so")) {
        assert_eq!(so.compression_method, 0);
        assert_eq!(so.compressed_size, so.uncompressed_size);
    }

    assert!(read_zip_entries(b"not a zip").is_err());

    // Path traversal, root prefixes, Windows drive prefixes, and NUL bytes must be rejected.
    for bad_path in [
        "",
        "../escape.so",
        "lib/../escape.so",
        "/etc/passwd",
        r"\windows\system32\cmd.exe",
        r"C:\Windows\win.ini",
        "C:/Windows/win.ini",
        "./C:/Windows/win.ini",
        "classes\0.dex",
    ] {
        assert!(
            normalize_zip_path(bad_path).is_err(),
            "expected bad ZIP path to be rejected: {bad_path:?}"
        );
    }

    // Duplicate normalized paths in extra entries are rejected.
    let dup_extra = merge_apk_zip(
        &base,
        &[
            StoredEntry {
                name: "lib/arm64-v8a/libordo.so".to_string(),
                data: b"a",
            },
            StoredEntry {
                name: r"lib\arm64-v8a\libordo.so".to_string(),
                data: b"b",
            },
        ],
    );
    assert!(dup_extra.is_err());

    // Malicious and duplicate entries inside an untrusted base APK must be rejected.
    for bad_base_entry in ["../evil.so", r"C:\Windows\win.ini", "C:/evil.so", "/etc/passwd"] {
        let malicious_base = build_raw_zip(&[(bad_base_entry, b"payload")]);
        assert!(
            read_zip_entries(&malicious_base).is_err(),
            "read_zip_entries must reject malicious base entry {bad_base_entry:?}"
        );
        assert!(
            merge_apk_zip(&malicious_base, &[]).is_err(),
            "merge_apk_zip must reject malicious base entry {bad_base_entry:?}"
        );
    }

    let dup_base = build_raw_zip(&[("classes.dex", b"one"), ("./classes.dex", b"two")]);
    assert!(read_zip_entries(&dup_base).is_err());
    assert!(merge_apk_zip(&dup_base, &[]).is_err());
}

/// Builds a minimal raw STORED ZIP archive without normalizing entry names (for negative testing).
fn build_raw_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data) in entries {
        let offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        let size = data.len() as u32;
        let checksum = crc32(data);

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0021u16.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0x0021u16.to_le_bytes());
        cd.extend_from_slice(&checksum.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&cd);

    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn alignment_and_signing_helpers_enforce_16k_alignment_and_env_secrets() {
    let za = zipalign_args(Path::new("in.apk"), Path::new("out.apk"));
    assert_eq!(
        za,
        vec![
            OsString::from("-f"),
            OsString::from("-P"),
            OsString::from("16"),
            OsString::from("4"),
            OsString::from("in.apk"),
            OsString::from("out.apk"),
        ]
    );

    let old_bt_err = diagnose_zipalign_failure("ERROR: unknown option '-P'", "", "34.0.0");
    assert!(old_bt_err.message.contains("34.0.0"));
    assert!(old_bt_err.message.contains("35.0.0"));
    assert!(old_bt_err.message.contains("16 KiB"));

    let kt = keytool_debug_keystore_args(Path::new("debug.keystore"));
    assert!(kt.contains(&OsString::from(DEBUG_KEY_ALIAS)));

    let release_inv = build_apksigner_invocation(
        &SigningConfig::Release {
            keystore: PathBuf::from("prod.jks"),
            store_pass: "top-secret-store".to_string(),
            key_alias: "prod-key".to_string(),
            key_pass: "top-secret-key".to_string(),
        },
        Path::new("aligned.apk"),
        Path::new("final.apk"),
    );
    for arg in &release_inv.args {
        let s = arg.to_string_lossy();
        assert!(!s.contains("top-secret-store"), "store password leaked in argv");
        assert!(!s.contains("top-secret-key"), "key password leaked in argv");
    }
    assert!(
        release_inv
            .args
            .contains(&OsString::from(format!("env:{APKSIGNER_KS_PASS_ENV}")))
    );
    assert!(
        release_inv
            .args
            .contains(&OsString::from(format!("env:{APKSIGNER_KEY_PASS_ENV}")))
    );
    assert_eq!(
        release_inv.env,
        vec![
            (APKSIGNER_KS_PASS_ENV, "top-secret-store".to_string()),
            (APKSIGNER_KEY_PASS_ENV, "top-secret-key".to_string()),
        ]
    );
}

#[test]
fn rune_binary_android_help_lists_build_run_and_key_flags() {
    let exe = env!("CARGO_BIN_EXE_rune");
    let out = std::process::Command::new(exe)
        .args(["android", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("rune android build"));
    assert!(text.contains("rune android run"));
    assert!(text.contains("--split-per-abi"));
    assert!(text.contains("--keystore"));
    assert!(text.contains("--res"));
    assert!(text.contains("--jni-libs"));
    assert!(text.contains("--library"));
    assert!(text.contains("--keep-debug-symbols"));
    assert!(text.contains("--compress-native-libs"));
    assert!(text.contains("--minify"));
    assert!(text.contains("--proguard-rules"));
    assert!(text.contains("--compact"));
}