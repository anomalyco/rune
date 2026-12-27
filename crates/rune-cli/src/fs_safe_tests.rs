use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use crate::android::dex::collect_dex_files;
#[cfg(unix)]
use crate::android::pipeline::{bundle_dir_to_jar, resolve_active_res_dir_path};
use crate::android::pipeline::{collect_all_files, dir_contains_any_file};
use crate::android::plan::collect_source_files;
use crate::bundle::windows::sign::collect_win_dir_sign_targets;
use crate::dev::cdylib::probe_cc_linker_flag;
#[cfg(unix)]
use crate::dev::fingerprint::clear_manifest_fingerprints;
use crate::fs_safe::{MAX_WALK_DEPTH, PrivateTempDir};

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn build_deep_dirs(root: &Path, levels: usize) -> PathBuf {
    let mut cur = root.to_path_buf();
    fs::create_dir_all(&cur).unwrap();
    for i in 0..levels {
        cur.push(format!("d{i}"));
        fs::create_dir(&cur).unwrap();
    }
    cur
}

#[cfg(unix)]
fn build_symlink_dag(root: &Path, levels: usize, leaf_name: &str, leaf_bytes: &[u8]) -> PathBuf {
    use std::os::unix::fs::symlink;

    for lvl in 0..=levels {
        fs::create_dir_all(root.join(format!("d{lvl}"))).unwrap();
    }
    fs::write(root.join(format!("d{levels}")).join(leaf_name), leaf_bytes).unwrap();
    for lvl in 0..levels {
        let cur = root.join(format!("d{lvl}"));
        let nxt = root.join(format!("d{}", lvl + 1));
        symlink(&nxt, cur.join("a")).unwrap();
        symlink(&nxt, cur.join("b")).unwrap();
    }
    root.join("d0")
}

#[cfg(unix)]
#[test]
fn clear_manifest_fingerprints_skips_symlinks_and_preserves_external_dirs() {
    use std::os::unix::fs::symlink;

    let tmp = PrivateTempDir::new("rune-fp-test").unwrap();
    let root = tmp.path();

    // External victim files/directories that must never be modified or deleted.
    let victim = root.join("victim");
    let victim_fp_dir = victim.join("fingerprint");
    let victim_fp_inner = victim_fp_dir.join("important.txt");
    write_file(&victim_fp_inner, b"must not be deleted");

    let victim_fp_file = root.join("victim-fp-file.txt");
    write_file(&victim_fp_file, b"keep file");

    let victim_legacy = root.join("victim-legacy");
    let victim_legacy_file = victim_legacy.join("keep.txt");
    write_file(&victim_legacy_file, b"keep legacy");

    let target = root.join("target");
    let profile = target.join("debug");
    let build = profile.join("build");
    let legacy = profile.join(".fingerprint");
    fs::create_dir_all(build.join("demo-app")).unwrap();
    fs::create_dir_all(&legacy).unwrap();

    // Symlink hazards at every level: hash dir, pkg dir, fingerprint dir, fingerprint file, legacy dir.
    symlink(&victim, build.join("demo-app/deadbeef")).unwrap();
    symlink(&victim, build.join("rune-core")).unwrap();
    fs::create_dir_all(build.join("demo-app/cafebabe")).unwrap();
    symlink(&victim_fp_dir, build.join("demo-app/cafebabe/fingerprint")).unwrap();
    fs::create_dir_all(build.join("demo-app/feedface")).unwrap();
    symlink(&victim_fp_file, build.join("demo-app/feedface/fingerprint")).unwrap();
    symlink(&victim_legacy, legacy.join("demo-app-1234abcd")).unwrap();

    // Real fingerprints that must still be cleared.
    let real_build_dir_fp = build.join("demo-app/11111111/fingerprint");
    write_file(&real_build_dir_fp.join("entry"), b"dir-fp");
    let real_build_file_fp = build.join("demo-app/22222222/fingerprint");
    write_file(&real_build_file_fp, b"file-fp");
    let real_legacy_fp = legacy.join("demo-app-33333333");
    write_file(&real_legacy_fp.join("lib-demo_app"), b"legacy-fp");

    // Build-script unit and third-party crate must remain untouched.
    let script_fp = build.join("demo-app/44444444/fingerprint");
    write_file(&script_fp.join("entry"), b"script-fp");
    fs::create_dir_all(build.join("demo-app/44444444/run")).unwrap();
    let third_party_fp = build.join("serde/55555555/fingerprint");
    write_file(&third_party_fp.join("entry"), b"third-party");

    let removed = clear_manifest_fingerprints(&target, "debug", "demo-app");
    assert_eq!(removed, 3, "only the 3 real app fingerprints must be removed");

    assert!(victim_fp_inner.is_file(), "external victim/fingerprint must stay intact");
    assert!(victim_fp_file.is_file(), "external symlinked fingerprint file must stay intact");
    assert!(victim_legacy_file.is_file(), "external legacy symlink target must stay intact");
    assert!(!real_build_dir_fp.exists(), "real build-dir fingerprint dir must be removed");
    assert!(!real_build_file_fp.exists(), "real build-dir fingerprint file must be removed");
    assert!(!real_legacy_fp.exists(), "real legacy fingerprint dir must be removed");
    assert!(script_fp.exists(), "build-script execution unit must stay cached");
    assert!(third_party_fp.exists(), "third-party fingerprint must stay cached");

    // Also verify symlinked top-level `build` / `.fingerprint` / `<profile>` directories are skipped.
    let sym_target = root.join("sym-target");
    let sym_profile = sym_target.join("debug");
    fs::create_dir_all(&sym_profile).unwrap();
    let victim_build = root.join("victim-build");
    let victim_build_fp = victim_build.join("demo-app/aaaa/fingerprint");
    write_file(&victim_build_fp.join("x"), b"keep");
    symlink(&victim_build, sym_profile.join("build")).unwrap();
    let victim_legacy_root = root.join("victim-legacy-root");
    let victim_legacy_entry = victim_legacy_root.join("demo_app-0123456789abcdef");
    write_file(&victim_legacy_entry.join("dep-lib"), b"keep");
    symlink(&victim_legacy_root, sym_profile.join(".fingerprint")).unwrap();
    assert_eq!(clear_manifest_fingerprints(&sym_target, "debug", "demo-app"), 0);
    assert!(victim_build_fp.exists());
    assert!(victim_legacy_entry.exists());

    let victim_profile = root.join("victim-profile");
    let victim_profile_fp = victim_profile.join("build/demo-app/bbbb/fingerprint");
    write_file(&victim_profile_fp.join("x"), b"keep");
    symlink(&victim_profile, sym_target.join("release")).unwrap();
    assert_eq!(clear_manifest_fingerprints(&sym_target, "release", "demo-app"), 0);
    assert!(victim_profile_fp.exists());
}

#[cfg(unix)]
#[test]
fn android_walkers_reject_symlinks_dags_and_preserve_regular_files() {
    use std::os::unix::fs::symlink;

    let tmp = PrivateTempDir::new("rune-android-walk").unwrap();
    let root = tmp.path();

    let secret_kt = root.join("outside/Escaped.kt");
    write_file(&secret_kt, b"class Escaped");

    // 1. collect_source_files rejects external symlink file.
    let kt_escape = root.join("kt-escape");
    write_file(&kt_escape.join("Main.kt"), b"class Main");
    symlink(&secret_kt, kt_escape.join("Escaped.kt")).unwrap();
    let err = collect_source_files(&kt_escape, &[]).unwrap_err();
    assert!(
        err.message.contains("symlink"),
        "expected symlink rejection, got: {}",
        err.message
    );

    // 2. collect_source_files rejects 10-level branching symlink DAG immediately.
    let dag_start = build_symlink_dag(&root.join("dag-kt"), 10, "Leaf.kt", b"class Leaf");
    let err = collect_source_files(&dag_start, &[]).unwrap_err();
    assert!(
        err.message.contains("symlink"),
        "expected DAG symlink rejection, got: {}",
        err.message
    );

    // 3. Regular directory + single regular extra source file + symlinked user roots still work.
    let kt_good = root.join("kt-good");
    write_file(&kt_good.join("sub/RuneActivity.kt"), b"class RuneActivity");
    let extra_file = root.join("SingleExtra.java");
    write_file(&extra_file, b"class SingleExtra {}");
    let (kts, javas) = collect_source_files(&kt_good, std::slice::from_ref(&extra_file)).unwrap();
    assert_eq!(kts, vec![kt_good.join("sub/RuneActivity.kt")]);
    assert_eq!(javas, vec![extra_file.clone()]);

    let kt_root_link = root.join("kt-root-link");
    symlink(&kt_good, &kt_root_link).unwrap();
    let extra_file_link = root.join("LinkedExtra.java");
    symlink(&extra_file, &extra_file_link).unwrap();
    let (link_kts, link_javas) =
        collect_source_files(&kt_root_link, std::slice::from_ref(&extra_file_link)).unwrap();
    assert_eq!(link_kts, vec![kt_root_link.join("sub/RuneActivity.kt")]);
    assert_eq!(link_javas, vec![extra_file_link]);

    // 4. dir_contains_any_file rejects symlinks and DAGs, and handles regular files/empty dirs
    //    as well as a symlinked root directory.
    let empty_res = root.join("res-empty/values");
    fs::create_dir_all(&empty_res).unwrap();
    assert!(!dir_contains_any_file(&root.join("res-empty")).unwrap());

    let res_sym = root.join("res-sym");
    fs::create_dir_all(&res_sym).unwrap();
    symlink(&secret_kt, res_sym.join("leak.xml")).unwrap();
    assert!(dir_contains_any_file(&res_sym).unwrap_err().message.contains("symlink"));

    // A regular file sorting before a symlink must not short-circuit validation, and explicit
    // resource directories must still be validated before invoking aapt2.
    let res_mixed = root.join("res-mixed");
    write_file(&res_mixed.join("values/a.xml"), b"<resources/>");
    symlink(&secret_kt, res_mixed.join("values/z_leak.xml")).unwrap();
    assert!(dir_contains_any_file(&res_mixed).unwrap_err().message.contains("symlink"));
    for explicit in [false, true] {
        assert!(
            resolve_active_res_dir_path(Some(&res_mixed), explicit)
                .unwrap_err()
                .message
                .contains("symlink")
        );
    }
    assert_eq!(
        resolve_active_res_dir_path(Some(&root.join("res-empty")), false).unwrap(),
        None
    );
    assert_eq!(
        resolve_active_res_dir_path(Some(&root.join("res-empty")), true).unwrap(),
        Some(root.join("res-empty"))
    );

    let dag_res = build_symlink_dag(&root.join("dag-res"), 10, "strings.xml", b"<resources/>");
    assert!(dir_contains_any_file(&dag_res).unwrap_err().message.contains("symlink"));

    let res_real = root.join("res-real");
    write_file(&res_real.join("values/strings.xml"), b"<resources/>");
    assert!(dir_contains_any_file(&res_real).unwrap());
    let res_root_link = root.join("res-root-link");
    symlink(&res_real, &res_root_link).unwrap();
    assert!(dir_contains_any_file(&res_root_link).unwrap());

    // 5. collect_all_files / bundle_dir_to_jar reject symlinks & DAGs, and bundle regular files.
    let classes_sym = root.join("classes-sym");
    write_file(&classes_sym.join("A.class"), b"cafe");
    symlink(&secret_kt, classes_sym.join("Leak.class")).unwrap();
    let mut collected = Vec::new();
    assert!(
        collect_all_files(&classes_sym, &mut collected)
            .unwrap_err()
            .message
            .contains("symlink")
    );
    assert!(
        bundle_dir_to_jar(&classes_sym, &root.join("bad.jar"))
            .unwrap_err()
            .message
            .contains("symlink")
    );

    let dag_cls = build_symlink_dag(&root.join("dag-cls"), 10, "Leaf.class", b"cafe");
    assert!(
        bundle_dir_to_jar(&dag_cls, &root.join("dag.jar"))
            .unwrap_err()
            .message
            .contains("symlink")
    );

    let classes_good = root.join("classes-good");
    write_file(&classes_good.join("dev/rune/Main.class"), b"cafebabe");
    let good_jar = root.join("good.jar");
    bundle_dir_to_jar(&classes_good, &good_jar).unwrap();
    assert!(good_jar.is_file());

    // 6. collect_dex_files rejects symlinked classes.dex.
    let dex_dir = root.join("dex-sym");
    fs::create_dir_all(&dex_dir).unwrap();
    symlink(&secret_kt, dex_dir.join("classes.dex")).unwrap();
    assert!(
        collect_dex_files(&dex_dir, "d8")
            .unwrap_err()
            .message
            .contains("symlink")
    );
}

#[cfg(unix)]
#[test]
fn windows_sign_targets_reject_symlinks_and_dags_and_keep_regular_order() {
    use std::os::unix::fs::symlink;

    let tmp = PrivateTempDir::new("rune-win-sign").unwrap();
    let root = tmp.path();

    let outside_dll = root.join("outside/ext.dll");
    write_file(&outside_dll, b"MZ");
    let outside_exe = root.join("outside/ext.exe");
    write_file(&outside_exe, b"MZ");

    // Symlinked primary exe is rejected.
    let sym_exe_dir = root.join("sym-exe");
    fs::create_dir_all(&sym_exe_dir).unwrap();
    symlink(&outside_exe, sym_exe_dir.join("app.exe")).unwrap();
    assert!(
        collect_win_dir_sign_targets(&sym_exe_dir, "app.exe")
            .unwrap_err()
            .message
            .contains("symlink")
    );

    // Symlinked DLL is rejected.
    let sym_dll_dir = root.join("sym-dll");
    write_file(&sym_dll_dir.join("app.exe"), b"MZ");
    symlink(&outside_dll, sym_dll_dir.join("evil.dll")).unwrap();
    assert!(
        collect_win_dir_sign_targets(&sym_dll_dir, "app.exe")
            .unwrap_err()
            .message
            .contains("symlink")
    );

    // 10-level branching symlink DAG is rejected.
    let dag_dir = build_symlink_dag(&root.join("dag-dll"), 10, "leaf.dll", b"MZ");
    assert!(
        collect_win_dir_sign_targets(&dag_dir, "app.exe")
            .unwrap_err()
            .message
            .contains("symlink")
    );

    // Regular layout keeps primary exe first followed by sorted nested DLLs.
    let good = root.join("good");
    write_file(&good.join("app.exe"), b"MZ");
    write_file(&good.join("b.DLL"), b"MZ");
    write_file(&good.join("sub/a.dll"), b"MZ");
    write_file(&good.join("readme.txt"), b"ok");
    let targets = collect_win_dir_sign_targets(&good, "app.exe").unwrap();
    assert_eq!(
        targets,
        vec![
            good.join("app.exe"),
            good.join("b.DLL"),
            good.join("sub/a.dll"),
        ]
    );
}

#[test]
fn iterative_walkers_enforce_max_walk_depth_without_stack_overflow() {
    let tmp = PrivateTempDir::new("rune-depth-cap").unwrap();
    let deep_root = tmp.path().join("deep");
    let leaf_dir = build_deep_dirs(&deep_root, MAX_WALK_DEPTH + 2);
    write_file(&leaf_dir.join("Deep.kt"), b"class Deep");
    write_file(&leaf_dir.join("deep.dll"), b"MZ");

    assert!(
        collect_source_files(&deep_root, &[])
            .unwrap_err()
            .message
            .contains("maximum depth")
    );
    assert!(
        dir_contains_any_file(&deep_root)
            .unwrap_err()
            .message
            .contains("maximum depth")
    );
    let mut files = Vec::new();
    assert!(
        collect_all_files(&deep_root, &mut files)
            .unwrap_err()
            .message
            .contains("maximum depth")
    );
    assert!(
        collect_win_dir_sign_targets(&deep_root, "app.exe")
            .unwrap_err()
            .message
            .contains("maximum depth")
    );
}

#[test]
fn private_temp_dir_and_cc_linker_probe_never_touch_predictable_tmp_paths() {
    let a = PrivateTempDir::new("rune-priv-test").unwrap();
    let b = PrivateTempDir::new("rune-priv-test").unwrap();
    assert_ne!(a.path(), b.path());
    assert!(a.path().is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(a.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "private temp dir must be mode 0o700 on Unix");
    }

    let dropped_path = a.path().to_path_buf();
    drop(a);
    assert!(!dropped_path.exists(), "PrivateTempDir must remove itself on drop");

    // Pre-create the old predictable `/tmp/rune-cc-linker-probe-<pid>-<seq>.so` paths and verify
    // `probe_cc_linker_flag` neither overwrites nor unlinks them.
    struct CleanupPaths(Vec<PathBuf>);
    impl Drop for CleanupPaths {
        fn drop(&mut self) {
            for p in &self.0 {
                fs::remove_file(p).ok();
            }
        }
    }

    let pid = std::process::id();
    let mut sentinels = CleanupPaths(Vec::new());
    for seq in 0..4u64 {
        let p = std::env::temp_dir().join(format!("rune-cc-linker-probe-{pid}-{seq}.so"));
        fs::write(&p, b"sentinel-must-survive").unwrap();
        sentinels.0.push(p);
    }

    let supported = probe_cc_linker_flag("-fuse-ld=nonexistent-rune-test-linker");
    assert!(!supported);

    for p in &sentinels.0 {
        assert_eq!(
            fs::read(p).expect("predictable /tmp sentinel must not be unlinked"),
            b"sentinel-must-survive",
            "predictable /tmp sentinel must not be overwritten"
        );
    }
}
