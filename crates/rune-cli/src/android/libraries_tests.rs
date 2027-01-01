use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::android::config::{SigningConfig, SigningEnv, resolve_android_config_with_env};
use crate::android::dex::{assemble_r8_proguard_files, run_dex_compiler};
use crate::android::jni_libs::{build_apk_zip_entries, collect_jni_libs_for_abi};
use crate::android::libraries::{
    LibraryKind, append_java_resource_entries, discover_android_libraries, filter_extra_packages,
    order_compiled_res_zips, prepare_android_libraries, should_package_jar_resource,
};
use crate::android::pipeline::format_dry_run_plan;
use crate::android::plan::{
    build_aapt2_link_args, build_d8_args, build_javac_args, build_kotlinc_args, build_r8_args,
    plan_apk_outputs,
};
use crate::android::toolchain::{ToolEnv, discover_toolchain};
use crate::android::zip::{
    StoredEntry, ZipCompression, merge_apk_zip_with_compression, read_zip_entries,
    read_zip_entry_data, write_stored_zip,
};
use crate::android::{AndroidAbi, AndroidBuildArgs, AndroidCommand, HostOs};
use crate::args::{Command, parse};
use crate::config::strip_windows_verbatim;

static LIB_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = LIB_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-android-libs-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(strip_windows_verbatim(fs::canonicalize(&dir).unwrap_or(dir)))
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

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let stored: Vec<StoredEntry<'_>> = entries
        .iter()
        .map(|(name, data)| StoredEntry {
            name: (*name).to_string(),
            data,
        })
        .collect();
    let bytes = write_stored_zip(&stored).expect("build test zip");
    fs::write(path, bytes).expect("write test zip");
}

#[test]
fn cli_parses_repeatable_library_flag_on_build_and_run() {
    let build_cmd = parse(&svec(&[
        "rune",
        "android",
        "build",
        "--library",
        "libs/okhttp.jar",
        "--library=libs/some-kit.aar",
    ]))
    .unwrap();
    match build_cmd {
        Command::Android(AndroidCommand::Build(args)) => {
            assert_eq!(
                args.libraries,
                vec![
                    PathBuf::from("libs/okhttp.jar"),
                    PathBuf::from("libs/some-kit.aar")
                ]
            );
        }
        other => panic!("expected Android Build, got {other:?}"),
    }

    let run_cmd = parse(&svec(&[
        "rune",
        "android",
        "run",
        "--library",
        "vendor/libs",
    ]))
    .unwrap();
    match run_cmd {
        Command::Android(AndroidCommand::Run(args)) => {
            assert_eq!(args.build.libraries, vec![PathBuf::from("vendor/libs")]);
        }
        other => panic!("expected Android Run, got {other:?}"),
    }

    assert!(parse(&svec(&["rune", "android", "build", "--library"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--library="])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--library", "   "])).is_err());
}

#[test]
fn config_merges_libraries_precedence_and_rejects_empty_entries() {
    let tmp = TempDir::new("config");
    let dir = tmp.path();

    fs::write(
        dir.join("Cargo.toml"),
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2024"

[package.metadata.rune.android]
libraries = ["libs/from-cargo.jar"]
"#,
    )
    .unwrap();

    // Cargo.toml metadata applies when rune.toml is absent.
    let from_cargo =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap();
    assert_eq!(from_cargo.libraries, vec![dir.join("libs/from-cargo.jar")]);

    // rune.toml overrides Cargo.toml, and CLI appends + deduplicates.
    fs::write(
        dir.join("rune.toml"),
        r#"[android]
libraries = ["libs/okhttp.jar", "libs/kit.aar", "libs/okhttp.jar"]
"#,
    )
    .unwrap();

    let cli = AndroidBuildArgs {
        libraries: vec![
            PathBuf::from("libs/kit.aar"),
            PathBuf::from("libs/extra.jar"),
        ],
        ..Default::default()
    };
    let merged = resolve_android_config_with_env(&cli, dir, &SigningEnv::default()).unwrap();
    assert_eq!(
        merged.libraries,
        vec![
            dir.join("libs/okhttp.jar"),
            dir.join("libs/kit.aar"),
            dir.join("libs/extra.jar"),
        ]
    );

    // Empty string entry in TOML fails cleanly.
    fs::write(
        dir.join("rune.toml"),
        r#"[android]
libraries = ["libs/okhttp.jar", ""]
"#,
    )
    .unwrap();
    let err =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), dir, &SigningEnv::default())
            .unwrap_err();
    assert!(
        err.message.contains("libraries") && err.message.contains("empty"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn discover_libraries_handles_jar_aar_dirs_dedup_and_errors() {
    let tmp = TempDir::new("discover");
    let root = tmp.path();

    let jar_a = root.join("libs/a.jar");
    let aar_b = root.join("libs/b.aar");
    let txt_ignore = root.join("libs/README.txt");
    write_zip(&jar_a, &[("com/a/A.class", b"class")]);
    write_zip(&aar_b, &[("classes.jar", b"jar")]);
    touch(&txt_ignore);

    let discovered = discover_android_libraries(&[jar_a.clone(), root.join("libs")]).unwrap();
    assert_eq!(discovered.len(), 2);
    assert_eq!(discovered[0].kind, LibraryKind::Jar);
    assert_eq!(discovered[0].path, jar_a);
    assert_eq!(discovered[1].kind, LibraryKind::Aar);
    assert_eq!(discovered[1].path, aar_b);

    // Missing path fails.
    let err = discover_android_libraries(&[root.join("missing.aar")]).unwrap_err();
    assert!(err.message.contains("does not exist"), "{}", err.message);

    // Unsupported extension fails.
    let err = discover_android_libraries(&[txt_ignore]).unwrap_err();
    assert!(
        err.message.contains("expected `.jar` or `.aar`"),
        "{}",
        err.message
    );

    // Empty directory fails.
    let empty_dir = root.join("empty");
    fs::create_dir_all(&empty_dir).unwrap();
    let err = discover_android_libraries(&[empty_dir]).unwrap_err();
    assert!(
        err.message.contains("no `.jar` or `.aar`"),
        "{}",
        err.message
    );
}

#[test]
fn prepare_jar_and_aar_extracts_classes_res_assets_jni_proguard_and_resources() {
    let tmp = TempDir::new("prepare");
    let root = tmp.path();

    // Standalone JAR with Java classpath resource, ServiceLoader provider, ProGuard rules,
    // signature metadata (excluded), and kotlin/Unit.class (stdlib detection).
    let jar_path = root.join("okhttp-and-kotlin.jar");
    write_zip(
        &jar_path,
        &[
            ("okhttp3/OkHttpClient.class", b"cafe"),
            ("kotlin/Unit.class", b"unit"),
            (
                "okhttp3/internal/publicsuffix/publicsuffixes.gz",
                b"gz-bytes",
            ),
            (
                "META-INF/services/kotlinx.coroutines.internal.MainDispatcherFactory",
                "\u{feff}# leading comment\nkotlinx.coroutines.android.AndroidDispatcherFactory # inline note\n"
                    .as_bytes(),
            ),
            ("META-INF/proguard/okhttp3.pro", b"-dontwarn okhttp3.**\n"),
            ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
            ("META-INF/CERT.RSA", b"signature"),
            ("META-INF/SIG-CUSTOM", b"custom-signature"),
            ("META-INF/okhttp.kotlin_module", b"mod"),
        ],
    );

    // Nested JARs for the AAR (`classes.jar` + `libs/helper.jar`).
    let aar_classes_jar = write_stored_zip(&[
        StoredEntry {
            name: "com/vendor/kit/Kit.class".to_string(),
            data: b"kit-class",
        },
        StoredEntry {
            name: "META-INF/services/kotlinx.coroutines.internal.MainDispatcherFactory".to_string(),
            data: b"com.vendor.kit.CustomDispatcherFactory\nkotlinx.coroutines.android.AndroidDispatcherFactory\n",
        },
        StoredEntry {
            name: "META-INF/proguard/classes-rules.pro".to_string(),
            data: b"-keep class com.vendor.kit.** { *; }\n",
        },
        StoredEntry {
            name: "vendor/config.properties".to_string(),
            data: b"mode=prod\n",
        },
    ])
    .unwrap();
    let nested_jar = write_stored_zip(&[StoredEntry {
        name: "com/vendor/helper/Helper.class".to_string(),
        data: b"helper-class",
    }])
    .unwrap();

    let aar_manifest = br#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="com.vendor.kit">
    <uses-permission android:name="android.permission.INTERNET" />
    <application>
        <activity android:name=".AuthActivity" android:exported="false" />
    </application>
</manifest>"#;

    let aar_path = root.join("some-kit.aar");
    write_zip(
        &aar_path,
        &[
            ("AndroidManifest.xml", aar_manifest),
            ("classes.jar", &aar_classes_jar),
            ("libs/helper.jar", &nested_jar),
            (
                "res/values/strings.xml",
                b"<resources><string name=\"kit_name\">Kit</string></resources>",
            ),
            ("assets/kit/model.bin", b"asset-payload"),
            ("jni/arm64-v8a/libkit.so", b"\x7fELF-arm64"),
            ("jni/armeabi-v7a/libkit.so", b"\x7fELF-armv7"),
            ("jni/mips/libignored.so", b"\x7fELF-mips"),
            ("proguard.txt", b"-keep class com.vendor.kit.AuthActivity\n"),
        ],
    );

    let discovered = discover_android_libraries(&[jar_path.clone(), aar_path]).unwrap();
    let prepared = prepare_android_libraries(&discovered, &root.join("stage")).unwrap();

    assert_eq!(
        prepared.kotlin_stdlib_provider.as_deref(),
        Some(jar_path.display().to_string().as_str())
    );
    assert_eq!(prepared.compile_jars.len(), 3);
    assert_eq!(prepared.compile_jars[0], jar_path);
    assert!(prepared.compile_jars[1].ends_with("classes.jar"));
    assert!(prepared.compile_jars[2].ends_with("helper.jar"));

    assert_eq!(prepared.aar_res_dirs.len(), 1);
    assert!(prepared.aar_res_dirs[0].join("values/strings.xml").is_file());
    assert_eq!(prepared.aar_asset_dirs.len(), 1);
    assert!(prepared.aar_asset_dirs[0].join("kit/model.bin").is_file());
    assert_eq!(prepared.aar_packages, vec!["com.vendor.kit"]);
    assert_eq!(prepared.aar_manifests.len(), 1);

    // AAR jni/<abi>/*.so integrates directly with jni_libs discovery.
    assert_eq!(prepared.jni_lib_dirs.len(), 1);
    let arm64_sos =
        collect_jni_libs_for_abi(&prepared.jni_lib_dirs, AndroidAbi::Arm64V8a, "libapp.so")
            .unwrap();
    assert_eq!(arm64_sos.len(), 1);
    assert!(arm64_sos.contains_key("libkit.so"));
    assert!(!prepared.jni_lib_dirs[0].join("mips").exists());

    // ProGuard rules collected from standalone JAR, AAR proguard.txt, and AAR classes.jar.
    assert_eq!(prepared.proguard_files.len(), 3);

    // Java resources include OkHttp publicsuffixes, vendor properties, and merged services,
    // while excluding signatures, MANIFEST.MF, .class, and .kotlin_module.
    let res_map: BTreeMap<&str, &[u8]> = prepared
        .java_resources
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    assert_eq!(
        res_map.get("okhttp3/internal/publicsuffix/publicsuffixes.gz"),
        Some(&b"gz-bytes".as_slice())
    );
    assert_eq!(
        res_map.get("vendor/config.properties"),
        Some(&b"mode=prod\n".as_slice())
    );
    assert_eq!(
        res_map.get("META-INF/services/kotlinx.coroutines.internal.MainDispatcherFactory"),
        Some(
            &b"kotlinx.coroutines.android.AndroidDispatcherFactory\ncom.vendor.kit.CustomDispatcherFactory\n"
                .as_slice()
        )
    );
    assert!(!res_map.contains_key("META-INF/MANIFEST.MF"));
    assert!(!res_map.contains_key("META-INF/CERT.RSA"));
    assert!(!res_map.contains_key("META-INF/SIG-CUSTOM"));
    assert!(!res_map.contains_key("META-INF/okhttp.kotlin_module"));
    assert!(!should_package_jar_resource("META-INF/SIG-FOO"));
    assert!(!should_package_jar_resource("AndroidManifest.xml"));
    assert!(!should_package_jar_resource("res/layout/main.xml"));
}

#[test]
fn prepare_aar_rejects_nested_drive_prefix_and_ntfs_ads_colons() {
    let tmp = TempDir::new("ads-colon");
    let root = tmp.path();

    // `res/values/strings.xml:ads` passes `normalize_zip_path` (no drive prefix) but must be
    // rejected by `relative_path_from_zip` because `:` targets NTFS Alternate Data Streams.
    let ads_aar = root.join("ads.aar");
    write_zip(&ads_aar, &[("res/values/strings.xml:ads", b"evil")]);
    let discovered = discover_android_libraries(&[ads_aar]).unwrap();
    let err = prepare_android_libraries(&discovered, &root.join("stage-ads")).unwrap_err();
    assert!(
        err.message.contains("disallowed characters") && err.message.contains("strings.xml:ads"),
        "unexpected error: {}",
        err.message
    );

    // `libs/D:/evil.jar` and `res/C:/evil.xml` fail before staging can write anything.
    for (tag, entry) in [
        ("drive-res", "res/C:/evil.xml"),
        ("drive-libs", "libs/D:/evil.jar"),
    ] {
        let aar = root.join(format!("{tag}.aar"));
        let raw = build_raw_single_entry_zip(entry, b"evil");
        fs::write(&aar, raw).unwrap();
        let discovered = discover_android_libraries(&[aar]).unwrap();
        let err = prepare_android_libraries(&discovered, &root.join(format!("stage-{tag}")))
            .unwrap_err();
        assert!(
            err.message.contains("drive prefix"),
            "{entry}: unexpected error: {}",
            err.message
        );
    }
}

fn build_raw_single_entry_zip(name: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let crc = crate::android::zip::crc32(data);
    let len = data.len() as u32;
    let nb = name.as_bytes();
    let nlen = nb.len() as u16;

    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0x0021u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(nb);
    out.extend_from_slice(data);

    let cd_offset = out.len() as u32;
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0x0021u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(nb);

    let cd_size = (out.len() as u32) - cd_offset;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn plan_and_dex_builders_wire_libraries_across_windows_unix_aapt2_kotlinc_javac_d8_and_r8() {
    let tmp = TempDir::new("plan");
    let root = tmp.path();

    let lib1_res = PathBuf::from("/work/compiled-res-lib-000.zip");
    let lib2_res = PathBuf::from("/work/compiled-res-lib-001.zip");
    let app_res = PathBuf::from("/work/compiled-res.zip");

    // Resource overlay order: lowest-priority lib positional, higher-priority lib -R, app -R last.
    let ordered = order_compiled_res_zips(Some(&app_res), &[lib1_res.clone(), lib2_res.clone()]);
    assert_eq!(
        ordered,
        vec![lib2_res.clone(), lib1_res.clone(), app_res.clone()]
    );

    let extra_pkgs = filter_extra_packages(
        &[
            "dev.example.hello".to_string(),
            "androidx.browser".to_string(),
            "com.vendor.kit".to_string(),
            "androidx.browser".to_string(),
        ],
        "dev.example.hello",
    );
    assert_eq!(extra_pkgs, vec!["androidx.browser", "com.vendor.kit"]);

    let link_args = build_aapt2_link_args(
        Path::new("/sdk/android.jar"),
        Path::new("/work/AndroidManifest.xml"),
        26,
        &ordered,
        &extra_pkgs,
        &[PathBuf::from("/work/libs/000-kit/assets")],
        Some(Path::new("/work/gen")),
        Some(Path::new("/work/aapt2.pro")),
        Path::new("/work/base.apk"),
    );
    let link_strs: Vec<String> = link_args
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(link_strs
        .windows(2)
        .any(|w| w == ["-A", "/work/libs/000-kit/assets"]));
    assert!(link_strs
        .windows(2)
        .any(|w| w == ["--extra-packages", "androidx.browser:com.vendor.kit"]));
    let pos_lib2 = link_strs
        .iter()
        .position(|s| s == "/work/compiled-res-lib-001.zip")
        .unwrap();
    let pos_lib1 = link_strs
        .iter()
        .position(|s| s == "/work/compiled-res-lib-000.zip")
        .unwrap();
    let pos_app = link_strs
        .iter()
        .position(|s| s == "/work/compiled-res.zip")
        .unwrap();
    assert!(pos_lib2 < pos_lib1 && pos_lib1 < pos_app);
    assert_eq!(link_strs[pos_lib1 - 1], "-R");
    assert_eq!(link_strs[pos_app - 1], "-R");

    // kotlinc and javac classpaths across Windows (`;`) and Linux (`:`).
    let lib_jars = vec![
        PathBuf::from("/libs/okhttp.jar"),
        PathBuf::from("/work/libs/kit/classes.jar"),
    ];
    let kt_win = build_kotlinc_args(
        HostOs::Windows,
        Path::new("C:/sdk/android.jar"),
        &lib_jars,
        true,
        Path::new("/work/classes.jar"),
        &[PathBuf::from("/src/App.kt")],
        &[],
    );
    assert_eq!(
        kt_win[1].to_string_lossy(),
        "C:/sdk/android.jar;/libs/okhttp.jar;/work/libs/kit/classes.jar"
    );
    assert!(kt_win.iter().any(|a| a == "-no-stdlib"));

    let kt_unix = build_kotlinc_args(
        HostOs::Linux,
        Path::new("/sdk/android.jar"),
        &lib_jars,
        false,
        Path::new("/work/classes.jar"),
        &[PathBuf::from("/src/App.kt")],
        &[],
    );
    assert_eq!(
        kt_unix[1].to_string_lossy(),
        "/sdk/android.jar:/libs/okhttp.jar:/work/libs/kit/classes.jar"
    );
    assert!(!kt_unix.iter().any(|a| a == "-no-stdlib"));

    let javac_unix = build_javac_args(
        HostOs::Linux,
        Path::new("/sdk/android.jar"),
        Path::new("/work/classes"),
        None,
        &lib_jars,
        Path::new("/work/classes"),
        &[PathBuf::from("/work/gen/com/vendor/kit/R.java")],
    );
    assert_eq!(
        javac_unix[5].to_string_lossy(),
        "/sdk/android.jar:/work/classes:/libs/okhttp.jar:/work/libs/kit/classes.jar"
    );

    // d8 and R8 args include library JARs and omit duplicate toolchain kotlin-stdlib when supplied.
    let d8_no_dup = build_d8_args(
        Path::new("/sdk/android.jar"),
        26,
        Path::new("/work/dex"),
        Path::new("/work/classes.jar"),
        None,
        &lib_jars,
    );
    assert!(d8_no_dup.iter().any(|a| a == "/libs/okhttp.jar"));
    assert!(d8_no_dup.iter().any(|a| a == "/work/libs/kit/classes.jar"));
    assert!(!d8_no_dup
        .iter()
        .any(|a| a.to_string_lossy().contains("kotlin-stdlib")));

    let aapt2_pg = root.join("aapt2.pro");
    let rune_pg = root.join("rune.pro");
    let lib_pg = root.join("kit-proguard.txt");
    let user_pg = root.join("user.pro");
    for p in [&aapt2_pg, &rune_pg, &lib_pg, &user_pg] {
        touch(p);
    }
    let assembled = assemble_r8_proguard_files(
        root,
        Some(&aapt2_pg),
        Some(&rune_pg),
        std::slice::from_ref(&lib_pg),
        std::slice::from_ref(&user_pg),
    )
    .unwrap();
    assert_eq!(assembled, vec![aapt2_pg, rune_pg, lib_pg.clone(), user_pg]);

    let r8 = build_r8_args(
        Path::new("/sdk/d8.jar"),
        Path::new("/sdk/android.jar"),
        26,
        Path::new("/work/dex"),
        &assembled,
        Path::new("/work/classes.jar"),
        Some(Path::new("/kotlin/kotlin-stdlib.jar")),
        &lib_jars,
    );
    assert!(r8.iter().any(|a| a == lib_pg.as_os_str()));
    assert!(r8.iter().any(|a| a == "/libs/okhttp.jar"));
    assert!(r8.iter().any(|a| a == "/kotlin/kotlin-stdlib.jar"));

    // Dex compiler runner forwards library JARs and omits toolchain stdlib when library provides it.
    let (sdk, ndk, jdk, kotlin) = build_mock_sdk(root);
    let toolchain = discover_toolchain(
        HostOs::Linux,
        Some(&sdk),
        Some(&ndk),
        None,
        &ToolEnv {
            java_home: Some(jdk),
            kotlin_home: Some(kotlin),
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let cfg =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), root, &SigningEnv::default())
            .unwrap();
    let recorded: RefCell<Vec<OsString>> = RefCell::new(Vec::new());
    let tool = run_dex_compiler(
        &cfg,
        &toolchain,
        26,
        root,
        &root.join("dex"),
        Path::new("/work/classes.jar"),
        &lib_jars,
        true,
        None,
        None,
        &[],
        |_prog, args, _label| {
            *recorded.borrow_mut() = args.to_vec();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(tool, "d8");
    let captured = recorded.borrow();
    assert!(captured.iter().any(|a| a == "/libs/okhttp.jar"));
    assert!(!captured
        .iter()
        .any(|a| a == toolchain.kotlin_stdlib_jar.as_os_str()));

    // Final APK ZIP merges base APK, DEX, .so, and Java classpath resources cleanly.
    let base_apk = write_stored_zip(&[StoredEntry {
        name: "AndroidManifest.xml".to_string(),
        data: b"manifest-bin",
    }])
    .unwrap();
    let dex_bytes = vec![("classes.dex".to_string(), b"dex-bytes".to_vec())];
    let mut abi_libs = BTreeMap::new();
    abi_libs.insert(
        AndroidAbi::Arm64V8a,
        vec![
            ("libdemo.so".to_string(), b"main-so".to_vec()),
            ("libkit.so".to_string(), b"kit-so".to_vec()),
        ],
    );
    let java_res = vec![(
        "okhttp3/internal/publicsuffix/publicsuffixes.gz".to_string(),
        b"gz-data".to_vec(),
    )];
    let mut entries = build_apk_zip_entries(
        &dex_bytes,
        &abi_libs,
        &[AndroidAbi::Arm64V8a],
        ZipCompression::Stored,
    )
    .unwrap();
    append_java_resource_entries(&mut entries, &java_res);
    let merged_apk = merge_apk_zip_with_compression(&base_apk, &entries).unwrap();
    let names: Vec<String> = read_zip_entries(&merged_apk)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(names.contains(&"lib/arm64-v8a/libkit.so".to_string()));
    assert!(names.contains(&"okhttp3/internal/publicsuffix/publicsuffixes.gz".to_string()));
    assert_eq!(
        read_zip_entry_data(
            &merged_apk,
            "okhttp3/internal/publicsuffix/publicsuffixes.gz"
        )
        .unwrap(),
        b"gz-data"
    );
}

#[test]
fn dry_run_plan_prints_libraries_only_when_configured() {
    let tmp = TempDir::new("dryrun");
    let root = tmp.path();
    let (sdk, ndk, jdk, kotlin) = build_mock_sdk(root);
    let toolchain = discover_toolchain(
        HostOs::Linux,
        Some(&sdk),
        Some(&ndk),
        None,
        &ToolEnv {
            java_home: Some(jdk),
            kotlin_home: Some(kotlin),
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();

    let apks = plan_apk_outputs(
        "demo",
        &[AndroidAbi::Arm64V8a],
        false,
        &root.join("work"),
        &root.join("out"),
    );
    let signing = SigningConfig::Debug {
        keystore: root.join("debug.keystore"),
    };

    let cfg_default =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), root, &SigningEnv::default())
            .unwrap();
    let text_default = format_dry_run_plan(
        &cfg_default,
        &toolchain,
        "dev.example.demo",
        "dev.rune.RuneActivity",
        26,
        "demo",
        &root.join("kotlin"),
        None,
        &signing,
        &apks,
    );
    assert!(!text_default.contains("libraries:"));

    let cfg_with_libs = resolve_android_config_with_env(
        &AndroidBuildArgs {
            libraries: vec![
                PathBuf::from("libs/okhttp.jar"),
                PathBuf::from("libs/kit.aar"),
            ],
            ..Default::default()
        },
        root,
        &SigningEnv::default(),
    )
    .unwrap();
    let text_with_libs = format_dry_run_plan(
        &cfg_with_libs,
        &toolchain,
        "dev.example.demo",
        "dev.rune.RuneActivity",
        26,
        "demo",
        &root.join("kotlin"),
        None,
        &signing,
        &apks,
    );
    assert!(text_with_libs.contains("libraries:"));
    assert!(text_with_libs.contains("okhttp.jar"));
    assert!(text_with_libs.contains("kit.aar"));
}

fn build_mock_sdk(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let sdk = root.join("sdk");
    let ndk = sdk.join("ndk").join("27.2.12479018");
    let jdk = root.join("jdk");
    let kotlin = root.join("kotlin");

    touch(&sdk.join("platforms/android-35/android.jar"));
    let bt = sdk.join("build-tools/35.0.0");
    for bin in ["aapt2", "d8", "zipalign", "apksigner"] {
        touch(&bt.join(bin));
    }
    touch(&bt.join("lib/d8.jar"));
    touch(&sdk.join("platform-tools/adb"));

    let ndk_bin = ndk.join("toolchains/llvm/prebuilt/linux-x86_64/bin");
    for bin in [
        "llvm-ar",
        "llvm-nm",
        "llvm-readelf",
        "aarch64-linux-android26-clang",
        "x86_64-linux-android26-clang",
    ] {
        touch(&ndk_bin.join(bin));
    }

    touch(&jdk.join("bin/java"));
    touch(&jdk.join("bin/javac"));
    touch(&jdk.join("bin/keytool"));
    touch(&kotlin.join("bin/kotlinc"));
    touch(&kotlin.join("lib/kotlin-stdlib.jar"));

    (sdk, ndk, jdk, kotlin)
}
