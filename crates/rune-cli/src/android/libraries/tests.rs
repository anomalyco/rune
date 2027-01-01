use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::android::config::{SigningConfig, SigningEnv, resolve_android_config_with_env};
use crate::android::dex::run_dex_compiler_with_libraries;
use crate::android::jni_libs::collect_jni_libs_for_abi;
use crate::android::libraries::{
    LibraryKind, compile_and_link_resources, merge_library_manifests, parse_library_manifest,
    prepare_libraries, prepare_libraries_with_limits, stage_effective_manifest,
    validate_library_paths,
};
use crate::android::manifest::ExtractNativeLibsPatch;
use crate::android::pipeline::format_dry_run_plan;
use crate::android::plan::{
    Aapt2LinkExtras, build_aapt2_link_args, build_aapt2_link_args_with_libraries, build_d8_args,
    build_d8_args_with_libraries, build_javac_args, build_javac_args_with_classpath,
    build_kotlinc_args, build_kotlinc_args_with_classpath, build_r8_args,
    build_r8_args_with_libraries, plan_apk_outputs,
};
use crate::android::toolchain::{ToolEnv, discover_toolchain};
use crate::android::zip::{
    METHOD_DEFLATED, METHOD_STORED, ZipExtractLimits, crc32, extract_zip_to_dir,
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

fn write_file(path: &Path, bytes: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

struct RawZipSpec<'a> {
    name: &'a str,
    payload: Vec<u8>,
    method: u16,
    flags: u16,
    crc: u32,
    uncompressed_size: u32,
    version_made_by: u16,
    external_attrs: u32,
}

impl<'a> RawZipSpec<'a> {
    fn stored(name: &'a str, data: &[u8]) -> Self {
        Self {
            name,
            payload: data.to_vec(),
            method: METHOD_STORED,
            flags: 0,
            crc: crc32(data),
            uncompressed_size: data.len() as u32,
            version_made_by: 20,
            external_attrs: 0,
        }
    }

    fn deflated(name: &'a str, data: &[u8]) -> Self {
        Self {
            name,
            payload: rune_deflate::compress_raw(data, 9),
            method: METHOD_DEFLATED,
            flags: 0,
            crc: crc32(data),
            uncompressed_size: data.len() as u32,
            version_made_by: (3 << 8) | 20,
            external_attrs: 0o100_644 << 16,
        }
    }

    fn dir(name: &'a str) -> Self {
        Self {
            name,
            payload: Vec::new(),
            method: METHOD_STORED,
            flags: 0,
            crc: 0,
            uncompressed_size: 0,
            version_made_by: (3 << 8) | 20,
            external_attrs: (0o040_755 << 16) | 0x10,
        }
    }
}

/// Builds a raw ZIP archive without normalizing names so tests can exercise hostile entries.
fn build_raw_zip(specs: &[RawZipSpec<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offsets = Vec::with_capacity(specs.len());
    for s in specs {
        offsets.push(out.len() as u32);
        let name = s.name.as_bytes();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&s.flags.to_le_bytes());
        out.extend_from_slice(&s.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0021u16.to_le_bytes());
        out.extend_from_slice(&s.crc.to_le_bytes());
        out.extend_from_slice(&(s.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&s.uncompressed_size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&s.payload);
    }
    let cd_offset = out.len() as u32;
    for (s, &off) in specs.iter().zip(&offsets) {
        let name = s.name.as_bytes();
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&s.version_made_by.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&s.flags.to_le_bytes());
        out.extend_from_slice(&s.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0021u16.to_le_bytes());
        out.extend_from_slice(&s.crc.to_le_bytes());
        out.extend_from_slice(&(s.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&s.uncompressed_size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&s.external_attrs.to_le_bytes());
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(name);
    }
    let cd_size = (out.len() as u32) - cd_offset;
    let count = specs.len() as u16;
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

fn make_fake_toolchain(root: &Path) -> crate::android::toolchain::AndroidToolchain {
    let sdk = root.join("sdk");
    let ndk = sdk.join("ndk/27.0.12077973");
    let kt = root.join("kotlinc");
    let jdk = root.join("jdk");
    write_file(&sdk.join("platforms/android-35/android.jar"), b"");
    for tool in ["aapt2", "d8", "zipalign", "apksigner"] {
        write_file(&sdk.join("build-tools/35.0.0").join(tool), b"");
    }
    let llvm_bin = ndk.join("toolchains/llvm/prebuilt/linux-x86_64/bin");
    for tool in [
        "llvm-ar",
        "llvm-nm",
        "llvm-readelf",
        "aarch64-linux-android26-clang",
        "x86_64-linux-android26-clang",
    ] {
        write_file(&llvm_bin.join(tool), b"");
    }
    write_file(&kt.join("bin/kotlinc"), b"");
    write_file(&kt.join("lib/kotlin-stdlib.jar"), b"");
    write_file(&jdk.join("bin/javac"), b"");
    write_file(&jdk.join("bin/keytool"), b"");
    let env = ToolEnv {
        android_home: Some(sdk),
        android_ndk_home: Some(ndk),
        java_home: Some(jdk),
        kotlin_home: Some(kt),
        ..ToolEnv::default()
    };
    discover_toolchain(HostOs::Linux, None, None, None, &env).unwrap()
}

#[test]
fn cli_parses_repeatable_library_on_build_and_run() {
    match parse(&svec(&[
        "rune",
        "android",
        "build",
        "--library",
        "libs/okhttp.jar",
        "--library=libs/kit.aar",
    ]))
    .unwrap()
    {
        Command::Android(AndroidCommand::Build(args)) => {
            assert_eq!(
                args.libraries,
                vec![
                    PathBuf::from("libs/okhttp.jar"),
                    PathBuf::from("libs/kit.aar"),
                ]
            );
        }
        other => panic!("unexpected command: {other:?}"),
    }

    match parse(&svec(&[
        "rune",
        "android",
        "run",
        "--library",
        "libs/kit.aar",
    ]))
    .unwrap()
    {
        Command::Android(AndroidCommand::Run(args)) => {
            assert_eq!(args.build.libraries, vec![PathBuf::from("libs/kit.aar")]);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    assert!(parse(&svec(&["rune", "android", "build", "--library"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--library="])).is_err());
    assert!(parse(&svec(&["rune", "android", "run", "--library", "   "])).is_err());
}

#[test]
fn config_merges_libraries_precedence_and_rejects_empty_entries() {
    let tmp = TempDir::new("cfg");
    let app = tmp.path().join("app");
    write_file(
        &app.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );

    let cfg_default =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    assert!(cfg_default.libraries.is_empty());

    write_file(
        &app.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.rune.android]\nlibraries = [\"meta/a.jar\"]\n",
    );
    let cfg_meta =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    assert_eq!(cfg_meta.libraries, vec![app.join("meta/a.jar")]);

    write_file(
        &app.join("rune.toml"),
        "[android]\nlibraries = [\"toml/b.aar\", \"toml/b.aar\"]\n",
    );
    let cfg_cli = resolve_android_config_with_env(
        &AndroidBuildArgs {
            libraries: vec![PathBuf::from("cli/c.jar"), PathBuf::from("toml/b.aar")],
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(
        cfg_cli.libraries,
        vec![app.join("toml/b.aar"), app.join("cli/c.jar")]
    );

    write_file(&app.join("rune.toml"), "[android]\nlibraries = [\"  \"]\n");
    assert!(
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .is_err()
    );

    fs::remove_file(app.join("rune.toml")).unwrap();
    assert!(
        resolve_android_config_with_env(
            &AndroidBuildArgs {
                libraries: vec![PathBuf::from("")],
                ..AndroidBuildArgs::default()
            },
            &app,
            &SigningEnv::default(),
        )
        .is_err()
    );
}

#[test]
fn validate_library_paths_checks_existence_type_and_extension() {
    let tmp = TempDir::new("validate");
    let jar = tmp.path().join("ok.JAR");
    let aar = tmp.path().join("kit.aar");
    let bad = tmp.path().join("weird.zip");
    let dir = tmp.path().join("folder.aar");
    write_file(&jar, b"PK");
    write_file(&aar, b"PK");
    write_file(&bad, b"PK");
    fs::create_dir_all(&dir).unwrap();

    assert_eq!(
        validate_library_paths(&[jar, aar]).unwrap(),
        vec![LibraryKind::Jar, LibraryKind::Aar]
    );
    assert!(
        validate_library_paths(&[tmp.path().join("missing.jar")])
            .unwrap_err()
            .message
            .contains("does not exist")
    );
    assert!(
        validate_library_paths(&[dir])
            .unwrap_err()
            .message
            .contains("not a regular file")
    );
    assert!(
        validate_library_paths(&[bad])
            .unwrap_err()
            .message
            .contains("expected a `.jar` or `.aar`")
    );

    #[cfg(unix)]
    {
        let dangling = tmp.path().join("dangling.aar");
        std::os::unix::fs::symlink(tmp.path().join("nope.aar"), &dangling).unwrap();
        assert!(
            validate_library_paths(&[dangling])
                .unwrap_err()
                .message
                .contains("broken symlink")
        );
    }
}

#[test]
fn prepare_libraries_unpacks_jar_and_aar_contents_and_checks_min_sdk() {
    let tmp = TempDir::new("unpack");
    let work = tmp.path().join("work");

    // Empty list does not touch disk.
    let empty = prepare_libraries(&[], &work, "dev.example.app", 26).unwrap();
    assert!(empty.jars.is_empty());
    assert!(!work.exists());

    let plain_jar = tmp.path().join("libs/okhttp.jar");
    write_file(&plain_jar, b"fake-jar");
    let dup_jar = tmp.path().join("libs/./okhttp.jar");

    let kit_manifest = br#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.vendor.kit">
  <uses-sdk android:minSdkVersion="24" />
  <uses-permission android:name="android.permission.INTERNET" />
</manifest>"#;
    let kit_aar_bytes = build_raw_zip(&[
        RawZipSpec::dir("res/"),
        RawZipSpec::dir("res/values/"),
        RawZipSpec::deflated("AndroidManifest.xml", kit_manifest),
        RawZipSpec::stored("classes.jar", b"kit-classes"),
        RawZipSpec::dir("libs/"),
        RawZipSpec::stored("libs/z-helper.jar", b"z"),
        RawZipSpec::stored("libs/a-helper.jar", b"a"),
        RawZipSpec::stored("libs/README.txt", b"ignore"),
        RawZipSpec::deflated(
            "res/values/strings.xml",
            b"<resources><string name=\"kit_name\">Kit</string></resources>",
        ),
        RawZipSpec::stored("assets/config.json", b"{}"),
        RawZipSpec::dir("jni/arm64-v8a/"),
        RawZipSpec::stored("jni/arm64-v8a/libkit.so", b"\x7fELF"),
        RawZipSpec::deflated("proguard.txt", b"-keep class com.vendor.kit.** { *; }\n"),
        RawZipSpec::stored("R.txt", b"int string kit_name 0x0\n"),
    ]);
    let kit_aar = tmp.path().join("libs/vendor-kit.aar");
    write_file(&kit_aar, &kit_aar_bytes);

    // Resource-less AAR with empty R.txt should not emit an extra R package.
    let no_res_aar = tmp.path().join("libs/nores.aar");
    write_file(
        &no_res_aar,
        &build_raw_zip(&[
            RawZipSpec::stored(
                "AndroidManifest.xml",
                b"<manifest package=\"com.vendor.nores\" />",
            ),
            RawZipSpec::dir("res/"),
            RawZipSpec::stored("R.txt", b"  \n"),
            RawZipSpec::stored("classes.jar", b"nores"),
        ]),
    );

    // AAR with R.txt only (no res/) still gets an extra R package.
    let r_only_aar = tmp.path().join("libs/ronly.aar");
    write_file(
        &r_only_aar,
        &build_raw_zip(&[
            RawZipSpec::stored(
                "AndroidManifest.xml",
                b"<manifest package=\"com.vendor.ronly\" />",
            ),
            RawZipSpec::stored("R.txt", b"int string kit_name 0x0\n"),
        ]),
    );

    // AAR whose package matches the app package is not duplicated in extra_packages.
    let same_pkg_aar = tmp.path().join("libs/same.aar");
    write_file(
        &same_pkg_aar,
        &build_raw_zip(&[
            RawZipSpec::stored(
                "AndroidManifest.xml",
                b"<manifest package=\"dev.example.app\" />",
            ),
            RawZipSpec::stored("R.txt", b"int string kit_name 0x0\n"),
        ]),
    );

    let prepared = prepare_libraries(
        &[plain_jar.clone(), dup_jar, kit_aar, no_res_aar, r_only_aar, same_pkg_aar],
        &work,
        "dev.example.app",
        26,
    )
    .unwrap();

    let jar_names: Vec<&str> = prepared
        .jars
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(
        jar_names,
        vec![
            "okhttp.jar",
            "classes.jar",
            "a-helper.jar",
            "z-helper.jar",
            "classes.jar",
        ]
    );
    assert_eq!(prepared.res_dirs.len(), 1);
    assert_eq!(prepared.asset_dirs.len(), 1);
    assert_eq!(prepared.jni_dirs.len(), 1);
    assert_eq!(prepared.proguard_files.len(), 1);
    assert_eq!(
        prepared.extra_packages,
        vec!["com.vendor.kit".to_string(), "com.vendor.ronly".to_string()]
    );
    assert_eq!(prepared.manifests.len(), 4);

    // Unpacked jni/ plugs straight into collect_jni_libs_for_abi.
    let arm64 =
        collect_jni_libs_for_abi(&prepared.jni_dirs, AndroidAbi::Arm64V8a, "libdemo.so").unwrap();
    assert!(arm64.contains_key("libkit.so"));
    let x64 =
        collect_jni_libs_for_abi(&prepared.jni_dirs, AndroidAbi::X86_64, "libdemo.so").unwrap();
    assert!(x64.is_empty());

    // Higher library minSdkVersion fails clearly.
    let high_sdk = tmp.path().join("libs/high.aar");
    write_file(
        &high_sdk,
        &build_raw_zip(&[RawZipSpec::stored(
            "AndroidManifest.xml",
            b"<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"com.vendor.high\"><uses-sdk android:minSdkVersion=\"31\" /></manifest>",
        )]),
    );
    let err = prepare_libraries(&[high_sdk], &tmp.path().join("work2"), "dev.example.app", 26)
        .unwrap_err();
    assert!(err.message.contains("minSdkVersion 31"));
    assert!(err.message.contains("26"));
}

#[test]
fn extract_zip_rejects_traversal_symlinks_special_files_and_zip_bombs() {
    let tmp = TempDir::new("security");
    let limits = ZipExtractLimits::default();

    for bad_name in [
        "../evil.txt",
        "res/../../evil.xml",
        "res\\..\\..\\evil.xml",
        "/etc/passwd",
        "\\Windows\\win.ini",
        "C:\\evil.txt",
        "C:/evil.txt",
        "res/nul\0byte.xml",
        "res/ctrl\nname.xml",
        "res/file:stream",
    ] {
        let dest = tmp.path().join("out-bad");
        let zip = build_raw_zip(&[
            RawZipSpec::stored("classes.jar", b"ok"),
            RawZipSpec::stored(bad_name, b"pwn"),
        ]);
        assert!(
            extract_zip_to_dir(&zip, &dest, limits).is_err(),
            "expected rejection for {bad_name:?}"
        );
        assert!(!dest.exists(), "should not create dest for {bad_name:?}");
    }
    assert!(!tmp.path().join("evil.txt").exists());
    assert!(!tmp.path().join("evil.xml").exists());

    // Unix symlink, Unix FIFO, Windows reparse point, encrypted, and ZIP64 sentinel.
    let mut symlink = RawZipSpec::stored("libs/link.jar", b"../secret");
    symlink.version_made_by = (3 << 8) | 20;
    symlink.external_attrs = 0o120_777 << 16;
    let err = extract_zip_to_dir(&build_raw_zip(&[symlink]), &tmp.path().join("sym"), limits)
        .unwrap_err();
    assert!(err.message.contains("symlink"), "{}", err.message);

    let mut fifo = RawZipSpec::stored("libs/pipe", b"");
    fifo.version_made_by = (3 << 8) | 20;
    fifo.external_attrs = 0o010_644 << 16;
    assert!(
        extract_zip_to_dir(&build_raw_zip(&[fifo]), &tmp.path().join("fifo"), limits)
            .unwrap_err()
            .message
            .contains("special-file")
    );

    let mut reparse = RawZipSpec::stored("libs/junc", b"");
    reparse.version_made_by = (10 << 8) | 20;
    reparse.external_attrs = 0x0400;
    assert!(
        extract_zip_to_dir(&build_raw_zip(&[reparse]), &tmp.path().join("rep"), limits)
            .unwrap_err()
            .message
            .contains("reparse-point")
    );

    let mut enc = RawZipSpec::stored("classes.jar", b"secret");
    enc.flags = 0x0001;
    assert!(
        extract_zip_to_dir(&build_raw_zip(&[enc]), &tmp.path().join("enc"), limits)
            .unwrap_err()
            .message
            .contains("encrypted")
    );

    let mut zip64 = RawZipSpec::stored("classes.jar", b"x");
    zip64.uncompressed_size = u32::MAX;
    assert!(
        extract_zip_to_dir(&build_raw_zip(&[zip64]), &tmp.path().join("z64"), limits)
            .unwrap_err()
            .message
            .contains("ZIP64")
    );

    // Oversized entry, total size, entry count, and deflate bomb ratio.
    let tight = ZipExtractLimits {
        max_entries: 2,
        max_entry_bytes: 64,
        max_total_bytes: 100,
        max_compression_ratio: 10,
        ratio_check_min_bytes: 32,
    };
    let too_many = build_raw_zip(&[
        RawZipSpec::stored("a", b"1"),
        RawZipSpec::stored("b", b"2"),
        RawZipSpec::stored("c", b"3"),
    ]);
    assert!(extract_zip_to_dir(&too_many, &tmp.path().join("many"), tight).is_err());

    let big_entry = build_raw_zip(&[RawZipSpec::stored("a", &[b'x'; 65])]);
    assert!(extract_zip_to_dir(&big_entry, &tmp.path().join("big"), tight).is_err());

    let big_total = build_raw_zip(&[
        RawZipSpec::stored("a", &[b'x'; 60]),
        RawZipSpec::stored("b", &[b'y'; 60]),
    ]);
    assert!(extract_zip_to_dir(&big_total, &tmp.path().join("tot"), tight).is_err());

    let bomb_limits = ZipExtractLimits {
        max_entries: 8,
        max_entry_bytes: 1024 * 1024,
        max_total_bytes: 1024 * 1024,
        max_compression_ratio: 20,
        ratio_check_min_bytes: 1024,
    };
    let bomb = build_raw_zip(&[RawZipSpec::deflated("bomb.bin", &vec![0u8; 64 * 1024])]);
    let bomb_aar = tmp.path().join("bomb.aar");
    write_file(&bomb_aar, &bomb);
    let err = prepare_libraries_with_limits(
        &[bomb_aar],
        &tmp.path().join("bomb-work"),
        "dev.example.app",
        26,
        bomb_limits,
    )
    .unwrap_err();
    assert!(err.message.contains("compression ratio"), "{}", err.message);

    // Lying uncompressed size (smaller than actual inflated stream) is caught by deflate limit.
    let mut liar = RawZipSpec::deflated("liar.bin", b"hello world hello world hello world");
    liar.uncompressed_size = 5;
    assert!(extract_zip_to_dir(&build_raw_zip(&[liar]), &tmp.path().join("liar"), limits).is_err());

    // CRC mismatch is rejected.
    let mut bad_crc = RawZipSpec::stored("classes.jar", b"abc");
    bad_crc.crc ^= 1;
    assert!(
        extract_zip_to_dir(&build_raw_zip(&[bad_crc]), &tmp.path().join("crc"), limits)
            .unwrap_err()
            .message
            .contains("CRC-32")
    );
}

#[test]
fn manifest_merge_combines_elements_resolves_names_and_strips_tools() {
    let app_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<!-- keep this comment -->
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="dev.example.app">
    <uses-permission android:name="android.permission.INTERNET" />
    <application android:label="Demo">
        <activity android:name=".MainActivity" android:exported="true" />
        <meta-data android:name="com.vendor.KEY" android:value="app-wins" />
    </application>
</manifest>
"#;

    let lib1 = parse_library_manifest(
        "kit.aar",
        r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android"
                     xmlns:t="http://schemas.android.com/tools"
                     package="com.vendor.kit">
            <!-- ignored lib comment -->
            <uses-sdk android:minSdkVersion="21" />
            <uses-permission android:name="android.permission.INTERNET" />
            <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" t:ignore="ProtectedPermissions" />
            <permission android:name="${applicationId}.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION" android:protectionLevel="signature" />
            <queries><intent><action android:name="android.intent.action.VIEW" /></intent></queries>
            <application>
                <activity android:name=".AuthActivity" android:exported="false" t:targetApi="31" />
                <activity-alias android:name=".AuthAlias" android:targetActivity=".AuthActivity" android:exported="true" />
                <service android:name="SyncService" android:exported="false" />
                <provider android:name="androidx.startup.InitializationProvider"
                          android:authorities="${applicationId}.androidx-startup"
                          android:exported="false"
                          t:node="merge">
                    <meta-data android:name="com.vendor.Init" android:value="androidx.startup" t:node="merge" />
                </provider>
                <meta-data android:name="com.vendor.KEY" android:value="lib-loses" />
                <meta-data android:name="com.vendor.ONLY_LIB" android:value="first" />
                <receiver android:name=".Removed" t:node="remove" />
            </application>
        </manifest>"#,
    )
    .unwrap();

    let lib2 = parse_library_manifest(
        "kit2.aar",
        r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.vendor.kit2">
            <application>
                <meta-data android:name="com.vendor.ONLY_LIB" android:value="second-loses" />
            </application>
        </manifest>"#,
    )
    .unwrap();

    assert_eq!(merge_library_manifests(app_xml, "dev.example.app", &[]).unwrap(), None);

    let merged = merge_library_manifests(app_xml, "dev.example.app", &[lib1, lib2])
        .unwrap()
        .expect("expected merged manifest");

    assert!(merged.contains("<!-- keep this comment -->"));
    assert_eq!(merged.matches("android.permission.INTERNET").count(), 1);
    assert!(merged.contains("android.permission.ACCESS_NETWORK_STATE"));
    assert!(merged.contains("dev.example.app.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION"));
    assert!(merged.contains("<queries>"));
    assert!(merged.contains("android:name=\"com.vendor.kit.AuthActivity\""));
    assert!(merged.contains("android:name=\"com.vendor.kit.AuthAlias\""));
    assert!(merged.contains("android:targetActivity=\"com.vendor.kit.AuthActivity\""));
    assert!(merged.contains("android:name=\"com.vendor.kit.SyncService\""));
    assert!(merged.contains("android:authorities=\"dev.example.app.androidx-startup\""));
    assert!(merged.contains("android:value=\"app-wins\""));
    assert!(!merged.contains("lib-loses"));
    assert!(merged.contains("android:value=\"first\""));
    assert!(!merged.contains("second-loses"));
    assert!(!merged.contains("Removed"));
    assert!(!merged.contains("t:ignore"));
    assert!(!merged.contains("t:targetApi"));
    assert!(!merged.contains("t:node"));
    assert!(!merged.contains("minSdkVersion=\"21\""));

    // Self-closing <application /> expands cleanly.
    let self_closing = "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"dev.example.app\">\n    <application android:label=\"Demo\" />\n</manifest>\n";
    let lib_meta = parse_library_manifest(
        "m.aar",
        "<manifest package=\"com.m\"><application><meta-data android:name=\"k\" android:value=\"v\" /></application></manifest>",
    )
    .unwrap();
    let expanded = merge_library_manifests(self_closing, "dev.example.app", &[lib_meta.clone()])
        .unwrap()
        .unwrap();
    assert!(expanded.contains("<application android:label=\"Demo\" >"));
    assert!(expanded.contains("android:name=\"k\""));
    assert!(expanded.contains("</application>"));

    // stage_effective_manifest leaves file untouched when no changes, and combines with patch.
    let tmp = TempDir::new("stage-manifest");
    let app_path = tmp.path().join("AndroidManifest.xml");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    write_file(&app_path, app_xml.as_bytes());
    let unchanged = stage_effective_manifest(&app_path, "dev.example.app", None, &[], &work).unwrap();
    assert_eq!(unchanged, app_path);

    let patched = ExtractNativeLibsPatch::Patched(
        app_xml.replace("android:label=\"Demo\"", "android:label=\"Demo\" android:extractNativeLibs=\"true\""),
    );
    let staged =
        stage_effective_manifest(&app_path, "dev.example.app", Some(&patched), &[lib_meta], &work)
            .unwrap();
    assert_eq!(staged, work.join("AndroidManifest.xml"));
    let staged_text = fs::read_to_string(&staged).unwrap();
    assert!(staged_text.contains("android:extractNativeLibs=\"true\""));
    assert!(staged_text.contains("android:name=\"k\""));
}

#[test]
fn tool_arg_builders_and_dry_run_include_libraries_and_preserve_defaults() {
    let jars = vec![PathBuf::from("libs/a.jar"), PathBuf::from("libs/b.jar")];
    let (aj, out, cls, stdlib) = (
        Path::new("android.jar"),
        Path::new("out.jar"),
        Path::new("classes"),
        Path::new("stdlib.jar"),
    );
    let (dex, cjar, d8j, mf, base) = (
        Path::new("dex"),
        Path::new("classes.jar"),
        Path::new("d8.jar"),
        Path::new("AndroidManifest.xml"),
        Path::new("base.apk"),
    );
    let kt_src = [PathBuf::from("A.kt")];
    let java_src = [PathBuf::from("R.java")];

    // Empty extras preserve existing argument lists verbatim.
    assert_eq!(
        build_kotlinc_args_with_classpath(HostOs::Windows, aj, &[], out, &kt_src, &[]),
        build_kotlinc_args(aj, out, &kt_src, &[])
    );
    let kt_win = build_kotlinc_args_with_classpath(HostOs::Windows, aj, &jars, out, &kt_src, &[]);
    assert_eq!(kt_win[1], OsString::from("android.jar;libs/a.jar;libs/b.jar"));
    let kt_unix = build_kotlinc_args_with_classpath(HostOs::Linux, aj, &jars, out, &kt_src, &[]);
    assert_eq!(kt_unix[1], OsString::from("android.jar:libs/a.jar:libs/b.jar"));

    assert_eq!(
        build_javac_args_with_classpath(HostOs::Linux, aj, cls, Some(stdlib), &[], cls, &java_src),
        build_javac_args(HostOs::Linux, aj, cls, Some(stdlib), cls, &java_src)
    );
    let javac =
        build_javac_args_with_classpath(HostOs::Linux, aj, cls, Some(stdlib), &jars, cls, &java_src);
    assert_eq!(javac[5], OsString::from("android.jar:classes:stdlib.jar:libs/a.jar:libs/b.jar"));

    assert_eq!(
        build_d8_args_with_libraries(aj, 26, dex, cjar, stdlib, &[]),
        build_d8_args(aj, 26, dex, cjar, stdlib)
    );
    let d8 = build_d8_args_with_libraries(aj, 26, dex, cjar, stdlib, &jars);
    assert_eq!(&d8[d8.len() - 2..], &[OsString::from("libs/a.jar"), OsString::from("libs/b.jar")]);

    let rules = [PathBuf::from("aar-proguard.txt"), PathBuf::from("app.pro")];
    assert_eq!(
        build_r8_args_with_libraries(d8j, aj, 26, dex, &rules, cjar, stdlib, &[]),
        build_r8_args(d8j, aj, 26, dex, &rules, cjar, stdlib)
    );
    let r8 = build_r8_args_with_libraries(d8j, aj, 26, dex, &rules, cjar, stdlib, &jars);
    assert_eq!(&r8[r8.len() - 2..], &[OsString::from("libs/a.jar"), OsString::from("libs/b.jar")]);

    let (app_res, gen_p) = (Some(Path::new("app.zip")), Some(Path::new("gen")));
    assert_eq!(
        build_aapt2_link_args_with_libraries(
            aj, mf, 26, app_res, gen_p, None, Aapt2LinkExtras::default(), base
        ),
        build_aapt2_link_args(aj, mf, 26, app_res, gen_p, None, base)
    );

    let lib_res = vec![PathBuf::from("lib0.zip"), PathBuf::from("lib1.zip")];
    let assets = vec![PathBuf::from("a0"), PathBuf::from("a1")];
    let pkgs = vec!["com.lib0".to_string(), "com.lib1".to_string()];
    let extras = Aapt2LinkExtras {
        library_res_zips: &lib_res,
        asset_dirs: &assets,
        extra_packages: &pkgs,
    };
    let link = build_aapt2_link_args_with_libraries(aj, mf, 26, app_res, gen_p, None, extras, base);
    let link_strs: Vec<String> = link.iter().map(|s| s.to_string_lossy().into_owned()).collect();
    assert!(link_strs.windows(2).any(|w| w == ["--extra-packages", "com.lib0:com.lib1"]));
    let r_order: Vec<&str> = link_strs.windows(2).filter(|w| w[0] == "-R").map(|w| w[1].as_str()).collect();
    assert_eq!(r_order, vec!["lib1.zip", "lib0.zip", "app.zip"]);
    let a_order: Vec<&str> = link_strs.windows(2).filter(|w| w[0] == "-A").map(|w| w[1].as_str()).collect();
    assert_eq!(a_order, vec!["a0", "a1"]);

    // compile_and_link_resources + run_dex_compiler_with_libraries + dry-run plan.
    let tmp = TempDir::new("wire");
    let tc = make_fake_toolchain(tmp.path());
    let app = tmp.path().join("app");
    write_file(&app.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
    let work = tmp.path().join("work");
    let gen_dir = work.join("gen");
    fs::create_dir_all(&work).unwrap();
    let prepared = crate::android::libraries::PreparedLibraries {
        jars: jars.clone(),
        res_dirs: vec![tmp.path().join("aar-res")],
        extra_packages: vec!["com.vendor.kit".to_string()],
        ..Default::default()
    };
    let calls = RefCell::new(Vec::<String>::new());
    let base_apk = compile_and_link_resources(
        &tc, mf, 26, None, &prepared, None, &work, &gen_dir,
        |_prog, _args, label| {
            calls.borrow_mut().push(label.to_string());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(base_apk, work.join("base.apk"));
    assert!(gen_dir.is_dir());
    assert_eq!(*calls.borrow(), vec!["aapt2 compile", "aapt2 link"]);

    let cfg_none =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    let dex_args_seen = RefCell::new(Vec::<OsString>::new());
    let tool = run_dex_compiler_with_libraries(
        &cfg_none, &tc, 26, &work, &work.join("dex"), &work.join("classes.jar"),
        &jars, &[], None, None,
        |_prog, args, _label| {
            *dex_args_seen.borrow_mut() = args.to_vec();
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(tool, "d8");
    assert!(dex_args_seen.borrow().contains(&OsString::from("libs/a.jar")));

    let signing = SigningConfig::Debug { keystore: tmp.path().join("debug.keystore") };
    let apks = plan_apk_outputs("demo", &[AndroidAbi::Arm64V8a], false, &work, tmp.path());
    let rune_kt = tmp.path().join("rune-kt");
    let plan_none = format_dry_run_plan(
        &cfg_none, &tc, "dev.rune.demo", "dev.rune.RuneActivity", 26, "demo",
        &rune_kt, None, &signing, &apks,
    );
    assert!(!plan_none.contains("libraries:"));

    let cfg_with = resolve_android_config_with_env(
        &AndroidBuildArgs {
            libraries: vec![PathBuf::from("libs/kit.aar")],
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    let plan_with = format_dry_run_plan(
        &cfg_with, &tc, "dev.rune.demo", "dev.rune.RuneActivity", 26, "demo",
        &rune_kt, None, &signing, &apks,
    );
    assert!(plan_with.contains("libraries:"));
    assert!(plan_with.contains("libs/kit.aar"));
}
