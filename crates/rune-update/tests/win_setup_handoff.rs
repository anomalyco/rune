//! Isolated Windows integration tests for the full per-user installer lifecycle:
//! non-admin `RNWINSETUP_V1` overlay install -> `install.json` + multi-scheme + `.ext`
//! `OpenWithProgids` + `DisplayVersion` + shortcuts -> in-app update `1.0.0 -> 2.0.0` ->
//! `--uninstall --quiet` full cleanup (including detached `%TEMP%` self-removal) against
//! isolated `HKCU` test registry roots and temporary shortcut directories.

#![cfg(all(windows, feature = "win-install", feature = "test-hooks"))]
#![forbid(unsafe_code)]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune_core::time::now;
use rune_update::apply::WindowsApplyArgs;
use rune_update::win_install::{
    ProductSpec, RECEIPT, SetupMeta, TEST_CLASSES_KEY_ENV, TEST_DESKTOP_DIR_ENV,
    TEST_START_MENU_DIR_ENV, TEST_UNINSTALL_KEY_ENV, WIN_INSTALL_MARKER, WinFileAssoc,
    append_overlay, assoc, checked_path, has_receipt, overlay::build_test_zip, registry, shortcut,
};
use rune_update::windows::{
    beside, default_updates_dir,
    supervisor::{self, SupervisorConfig},
};
use rune_core::win_reg::CURRENT_USER;

use support::probe_builder::{ProbeSpec, stamp_probe_binary};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn probe_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_rune-update-probe"))
}

struct IsolatedEnv {
    sandbox: PathBuf,
    reg_root: String,
    uninstall_key: String,
    classes_key: String,
    start_menu_dir: PathBuf,
    desktop_dir: PathBuf,
}

impl IsolatedEnv {
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let raw_sandbox = std::env::temp_dir().join(format!("rune-win-setup-{tag}-{pid}-{seq}"));
        std::fs::remove_dir_all(&raw_sandbox).ok();
        std::fs::create_dir_all(&raw_sandbox).unwrap();
        let sandbox = checked_path(&raw_sandbox).expect("canonical sandbox path");
        let start_menu_dir = sandbox.join("StartMenu");
        let desktop_dir = sandbox.join("Desktop");
        std::fs::create_dir_all(&start_menu_dir).unwrap();
        std::fs::create_dir_all(&desktop_dir).unwrap();

        let reg_root = format!(r"Software\RuneUpdateTest\WinSetupHandoff\{tag}-{pid}-{seq}");
        let uninstall_key = format!(r"{reg_root}\Uninstall");
        let classes_key = format!(r"{reg_root}\Classes");
        CURRENT_USER.remove_tree(&reg_root).ok();

        Self {
            sandbox,
            reg_root,
            uninstall_key,
            classes_key,
            start_menu_dir,
            desktop_dir,
        }
    }

    fn apply_env<'a>(&self, cmd: &'a mut Command) -> &'a mut Command {
        cmd.env(TEST_UNINSTALL_KEY_ENV, &self.uninstall_key)
            .env(TEST_CLASSES_KEY_ENV, &self.classes_key)
            .env(TEST_START_MENU_DIR_ENV, &self.start_menu_dir)
            .env(TEST_DESKTOP_DIR_ENV, &self.desktop_dir)
    }
}

impl Drop for IsolatedEnv {
    fn drop(&mut self) {
        CURRENT_USER.remove_tree(&self.reg_root).ok();
        std::fs::remove_dir_all(&self.sandbox).ok();
    }
}

fn build_stamped_exe(dst: &Path, version: &str) -> Vec<u8> {
    let spec = ProbeSpec {
        app: "acme-app",
        version,
        channel: "stable",
        mode: "happy",
        extra_u64: 0,
    };
    stamp_probe_binary(probe_bin(), dst, &spec).expect("stamp probe exe");
    std::fs::read(dst).expect("read stamped exe")
}

fn make_product_spec(exe_name: &str, version: &str) -> ProductSpec {
    ProductSpec::new("Acme App", "test.acme.winsetup", exe_name, version)
        .with_folder("Acme App")
        .with_scheme("acme-primary")
        .with_extra_schemes(vec!["acme-secondary".into()])
        .with_file_types(vec![
            WinFileAssoc::new(".acmedoc", "test.acme.winsetup.doc")
                .with_mime("application/x-acme-doc")
                .with_description("Acme Document")
                .with_role("Editor"),
        ])
        .with_app_artifact("acme-app", "desktop")
        .with_channels("stable", "stable")
        .with_publisher("Acme Corp")
}

fn wait_until_gone(path: &Path, timeout: Duration) -> bool {
    let start = now();
    while path.exists() {
        if now().saturating_duration_since(start) >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[test]
fn non_admin_overlay_install_in_app_update_and_quiet_uninstall_lifecycle() {
    let env = IsolatedEnv::new("lifecycle");
    let exe_name = "acme-app.exe";
    let install_root = env.sandbox.join("Programs").join("Acme App");
    let user_data_dir = env.sandbox.join("UserData").join("AcmeData");
    std::fs::create_dir_all(&user_data_dir).unwrap();
    std::fs::write(user_data_dir.join("prefs.json"), b"{\"theme\":\"dark\"}").unwrap();

    // 0. Verify compiled binary embeds the RNWININSTALL_V1 capability marker.
    let probe_bytes = std::fs::read(probe_bin()).expect("read probe binary");
    assert!(
        probe_bytes
            .windows(WIN_INSTALL_MARKER.len())
            .any(|w| w == WIN_INSTALL_MARKER),
        "probe binary compiled with win-install must contain RNWININSTALL_V1 marker"
    );

    // 1. Build v1.0.0 payload ZIP and attach RNWINSETUP_V1 overlay onto setup.exe.
    let v1_exe = env.sandbox.join("build-v1").join(exe_name);
    let v1_bytes = build_stamped_exe(&v1_exe, "1.0.0");
    let payload_zip = build_test_zip(&[
        (exe_name, &v1_bytes),
        ("notification-icon.png", b"PNG-FAKE-ICON"),
    ]);

    let spec_v1 = make_product_spec(exe_name, "1.0.0");
    let meta_v1 = SetupMeta::from_product(&spec_v1);
    let mut setup_bytes = probe_bytes;
    append_overlay(&mut setup_bytes, &payload_zip, &meta_v1).expect("append RNWINSETUP_V1");
    let setup_exe = env.sandbox.join("acme-1.0.0-setup.exe");
    std::fs::write(&setup_exe, &setup_bytes).expect("write setup.exe");

    // 2. Execute setup.exe via overlay auto-detect (no --install-windows flag needed!).
    let mut install_cmd = Command::new(&setup_exe);
    env.apply_env(&mut install_cmd);
    let install_out = install_cmd
        .arg("--root")
        .arg(&install_root)
        .arg("--desktop-shortcut")
        .arg("--no-launch")
        .arg("--quiet")
        .output()
        .expect("spawn setup.exe");
    assert!(
        install_out.status.success(),
        "setup.exe failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );

    // 3. Assert owned-install contract: exe, install.json, Uninstall key, schemes, file assoc, shortcuts.
    let installed_exe = install_root.join(exe_name);
    assert!(installed_exe.is_file(), "installed exe missing");
    assert!(
        has_receipt(&spec_v1, &install_root),
        "install.json must validate against ProductSpec"
    );
    let receipt_val: rune_json::Value =
        rune_json::parse_owned(&std::fs::read_to_string(install_root.join(RECEIPT)).unwrap())
            .unwrap();
    assert_eq!(receipt_val["method"].as_str(), Some("direct"));
    assert_eq!(receipt_val["app"].as_str(), Some("acme-app"));
    assert_eq!(receipt_val["artifact"].as_str(), Some("desktop"));
    assert_eq!(receipt_val["channel"].as_str(), Some("stable"));

    assert_eq!(
        registry::read_display_version_under(&env.uninstall_key, &spec_v1.app_id).as_deref(),
        Some("1.0.0")
    );
    let expected_cmd = format!("\"{}\" \"%1\"", installed_exe.display());
    assert_eq!(
        assoc::scheme_command_under(&env.classes_key, "acme-primary").as_deref(),
        Some(expected_cmd.as_str())
    );
    assert_eq!(
        assoc::scheme_command_under(&env.classes_key, "acme-secondary").as_deref(),
        Some(expected_cmd.as_str())
    );
    assert!(assoc::has_open_with_progid_under(
        &env.classes_key,
        "acmedoc",
        "test.acme.winsetup.doc"
    ));
    assert_eq!(
        assoc::prog_id_command_under(&env.classes_key, "test.acme.winsetup.doc").as_deref(),
        Some(expected_cmd.as_str())
    );

    let start_lnk = env.start_menu_dir.join("Acme App.lnk");
    let desktop_lnk = env.desktop_dir.join("Acme App.lnk");
    assert!(shortcut::target_of(&start_lnk).is_some());
    assert!(shortcut::target_of(&desktop_lnk).is_some());

    // 4. Perform real in-app update 1.0.0 -> 2.0.0 via Windows supervisor and verify DisplayVersion refresh.
    let staged_v2 = beside(&install_root, "ready-200-test");
    std::fs::create_dir_all(&staged_v2).unwrap();
    build_stamped_exe(&staged_v2.join(exe_name), "2.0.0");
    std::fs::copy(
        install_root.join(RECEIPT),
        staged_v2.join(RECEIPT),
    )
    .expect("carry install.json into stage");
    let updates_dir = default_updates_dir(&install_root, None);
    std::fs::create_dir_all(&updates_dir).unwrap();

    let apply_args = WindowsApplyArgs {
        wait: 0,
        root: install_root.clone(),
        staged: staged_v2,
        exe: exe_name.to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "a".repeat(64),
        updates: updates_dir.clone(),
        cwd: env.sandbox.clone(),
        relaunch: false,
        rest: Vec::new(),
    };
    let mut sup_cfg = SupervisorConfig::default();
    sup_cfg.product = Some(make_product_spec(exe_name, "2.0.0"));
    sup_cfg.registry_base = Some(env.uninstall_key.clone());
    assert_eq!(supervisor::run_apply_args(&apply_args, &sup_cfg), 0);

    let ver_out = Command::new(&installed_exe)
        .arg("--version")
        .output()
        .expect("run updated exe --version");
    assert!(
        String::from_utf8_lossy(&ver_out.stdout).contains("2.0.0"),
        "expected v2.0.0 after in-app update, got: {}",
        String::from_utf8_lossy(&ver_out.stdout)
    );
    assert_eq!(
        registry::read_display_version_under(&env.uninstall_key, &spec_v1.app_id).as_deref(),
        Some("2.0.0")
    );
    assert!(has_receipt(&spec_v1, &install_root));

    // Seed a foreign ProgID on `.acmedoc` (must NOT be touched by uninstall) plus a leftover `.ready-*` dir.
    CURRENT_USER
        .create(&format!(r"{}\.acmedoc\OpenWithProgids", env.classes_key))
        .unwrap()
        .set_string("foreign.editor.doc", "")
        .unwrap();
    let leftover_ready = beside(&install_root, "ready-stale");
    std::fs::create_dir_all(&leftover_ready).unwrap();

    // 5. Run self-uninstall from INSIDE install_root: `<root>\acme-app.exe --uninstall --quiet`.
    let spec_v2_json = SetupMeta::from_product(&make_product_spec(exe_name, "2.0.0"))
        .to_json_string()
        .unwrap();
    let mut uninstall_cmd = Command::new(&installed_exe);
    env.apply_env(&mut uninstall_cmd);
    let uninstall_out = uninstall_cmd
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_v2_json)
        .env("RUNE_UPDATE_TEST_DATA_DIR", &user_data_dir)
        .args(["--uninstall", "--quiet"])
        .stdin(Stdio::null())
        .output()
        .expect("run --uninstall --quiet");
    assert!(
        uninstall_out.status.success(),
        "--uninstall failed: {}",
        String::from_utf8_lossy(&uninstall_out.stderr)
    );

    // 6. Wait for detached %TEMP% cleanup helper to remove install_root, and verify full cleanup.
    assert!(
        wait_until_gone(&install_root, Duration::from_secs(15)),
        "install_root {} was not removed by detached --uninstall-cleanup",
        install_root.display()
    );
    assert!(!updates_dir.exists(), "sibling updates dir should be swept");
    assert!(
        !leftover_ready.exists(),
        "sibling .ready-* dir should be swept"
    );
    assert!(
        registry::entry_root_under(&env.uninstall_key, &spec_v1.app_id).is_none(),
        "Uninstall registry entry should be removed"
    );
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-primary").is_none());
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-secondary").is_none());
    assert!(assoc::prog_id_command_under(&env.classes_key, "test.acme.winsetup.doc").is_none());
    assert!(!assoc::has_open_with_progid_under(
        &env.classes_key,
        "acmedoc",
        "test.acme.winsetup.doc"
    ));
    assert!(
        assoc::has_open_with_progid_under(&env.classes_key, "acmedoc", "foreign.editor.doc"),
        "foreign OpenWithProgids entry must be preserved"
    );
    assert!(!start_lnk.exists(), "Start menu shortcut should be removed");
    assert!(!desktop_lnk.exists(), "Desktop shortcut should be removed");
    assert!(
        user_data_dir.join("prefs.json").is_file(),
        "user data dir must be preserved unless --purge is passed"
    );
}

#[test]
fn uninstall_refuses_unowned_dir_and_purge_removes_verified_data_dir() {
    let env = IsolatedEnv::new("purge");
    let exe_name = "acme-app.exe";
    let unowned = env.sandbox.join("UnownedDir");
    std::fs::create_dir_all(&unowned).unwrap();
    std::fs::write(unowned.join("keep.txt"), b"important").unwrap();

    // Unowned directory (no install.json and no Uninstall key) must fail closed.
    let spec = make_product_spec(exe_name, "1.0.0");
    let spec_json = SetupMeta::from_product(&spec).to_json_string().unwrap();
    let mut bad_cmd = Command::new(probe_bin());
    env.apply_env(&mut bad_cmd);
    let bad_out = bad_cmd
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
        .arg("--uninstall")
        .arg("--root")
        .arg(&unowned)
        .arg("--quiet")
        .output()
        .expect("run --uninstall on unowned dir");
    assert!(!bad_out.status.success(), "unowned --uninstall must fail");
    assert!(unowned.join("keep.txt").is_file());

    // Now install via `--install-windows --payload <zip>` and remove with `--uninstall --purge`.
    let v1_exe = env.sandbox.join("build-purge").join(exe_name);
    let v1_bytes = build_stamped_exe(&v1_exe, "1.0.0");
    let zip_path = env.sandbox.join("payload.zip");
    std::fs::write(&zip_path, build_test_zip(&[(exe_name, &v1_bytes)])).unwrap();

    let install_root = env.sandbox.join("Programs").join("AcmePurge");
    let data_dir = env.sandbox.join("PurgeData");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("state.db"), b"data").unwrap();

    let mut inst_cmd = Command::new(probe_bin());
    env.apply_env(&mut inst_cmd);
    let inst_out = inst_cmd
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
        .arg("--install-windows")
        .arg("--root")
        .arg(&install_root)
        .arg("--payload")
        .arg(&zip_path)
        .arg("--no-launch")
        .arg("--quiet")
        .output()
        .expect("run --install-windows --payload");
    assert!(
        inst_out.status.success(),
        "--install-windows failed: {}",
        String::from_utf8_lossy(&inst_out.stderr)
    );
    assert!(install_root.join(exe_name).is_file());

    let mut purge_cmd = Command::new(probe_bin());
    env.apply_env(&mut purge_cmd);
    let purge_out = purge_cmd
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
        .env("RUNE_UPDATE_TEST_DATA_DIR", &data_dir)
        .arg("--uninstall")
        .arg("--root")
        .arg(&install_root)
        .arg("--quiet")
        .arg("--purge")
        .output()
        .expect("run --uninstall --purge");
    assert!(
        purge_out.status.success(),
        "--uninstall --purge failed: {}",
        String::from_utf8_lossy(&purge_out.stderr)
    );
    assert!(!install_root.exists());
    assert!(!data_dir.exists(), "--purge must remove verified data_dir");
}
#[test]
fn unregister_preserves_other_install_roots_uninstall_and_toast_identity_and_partial_overrides_fail_closed() {
    use rune_update::win_install::{InstallTargets, register_in, unregister_in};

    let env = IsolatedEnv::new("ownership");
    let exe_name = "acme-app.exe";
    let root_a = env.sandbox.join("RootA");
    let root_b = env.sandbox.join("RootB");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    build_stamped_exe(&root_a.join(exe_name), "1.0.0");
    build_stamped_exe(&root_b.join(exe_name), "1.0.0");

    let spec = make_product_spec(exe_name, "1.0.0");
    let targets = InstallTargets {
        uninstall_key: env.uninstall_key.clone(),
        classes_key: env.classes_key.clone(),
        start_menu_dir: Some(env.start_menu_dir.clone()),
        desktop_dir: Some(env.desktop_dir.clone()),
        taskbar_pins_dir: None,
        notify_shell: false,
        clear_toast_history: false,
    };
    register_in(&targets, &spec, &root_a, true).expect("register root_a");

    // Unregistering for a DIFFERENT root_b must leave every root_a registration untouched.
    let removed = unregister_in(&targets, &spec, &root_b);
    assert!(
        removed.is_empty(),
        "unregister for another root must remove nothing, got: {removed:?}"
    );
    assert_eq!(
        registry::read_display_version_under(&env.uninstall_key, &spec.app_id).as_deref(),
        Some("1.0.0")
    );
    assert!(registry::identity_owned_by_root_under(
        &env.classes_key,
        &spec,
        &root_a
    ));
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-primary").is_some());
    assert!(assoc::has_open_with_progid_under(
        &env.classes_key,
        "acmedoc",
        "test.acme.winsetup.doc"
    ));
    assert!(shortcut::target_of(&env.start_menu_dir.join("Acme App.lnk")).is_some());

    // Unregistering for the true owner root_a removes Uninstall, Toast identity, associations, and shortcuts.
    let removed_a = unregister_in(&targets, &spec, &root_a);
    assert!(!removed_a.is_empty());
    assert!(registry::entry_root_under(&env.uninstall_key, &spec.app_id).is_none());
    assert!(!registry::identity_owned_by_root_under(
        &env.classes_key,
        &spec,
        &root_a
    ));
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-primary").is_none());
    assert!(!env.start_menu_dir.join("Acme App.lnk").exists());

    // Both partial and completely absent test-hooks overrides must fail closed without falling
    // back to real HKCU hives or the real Start menu.
    let spec_json = SetupMeta::from_product(&spec).to_json_string().unwrap();
    for set_uninstall in [true, false] {
        let mut cmd = Command::new(probe_bin());
        if set_uninstall {
            cmd.env(TEST_UNINSTALL_KEY_ENV, &env.uninstall_key);
        } else {
            cmd.env_remove(TEST_UNINSTALL_KEY_ENV);
        }
        let out = cmd
            .env_remove(TEST_CLASSES_KEY_ENV)
            .env_remove(TEST_START_MENU_DIR_ENV)
            .env_remove(TEST_DESKTOP_DIR_ENV)
            .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
            .arg("--uninstall")
            .arg("--root")
            .arg(&root_a)
            .output()
            .expect("run probe without complete test overrides");
        assert!(
            !out.status.success(),
            "test-hooks override (set_uninstall={set_uninstall}) must fail closed"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("test-hooks install isolation requires"),
            "expected isolation diagnostic, got: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
#[test]
fn uninstall_without_explicit_product_spec_hydrates_shortcuts_schemes_and_shared_progids() {
    let env = IsolatedEnv::new("no-spec-uninstall");
    let exe_name = "acme-app.exe";
    let install_root = env.sandbox.join("Programs").join("AcmeHydrate");

    let v1_exe = env.sandbox.join("build-hydrate").join(exe_name);
    let v1_bytes = build_stamped_exe(&v1_exe, "1.0.0");
    let payload_zip = build_test_zip(&[(exe_name, &v1_bytes)]);

    let spec = make_product_spec(exe_name, "1.0.0")
        .with_shortcut_basename("Acme Custom Launcher")
        .with_file_types(vec![
            WinFileAssoc::new(".acmedoc", "test.acme.winsetup.doc")
                .with_mime("application/x-acme-doc")
                .with_description("Acme Document")
                .with_role("Editor"),
            WinFileAssoc::new(".acmenote", "test.acme.winsetup.doc")
                .with_mime("application/x-acme-doc")
                .with_description("Acme Document")
                .with_role("Editor"),
        ]);
    let meta = SetupMeta::from_product(&spec);
    let mut setup_bytes = std::fs::read(probe_bin()).expect("read probe binary");
    append_overlay(&mut setup_bytes, &payload_zip, &meta).expect("append overlay");
    let setup_exe = env.sandbox.join("acme-hydrate-setup.exe");
    std::fs::write(&setup_exe, &setup_bytes).expect("write setup.exe");

    let mut install_cmd = Command::new(&setup_exe);
    env.apply_env(&mut install_cmd);
    let install_out = install_cmd
        .arg("--root")
        .arg(&install_root)
        .arg("--desktop-shortcut")
        .arg("--no-launch")
        .arg("--quiet")
        .output()
        .expect("run setup.exe");
    assert!(
        install_out.status.success(),
        "setup.exe failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );

    // Seed foreign ProgIDs on BOTH extensions sharing our ProgID to prove ownership filtering holds.
    for ext in ["acmedoc", "acmenote"] {
        CURRENT_USER
            .create(&format!(r"{}\.{ext}\OpenWithProgids", env.classes_key))
            .unwrap()
            .set_string("foreign.viewer.doc", "")
            .unwrap();
    }

    // Confirm install.json persisted shortcut_basename, schemes, and both shared-ProgID file_types.
    let receipt_val: rune_json::Value =
        rune_json::parse_owned(&std::fs::read_to_string(install_root.join(RECEIPT)).unwrap())
            .unwrap();
    assert_eq!(receipt_val["shortcut_basename"].as_str(), Some("Acme Custom Launcher"));
    assert_eq!(receipt_val["scheme"].as_str(), Some("acme-primary"));
    assert_eq!(
        receipt_val["extra_schemes"],
        rune_json::json!(["acme-secondary"])
    );
    assert_eq!(receipt_val["file_types"].as_array().map(<[_]>::len), Some(2));

    let custom_start_lnk = env.start_menu_dir.join("Acme Custom Launcher.lnk");
    let custom_desktop_lnk = env.desktop_dir.join("Acme Custom Launcher.lnk");
    assert!(shortcut::target_of(&custom_start_lnk).is_some());
    assert!(shortcut::target_of(&custom_desktop_lnk).is_some());
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-primary").is_some());
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-secondary").is_some());
    assert!(assoc::has_open_with_progid_under(
        &env.classes_key,
        "acmedoc",
        "test.acme.winsetup.doc"
    ));
    assert!(assoc::has_open_with_progid_under(
        &env.classes_key,
        "acmenote",
        "test.acme.winsetup.doc"
    ));

    // Invoke --uninstall with NO explicit ProductSpec (RUNE_UPDATE_TEST_NO_PRODUCT=1):
    // registry::find_product_by_root_under must hydrate shortcut_basename + schemes + file_types,
    // and two-pass cleanup must remove OpenWithProgids from BOTH .acmedoc and .acmenote!
    let installed_exe = install_root.join(exe_name);
    let mut uninstall_cmd = Command::new(&installed_exe);
    env.apply_env(&mut uninstall_cmd);
    let uninstall_out = uninstall_cmd
        .env("RUNE_UPDATE_TEST_NO_PRODUCT", "1")
        .env_remove("RUNE_UPDATE_TEST_PRODUCT_JSON")
        .args(["--uninstall", "--quiet"])
        .stdin(Stdio::null())
        .output()
        .expect("run --uninstall without ProductSpec");
    assert!(
        uninstall_out.status.success(),
        "--uninstall without ProductSpec failed: {}",
        String::from_utf8_lossy(&uninstall_out.stderr)
    );

    assert!(
        wait_until_gone(&install_root, Duration::from_secs(15)),
        "install_root {} was not removed",
        install_root.display()
    );
    assert!(!custom_start_lnk.exists(), "custom Start menu shortcut must be removed");
    assert!(!custom_desktop_lnk.exists(), "custom Desktop shortcut must be removed");
    assert!(registry::entry_root_under(&env.uninstall_key, &spec.app_id).is_none());
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-primary").is_none());
    assert!(assoc::scheme_command_under(&env.classes_key, "acme-secondary").is_none());
    assert!(assoc::prog_id_command_under(&env.classes_key, "test.acme.winsetup.doc").is_none());
    for ext in ["acmedoc", "acmenote"] {
        assert!(
            !assoc::has_open_with_progid_under(&env.classes_key, ext, "test.acme.winsetup.doc"),
            "shared ProgID must be removed from .{ext}\\OpenWithProgids"
        );
        assert!(
            assoc::has_open_with_progid_under(&env.classes_key, ext, "foreign.viewer.doc"),
            "foreign OpenWithProgids entry on .{ext} must remain untouched"
        );
    }
}

#[test]
fn cli_refuses_exe_traversal_cross_channel_uninstall_and_forged_cleanup() {
    let env = IsolatedEnv::new("security");
    let exe_name = "acme-app.exe";
    let install_root = env.sandbox.join("Programs").join("AcmeSec");
    let zip_path = env.sandbox.join("payload.zip");
    std::fs::write(&zip_path, build_test_zip(&[(exe_name, b"MZ-stub")])).unwrap();

    // 1. Traversal in spec.exe must be rejected before creating or touching root.
    let mut bad_exe_spec = make_product_spec(exe_name, "1.0.0");
    bad_exe_spec.exe = r"..\escape.exe".to_owned();
    let bad_exe_json = SetupMeta::from_product(&bad_exe_spec).to_json_string().unwrap();
    let mut bad_inst = Command::new(probe_bin());
    env.apply_env(&mut bad_inst);
    let bad_inst_out = bad_inst
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &bad_exe_json)
        .arg("--install-windows")
        .arg("--root")
        .arg(&install_root)
        .arg("--payload")
        .arg(&zip_path)
        .arg("--no-launch")
        .output()
        .expect("run --install-windows with traversal exe");
    assert!(!bad_inst_out.status.success(), "traversal exe must fail");
    assert!(
        String::from_utf8_lossy(&bad_inst_out.stderr).contains("invalid exe filename"),
        "got: {}",
        String::from_utf8_lossy(&bad_inst_out.stderr)
    );
    assert!(!install_root.exists());

    // 2. Cross-channel uninstall refusal: install stable channel, then try to uninstall as dev
    //    channel sharing the same family_prefix — must fail closed and leave root intact!
    let stable_spec = make_product_spec(exe_name, "1.0.0");
    let stable_json = SetupMeta::from_product(&stable_spec).to_json_string().unwrap();
    let mut ok_inst = Command::new(probe_bin());
    env.apply_env(&mut ok_inst);
    let ok_out = ok_inst
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &stable_json)
        .arg("--install-windows")
        .arg("--root")
        .arg(&install_root)
        .arg("--payload")
        .arg(&zip_path)
        .arg("--no-launch")
        .arg("--quiet")
        .output()
        .expect("install stable");
    assert!(ok_out.status.success());

    let dev_spec = make_product_spec(exe_name, "1.0.0")
        .with_app_id("test.acme.winsetup.dev")
        .with_family("test.acme.winsetup", Vec::new())
        .with_channels("dev", "dev");
    let dev_json = SetupMeta::from_product(&dev_spec).to_json_string().unwrap();
    let mut cross_uninst = Command::new(probe_bin());
    env.apply_env(&mut cross_uninst);
    let cross_out = cross_uninst
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &dev_json)
        .arg("--uninstall")
        .arg("--root")
        .arg(&install_root)
        .output()
        .expect("cross-channel --uninstall");
    assert!(
        !cross_out.status.success(),
        "cross-channel --uninstall must fail closed"
    );
    assert!(install_root.join(exe_name).is_file());
    assert!(registry::entry_root_under(&env.uninstall_key, &stable_spec.app_id).is_some());

    // 3. Forged --uninstall-cleanup targeting an unowned dir must fail closed, and CLI --data-dir
    //    must be rejected outright.
    let unowned = env.sandbox.join("VictimDir");
    std::fs::create_dir_all(&unowned).unwrap();
    std::fs::write(unowned.join("important.txt"), b"keep").unwrap();

    let mut forged = Command::new(probe_bin());
    env.apply_env(&mut forged);
    let forged_out = forged
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &stable_json)
        .args(["--uninstall-cleanup", "--wait", "0", "--root"])
        .arg(&unowned)
        .output()
        .expect("run forged --uninstall-cleanup");
    assert!(!forged_out.status.success(), "forged cleanup must fail");
    assert!(unowned.join("important.txt").is_file());

    let mut bad_flag = Command::new(probe_bin());
    env.apply_env(&mut bad_flag);
    let bad_flag_out = bad_flag
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &stable_json)
        .args(["--uninstall-cleanup", "--wait", "0", "--root"])
        .arg(&install_root)
        .arg("--data-dir")
        .arg(&unowned)
        .output()
        .expect("run --uninstall-cleanup with --data-dir");
    assert!(
        !bad_flag_out.status.success(),
        "--uninstall-cleanup must reject arbitrary --data-dir flag"
    );
    assert!(unowned.join("important.txt").is_file());
}

#[test]
fn before_remove_hook_runs_once_in_detached_and_cli_uninstall_and_survives_failures() {
    let env = IsolatedEnv::new("before-remove");
    let exe_name = "acme-app.exe";
    let spec = make_product_spec(exe_name, "1.0.0");
    let spec_json = SetupMeta::from_product(&spec).to_json_string().unwrap();

    let v1_exe = env.sandbox.join("build-br").join(exe_name);
    let v1_bytes = build_stamped_exe(&v1_exe, "1.0.0");
    let zip_path = env.sandbox.join("payload-br.zip");
    std::fs::write(&zip_path, build_test_zip(&[(exe_name, &v1_bytes)])).unwrap();

    let install_into = |root: &Path| {
        let mut cmd = Command::new(probe_bin());
        env.apply_env(&mut cmd);
        let out = cmd
            .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
            .args(["--install-windows", "--root"])
            .arg(root)
            .args(["--payload"])
            .arg(&zip_path)
            .args(["--no-launch", "--quiet"])
            .output()
            .expect("install probe");
        assert!(
            out.status.success(),
            "install failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // 1. Failed ownership check must NOT invoke before_remove.
    let unowned = env.sandbox.join("UnownedHookDir");
    std::fs::create_dir_all(&unowned).unwrap();
    let unowned_log = env.sandbox.join("unowned.log");
    let mut bad_cmd = Command::new(probe_bin());
    env.apply_env(&mut bad_cmd);
    let bad_out = bad_cmd
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
        .env("RUNE_UPDATE_TEST_BEFORE_REMOVE_LOG", &unowned_log)
        .args(["--uninstall", "--root"])
        .arg(&unowned)
        .arg("--quiet")
        .output()
        .expect("run unowned --uninstall");
    assert!(!bad_out.status.success());
    assert!(
        !unowned_log.exists(),
        "before_remove must not run when ownership verification fails"
    );

    // 2. Self-uninstall from INSIDE install_root (detached %TEMP% helper, as from Apps & features)
    //    must run before_remove exactly once with quiet=true, purge=false, and root still intact.
    let detached_root = env.sandbox.join("Programs").join("AcmeDetached");
    install_into(&detached_root);
    let detached_log = env.sandbox.join("detached.log");
    let mut det_cmd = Command::new(detached_root.join(exe_name));
    env.apply_env(&mut det_cmd);
    let det_out = det_cmd
        .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
        .env("RUNE_UPDATE_TEST_BEFORE_REMOVE_LOG", &detached_log)
        .args(["--uninstall", "--quiet"])
        .stdin(Stdio::null())
        .output()
        .expect("run detached --uninstall --quiet");
    assert!(
        det_out.status.success(),
        "detached --uninstall failed: {}",
        String::from_utf8_lossy(&det_out.stderr)
    );
    assert!(wait_until_gone(&detached_root, Duration::from_secs(15)));
    let lines: Vec<String> = std::fs::read_to_string(&detached_log)
        .expect("before_remove log should exist")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 1, "expected exactly 1 callback run: {lines:?}");
    let parts: Vec<&str> = lines[0].split('|').collect();
    assert_eq!(parts[1], "false", "purge should be false");
    assert_eq!(parts[2], "true", "quiet should be forwarded to %TEMP% helper");
    assert_eq!(parts[3], "true", "root must still exist when before_remove runs");

    // 3. CLI --uninstall --root --purge with failing, panicking, and hanging callbacks must still
    //    complete uninstall and pass purge=true.
    for mode in ["err", "panic", "hang"] {
        let root = env.sandbox.join("Programs").join(format!("Acme-{mode}"));
        install_into(&root);
        let log = env.sandbox.join(format!("mode-{mode}.log"));
        let mut cmd = Command::new(probe_bin());
        env.apply_env(&mut cmd);
        let out = cmd
            .env("RUNE_UPDATE_TEST_PRODUCT_JSON", &spec_json)
            .env("RUNE_UPDATE_TEST_BEFORE_REMOVE_LOG", &log)
            .env("RUNE_UPDATE_TEST_BEFORE_REMOVE_MODE", mode)
            .env("RUNE_UPDATE_TEST_BEFORE_REMOVE_TIMEOUT_MS", "200")
            .args(["--uninstall", "--root"])
            .arg(&root)
            .args(["--purge", "--quiet"])
            .output()
            .expect("run --uninstall with faulty before_remove");
        assert!(
            out.status.success(),
            "uninstall with before_remove mode={mode} must succeed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!root.exists(), "install root must be removed in mode={mode}");
        let recorded: Vec<String> = std::fs::read_to_string(&log)
            .expect("faulty mode should still record callback invocation")
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(recorded.len(), 1, "mode={mode} should run callback once");
        let fields: Vec<&str> = recorded[0].split('|').collect();
        assert_eq!(fields[1], "true", "mode={mode} should observe purge=true");
        assert_eq!(fields[2], "true", "mode={mode} should observe quiet=true");
    }
}