use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::win_reg::CURRENT_USER;

use crate::trust::WindowsPublisherPolicy;
use crate::win_install::adopt::{
    AdoptOutcome, ForeignInstall, adopt_in, cleanup_adopted_leftovers_after_update,
};
use crate::win_install::cli::UninstallCliOptions;
use crate::win_install::receipt::{self, AdoptedInstall, RECEIPT};
use crate::win_install::{InstallTargets, ProductSpec, has_receipt, registry, same_path, shortcut};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct Sandbox {
    dir: PathBuf,
    reg_root: String,
    targets: InstallTargets,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("rune-update-adopt-{tag}-{pid}-{seq}"));
        fs::remove_dir_all(&dir).ok();
        let start = dir.join("StartMenu");
        let desktop = dir.join("Desktop");
        let pins = dir.join("TaskBar");
        fs::create_dir_all(&start).unwrap();
        fs::create_dir_all(&desktop).unwrap();
        fs::create_dir_all(&pins).unwrap();

        let reg_root = format!(r"Software\RuneUpdateTest\Adopt-{tag}-{pid}-{seq}");
        CURRENT_USER.remove_tree(&reg_root).ok();
        let targets = InstallTargets {
            uninstall_key: format!(r"{reg_root}\Uninstall"),
            classes_key: format!(r"{reg_root}\Classes"),
            start_menu_dir: Some(start),
            desktop_dir: Some(desktop),
            taskbar_pins_dir: Some(pins),
            notify_shell: false,
            clear_toast_history: false,
        };
        Self {
            dir,
            reg_root,
            targets,
        }
    }

    fn write_foreign_entry(&self, key_name: &str, install_location: &Path, display_name: &str) {
        let key = CURRENT_USER
            .create(&format!(r"{}\{key_name}", self.targets.uninstall_key))
            .unwrap();
        key.set_string("DisplayName", display_name).unwrap();
        key.set_string("InstallLocation", &install_location.to_string_lossy())
            .unwrap();
        key.set_string(
            "UninstallString",
            &format!("\"{}\" --uninstall", install_location.join("Update.exe").display()),
        )
        .unwrap();
    }

    fn make_velopack_layout(&self, folder: &str, exe_name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let parent = self.dir.join(folder);
        let current = parent.join("current");
        let packages = parent.join("packages");
        fs::create_dir_all(&current).unwrap();
        fs::create_dir_all(&packages).unwrap();
        let exe = current.join(exe_name);
        fs::write(&exe, b"MZ-app").unwrap();
        fs::write(parent.join("Update.exe"), b"MZ-update").unwrap();
        fs::write(packages.join("Example-1.0.0-full.nupkg"), b"PK").unwrap();
        (parent, current, exe)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        CURRENT_USER.remove_tree(&self.reg_root).ok();
        fs::remove_dir_all(&self.dir).ok();
    }
}

fn demo_spec() -> ProductSpec {
    ProductSpec::new("Example", "com.example.app", "Example.exe", "2.0.0")
        .with_app_artifact("example", "desktop")
}

fn velopack_candidate(key: &str) -> ForeignInstall {
    ForeignInstall {
        uninstall_key: key.to_owned(),
        app_subdir: "current".to_owned(),
        leftovers: vec!["Update.exe".to_owned(), "packages".to_owned()],
    }
}

#[test]
fn adopt_velopack_lifecycle_repairs_shortcuts_defers_leftovers_and_uninstalls_cleanly() {
    let sb = Sandbox::new("lifecycle");
    let spec = demo_spec();
    let (parent, current, exe) = sb.make_velopack_layout("ExampleApp", "Example.exe");
    let update_exe = parent.join("Update.exe");
    sb.write_foreign_entry("Example.App", &parent, "Example");

    let start_lnk = sb
        .targets
        .start_menu_dir
        .as_ref()
        .unwrap()
        .join("ExampleCo")
        .join("Example.lnk");
    shortcut::create(
        &start_lnk,
        &update_exe,
        "com.squirrel.Example.App",
        None,
        "Example",
        &parent,
    )
    .unwrap();
    shortcut::set_arguments_for_test(&start_lnk, "--processStart Example.exe").unwrap();

    let uninstall_lnk = sb
        .targets
        .start_menu_dir
        .as_ref()
        .unwrap()
        .join("Uninstall Example.lnk");
    shortcut::create(&uninstall_lnk, &update_exe, "", None, "Uninstall", &parent).unwrap();
    shortcut::set_arguments_for_test(&uninstall_lnk, "--uninstall").unwrap();

    let pin_lnk = sb
        .targets
        .taskbar_pins_dir
        .as_ref()
        .unwrap()
        .join("Example.lnk");
    shortcut::create(
        &pin_lnk,
        &update_exe,
        "com.squirrel.Example.App",
        None,
        "Example",
        &parent,
    )
    .unwrap();
    shortcut::set_arguments_for_test(&pin_lnk, "--processStart Example.exe").unwrap();

    let other_exe = sb.dir.join("Other").join("other.exe");
    fs::create_dir_all(other_exe.parent().unwrap()).unwrap();
    fs::write(&other_exe, b"MZ-other").unwrap();
    let other_lnk = sb.targets.desktop_dir.as_ref().unwrap().join("Other.lnk");
    shortcut::create(&other_lnk, &other_exe, "com.other.app", None, "Other", &sb.dir).unwrap();

    let outcome = adopt_in(
        &sb.targets,
        &spec,
        &exe,
        &[velopack_candidate("Example.App")],
        &WindowsPublisherPolicy::Disabled,
    )
    .expect("adopt succeeds");

    match outcome {
        AdoptOutcome::Adopted {
            uninstall_key,
            root,
            adopted_parent,
            repaired_shortcuts,
            preserved_app_user_model_ids,
        } => {
            assert_eq!(uninstall_key, "Example.App");
            assert!(same_path(&root, &current));
            assert!(adopted_parent.is_some_and(|p| same_path(&p, &parent)));
            assert_eq!(repaired_shortcuts, 2);
            assert_eq!(
                preserved_app_user_model_ids,
                vec!["com.squirrel.Example.App".to_owned()]
            );
        }
        other => panic!("expected Adopted, got {other:?}"),
    }

    assert!(has_receipt(&spec, &current));
    // Single Uninstall entry under `spec.app_id`, old key removed.
    assert!(
        registry::entry_root_under(&sb.targets.uninstall_key, &spec.app_id)
            .is_some_and(|loc| same_path(&loc, &current))
    );
    assert!(registry::entry_root_under(&sb.targets.uninstall_key, "Example.App").is_none());

    // Shortcuts retargeted, arguments cleared, AUMID preserved.
    for lnk in [&start_lnk, &pin_lnk] {
        assert!(shortcut::target_of(lnk).is_some_and(|t| same_path(&t, &exe)));
        assert_eq!(shortcut::arguments_of_for_test(lnk).as_deref(), Some(""));
        assert_eq!(
            shortcut::app_id_of_for_test(lnk).as_deref(),
            Some("com.squirrel.Example.App")
        );
    }
    // Uninstall shortcut and unrelated shortcut were left alone.
    assert!(shortcut::target_of(&uninstall_lnk).is_some_and(|t| same_path(&t, &update_exe)));
    assert!(shortcut::target_of(&other_lnk).is_some_and(|t| same_path(&t, &other_exe)));

    // Leftovers remain until after the first successful Rune update.
    assert!(update_exe.is_file());
    assert!(parent.join("packages").is_dir());

    // Re-running adopt is an idempotent no-op returning the preserved AUMID.
    let again = adopt_in(
        &sb.targets,
        &spec,
        &exe,
        &[velopack_candidate("Example.App")],
        &WindowsPublisherPolicy::Disabled,
    )
    .unwrap();
    assert_eq!(
        again,
        AdoptOutcome::AlreadyOwned {
            preserved_app_user_model_ids: vec!["com.squirrel.Example.App".to_owned()],
        }
    );

    // Post-update cleanup removes leftovers and retains `parent` in `install.json`.
    let removed = cleanup_adopted_leftovers_after_update(&current);
    assert_eq!(removed.len(), 2);
    assert!(!update_exe.exists());
    assert!(!parent.join("packages").exists());
    assert!(current.is_dir());
    let rec = receipt::read_receipt_adoption(&current).expect("adoption record retained");
    assert!(rec.leftovers.is_empty());
    assert!(rec.parent.is_some());
    assert!(!rec.pending);

    // Uninstall removes `current` and the now-empty `parent`.
    let opts = UninstallCliOptions {
        root: Some(current.clone()),
        quiet: true,
        purge: false,
    };
    crate::win_install::uninstall::run_uninstall(Some(spec.clone()), None, &opts, &sb.targets)
        .expect("uninstall succeeds");
    assert!(!current.exists());
    assert!(!parent.exists());
    assert!(registry::entry_root_under(&sb.targets.uninstall_key, &spec.app_id).is_none());
}

#[test]
fn adopt_uninstall_before_first_update_removes_leftovers_and_keeps_nonempty_parent() {
    let sb = Sandbox::new("uninstall-early");
    let spec = demo_spec();
    let (parent, current, exe) = sb.make_velopack_layout("ExampleApp", "Example.exe");
    let keep_file = parent.join("user-note.txt");
    fs::write(&keep_file, b"keep me").unwrap();
    sb.write_foreign_entry("Example.App", &parent, "Example");

    adopt_in(
        &sb.targets,
        &spec,
        &exe,
        &[velopack_candidate("Example.App")],
        &WindowsPublisherPolicy::Disabled,
    )
    .unwrap();

    let opts = UninstallCliOptions {
        root: Some(current.clone()),
        quiet: true,
        purge: false,
    };
    crate::win_install::uninstall::run_uninstall(Some(spec), None, &opts, &sb.targets).unwrap();
    assert!(!current.exists());
    assert!(!parent.join("Update.exe").exists());
    assert!(!parent.join("packages").exists());
    assert!(keep_file.is_file());
    assert!(parent.is_dir());
}

#[test]
fn adopt_resumes_pending_receipt_after_crash_and_skips_early_leftover_cleanup() {
    let sb = Sandbox::new("resume");
    let spec = demo_spec();
    let (parent, current, exe) = sb.make_velopack_layout("ExampleApp", "Example.exe");
    let update_exe = parent.join("Update.exe");
    sb.write_foreign_entry("Example.App", &parent, "Example");

    let lnk = sb.targets.desktop_dir.as_ref().unwrap().join("Example.lnk");
    shortcut::create(&lnk, &update_exe, "", None, "Example", &parent).unwrap();

    // Simulate a crash right after writing `install.json` with `pending: true`.
    let pending = AdoptedInstall {
        uninstall_key: "Example.App".to_owned(),
        parent: Some(parent.to_string_lossy().into_owned()),
        leftovers: vec!["Update.exe".to_owned(), "packages".to_owned()],
        pending: true,
        preserved_aumids: Vec::new(),
    };
    receipt::write_receipt_with_adoption(&spec, &current, Some(&pending)).unwrap();
    assert!(has_receipt(&spec, &current));

    // Pending adoption must not delete leftovers yet.
    assert!(cleanup_adopted_leftovers_after_update(&current).is_empty());
    assert!(update_exe.is_file());

    // Next `adopt_in` resumes even though `has_receipt` is already true.
    let outcome = adopt_in(
        &sb.targets,
        &spec,
        &exe,
        &[velopack_candidate("Example.App")],
        &WindowsPublisherPolicy::Disabled,
    )
    .unwrap();
    assert!(matches!(outcome, AdoptOutcome::Adopted { repaired_shortcuts: 1, .. }));
    assert!(registry::entry_root_under(&sb.targets.uninstall_key, "Example.App").is_none());
    assert!(
        registry::entry_root_under(&sb.targets.uninstall_key, &spec.app_id)
            .is_some_and(|loc| same_path(&loc, &current))
    );
    assert!(shortcut::target_of(&lnk).is_some_and(|t| same_path(&t, &exe)));
    assert_eq!(
        shortcut::app_id_of_for_test(&lnk).as_deref(),
        Some(spec.app_id.as_str())
    );
    assert!(!receipt::read_receipt_adoption(&current).unwrap().pending);
}

#[test]
fn adopt_same_uninstall_key_updates_in_place_without_deleting_entry() {
    let sb = Sandbox::new("same-key");
    let spec = demo_spec();
    let (parent, current, exe) = sb.make_velopack_layout("ExampleApp", "Example.exe");
    sb.write_foreign_entry(&spec.app_id, &parent, "Example");

    let outcome = adopt_in(
        &sb.targets,
        &spec,
        &exe,
        &[velopack_candidate(&spec.app_id)],
        &WindowsPublisherPolicy::Disabled,
    )
    .unwrap();
    assert!(matches!(outcome, AdoptOutcome::Adopted { .. }));
    assert!(
        registry::entry_root_under(&sb.targets.uninstall_key, &spec.app_id)
            .is_some_and(|loc| same_path(&loc, &current))
    );
}

#[test]
fn adopt_rejects_mismatch_traversal_other_owner_and_unsigned_policy() {
    let sb = Sandbox::new("reject");
    let spec = demo_spec();
    let (parent, current, exe) = sb.make_velopack_layout("ExampleApp", "Example.exe");
    sb.write_foreign_entry("Example.App", &parent, "Example");

    // Non-matching directory.
    let elsewhere = sb.dir.join("Elsewhere").join("current");
    fs::create_dir_all(&elsewhere).unwrap();
    let elsewhere_exe = elsewhere.join("Example.exe");
    fs::write(&elsewhere_exe, b"MZ").unwrap();
    assert_eq!(
        adopt_in(
            &sb.targets,
            &spec,
            &elsewhere_exe,
            &[velopack_candidate("Example.App")],
            &WindowsPublisherPolicy::Disabled,
        )
        .unwrap(),
        AdoptOutcome::NotMatched
    );
    assert!(!elsewhere.join(RECEIPT).exists());

    // Invalid candidate fields (traversal / separator / leftover overlapping app_subdir).
    for bad in [
        ForeignInstall {
            uninstall_key: r"..\Evil".into(),
            app_subdir: "current".into(),
            leftovers: vec![],
        },
        ForeignInstall {
            uninstall_key: "Example.App".into(),
            app_subdir: r"..\current".into(),
            leftovers: vec![],
        },
        ForeignInstall {
            uninstall_key: "Example.App".into(),
            app_subdir: "current".into(),
            leftovers: vec![r"..\secret".into()],
        },
        ForeignInstall {
            uninstall_key: "Example.App".into(),
            app_subdir: "current".into(),
            leftovers: vec!["CURRENT".into()],
        },
    ] {
        assert!(
            adopt_in(
                &sb.targets,
                &spec,
                &exe,
                &[bad],
                &WindowsPublisherPolicy::Disabled,
            )
            .is_err()
        );
    }

    // Active publisher policy fails closed on unsigned test binary (or without `authenticode`).
    let policy = WindowsPublisherPolicy::AnyOf(vec!["Example Corp".into()]);
    assert!(
        adopt_in(
            &sb.targets,
            &spec,
            &exe,
            &[velopack_candidate("Example.App")],
            &policy,
        )
        .is_err()
    );
    assert!(!current.join(RECEIPT).exists());

    // Another registered live install overlapping `current` blocks adoption.
    let other = ProductSpec::new("Other", "com.other.app", "Example.exe", "1.0.0");
    registry::write_entry_under(&sb.targets.uninstall_key, &other, &current, 10).unwrap();
    assert!(
        adopt_in(
            &sb.targets,
            &spec,
            &exe,
            &[velopack_candidate("Example.App")],
            &WindowsPublisherPolicy::Disabled,
        )
        .is_err()
    );
    registry::remove_entry_under(&sb.targets.uninstall_key, &other.app_id);

    // Existing `spec.app_id` pointing at a separate live install blocks adoption.
    registry::write_entry_under(&sb.targets.uninstall_key, &spec, &elsewhere, 10).unwrap();
    assert!(
        adopt_in(
            &sb.targets,
            &spec,
            &exe,
            &[velopack_candidate("Example.App")],
            &WindowsPublisherPolicy::Disabled,
        )
        .is_err()
    );
    registry::remove_entry_under(&sb.targets.uninstall_key, &spec.app_id);

    // Foreign `install.json` blocks adoption.
    receipt::write_receipt(&other, &current).unwrap();
    assert!(
        adopt_in(
            &sb.targets,
            &spec,
            &exe,
            &[velopack_candidate("Example.App")],
            &WindowsPublisherPolicy::Disabled,
        )
        .is_err()
    );
    assert!(registry::entry_root_under(&sb.targets.uninstall_key, "Example.App").is_some());
}

#[test]
fn adopt_and_refresh_preserve_velopack_string_vector_app_user_model_id() {
    use rune_win32::Win32::System::Variant::{VT_LPWSTR, VT_VECTOR};

    let sb = Sandbox::new("velopack-aumid-vec");
    let spec = ProductSpec::new("Example", "Example.App", "Example.exe", "2.0.0")
        .with_app_artifact("example", "desktop");
    let (parent, current, exe) = sb.make_velopack_layout("ExampleApp", "Example.exe");
    let update_exe = parent.join("Update.exe");
    sb.write_foreign_entry("Example.App", &parent, "Example");

    let link_file = spec.shortcut_file_name().unwrap();
    // Start Menu shortcut already targets `current\Example.exe` with a `VT_VECTOR | VT_LPWSTR` ID.
    let start_lnk = sb.targets.start_menu_dir.as_ref().unwrap().join(&link_file);
    shortcut::create(&start_lnk, &exe, "", None, "Example", &current).unwrap();
    shortcut::set_app_id_vector_for_test(&start_lnk, &["velopack.Example.App"]).unwrap();
    assert_eq!(shortcut::app_id_vt_for_test(&start_lnk), Some(VT_VECTOR | VT_LPWSTR));

    // Desktop shortcut targets `Update.exe --processStart Example.exe` with a `VT_VECTOR | VT_LPWSTR` ID.
    let desktop_lnk = sb.targets.desktop_dir.as_ref().unwrap().join(&link_file);
    shortcut::create(&desktop_lnk, &update_exe, "", None, "Example", &parent).unwrap();
    shortcut::set_arguments_for_test(&desktop_lnk, "--processStart Example.exe").unwrap();
    shortcut::set_app_id_vector_for_test(&desktop_lnk, &["velopack.Example.App"]).unwrap();

    // Taskbar pin carries an empty `VT_VECTOR | VT_LPWSTR`, which should fall back to `spec.app_id`.
    let empty_vec_lnk = sb
        .targets
        .taskbar_pins_dir
        .as_ref()
        .unwrap()
        .join("EmptyVec.lnk");
    shortcut::create(&empty_vec_lnk, &exe, "", None, "Example", &current).unwrap();
    shortcut::set_app_id_vector_for_test(&empty_vec_lnk, &[]).unwrap();

    let outcome = adopt_in(
        &sb.targets,
        &spec,
        &exe,
        &[velopack_candidate("Example.App")],
        &WindowsPublisherPolicy::Disabled,
    )
    .expect("adopt succeeds");

    match outcome {
        AdoptOutcome::Adopted {
            repaired_shortcuts,
            preserved_app_user_model_ids,
            ..
        } => {
            assert_eq!(repaired_shortcuts, 2);
            assert_eq!(
                preserved_app_user_model_ids,
                vec!["velopack.Example.App".to_owned()]
            );
        }
        other => panic!("expected Adopted, got {other:?}"),
    }

    for lnk in [&start_lnk, &desktop_lnk] {
        assert!(shortcut::target_of(lnk).is_some_and(|t| same_path(&t, &exe)));
        assert_eq!(
            shortcut::app_id_of_for_test(lnk).as_deref(),
            Some("velopack.Example.App")
        );
        assert_eq!(shortcut::app_id_vt_for_test(lnk), Some(VT_VECTOR | VT_LPWSTR));
        assert!(!shortcut::has_toast_clsid_for_test(lnk));
    }
    assert_eq!(
        shortcut::app_id_of_for_test(&empty_vec_lnk).as_deref(),
        Some("Example.App")
    );
    assert!(shortcut::has_toast_clsid_for_test(&empty_vec_lnk));

    // A subsequent post-update `refresh_in` must not clobber the preserved ID or stamp
    // `spec.app_id`'s toast activator CLSID onto a shortcut carrying a different ID.
    let mut updated = spec.clone();
    updated.version = "2.1.0".to_owned();
    assert!(crate::win_install::refresh_in(&sb.targets, &updated, &current).unwrap());
    for lnk in [&start_lnk, &desktop_lnk] {
        assert_eq!(
            shortcut::app_id_of_for_test(lnk).as_deref(),
            Some("velopack.Example.App")
        );
        assert_eq!(shortcut::app_id_vt_for_test(lnk), Some(VT_VECTOR | VT_LPWSTR));
        assert!(!shortcut::has_toast_clsid_for_test(lnk));
    }

    // Calling `stamp_toast_clsid` directly also leaves the `VT_VECTOR | VT_LPWSTR` ID intact.
    shortcut::stamp_toast_clsid(&start_lnk, &spec.toast_activator()).unwrap();
    assert!(shortcut::has_toast_clsid_for_test(&start_lnk));
    assert_eq!(
        shortcut::app_id_of_for_test(&start_lnk).as_deref(),
        Some("velopack.Example.App")
    );
    assert_eq!(shortcut::app_id_vt_for_test(&start_lnk), Some(VT_VECTOR | VT_LPWSTR));

    // Default (matching `spec.app_id`) shortcut still receives `ToastActivatorCLSID` on `refresh_in`.
    shortcut::create(&desktop_lnk, &exe, &spec.app_id, None, "Example", &current).unwrap();
    assert!(!shortcut::has_toast_clsid_for_test(&desktop_lnk));
    assert!(crate::win_install::refresh_in(&sb.targets, &updated, &current).unwrap());
    assert!(shortcut::has_toast_clsid_for_test(&desktop_lnk));
}
