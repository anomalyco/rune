use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::android::config::{SigningConfig, SigningEnv, resolve_android_config_with_env};
use crate::android::jni_libs::{
    build_apk_zip_entries, collect_jni_libs, collect_jni_libs_for_abi, stage_abi_native_libs_with,
    validate_jni_lib_dirs, verify_so_set_with,
};
use crate::android::pipeline::format_dry_run_plan;
use crate::android::plan::plan_apk_outputs;
use crate::android::so::{StripMode, verify_so_with};
use crate::android::toolchain::{ToolEnv, discover_toolchain};
use crate::android::zip::{
    METHOD_DEFLATED, METHOD_STORED, StoredEntry, ZipCompression, merge_apk_zip_with_compression,
    read_zip_entries, read_zip_entry_data, write_stored_zip,
};
use crate::android::{AndroidAbi, AndroidBuildArgs, AndroidCommand, HostOs};
use crate::args::{Command, parse};
use crate::config::strip_windows_verbatim;

static JNI_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = JNI_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-android-jnilibs-{tag}-{}-{id}",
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

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

#[test]
fn cli_parses_repeatable_jni_libs_on_build_and_run() {
    match parse(&svec(&[
        "rune",
        "android",
        "build",
        "--jni-libs",
        "vendor/jniLibs",
        "--jni-libs=blood/out/jniLibs",
    ]))
    .unwrap()
    {
        Command::Android(AndroidCommand::Build(args)) => {
            assert_eq!(
                args.jni_libs,
                vec![
                    PathBuf::from("vendor/jniLibs"),
                    PathBuf::from("blood/out/jniLibs"),
                ]
            );
        }
        other => panic!("expected Android Build, got {other:?}"),
    }

    match parse(&svec(&[
        "rune",
        "android",
        "run",
        "--jni-libs",
        "jniLibs",
    ]))
    .unwrap()
    {
        Command::Android(AndroidCommand::Run(args)) => {
            assert_eq!(args.build.jni_libs, vec![PathBuf::from("jniLibs")]);
        }
        other => panic!("expected Android Run, got {other:?}"),
    }

    assert!(parse(&svec(&["rune", "android", "build", "--jni-libs"])).is_err());
    assert!(parse(&svec(&["rune", "android", "build", "--jni-libs="])).is_err());
    assert!(parse(&svec(&["rune", "android", "run", "--jni-libs", "   "])).is_err());
}

#[test]
fn config_merges_jni_libs_precedence_and_rejects_empty_entries() {
    let tmp = TempDir::new("config");
    let app = tmp.path().join("app");
    fs::create_dir_all(&app).unwrap();

    // Default has no jni_libs.
    fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    let cfg_default =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    assert!(cfg_default.jni_libs.is_empty());

    // Cargo.toml metadata resolves relative to crate_dir.
    fs::write(
        app.join("Cargo.toml"),
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2024"

[package.metadata.rune.android]
jni_libs = ["meta/jniLibs"]
"#,
    )
    .unwrap();
    let cfg_meta =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    assert_eq!(cfg_meta.jni_libs, vec![app.join("meta/jniLibs")]);

    // rune.toml replaces Cargo.toml's jni_libs, and CLI appends + deduplicates relative to cwd.
    fs::write(
        app.join("rune.toml"),
        "[android]\njni_libs = [\"toml/jniLibs\", \"toml/jniLibs\"]\n",
    )
    .unwrap();
    let cfg_cli = resolve_android_config_with_env(
        &AndroidBuildArgs {
            jni_libs: vec![PathBuf::from("cli/jniLibs"), PathBuf::from("toml/jniLibs")],
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    assert_eq!(
        cfg_cli.jni_libs,
        vec![app.join("toml/jniLibs"), app.join("cli/jniLibs")]
    );

    // Empty entry in TOML or CLI struct is rejected.
    fs::write(app.join("rune.toml"), "[android]\njni_libs = [\"\"]\n").unwrap();
    assert!(
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .is_err()
    );
    fs::remove_file(app.join("rune.toml")).unwrap();
    assert!(
        resolve_android_config_with_env(
            &AndroidBuildArgs {
                jni_libs: vec![PathBuf::from("")],
                ..AndroidBuildArgs::default()
            },
            &app,
            &SigningEnv::default(),
        )
        .is_err()
    );
}

#[test]
fn jni_libs_discovery_validates_layout_collisions_and_deduplicates_same_dir() {
    let tmp = TempDir::new("discover");
    let root = tmp.path();

    // Missing directory fails fast.
    let missing = root.join("does-not-exist");
    let err = validate_jni_lib_dirs(std::slice::from_ref(&missing)).unwrap_err();
    assert!(err.message.contains("does not exist"));

    // Regular file instead of directory fails fast.
    let not_a_dir = root.join("libfoo.so");
    write_file(&not_a_dir, b"\x7fELF");
    let err = validate_jni_lib_dirs(std::slice::from_ref(&not_a_dir)).unwrap_err();
    assert!(err.message.contains("not a directory"));

    // Top-level .so file directly inside jni-libs dir catches the missing <abi>/ trap.
    let flat_dir = root.join("flat");
    write_file(&flat_dir.join("libblood.so"), b"\x7fELF");
    let err = validate_jni_lib_dirs(std::slice::from_ref(&flat_dir)).unwrap_err();
    assert!(err.message.contains("libblood.so"));
    assert!(err.message.contains("<dir>/<abi>/*.so"));

    // Valid Gradle layout across two directories, with non-.so files ignored and missing ABI skipped.
    let dir_a = root.join("jniA");
    let dir_b = root.join("jniB");
    write_file(&dir_a.join("README.md"), b"ignored");
    write_file(&dir_a.join("arm64-v8a/libblood.so"), b"\x7fELF-blood-arm64");
    write_file(&dir_a.join("arm64-v8a/README.txt"), b"ignored");
    write_file(&dir_a.join("arm64-v8a/nested/libignored.so"), b"ignored");
    write_file(&dir_b.join("arm64-v8a/libextra.so"), b"\x7fELF-extra-arm64");
    write_file(&dir_b.join("x86_64/libextra.so"), b"\x7fELF-extra-x86_64");

    // Passing the same directory twice via ./ alias does not trigger a false duplicate collision.
    let dir_a_alias = dir_a.join(".");
    let collected = collect_jni_libs(
        &[dir_a.clone(), dir_a_alias, dir_b.clone()],
        &[AndroidAbi::Arm64V8a, AndroidAbi::X86_64, AndroidAbi::ArmeabiV7a],
        "libdemo.so",
    )
    .unwrap();
    let arm64 = collected.get(&AndroidAbi::Arm64V8a).unwrap();
    assert_eq!(
        arm64.keys().cloned().collect::<Vec<_>>(),
        svec(&["libblood.so", "libextra.so"])
    );
    let x86_64 = collected.get(&AndroidAbi::X86_64).unwrap();
    assert_eq!(x86_64.keys().cloned().collect::<Vec<_>>(), svec(&["libextra.so"]));
    assert!(!collected.contains_key(&AndroidAbi::ArmeabiV7a));

    // Collision with main library lib<stem>.so is rejected.
    let collide_main = root.join("collide-main");
    write_file(&collide_main.join("arm64-v8a/libdemo.so"), b"\x7fELF");
    let err = collect_jni_libs_for_abi(&[collide_main], AndroidAbi::Arm64V8a, "libdemo.so")
        .unwrap_err();
    assert!(err.message.contains("collides with built native library"));

    // Duplicate .so across two distinct jni-libs directories is rejected.
    let dir_dup = root.join("jniDup");
    write_file(&dir_dup.join("arm64-v8a/libblood.so"), b"\x7fELF-dup");
    let err = collect_jni_libs_for_abi(&[dir_a, dir_dup], AndroidAbi::Arm64V8a, "libdemo.so")
        .unwrap_err();
    assert!(err.message.contains("duplicate jni-libs library"));
    assert!(err.message.contains("libblood.so"));

    // A directory named `*.so` inside `<dir>/<abi>/` is rejected rather than silently ignored.
    let so_dir = root.join("so-as-dir");
    fs::create_dir_all(so_dir.join("arm64-v8a/libfake.so")).unwrap();
    let err = collect_jni_libs_for_abi(&[so_dir], AndroidAbi::Arm64V8a, "libdemo.so").unwrap_err();
    assert!(err.message.contains("not a regular file"));
}

#[cfg(unix)]
#[test]
fn jni_libs_rejects_broken_symlinks_invalid_filenames_and_non_utf8_so_entries() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("unix-hardening");
    let root = tmp.path();

    // 1. Dangling `<dir>/<abi>` symlink fails fast instead of skipping the ABI.
    let dangling_abi_root = root.join("dangling-abi");
    fs::create_dir_all(&dangling_abi_root).unwrap();
    symlink(
        root.join("missing-abi-target"),
        dangling_abi_root.join("arm64-v8a"),
    )
    .unwrap();
    let err = collect_jni_libs_for_abi(&[dangling_abi_root], AndroidAbi::Arm64V8a, "libdemo.so")
        .unwrap_err();
    assert!(err.message.contains("broken symlink"), "got: {}", err.message);

    // 2. Cyclic `<dir>/<abi>` symlink fails fast.
    let cyclic_abi_root = root.join("cyclic-abi");
    fs::create_dir_all(&cyclic_abi_root).unwrap();
    symlink(
        cyclic_abi_root.join("arm64-v8a"),
        cyclic_abi_root.join("arm64-v8a"),
    )
    .unwrap();
    let err = collect_jni_libs_for_abi(&[cyclic_abi_root], AndroidAbi::Arm64V8a, "libdemo.so")
        .unwrap_err();
    assert!(err.message.contains("broken symlink"), "got: {}", err.message);

    // 3. Dangling and cyclic `<dir>/<abi>/lib*.so` symlinks fail fast.
    let dangling_so_root = root.join("dangling-so");
    fs::create_dir_all(dangling_so_root.join("arm64-v8a")).unwrap();
    symlink(
        root.join("unbuilt/libblood.so"),
        dangling_so_root.join("arm64-v8a/libblood.so"),
    )
    .unwrap();
    let err = collect_jni_libs_for_abi(&[dangling_so_root], AndroidAbi::Arm64V8a, "libdemo.so")
        .unwrap_err();
    assert!(err.message.contains("broken symlink"), "got: {}", err.message);

    let cyclic_so_root = root.join("cyclic-so");
    fs::create_dir_all(cyclic_so_root.join("arm64-v8a")).unwrap();
    symlink(
        cyclic_so_root.join("arm64-v8a/libb.so"),
        cyclic_so_root.join("arm64-v8a/liba.so"),
    )
    .unwrap();
    symlink(
        cyclic_so_root.join("arm64-v8a/liba.so"),
        cyclic_so_root.join("arm64-v8a/libb.so"),
    )
    .unwrap();
    let err = collect_jni_libs_for_abi(&[cyclic_so_root], AndroidAbi::Arm64V8a, "libdemo.so")
        .unwrap_err();
    assert!(err.message.contains("broken symlink"), "got: {}", err.message);

    // 4. Dangling top-level `*.so` symlink in `<dir>` fails fast.
    let dangling_top = root.join("dangling-top");
    fs::create_dir_all(&dangling_top).unwrap();
    symlink(root.join("missing.so"), dangling_top.join("libtop.so")).unwrap();
    let err = validate_jni_lib_dirs(&[dangling_top]).unwrap_err();
    assert!(err.message.contains("broken symlink"), "got: {}", err.message);

    // 5. Symlink named `*.so` pointing to a directory fails fast.
    let dir_target = root.join("some-dir");
    fs::create_dir_all(&dir_target).unwrap();
    let symlink_to_dir = root.join("symlink-to-dir");
    fs::create_dir_all(symlink_to_dir.join("arm64-v8a")).unwrap();
    symlink(&dir_target, symlink_to_dir.join("arm64-v8a/libbad.so")).unwrap();
    let err = collect_jni_libs_for_abi(&[symlink_to_dir], AndroidAbi::Arm64V8a, "libdemo.so")
        .unwrap_err();
    assert!(
        err.message.contains("not a regular file"),
        "got: {}",
        err.message
    );

    // 6. Valid symlinked `<dir>/<abi>` and valid symlinked `.so` succeed.
    let real_abi = root.join("real-abi");
    let real_so = root.join("built/libgood.so");
    write_file(&real_so, b"\x7fELF-good");
    fs::create_dir_all(&real_abi).unwrap();
    symlink(&real_so, real_abi.join("libgood.so")).unwrap();
    let valid_link_root = root.join("valid-links");
    fs::create_dir_all(&valid_link_root).unwrap();
    symlink(&real_abi, valid_link_root.join("arm64-v8a")).unwrap();
    let found =
        collect_jni_libs_for_abi(&[valid_link_root], AndroidAbi::Arm64V8a, "libdemo.so").unwrap();
    assert_eq!(found.keys().cloned().collect::<Vec<_>>(), svec(&["libgood.so"]));

    // 7. `.so` filenames containing backslashes or control characters fail fast.
    for bad_name in [r"sub\libfoo.so", r".\libfoo.so", "libfoo\n.so", "libfoo\x07.so"] {
        let bad_dir = root.join(format!("bad-name-{}", bad_name.len()));
        fs::remove_dir_all(&bad_dir).ok();
        write_file(&bad_dir.join("arm64-v8a").join(bad_name), b"\x7fELF");
        let err = collect_jni_libs_for_abi(&[bad_dir], AndroidAbi::Arm64V8a, "libdemo.so")
            .unwrap_err();
        assert!(
            err.message.contains("path separators or control characters"),
            "expected invalid filename error for {bad_name:?}, got: {}",
            err.message
        );
    }

    // 8. Non-UTF-8 `.so` filenames inside `<dir>/<abi>` and at top-level `<dir>` fail fast.
    // Apple filesystems (APFS/HFS+) reject non-UTF-8 filenames with EILSEQ at creation time.
    #[cfg(not(target_vendor = "apple"))]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let non_utf8_name = OsStr::from_bytes(b"lib\xff.so");
        let non_utf8_abi = root.join("non-utf8-abi");
        fs::create_dir_all(non_utf8_abi.join("arm64-v8a")).unwrap();
        fs::write(non_utf8_abi.join("arm64-v8a").join(non_utf8_name), b"\x7fELF").unwrap();
        let err = collect_jni_libs_for_abi(&[non_utf8_abi], AndroidAbi::Arm64V8a, "libdemo.so")
            .unwrap_err();
        assert!(err.message.contains("non-UTF-8"), "got: {}", err.message);

        let non_utf8_top = root.join("non-utf8-top");
        fs::create_dir_all(&non_utf8_top).unwrap();
        fs::write(non_utf8_top.join(non_utf8_name), b"\x7fELF").unwrap();
        let err = validate_jni_lib_dirs(&[non_utf8_top]).unwrap_err();
        assert!(err.message.contains("non-UTF-8"), "got: {}", err.message);
    }
}

#[test]
fn verify_so_set_accepts_jni_libs_checks_transitive_deps_and_preserves_default_error() {
    let mut outputs: BTreeMap<String, String> = BTreeMap::new();
    outputs.insert(
        "nm:--defined-only:/target/libdemo.so".to_string(),
        "0001 T JNI_OnLoad\n0002 T rune_host_cb\n".to_string(),
    );
    outputs.insert(
        "nm:--undefined-only:/target/libdemo.so".to_string(),
        "     U blood_entry\n     U malloc@LIBC\n".to_string(),
    );
    outputs.insert(
        "readelf:/target/libdemo.so".to_string(),
        "(NEEDED) Shared library: [libblood.so]\n(NEEDED) Shared library: [libc.so]\n".to_string(),
    );

    // libblood.so calls a helper in libhelper.so, malloc in libc.so, AND host callback rune_host_cb in libdemo.so.
    outputs.insert(
        "nm:--defined-only:/jni/libblood.so".to_string(),
        "0010 T blood_entry\n".to_string(),
    );
    outputs.insert(
        "nm:--undefined-only:/jni/libblood.so".to_string(),
        "     U helper_step\n     U malloc@LIBC\n     U rune_host_cb\n".to_string(),
    );
    outputs.insert(
        "readelf:/jni/libblood.so".to_string(),
        "(NEEDED) Shared library: [libhelper.so]\n(NEEDED) Shared library: [libc.so]\n".to_string(),
    );

    outputs.insert(
        "nm:--defined-only:/jni/libhelper.so".to_string(),
        "0020 T helper_step\n".to_string(),
    );
    outputs.insert(
        "nm:--undefined-only:/jni/libhelper.so".to_string(),
        "     U malloc@LIBC\n".to_string(),
    );
    outputs.insert(
        "readelf:/jni/libhelper.so".to_string(),
        "(NEEDED) Shared library: [libc.so]\n".to_string(),
    );

    outputs.insert(
        "nm:--defined-only:/ndk/libc.so".to_string(),
        "0030 T malloc@@LIBC\n".to_string(),
    );
    outputs.insert("readelf:/ndk/libc.so".to_string(), String::new());
    outputs.insert(
        "nm:--defined-only:/jni/libplugin.so".to_string(),
        "0040 T plugin_init\n".to_string(),
    );
    outputs.insert(
        "nm:--undefined-only:/jni/libplugin.so".to_string(),
        "     U missing_plugin_dep\n".to_string(),
    );
    outputs.insert(
        "readelf:/jni/libplugin.so".to_string(),
        "(NEEDED) Shared library: [libabsent.so]\n".to_string(),
    );

    let mut run_mock = |tool: &Path, args: &[OsString]| {
        let key = if tool == Path::new("llvm-nm") {
            format!("nm:{}:{}", args[1].to_string_lossy(), args[2].to_string_lossy())
        } else {
            format!("readelf:{}", args[1].to_string_lossy())
        };
        Ok(outputs.get(&key).cloned().unwrap_or_default())
    };
    let mut resolve_ndk = |lib: &str| {
        if lib == "libc.so" {
            Ok(Some(PathBuf::from("/ndk/libc.so")))
        } else {
            Ok(None)
        }
    };

    // 1. Without jni-libs, libblood.so fails with the exact legacy NDK sysroot message.
    let without = verify_so_with(
        Path::new("/target/libdemo.so"),
        Path::new("llvm-nm"),
        Path::new("llvm-readelf"),
        &svec(&["JNI_OnLoad"]),
        &mut run_mock,
        &mut resolve_ndk,
    )
    .unwrap();
    assert!(
        without
            .errors
            .contains(&"DT_NEEDED library not found in NDK sysroot: libblood.so".to_string()),
        "expected legacy NDK error, got: {:?}",
        without.errors
    );

    // 2. With both libblood.so and transitive libhelper.so in jni-libs, verification passes cleanly.
    let mut extras = BTreeMap::new();
    extras.insert("libblood.so".to_string(), PathBuf::from("/jni/libblood.so"));
    extras.insert("libhelper.so".to_string(), PathBuf::from("/jni/libhelper.so"));
    let ok_report = verify_so_set_with(
        Path::new("/target/libdemo.so"),
        &extras,
        true,
        Path::new("llvm-nm"),
        Path::new("llvm-readelf"),
        &svec(&["JNI_OnLoad"]),
        &mut run_mock,
        &mut resolve_ndk,
    )
    .unwrap();
    assert!(
        ok_report.errors.is_empty(),
        "expected clean verification with jni-libs, got: {:?}",
        ok_report.errors
    );

    // 3. Missing transitive dependency (libhelper.so omitted) fails once with jni-libs diagnostic.
    let mut missing_transitive = BTreeMap::new();
    missing_transitive.insert("libblood.so".to_string(), PathBuf::from("/jni/libblood.so"));
    let bad_transitive = verify_so_set_with(
        Path::new("/target/libdemo.so"),
        &missing_transitive,
        true,
        Path::new("llvm-nm"),
        Path::new("llvm-readelf"),
        &svec(&["JNI_OnLoad"]),
        &mut run_mock,
        &mut resolve_ndk,
    )
    .unwrap();
    assert_eq!(
        bad_transitive
            .errors
            .iter()
            .filter(|e| e.contains("libhelper.so"))
            .count(),
        1,
        "expected single missing libhelper.so diagnostic, got: {:?}",
        bad_transitive.errors
    );
    assert!(
        bad_transitive
            .errors
            .iter()
            .any(|e| e.contains("NDK sysroot or jni-libs: libhelper.so"))
    );
    assert!(
        bad_transitive
            .errors
            .iter()
            .any(|e| e.contains("unresolved strong undefined symbol in libblood.so: helper_step"))
    );

    // 4. Unreferenced dlopen extra .so with missing DT_NEEDED is also caught.
    extras.insert("libplugin.so".to_string(), PathBuf::from("/jni/libplugin.so"));
    let plugin_fail = verify_so_set_with(
        Path::new("/target/libdemo.so"),
        &extras,
        true,
        Path::new("llvm-nm"),
        Path::new("llvm-readelf"),
        &svec(&["JNI_OnLoad"]),
        &mut run_mock,
        &mut resolve_ndk,
    )
    .unwrap();
    assert!(
        plugin_fail
            .errors
            .iter()
            .any(|e| e.contains("DT_NEEDED library of libplugin.so not found in NDK sysroot or jni-libs: libabsent.so")),
        "expected libplugin.so missing DT_NEEDED error, got: {:?}",
        plugin_fail.errors
    );
    assert!(
        plugin_fail
            .errors
            .iter()
            .any(|e| e.contains("unresolved strong undefined symbol in libplugin.so: missing_plugin_dep")),
        "expected libplugin.so unresolved symbol error, got: {:?}",
        plugin_fail.errors
    );
}

#[test]
fn staging_and_apk_packaging_apply_matching_strip_compression_and_split_abi_rules() {
    let tmp = TempDir::new("stage-and-pack");
    let root = tmp.path();
    let work_dir = root.join("work");
    let strip_bin = root.join("ndk/bin/llvm-strip");

    let arm64_main = root.join("target/aarch64-linux-android/debug/libdemo.so");
    let x86_main = root.join("target/x86_64-linux-android/debug/libdemo.so");
    let arm64_blood = root.join("jniLibs/arm64-v8a/libblood.so");
    let x86_blood = root.join("jniLibs/x86_64/libblood.so");
    let arm64_main_orig = b"\x7fELF-demo-arm64-unstripped-payload-repeat-repeat-repeat".to_vec();
    let x86_main_orig = b"\x7fELF-demo-x86-unstripped-payload-repeat-repeat-repeat".to_vec();
    let arm64_blood_orig = b"\x7fELF-blood-arm64-unstripped-payload-repeat-repeat-repeat".to_vec();
    let x86_blood_orig = b"\x7fELF-blood-x86-unstripped-payload-repeat-repeat-repeat".to_vec();
    write_file(&arm64_main, &arm64_main_orig);
    write_file(&x86_main, &x86_main_orig);
    write_file(&arm64_blood, &arm64_blood_orig);
    write_file(&x86_blood, &x86_blood_orig);

    let mut arm64_extras = BTreeMap::new();
    arm64_extras.insert("libblood.so".to_string(), arm64_blood.clone());
    let mut x86_extras = BTreeMap::new();
    x86_extras.insert("libblood.so".to_string(), x86_blood.clone());

    // StripMode::Debuginfo strips both main and extra .so into work_dir without mutating originals.
    let mut strip_calls: Vec<Vec<OsString>> = Vec::new();
    let staged_arm64 = stage_abi_native_libs_with(
        AndroidAbi::Arm64V8a,
        &arm64_main,
        "libdemo.so",
        &arm64_extras,
        &work_dir,
        StripMode::Debuginfo,
        Some(&strip_bin),
        &mut |_bin, args| {
            strip_calls.push(args.to_vec());
            let out_path = PathBuf::from(&args[2]);
            let src_path = PathBuf::from(&args[3]);
            let mut stripped = b"STRIPPED:".to_vec();
            stripped.extend_from_slice(&fs::read(&src_path).unwrap());
            fs::write(&out_path, stripped).unwrap();
            Ok(String::new())
        },
    )
    .unwrap();
    assert_eq!(strip_calls.len(), 2);
    assert!(strip_calls.iter().all(|a| a[0] == "--strip-debug"));
    assert!(staged_arm64.main.stripped);
    assert_eq!(staged_arm64.extras.len(), 1);
    assert!(staged_arm64.extras[0].2.stripped);
    assert!(staged_arm64.extras[0].2.oversized_note.is_none());
    // Originals stay untouched on disk.
    assert_eq!(fs::read(&arm64_main).unwrap(), arm64_main_orig);
    assert_eq!(fs::read(&arm64_blood).unwrap(), arm64_blood_orig);

    // StripMode::None skips llvm-strip completely for both main and extra .so.
    let staged_x86 = stage_abi_native_libs_with(
        AndroidAbi::X86_64,
        &x86_main,
        "libdemo.so",
        &x86_extras,
        &work_dir,
        StripMode::None,
        Some(&strip_bin),
        &mut |_, _| panic!("StripMode::None must not run llvm-strip"),
    )
    .unwrap();
    assert!(!staged_x86.main.stripped);
    assert!(!staged_x86.extras[0].2.stripped);

    let mut abi_libs = BTreeMap::new();
    abi_libs.insert(AndroidAbi::Arm64V8a, staged_arm64.entries);
    abi_libs.insert(AndroidAbi::X86_64, staged_x86.entries);
    let dex_bytes = vec![("classes.dex".to_string(), b"dex-bytes-repeat-repeat".to_vec())];
    let base_apk = write_stored_zip(&[StoredEntry {
        name: "AndroidManifest.xml".to_string(),
        data: b"manifest-xml",
    }])
    .unwrap();

    // Default universal APK: STORED compression for both main and extra .so across all ABIs.
    let universal_entries = build_apk_zip_entries(
        &dex_bytes,
        &abi_libs,
        &[AndroidAbi::Arm64V8a, AndroidAbi::X86_64],
        ZipCompression::Stored,
    )
    .unwrap();
    let universal_apk = merge_apk_zip_with_compression(&base_apk, &universal_entries).unwrap();
    let summary = read_zip_entries(&universal_apk).unwrap();
    let names: Vec<&str> = summary.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "AndroidManifest.xml",
            "classes.dex",
            "lib/arm64-v8a/libdemo.so",
            "lib/arm64-v8a/libblood.so",
            "lib/x86_64/libdemo.so",
            "lib/x86_64/libblood.so",
        ]
    );
    for so in summary.iter().filter(|e| e.name.ends_with(".so")) {
        assert_eq!(so.compression_method, METHOD_STORED);
    }
    let packed_blood = read_zip_entry_data(&universal_apk, "lib/arm64-v8a/libblood.so").unwrap();
    assert!(packed_blood.starts_with(b"STRIPPED:"));

    // --compress-native-libs + --split-per-abi: DEFLATED compression, only requested ABI in each split APK.
    let split_entries = build_apk_zip_entries(
        &dex_bytes,
        &abi_libs,
        &[AndroidAbi::Arm64V8a],
        ZipCompression::DeflateLevel9,
    )
    .unwrap();
    let split_apk = merge_apk_zip_with_compression(&base_apk, &split_entries).unwrap();
    let split_summary = read_zip_entries(&split_apk).unwrap();
    let split_names: Vec<&str> = split_summary.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        split_names,
        vec![
            "AndroidManifest.xml",
            "classes.dex",
            "lib/arm64-v8a/libdemo.so",
            "lib/arm64-v8a/libblood.so",
        ]
    );
    for so in split_summary.iter().filter(|e| e.name.ends_with(".so")) {
        assert_eq!(so.compression_method, METHOD_DEFLATED);
    }
}

#[test]
fn dry_run_plan_prints_jni_libs_only_when_configured() {
    let tmp = TempDir::new("dry-run");
    let sdk = tmp.path().join("sdk");
    let ndk = sdk.join("ndk/27.0.0");
    let kotlin = tmp.path().join("kotlin");
    write_file(&sdk.join("platforms/android-35/android.jar"), b"stub");
    for tool in ["aapt2", "d8", "zipalign", "apksigner"] {
        write_file(&sdk.join("build-tools/35.0.0").join(tool), b"stub");
    }
    let ndk_bin = ndk.join("toolchains/llvm/prebuilt/linux-x86_64/bin");
    for tool in ["llvm-ar", "llvm-nm", "llvm-readelf", "llvm-strip"] {
        write_file(&ndk_bin.join(tool), b"stub");
    }
    write_file(&kotlin.join("bin/kotlinc"), b"stub");
    write_file(&kotlin.join("lib/kotlin-stdlib.jar"), b"stub");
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
    write_file(
        &app.join("Cargo.toml"),
        b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    let apks = plan_apk_outputs(
        "demo",
        &[AndroidAbi::Arm64V8a],
        false,
        &tmp.path().join("work"),
        &tmp.path().join("out"),
    );
    let signing = SigningConfig::Debug {
        keystore: tmp.path().join("debug.keystore"),
    };

    let cfg_none =
        resolve_android_config_with_env(&AndroidBuildArgs::default(), &app, &SigningEnv::default())
            .unwrap();
    let plan_none = format_dry_run_plan(
        &cfg_none,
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
    assert!(!plan_none.contains("jni_libs:"));

    let cfg_with = resolve_android_config_with_env(
        &AndroidBuildArgs {
            jni_libs: vec![PathBuf::from("vendor/jniLibs")],
            ..AndroidBuildArgs::default()
        },
        &app,
        &SigningEnv::default(),
    )
    .unwrap();
    let plan_with = format_dry_run_plan(
        &cfg_with,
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
    assert!(plan_with.contains("jni_libs:"));
    assert!(plan_with.contains("vendor/jniLibs"));
}
