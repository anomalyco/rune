#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    TempUninstallerEntry, copy_regular_file_exclusive, parse_temp_uninstaller_entry,
    remove_temp_helper_dir, stage_uninstall_helper, sweep_dead_temp_uninstallers_in,
    validate_plain_filename,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-uninstall-temp-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn stage_uninstall_helper_creates_private_random_dir_and_preserves_companion_dll_name() {
    let sb = ScratchDir::new("stage");
    let fake_temp = sb.path().join("temp");
    let install_root = sb.path().join("install");
    fs::create_dir_all(&fake_temp).unwrap();
    fs::create_dir_all(&install_root).unwrap();

    let src_exe = install_root.join("my-app.exe");
    let src_dll = install_root.join("app_core.dll");
    fs::write(&src_exe, b"MZ-app-binary").unwrap();
    fs::write(&src_dll, b"MZ-companion-core-dll").unwrap();

    // 1. Separate companion DLL name (`app_core.dll`) must keep its exact validated name inside
    //    a freshly created private directory rather than being renamed to `rune-uninstall-<pid>.dll`.
    let (staged_a, mut guard_a) = stage_uninstall_helper(
        &fake_temp,
        4242,
        &src_exe,
        "my-app.exe",
        &install_root,
        Some("app_core.dll"),
    )
    .expect("stage helper with app_core.dll");

    assert_eq!(staged_a.dir.parent(), Some(fake_temp.as_path()));
    assert_ne!(staged_a.dir, fake_temp);
    let dir_name_a = staged_a.dir.file_name().unwrap().to_str().unwrap();
    assert_eq!(
        parse_temp_uninstaller_entry(dir_name_a),
        Some(TempUninstallerEntry::Dir { pid: 4242 })
    );
    assert_eq!(staged_a.exe, staged_a.dir.join("my-app.exe"));
    assert_eq!(
        staged_a.companion_dll.as_deref(),
        Some(staged_a.dir.join("app_core.dll").as_path())
    );
    assert_eq!(fs::read(&staged_a.exe).unwrap(), b"MZ-app-binary");
    assert_eq!(
        fs::read(staged_a.companion_dll.as_ref().unwrap()).unwrap(),
        b"MZ-companion-core-dll"
    );
    assert!(!fake_temp.join("rune-uninstall-4242.exe").exists());
    assert!(!staged_a.dir.join("my-app.dll").exists());

    // 2. A second staging call with the same PID gets a distinct unpredictable directory.
    let (staged_b, guard_b) = stage_uninstall_helper(
        &fake_temp,
        4242,
        &src_exe,
        "my-app.exe",
        &install_root,
        Some("app_core.dll"),
    )
    .expect("second stage helper");
    assert_ne!(staged_a.dir, staged_b.dir);

    // Dropping an undisarmed guard cleans up the private directory automatically.
    let dir_b = staged_b.dir.clone();
    drop(guard_b);
    assert!(!dir_b.exists(), "undisarmed guard must clean up staged dir");

    // Disarming keeps the staged directory alive for the detached helper process.
    guard_a.disarm();
    drop(guard_a);
    assert!(staged_a.exe.is_file());

    // 3. Thin-launcher matching basename (`my-app.exe` + `my-app.dll`) preserves both names so
    //    `current_exe().with_extension("dll")` resolves to the staged companion DLL too.
    let thin_dll = install_root.join("my-app.dll");
    fs::write(&thin_dll, b"MZ-thin-dll").unwrap();
    let (staged_thin, guard_thin) = stage_uninstall_helper(
        &fake_temp,
        4242,
        &src_exe,
        "my-app.exe",
        &install_root,
        Some("my-app.dll"),
    )
    .expect("stage thin launcher helper");
    assert_eq!(
        staged_thin.exe.with_extension("dll"),
        staged_thin.companion_dll.clone().unwrap()
    );
    assert_eq!(
        fs::read(staged_thin.companion_dll.as_ref().unwrap()).unwrap(),
        b"MZ-thin-dll"
    );
    drop(guard_thin);

    // 4. Optional companion_dll absent on disk succeeds with `companion_dll: None`.
    let (staged_missing, guard_missing) = stage_uninstall_helper(
        &fake_temp,
        4242,
        &src_exe,
        "my-app.exe",
        &install_root,
        Some("optional_absent.dll"),
    )
    .expect("absent optional companion dll succeeds");
    assert_eq!(staged_missing.companion_dll, None);
    assert!(staged_missing.exe.is_file());

    // 5. Exclusive copy refuses to overwrite an existing destination file (`create_new(true)`).
    let err = copy_regular_file_exclusive(&src_exe, &staged_missing.exe).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    drop(guard_missing);
}

#[test]
fn stage_uninstall_helper_rejects_invalid_names_collisions_and_symlinks_without_leaking() {
    let sb = ScratchDir::new("reject");
    let fake_temp = sb.path().join("temp");
    let install_root = sb.path().join("install");
    fs::create_dir_all(&fake_temp).unwrap();
    fs::create_dir_all(&install_root).unwrap();

    let src_exe = install_root.join("acme.exe");
    fs::write(&src_exe, b"MZ-acme").unwrap();

    // Traversal or collision in companion_dll fails before creating any temp directory.
    assert!(
        stage_uninstall_helper(
            &fake_temp,
            100,
            &src_exe,
            "acme.exe",
            &install_root,
            Some(r"..\escape.dll"),
        )
        .is_err()
    );
    assert!(
        stage_uninstall_helper(
            &fake_temp,
            100,
            &src_exe,
            "acme.exe",
            &install_root,
            Some("ACME.EXE"),
        )
        .is_err()
    );
    assert_eq!(fs::read_dir(&fake_temp).unwrap().count(), 0);

    // Directory at companion_dll path fails closed and cleans up the newly created temp dir.
    fs::create_dir_all(install_root.join("dir_as.dll")).unwrap();
    assert!(
        stage_uninstall_helper(
            &fake_temp,
            100,
            &src_exe,
            "acme.exe",
            &install_root,
            Some("dir_as.dll"),
        )
        .is_err()
    );
    assert_eq!(
        fs::read_dir(&fake_temp).unwrap().count(),
        0,
        "failed staging must clean up its private temp dir"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = sb.path().join("outside.dll");
        fs::write(&outside, b"secret-outside").unwrap();
        let link_dll = install_root.join("linked.dll");
        symlink(&outside, &link_dll).unwrap();

        let err = stage_uninstall_helper(
            &fake_temp,
            100,
            &src_exe,
            "acme.exe",
            &install_root,
            Some("linked.dll"),
        )
        .unwrap_err();
        assert!(
            err.contains("non-regular or reparse"),
            "expected symlink refusal, got: {err}"
        );
        assert_eq!(
            fs::read_dir(&fake_temp).unwrap().count(),
            0,
            "symlink refusal must not leak temp dir"
        );

        let link_exe = install_root.join("linked.exe");
        symlink(&src_exe, &link_exe).unwrap();
        assert!(
            stage_uninstall_helper(
                &fake_temp,
                100,
                &link_exe,
                "acme.exe",
                &install_root,
                None,
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(&fake_temp).unwrap().count(), 0);
    }
}

#[test]
fn parse_temp_uninstaller_entry_and_validate_plain_filename_edges() {
    assert_eq!(
        parse_temp_uninstaller_entry("rune-uninstall-1234-0123456789abcdef0123456789abcdef"),
        Some(TempUninstallerEntry::Dir { pid: 1234 })
    );
    assert_eq!(
        parse_temp_uninstaller_entry("RUNE-UNINSTALL-9-0123456789ABCDEF"),
        Some(TempUninstallerEntry::Dir { pid: 9 })
    );
    assert_eq!(
        parse_temp_uninstaller_entry("rune-uninstall-55.exe"),
        Some(TempUninstallerEntry::LegacyFile { pid: 55 })
    );
    assert_eq!(
        parse_temp_uninstaller_entry("rune-uninstall-55.DLL"),
        Some(TempUninstallerEntry::LegacyFile { pid: 55 })
    );

    for bad in [
        "rune-uninstall-0.exe",
        "rune-uninstall-0-0123456789abcdef",
        "rune-uninstall-55-short",
        "rune-uninstall-55-0123456789abcdef-extra",
        "rune-uninstall-55-zzzzzzzzzzzzzzzz",
        "rune-uninstall-abc.exe",
        "other-55.exe",
    ] {
        assert_eq!(parse_temp_uninstaller_entry(bad), None, "bad={bad:?}");
    }

    assert!(validate_plain_filename("dll", "app_core.dll").is_ok());
    for bad in ["", ".", "..", "a/b.dll", r"a\b.dll", "a:b.dll", "a.dll ", "a.dll."] {
        assert!(validate_plain_filename("dll", bad).is_err(), "bad={bad:?}");
    }
}

#[test]
fn sweep_removes_dead_dirs_and_legacy_files_and_refuses_symlinks_and_active_helpers() {
    let sb = ScratchDir::new("sweep");
    let fake_temp = sb.path().join("temp");
    let victim_dir = sb.path().join("victim-dir");
    let victim_file = sb.path().join("victim.txt");
    fs::create_dir_all(&fake_temp).unwrap();
    fs::create_dir_all(&victim_dir).unwrap();
    fs::write(victim_dir.join("keep.txt"), b"victim-dir-data").unwrap();
    fs::write(&victim_file, b"victim-file-data").unwrap();

    let self_pid = 9001u32;
    let dead_pid = 4242u32;
    let dead_sym_pid = 4243u32;
    let live_pid = 7777u32;

    // 1. Dead private helper dir (should be removed).
    let dead_dir = fake_temp.join("rune-uninstall-4242-0123456789abcdef0123456789abcdef");
    fs::create_dir(&dead_dir).unwrap();
    fs::write(dead_dir.join("my-app.exe"), b"MZ").unwrap();
    fs::write(dead_dir.join("app_core.dll"), b"DLL").unwrap();

    // 2. Dead legacy flat files (should be removed).
    let dead_legacy_exe = fake_temp.join("rune-uninstall-4242.exe");
    let dead_legacy_dll = fake_temp.join("rune-uninstall-4242.DLL");
    fs::write(&dead_legacy_exe, b"MZ").unwrap();
    fs::write(&dead_legacy_dll, b"DLL").unwrap();

    // 3. Own currently running helper dir (spawning pid is dead, but listed in skip_paths -> keep).
    let own_dir = fake_temp.join("rune-uninstall-4242-fedcba9876543210fedcba9876543210");
    fs::create_dir(&own_dir).unwrap();
    fs::write(own_dir.join("my-app.exe"), b"MZ").unwrap();

    // 4. Another concurrent live helper dir whose spawning pid exited (`entry_idle == false` -> keep).
    let busy_dir = fake_temp.join("rune-uninstall-4242-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    fs::create_dir(&busy_dir).unwrap();
    fs::write(busy_dir.join("my-app.exe"), b"MZ").unwrap();

    // 5. Live-PID helper dir and self-PID legacy file (keep).
    let live_dir = fake_temp.join("rune-uninstall-7777-11111111111111111111111111111111");
    fs::create_dir(&live_dir).unwrap();
    fs::write(live_dir.join("my-app.exe"), b"MZ").unwrap();
    let self_legacy = fake_temp.join("rune-uninstall-9001.exe");
    fs::write(&self_legacy, b"MZ").unwrap();

    // 6. Regular dir with unexpected nested subdirectory (must fail closed and stay untouched).
    let nested_dir = fake_temp.join("rune-uninstall-4242-22222222222222222222222222222222");
    fs::create_dir_all(nested_dir.join("unexpected-sub")).unwrap();
    fs::write(nested_dir.join("my-app.exe"), b"MZ").unwrap();
    fs::write(nested_dir.join("unexpected-sub").join("keep.txt"), b"keep").unwrap();

    // 7. Unrelated file in temp (keep).
    let unrelated = fake_temp.join("unrelated.txt");
    fs::write(&unrelated, b"keep").unwrap();

    #[cfg(unix)]
    let (sym_dir, sym_legacy_file, nested_sym_dir) = {
        use std::os::unix::fs::symlink;

        let sym_dir = fake_temp.join("rune-uninstall-4242-33333333333333333333333333333333");
        symlink(&victim_dir, &sym_dir).unwrap();

        // Distinct dead PID avoids colliding with `rune-uninstall-4242.DLL` on case-insensitive APFS.
        let sym_legacy_file = fake_temp.join("rune-uninstall-4243.dll");
        symlink(&victim_file, &sym_legacy_file).unwrap();

        let nested_sym_dir =
            fake_temp.join("rune-uninstall-4242-44444444444444444444444444444444");
        fs::create_dir(&nested_sym_dir).unwrap();
        fs::write(nested_sym_dir.join("my-app.exe"), b"MZ").unwrap();
        symlink(&victim_file, nested_sym_dir.join("app_core.dll")).unwrap();

        (sym_dir, sym_legacy_file, nested_sym_dir)
    };

    sweep_dead_temp_uninstallers_in(
        &fake_temp,
        self_pid,
        &[own_dir.as_path()],
        &|pid| (pid == dead_pid || pid == dead_sym_pid) && pid != live_pid,
        &|path, _is_dir| path != busy_dir,
    );

    assert!(!dead_dir.exists(), "dead private helper dir must be swept");
    assert!(!dead_legacy_exe.exists(), "dead legacy .exe must be swept");
    assert!(!dead_legacy_dll.exists(), "dead legacy .DLL must be swept");

    assert!(own_dir.join("my-app.exe").is_file(), "own helper dir must stay");
    assert!(busy_dir.join("my-app.exe").is_file(), "active helper dir must stay");
    assert!(live_dir.join("my-app.exe").is_file(), "live-PID dir must stay");
    assert!(self_legacy.is_file(), "self-PID legacy file must stay");
    assert!(
        nested_dir.join("unexpected-sub").join("keep.txt").is_file(),
        "dir containing unexpected subdir must be refused untouched"
    );
    assert!(
        nested_dir.join("my-app.exe").is_file(),
        "no child should be deleted when dir validation fails"
    );
    assert!(!remove_temp_helper_dir(&nested_dir));
    assert!(unrelated.is_file());

    #[cfg(unix)]
    {
        assert!(
            fs::symlink_metadata(&sym_dir).is_ok(),
            "symlinked temp dir must not be removed"
        );
        assert!(victim_dir.join("keep.txt").is_file());
        assert!(
            fs::symlink_metadata(&sym_legacy_file).is_ok(),
            "symlinked legacy file must not be removed"
        );
        assert!(victim_file.is_file());
        assert!(
            fs::symlink_metadata(nested_sym_dir.join("app_core.dll")).is_ok(),
            "dir containing nested symlink must not be touched"
        );
        assert!(nested_sym_dir.join("my-app.exe").is_file());
        assert!(!remove_temp_helper_dir(&sym_dir));
        assert!(!remove_temp_helper_dir(&nested_sym_dir));
    }
}
