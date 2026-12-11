use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::linux::{
    autostart_dir_from_env, autostart_exe_from_env, desktop_filename, disable_in_dir,
    enable_in_dir, escape_desktop_string, format_desktop_entry, format_exec_arg,
    format_exec_line, legacy_desktop_filename, parse_desktop_entry_status,
    status_in_dir,
};
use super::macos::{
    LAUNCH_AGENTS_REL_DIR, MacosServiceTarget, SM_ERROR_OPERATION_NOT_PERMITTED, SM_STATUS_ENABLED,
    SM_STATUS_NOT_FOUND, SM_STATUS_NOT_REGISTERED, SM_STATUS_REQUIRES_APPROVAL, SmBackend, SmError,
    agent_plist_path, app_bundle_path, classify_register_error, classify_unregister_error,
    dispatch_disable, dispatch_enable, dispatch_open_settings, dispatch_status, map_sm_status,
};
use super::windows::{
    HRESULT_ACCESS_DENIED, HRESULT_FILE_NOT_FOUND, HRESULT_PATH_NOT_FOUND,
    classify_registry_state, format_command, is_hresult_access_denied, is_hresult_not_found,
    parse_command_exe, quote_win32_arg, startup_approved_disabled,
};
use super::{
    LoginItemError, LoginItemOptions, LoginItemStatus, clear_memory_for_test, disable_with,
    enable_with, login_item_status, open_settings, resolve_app_id, resolve_display_name,
    set_enabled_with, set_login_item, status_with, validate_macos_agent_plist,
};

#[test]
fn status_helpers_classify_enabled_and_supported() {
    assert!(LoginItemStatus::Enabled.is_enabled());
    assert!(!LoginItemStatus::Disabled.is_enabled());
    assert!(!LoginItemStatus::RequiresApproval.is_enabled());
    assert!(!LoginItemStatus::NotFound.is_enabled());
    assert!(!LoginItemStatus::Unsupported.is_enabled());

    assert!(LoginItemStatus::Enabled.is_supported());
    assert!(LoginItemStatus::Disabled.is_supported());
    assert!(LoginItemStatus::RequiresApproval.is_supported());
    assert!(LoginItemStatus::NotFound.is_supported());
    assert!(!LoginItemStatus::Unsupported.is_supported());
}

#[test]
fn in_memory_headless_isolation_round_trips_and_separates_app_ids() {
    clear_memory_for_test();
    let app_a = LoginItemOptions::new().app_id("com.example.alpha");
    let app_b = LoginItemOptions::new().app_id("com.example.beta");

    assert_eq!(status_with(&app_a), LoginItemStatus::Disabled);
    assert_eq!(enable_with(&app_a), Ok(LoginItemStatus::Enabled));
    assert_eq!(status_with(&app_a), LoginItemStatus::Enabled);
    assert_eq!(status_with(&app_b), LoginItemStatus::Disabled);

    assert_eq!(set_enabled_with(true, &app_b), Ok(LoginItemStatus::Enabled));
    assert_eq!(disable_with(&app_a), Ok(LoginItemStatus::Disabled));
    assert_eq!(status_with(&app_a), LoginItemStatus::Disabled);
    assert_eq!(status_with(&app_b), LoginItemStatus::Enabled);

    assert_eq!(set_login_item(true), Ok(LoginItemStatus::Enabled));
    assert_eq!(login_item_status(), LoginItemStatus::Enabled);
    assert_eq!(set_login_item(false), Ok(LoginItemStatus::Disabled));
    assert_eq!(login_item_status(), LoginItemStatus::Disabled);
}

#[test]
fn validation_rejects_bad_app_ids_display_names_and_args() {
    for bad_id in ["", "  ", " padded", ".hidden", "../escape", "a/b", "a\\b", "a\0b", "a\nb"] {
        let opts = LoginItemOptions::new().app_id(bad_id);
        assert!(
            matches!(enable_with(&opts), Err(LoginItemError::Invalid(_))),
            "expected Invalid for app_id {bad_id:?}"
        );
    }

    for bad_name in ["", "   ", "bad\nname", "bad\0name"] {
        let opts = LoginItemOptions::new().app_id("com.example.app").display_name(bad_name);
        assert!(
            matches!(enable_with(&opts), Err(LoginItemError::Invalid(_))),
            "expected Invalid for display_name {bad_name:?}"
        );
    }

    for bad_arg in ["line\nbreak", "cr\rbreak", "nul\0byte"] {
        let opts = LoginItemOptions::new().app_id("com.example.app").arg(bad_arg);
        assert!(
            matches!(enable_with(&opts), Err(LoginItemError::Invalid(_))),
            "expected Invalid for arg {bad_arg:?}"
        );
    }

    let opts = LoginItemOptions::new().app_id("dev.rune.sample").display_name("Rune Sample").args(["--hidden"]);
    assert_eq!(resolve_app_id(&opts), Ok("dev.rune.sample".to_owned()));
    assert_eq!(resolve_display_name(&opts, "fallback"), Ok("Rune Sample".to_owned()));
    assert_eq!(resolve_display_name(&LoginItemOptions::new(), "fallback"), Ok("fallback".to_owned()));
    assert_eq!(opts.app_id_override(), Some("dev.rune.sample"));
    assert_eq!(opts.display_name_override(), Some("Rune Sample"));
    assert_eq!(opts.launch_args(), &["--hidden"]);
    assert!(LoginItemError::Unsupported("no".into()).to_string().contains("unsupported"));
}

#[test]
fn macos_status_and_error_classification_map_sm_app_service_codes() {
    assert_eq!(map_sm_status(SM_STATUS_NOT_REGISTERED), LoginItemStatus::Disabled);
    assert_eq!(map_sm_status(SM_STATUS_ENABLED), LoginItemStatus::Enabled);
    assert_eq!(map_sm_status(SM_STATUS_REQUIRES_APPROVAL), LoginItemStatus::RequiresApproval);
    assert_eq!(map_sm_status(SM_STATUS_NOT_FOUND), LoginItemStatus::NotFound);
    assert_eq!(map_sm_status(99), LoginItemStatus::Unsupported);

    assert_eq!(
        classify_register_error(
            LoginItemStatus::RequiresApproval,
            SM_ERROR_OPERATION_NOT_PERMITTED,
            "Operation not permitted".into(),
        ),
        Ok(LoginItemStatus::RequiresApproval),
    );
    assert_eq!(
        classify_register_error(
            LoginItemStatus::Disabled,
            SM_ERROR_OPERATION_NOT_PERMITTED,
            "Operation not permitted".into(),
        ),
        Err(LoginItemError::Denied("Operation not permitted".into())),
    );
    assert_eq!(
        classify_register_error(LoginItemStatus::NotFound, 22, "Invalid argument".into()),
        Err(LoginItemError::Failed("Invalid argument".into())),
    );
    assert_eq!(
        classify_unregister_error(LoginItemStatus::Disabled, "Job not found".into()),
        Ok(LoginItemStatus::Disabled),
    );
    assert_eq!(
        classify_unregister_error(LoginItemStatus::Enabled, "Busy".into()),
        Err(LoginItemError::Failed("Busy".into())),
    );
}

#[test]
fn windows_command_quoting_and_parsing_handle_spaces_quotes_and_backslashes() {
    assert_eq!(quote_win32_arg("--hidden"), "--hidden");
    assert_eq!(quote_win32_arg(""), r#""""#);
    assert_eq!(quote_win32_arg("two words"), r#""two words""#);
    assert_eq!(quote_win32_arg(r#"say "hi""#), r#""say \"hi\"""#);
    assert_eq!(quote_win32_arg(r"C:\My Dir\"), r#""C:\My Dir\\""#);

    let cmd = format_command(
        r"C:\Program Files\Rune App\rune.exe",
        &["--hidden".into(), "with space".into()],
    );
    assert_eq!(cmd, r#""C:\Program Files\Rune App\rune.exe" --hidden "with space""#);
    assert_eq!(
        parse_command_exe(&cmd),
        Some(r"C:\Program Files\Rune App\rune.exe".to_owned())
    );
    assert_eq!(
        parse_command_exe(r"C:\Apps\rune.exe --hidden"),
        Some(r"C:\Apps\rune.exe".to_owned())
    );
    assert_eq!(parse_command_exe("   "), None);
}

#[test]
fn windows_registry_state_and_hresult_classification() {
    let enabled_bytes = [0x02u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let disabled_bytes = [0x03u8, 0, 0, 0, 0x10, 0x20, 0, 0, 0, 0, 0, 0];
    assert!(!startup_approved_disabled(&enabled_bytes));
    assert!(startup_approved_disabled(&disabled_bytes));
    assert!(!startup_approved_disabled(&[]));

    assert_eq!(classify_registry_state(None, None), LoginItemStatus::Disabled);
    assert_eq!(classify_registry_state(Some(""), None), LoginItemStatus::Disabled);
    assert_eq!(
        classify_registry_state(Some(r#""C:\App\rune.exe""#), None),
        LoginItemStatus::Enabled
    );
    assert_eq!(
        classify_registry_state(Some(r#""C:\App\rune.exe""#), Some(&enabled_bytes)),
        LoginItemStatus::Enabled
    );
    assert_eq!(
        classify_registry_state(Some(r#""C:\App\rune.exe""#), Some(&disabled_bytes)),
        LoginItemStatus::RequiresApproval
    );

    assert!(is_hresult_not_found(HRESULT_FILE_NOT_FOUND));
    assert!(is_hresult_not_found(HRESULT_PATH_NOT_FOUND));
    assert!(!is_hresult_not_found(HRESULT_ACCESS_DENIED));
    assert!(is_hresult_access_denied(HRESULT_ACCESS_DENIED));
}

#[test]
fn linux_xdg_autostart_dir_and_desktop_escaping() {
    assert_eq!(desktop_filename("dev.rune.app"), "dev.rune.app.desktop");
    assert_eq!(desktop_filename("opencode-rune"), "opencode-rune.desktop");
    assert_eq!(desktop_filename("ai.opencode.desktop"), "ai.opencode.desktop.desktop");
    assert_eq!(desktop_filename("org.telegram.desktop"), "org.telegram.desktop.desktop");
    assert_eq!(desktop_filename("dev.rune.app.desktop"), "dev.rune.app.desktop.desktop");

    let abs_xdg = PathBuf::from(if cfg!(windows) { r"C:\xdg-config" } else { "/tmp/xdg-config" });
    let abs_home = PathBuf::from(if cfg!(windows) { r"C:\user-home" } else { "/home/tester" });

    assert_eq!(
        autostart_dir_from_env(|k| match k {
            "XDG_CONFIG_HOME" => Some(OsString::from(&abs_xdg)),
            "HOME" => Some(OsString::from(&abs_home)),
            _ => None,
        }),
        Some(abs_xdg.join("autostart")),
    );
    // Relative XDG_CONFIG_HOME must be ignored per XDG Base Directory spec.
    assert_eq!(
        autostart_dir_from_env(|k| match k {
            "XDG_CONFIG_HOME" => Some(OsString::from("relative/config")),
            "HOME" => Some(OsString::from(&abs_home)),
            _ => None,
        }),
        Some(abs_home.join(".config").join("autostart")),
    );
    assert_eq!(autostart_dir_from_env(|_| None), None);

    assert_eq!(escape_desktop_string(" Leading"), r"\sLeading");
    assert_eq!(escape_desktop_string(r"a\b"), r"a\\b");

    assert_eq!(format_exec_arg("/usr/bin/rune"), "/usr/bin/rune");
    assert_eq!(format_exec_arg("/opt/My App/rune"), r#""/opt/My App/rune""#);
    assert_eq!(format_exec_arg("100%"), "100%%");
    // Inside quotes: `$` becomes `\$` for Exec, then `\\$` for .desktop string escaping.
    assert_eq!(format_exec_arg("a $b"), r#""a \\$b""#);
    assert_eq!(
        format_exec_line("/opt/My App/rune", &["--hidden".into(), "--tag=100%".into()]),
        r#""/opt/My App/rune" --hidden --tag=100%%"#
    );
}

#[test]
fn linux_desktop_entry_parse_and_temp_dir_round_trip() {
    let entry = format_desktop_entry("Rune Notes", "/opt/Rune Notes/notes", &["--hidden".into()]);
    assert!(entry.contains("[Desktop Entry]\n"));
    assert!(entry.contains("Name=Rune Notes\n"));
    assert!(entry.contains("Exec=\"/opt/Rune Notes/notes\" --hidden\n"));
    assert_eq!(parse_desktop_entry_status(&entry), LoginItemStatus::Enabled);

    assert_eq!(
        parse_desktop_entry_status("[Desktop Entry]\nExec=/bin/app\nHidden=true\n"),
        LoginItemStatus::Disabled
    );
    assert_eq!(
        parse_desktop_entry_status(
            "[Desktop Entry]\nExec=/bin/app\nX-GNOME-Autostart-enabled=false\n"
        ),
        LoginItemStatus::Disabled
    );
    // Keys inside another section must not enable or disable the main [Desktop Entry].
    assert_eq!(
        parse_desktop_entry_status(
            "[Desktop Entry]\nExec=/bin/app\n\n[Desktop Action Extra]\nHidden=true\n"
        ),
        LoginItemStatus::Enabled
    );
    assert_eq!(
        parse_desktop_entry_status("[Desktop Entry]\nName=NoExec\n"),
        LoginItemStatus::Disabled
    );

    let temp_dir = std::env::temp_dir().join(format!(
        "rune-login-item-test-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("main").replace(':', "_")
    ));
    std::fs::remove_dir_all(&temp_dir).ok();

    let id = "dev.rune.test-app";
    assert_eq!(status_in_dir(&temp_dir, id, None, &[]), LoginItemStatus::Disabled);
    assert_eq!(
        enable_in_dir(&temp_dir, id, "Rune Test", "/opt/Rune Test/app", &["--minimized".into()]),
        Ok(LoginItemStatus::Enabled)
    );
    assert_eq!(status_in_dir(&temp_dir, id, None, &[]), LoginItemStatus::Enabled);
    let written = std::fs::read_to_string(temp_dir.join("dev.rune.test-app.desktop")).unwrap();
    assert!(written.contains("Name=Rune Test\n"));
    assert!(written.contains("Exec=\"/opt/Rune Test/app\" --minimized\n"));
    assert!(written.contains("X-Rune-AppId=dev.rune.test-app\n"));

    assert_eq!(disable_in_dir(&temp_dir, id, None, &[]), Ok(LoginItemStatus::Disabled));
    assert_eq!(status_in_dir(&temp_dir, id, None, &[]), LoginItemStatus::Disabled);
    assert!(!temp_dir.join("dev.rune.test-app.desktop").exists());
    // Idempotent second disable.
    assert_eq!(disable_in_dir(&temp_dir, id, None, &[]), Ok(LoginItemStatus::Disabled));

    std::fs::remove_dir_all(&temp_dir).ok();
}

#[test]
fn linux_desktop_entry_round_trip_preserves_trailing_desktop_segment() {
    let opts = LoginItemOptions::new().app_id("ai.opencode.desktop");
    assert_eq!(resolve_app_id(&opts), Ok("ai.opencode.desktop".to_owned()));
    assert_eq!(legacy_desktop_filename("ai.opencode.desktop"), Some("ai.opencode.desktop"));
    assert_eq!(legacy_desktop_filename("opencode-rune"), None);
    assert_eq!(legacy_desktop_filename(".desktop"), None);

    let temp_dir = std::env::temp_dir().join(format!(
        "rune-login-item-rdns-test-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("main").replace(':', "_")
    ));
    std::fs::remove_dir_all(&temp_dir).ok();

    let id = "ai.opencode.desktop";
    let exe = "/usr/bin/opencode";
    let args = ["--hidden".to_owned()];
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &args), LoginItemStatus::Disabled);
    // Disabling before the autostart directory exists stays idempotent and creates nothing.
    assert_eq!(disable_in_dir(&temp_dir, id, Some(exe), &args), Ok(LoginItemStatus::Disabled));
    assert!(!temp_dir.exists());
    assert_eq!(enable_in_dir(&temp_dir, id, "OpenCode", exe, &args), Ok(LoginItemStatus::Enabled));
    assert!(temp_dir.join("ai.opencode.desktop.desktop").is_file());
    assert!(!temp_dir.join("ai.opencode.desktop").exists());
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &args), LoginItemStatus::Enabled);
    assert_eq!(status_in_dir(&temp_dir, "ai.opencode", Some(exe), &[]), LoginItemStatus::Disabled);

    let written = std::fs::read_to_string(temp_dir.join("ai.opencode.desktop.desktop")).unwrap();
    assert!(written.contains("Name=OpenCode\n"));
    assert!(written.contains("Exec=/usr/bin/opencode --hidden\n"));
    assert!(written.contains("X-Rune-AppId=ai.opencode.desktop\n"));

    assert_eq!(disable_in_dir(&temp_dir, id, Some(exe), &args), Ok(LoginItemStatus::Disabled));
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &args), LoginItemStatus::Disabled);
    assert!(!temp_dir.join("ai.opencode.desktop.desktop").exists());

    std::fs::remove_dir_all(&temp_dir).ok();
}

#[test]
fn linux_legacy_desktop_suffix_upgrade_migrates_own_entry_and_protects_distinct_app() {
    let temp_dir = std::env::temp_dir().join(format!(
        "rune-login-item-legacy-test-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("main").replace(':', "_")
    ));
    std::fs::remove_dir_all(&temp_dir).ok();
    std::fs::create_dir_all(&temp_dir).unwrap();

    let id = "ai.opencode.desktop";
    let exe = "/opt/My App/opencode";
    let args = ["--hidden".to_owned()];
    let legacy_path = temp_dir.join("ai.opencode.desktop");
    let new_path = temp_dir.join("ai.opencode.desktop.desktop");

    // 1. Pre-fix legacy file (no X-Rune-AppId, exact Exec= match): status/enable/disable handle it.
    let legacy_contents = format_desktop_entry("OpenCode", exe, &args);
    std::fs::write(&legacy_path, &legacy_contents).unwrap();
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &args), LoginItemStatus::Enabled);
    assert_eq!(status_in_dir(&temp_dir, id, None, &args), LoginItemStatus::Disabled);
    // Unexpected extra/different flags on an untagged entry must NOT match (protects sibling profile).
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &[]), LoginItemStatus::Disabled);

    // Enabling writes the new `<app-id>.desktop` file and removes the legacy file (no duplicates).
    assert_eq!(enable_in_dir(&temp_dir, id, "OpenCode", exe, &args), Ok(LoginItemStatus::Enabled));
    assert!(new_path.is_file());
    assert!(!legacy_path.exists());
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &args), LoginItemStatus::Enabled);

    // Disabling removes both new and matching legacy entries cleanly.
    std::fs::write(&legacy_path, &legacy_contents).unwrap();
    assert_eq!(disable_in_dir(&temp_dir, id, Some(exe), &args), Ok(LoginItemStatus::Disabled));
    assert!(!new_path.exists());
    assert!(!legacy_path.exists());

    // Hidden matching legacy entry reports Disabled rather than Enabled.
    std::fs::write(&legacy_path, format!("{legacy_contents}Hidden=true\n")).unwrap();
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &args), LoginItemStatus::Disabled);
    assert_eq!(disable_in_dir(&temp_dir, id, Some(exe), &args), Ok(LoginItemStatus::Disabled));
    assert!(!legacy_path.exists());

    // Explicit X-Rune-AppId=<app_id> on a legacy file matches even without matching exe/args.
    std::fs::write(&legacy_path, format!("{legacy_contents}X-Rune-AppId={id}\n")).unwrap();
    assert_eq!(status_in_dir(&temp_dir, id, None, &[]), LoginItemStatus::Enabled);
    assert_eq!(disable_in_dir(&temp_dir, id, None, &[]), Ok(LoginItemStatus::Disabled));
    assert!(!legacy_path.exists());

    // Exact Exec= matching distinguishes Desktop Entry `%f` field codes from literal `%%f` args.
    let literal_pct_args = ["%f".to_owned()];
    let field_code_entry =
        format!("[Desktop Entry]\nType=Application\nName=FieldCode\nExec=\"{exe}\" %f\n");
    std::fs::write(&legacy_path, &field_code_entry).unwrap();
    assert_eq!(
        status_in_dir(&temp_dir, id, Some(exe), &literal_pct_args),
        LoginItemStatus::Disabled
    );
    assert_eq!(
        disable_in_dir(&temp_dir, id, Some(exe), &literal_pct_args),
        Ok(LoginItemStatus::Disabled)
    );
    assert_eq!(std::fs::read_to_string(&legacy_path).unwrap(), field_code_entry);
    let escaped_pct_entry = format_desktop_entry("OpenCode", exe, &literal_pct_args);
    std::fs::write(&legacy_path, &escaped_pct_entry).unwrap();
    assert_eq!(
        status_in_dir(&temp_dir, id, Some(exe), &literal_pct_args),
        LoginItemStatus::Enabled
    );
    assert_eq!(
        disable_in_dir(&temp_dir, id, Some(exe), &literal_pct_args),
        Ok(LoginItemStatus::Disabled)
    );
    assert!(!legacy_path.exists());

    // 2. Untagged `ai.opencode` entry (different exe OR different args) is never touched.
    for other_contents in [
        format_desktop_entry("Other App", "/usr/bin/other-app", &[]),
        format_desktop_entry("Other Profile", exe, &["--profile=cli".into()]),
    ] {
        std::fs::write(&legacy_path, &other_contents).unwrap();
        assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &[]), LoginItemStatus::Disabled);
        assert_eq!(
            enable_in_dir(&temp_dir, id, "OpenCode", exe, &[]),
            Ok(LoginItemStatus::Enabled)
        );
        assert!(new_path.is_file());
        assert_eq!(std::fs::read_to_string(&legacy_path).unwrap(), other_contents);
        assert_eq!(disable_in_dir(&temp_dir, id, Some(exe), &[]), Ok(LoginItemStatus::Disabled));
        assert!(!new_path.exists());
        assert_eq!(std::fs::read_to_string(&legacy_path).unwrap(), other_contents);
    }

    // 3. Distinct `ai.opencode` entry tagged with `X-Rune-AppId=ai.opencode` is never touched even
    // if it shares the same executable path and arguments.
    assert_eq!(
        enable_in_dir(&temp_dir, "ai.opencode", "OpenCode Base", exe, &[]),
        Ok(LoginItemStatus::Enabled)
    );
    let tagged_other = std::fs::read_to_string(&legacy_path).unwrap();
    assert!(tagged_other.contains("X-Rune-AppId=ai.opencode\n"));
    assert_eq!(status_in_dir(&temp_dir, id, Some(exe), &[]), LoginItemStatus::Disabled);
    assert_eq!(enable_in_dir(&temp_dir, id, "OpenCode", exe, &[]), Ok(LoginItemStatus::Enabled));
    assert!(new_path.is_file());
    assert_eq!(std::fs::read_to_string(&legacy_path).unwrap(), tagged_other);
    assert_eq!(disable_in_dir(&temp_dir, id, Some(exe), &[]), Ok(LoginItemStatus::Disabled));
    assert!(!new_path.exists());
    assert_eq!(std::fs::read_to_string(&legacy_path).unwrap(), tagged_other);

    std::fs::remove_dir_all(&temp_dir).ok();
}

#[test]
fn linux_autostart_exe_prefers_non_empty_appimage_env_and_quotes_spaces() {
    let mount_exe = || Ok(PathBuf::from("/tmp/.mount_RuneAbCdEf/usr/bin/rune"));

    // Unset $APPIMAGE falls back to current_exe().
    assert_eq!(
        autostart_exe_from_env(|_| None, mount_exe),
        Ok(PathBuf::from("/tmp/.mount_RuneAbCdEf/usr/bin/rune")),
    );

    // Empty $APPIMAGE falls back to current_exe().
    assert_eq!(
        autostart_exe_from_env(
            |k| (k == "APPIMAGE").then(|| OsString::from("")),
            mount_exe,
        ),
        Ok(PathBuf::from("/tmp/.mount_RuneAbCdEf/usr/bin/rune")),
    );

    // Non-empty $APPIMAGE overrides current_exe() (even if current_exe would fail).
    let appimage_simple = "/home/tester/Applications/Rune.AppImage";
    assert_eq!(
        autostart_exe_from_env(
            |k| (k == "APPIMAGE").then(|| OsString::from(appimage_simple)),
            || Err(std::io::Error::other("should not call current_exe")),
        ),
        Ok(PathBuf::from(appimage_simple)),
    );

    // $APPIMAGE with spaces is resolved and properly quoted in the generated Exec= line.
    let appimage_spaces = "/home/tester/My Apps/Rune Notes.AppImage";
    let resolved = autostart_exe_from_env(
        |k| (k == "APPIMAGE").then(|| OsString::from(appimage_spaces)),
        mount_exe,
    )
    .expect("non-empty APPIMAGE resolves");
    assert_eq!(resolved, PathBuf::from(appimage_spaces));
    let entry = format_desktop_entry(
        "Rune Notes",
        resolved.to_str().expect("valid UTF-8"),
        &["--hidden".into()],
    );
    assert!(
        entry.contains("Exec=\"/home/tester/My Apps/Rune Notes.AppImage\" --hidden\n"),
        "expected quoted AppImage Exec= line, got:\n{entry}"
    );
    assert_eq!(parse_desktop_entry_status(&entry), LoginItemStatus::Enabled);

    // Fallback propagates current_exe() errors when $APPIMAGE is unset.
    assert!(matches!(
        autostart_exe_from_env(
            |_| None,
            || Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        ),
        Err(LoginItemError::Failed(msg)) if msg.contains("current exe")
    ));
}

#[test]
fn macos_agent_plist_builder_validation_and_headless_isolation() {
    clear_memory_for_test();

    let default_opts = LoginItemOptions::new();
    assert_eq!(default_opts.macos_agent_plist_name(), None);
    assert_eq!(MacosServiceTarget::from_options(&default_opts), MacosServiceTarget::MainApp);

    // Setting app_id alone must NOT overload or select a macOS LaunchAgent plist.
    let app_id_only = LoginItemOptions::new().app_id("com.example.app").arg("--hidden");
    assert_eq!(app_id_only.macos_agent_plist_name(), None);
    assert_eq!(MacosServiceTarget::from_options(&app_id_only), MacosServiceTarget::MainApp);

    let agent_a = LoginItemOptions::new()
        .app_id("com.example.app")
        .arg("--background")
        .macos_agent_plist("com.example.job.plist");
    assert_eq!(agent_a.macos_agent_plist_name(), Some("com.example.job.plist"));
    assert_eq!(agent_a.app_id_override(), Some("com.example.app"));
    assert_eq!(agent_a.launch_args(), &["--background"]);
    assert_eq!(
        MacosServiceTarget::from_options(&agent_a),
        MacosServiceTarget::AgentPlist("com.example.job.plist")
    );

    let agent_b = LoginItemOptions::new()
        .app_id("com.example.app")
        .macos_agent_plist("com.example.sync.plist");

    // Main app and bundled LaunchAgents stay isolated in headless memory even with the same app_id.
    assert_eq!(status_with(&app_id_only), LoginItemStatus::Disabled);
    assert_eq!(status_with(&agent_a), LoginItemStatus::Disabled);
    assert_eq!(status_with(&agent_b), LoginItemStatus::Disabled);

    assert_eq!(enable_with(&agent_a), Ok(LoginItemStatus::Enabled));
    assert_eq!(status_with(&agent_a), LoginItemStatus::Enabled);
    assert_eq!(status_with(&app_id_only), LoginItemStatus::Disabled);
    assert_eq!(status_with(&agent_b), LoginItemStatus::Disabled);

    assert_eq!(enable_with(&app_id_only), Ok(LoginItemStatus::Enabled));
    assert_eq!(disable_with(&agent_a), Ok(LoginItemStatus::Disabled));
    assert_eq!(status_with(&app_id_only), LoginItemStatus::Enabled);
    assert_eq!(status_with(&agent_a), LoginItemStatus::Disabled);

    // Valid plist file names pass validation.
    for good in [
        "com.example.job.plist",
        "dev.rune.bg_worker-1.plist",
        "My App Helper.plist",
    ] {
        assert_eq!(validate_macos_agent_plist(good), Ok(good));
    }

    // Empty, whitespace, leading-dot, path-traversal, separator, control, and non-.plist names fail.
    for bad in [
        "",
        "   ",
        " com.example.job.plist",
        "com.example.job.plist ",
        ".plist",
        ".hidden.plist",
        "../escape.plist",
        "a/../b.plist",
        "Contents/Library/LaunchAgents/com.example.job.plist",
        r"sub\com.example.job.plist",
        "C:com.example.job.plist",
        "com.example..plist",
        "com.example.job\0.plist",
        "com.example.job\n.plist",
        "com.example.job\r.plist",
        "com.example.job\t.plist",
        "com.example.job",
        "com.example.job.PLIST",
        "com.example.job.plist.bak",
    ] {
        assert!(
            matches!(validate_macos_agent_plist(bad), Err(LoginItemError::Invalid(_))),
            "expected Invalid for macOS agent plist {bad:?}"
        );
        let opts = LoginItemOptions::new().macos_agent_plist(bad);
        assert_eq!(status_with(&opts), LoginItemStatus::Disabled);
        assert!(
            matches!(enable_with(&opts), Err(LoginItemError::Invalid(_))),
            "expected enable_with Invalid for macOS agent plist {bad:?}"
        );
        assert!(
            matches!(disable_with(&opts), Err(LoginItemError::Invalid(_))),
            "expected disable_with Invalid for macOS agent plist {bad:?}"
        );
    }
}

#[test]
fn macos_bundle_and_agent_plist_path_helpers() {
    assert_eq!(
        app_bundle_path(Some("dev.rune.notes"), Some("/Applications/Rune Notes.app")),
        Some(PathBuf::from("/Applications/Rune Notes.app")),
    );
    assert_eq!(app_bundle_path(None, Some("/Applications/Rune Notes.app")), None);
    assert_eq!(app_bundle_path(Some(""), Some("/Applications/Rune Notes.app")), None);
    assert_eq!(app_bundle_path(Some("dev.rune.notes"), None), None);
    assert_eq!(app_bundle_path(Some("dev.rune.notes"), Some("/usr/local/bin/rune")), None);

    let plist = agent_plist_path(Path::new("/Applications/Rune Notes.app"), "com.example.job.plist");
    assert_eq!(
        plist,
        PathBuf::from("/Applications/Rune Notes.app")
            .join("Contents")
            .join("Library")
            .join("LaunchAgents")
            .join("com.example.job.plist")
    );
    assert_eq!(LAUNCH_AGENTS_REL_DIR, "Contents/Library/LaunchAgents");
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RecordedTarget {
    MainApp,
    AgentPlist(String),
}

impl From<MacosServiceTarget<'_>> for RecordedTarget {
    fn from(target: MacosServiceTarget<'_>) -> Self {
        match target {
            MacosServiceTarget::MainApp => Self::MainApp,
            MacosServiceTarget::AgentPlist(name) => Self::AgentPlist(name.to_owned()),
        }
    }
}

struct FakeSmServiceState {
    status: LoginItemStatus,
    register_result: Result<LoginItemStatus, (LoginItemStatus, SmError)>,
    unregister_result: Result<LoginItemStatus, (LoginItemStatus, SmError)>,
}

struct FakeSmBackend {
    supports_main: bool,
    supports_agent: bool,
    supports_open_settings: bool,
    bundle_path: Option<PathBuf>,
    use_real_fs: bool,
    existing_plists: Vec<PathBuf>,
    nil_targets: Vec<RecordedTarget>,
    services: RefCell<BTreeMap<RecordedTarget, FakeSmServiceState>>,
    opened: RefCell<Vec<RecordedTarget>>,
    open_settings_calls: RefCell<usize>,
}

impl FakeSmBackend {
    fn new(bundle_path: Option<PathBuf>) -> Self {
        Self {
            supports_main: true,
            supports_agent: true,
            supports_open_settings: true,
            bundle_path,
            use_real_fs: false,
            existing_plists: Vec::new(),
            nil_targets: Vec::new(),
            services: RefCell::new(BTreeMap::new()),
            opened: RefCell::new(Vec::new()),
            open_settings_calls: RefCell::new(0),
        }
    }

    fn open_settings_calls(&self) -> usize {
        *self.open_settings_calls.borrow()
    }

    fn set_service(&self, target: RecordedTarget, state: FakeSmServiceState) {
        self.services.borrow_mut().insert(target, state);
    }

    fn take_opened(&self) -> Vec<RecordedTarget> {
        std::mem::take(&mut *self.opened.borrow_mut())
    }
}

impl SmBackend for FakeSmBackend {
    type Service = RecordedTarget;

    fn supports_target(&self, target: MacosServiceTarget<'_>) -> bool {
        match target {
            MacosServiceTarget::MainApp => self.supports_main,
            MacosServiceTarget::AgentPlist(_) => self.supports_agent,
        }
    }

    fn supports_open_settings(&self) -> bool {
        self.supports_open_settings
    }

    fn main_bundle_path(&self) -> Option<PathBuf> {
        self.bundle_path.clone()
    }

    fn plist_exists(&self, path: &Path) -> bool {
        if self.use_real_fs {
            path.is_file()
        } else {
            self.existing_plists.iter().any(|p| p == path)
        }
    }

    fn open_service(&self, target: MacosServiceTarget<'_>) -> Option<Self::Service> {
        let key = RecordedTarget::from(target);
        self.opened.borrow_mut().push(key.clone());
        if self.nil_targets.contains(&key) { None } else { Some(key) }
    }

    fn service_status(&self, service: &Self::Service) -> LoginItemStatus {
        self.services
            .borrow()
            .get(service)
            .map_or(LoginItemStatus::NotFound, |s| s.status)
    }

    fn register(&self, service: &Self::Service) -> Result<(), SmError> {
        let mut map = self.services.borrow_mut();
        let state = map.get_mut(service).expect("service configured in test");
        match state.register_result.clone() {
            Ok(after) => {
                state.status = after;
                Ok(())
            }
            Err((after, err)) => {
                state.status = after;
                Err(err)
            }
        }
    }

    fn unregister(&self, service: &Self::Service) -> Result<(), SmError> {
        let mut map = self.services.borrow_mut();
        let state = map.get_mut(service).expect("service configured in test");
        match state.unregister_result.clone() {
            Ok(after) => {
                state.status = after;
                Ok(())
            }
            Err((after, err)) => {
                state.status = after;
                Err(err)
            }
        }
    }

    fn open_settings(&self) {
        *self.open_settings_calls.borrow_mut() += 1;
    }
}

#[test]
fn macos_dispatch_handles_main_app_and_bundled_agent_without_fallback() {
    let temp_bundle = std::env::temp_dir().join(format!(
        "rune-login-item-macos-bundle-{}-{}.app",
        std::process::id(),
        std::thread::current().name().unwrap_or("main").replace(':', "_")
    ));
    std::fs::remove_dir_all(&temp_bundle).ok();
    let launch_agents = temp_bundle.join("Contents").join("Library").join("LaunchAgents");
    std::fs::create_dir_all(&launch_agents).unwrap();
    let job_plist = "com.example.job.plist";
    std::fs::write(launch_agents.join(job_plist), "<plist version=\"1.0\"/>").unwrap();
    // A directory with a .plist name must not satisfy `plist_exists` (`Path::is_file()`).
    std::fs::create_dir_all(launch_agents.join("com.example.dir.plist")).unwrap();

    let mut backend = FakeSmBackend::new(Some(temp_bundle.clone()));
    backend.use_real_fs = true;
    backend.set_service(
        RecordedTarget::MainApp,
        FakeSmServiceState {
            status: LoginItemStatus::Disabled,
            register_result: Ok(LoginItemStatus::Enabled),
            unregister_result: Ok(LoginItemStatus::Disabled),
        },
    );
    backend.set_service(
        RecordedTarget::AgentPlist(job_plist.into()),
        FakeSmServiceState {
            status: LoginItemStatus::Disabled,
            register_result: Ok(LoginItemStatus::Enabled),
            unregister_result: Ok(LoginItemStatus::Disabled),
        },
    );

    // 1. Default options (and app_id-only options) dispatch to MainApp.
    let main_opts = LoginItemOptions::new().app_id("com.example.app").arg("--hidden");
    assert_eq!(dispatch_status(&backend, &main_opts), LoginItemStatus::Disabled);
    assert_eq!(dispatch_enable(&backend, &main_opts), Ok(LoginItemStatus::Enabled));
    assert_eq!(dispatch_status(&backend, &main_opts), LoginItemStatus::Enabled);
    assert_eq!(dispatch_disable(&backend, &main_opts), Ok(LoginItemStatus::Disabled));
    assert_eq!(
        backend.take_opened(),
        vec![
            RecordedTarget::MainApp,
            RecordedTarget::MainApp,
            RecordedTarget::MainApp,
            RecordedTarget::MainApp,
        ]
    );

    // 2. Existing bundled LaunchAgent dispatches exclusively to AgentPlist (never MainApp).
    let agent_opts = LoginItemOptions::new()
        .app_id("com.example.app")
        .macos_agent_plist(job_plist);
    assert_eq!(dispatch_status(&backend, &agent_opts), LoginItemStatus::Disabled);
    assert_eq!(dispatch_enable(&backend, &agent_opts), Ok(LoginItemStatus::Enabled));
    assert_eq!(dispatch_status(&backend, &agent_opts), LoginItemStatus::Enabled);
    assert_eq!(dispatch_disable(&backend, &agent_opts), Ok(LoginItemStatus::Disabled));
    assert_eq!(
        backend.take_opened(),
        vec![
            RecordedTarget::AgentPlist(job_plist.into()),
            RecordedTarget::AgentPlist(job_plist.into()),
            RecordedTarget::AgentPlist(job_plist.into()),
            RecordedTarget::AgentPlist(job_plist.into()),
        ]
    );

    // 3. Missing plist returns NotFound on status and Failed on enable/disable, NEVER falling back.
    let missing_opts = LoginItemOptions::new().macos_agent_plist("com.example.missing.plist");
    assert_eq!(dispatch_status(&backend, &missing_opts), LoginItemStatus::NotFound);
    assert!(matches!(
        dispatch_enable(&backend, &missing_opts),
        Err(LoginItemError::Failed(msg))
            if msg.contains("com.example.missing.plist") && msg.contains(LAUNCH_AGENTS_REL_DIR)
    ));
    assert!(matches!(
        dispatch_disable(&backend, &missing_opts),
        Err(LoginItemError::Failed(msg))
            if msg.contains("com.example.missing.plist") && msg.contains(LAUNCH_AGENTS_REL_DIR)
    ));
    assert!(backend.take_opened().is_empty(), "missing plist must not open any SMAppService");

    // 4. A directory named like a plist is also treated as missing.
    let dir_opts = LoginItemOptions::new().macos_agent_plist("com.example.dir.plist");
    assert_eq!(dispatch_status(&backend, &dir_opts), LoginItemStatus::NotFound);
    assert!(matches!(dispatch_enable(&backend, &dir_opts), Err(LoginItemError::Failed(_))));
    assert!(backend.take_opened().is_empty());

    // 5. LaunchAgent approval-required and idempotent-disable match mainAppService semantics.
    backend.set_service(
        RecordedTarget::AgentPlist(job_plist.into()),
        FakeSmServiceState {
            status: LoginItemStatus::Disabled,
            register_result: Err((
                LoginItemStatus::RequiresApproval,
                SmError {
                    code: SM_ERROR_OPERATION_NOT_PERMITTED,
                    description: "Operation not permitted".into(),
                },
            )),
            unregister_result: Err((
                LoginItemStatus::Disabled,
                SmError { code: 3, description: "Job not found".into() },
            )),
        },
    );
    assert_eq!(dispatch_enable(&backend, &agent_opts), Ok(LoginItemStatus::RequiresApproval));
    assert_eq!(dispatch_disable(&backend, &agent_opts), Ok(LoginItemStatus::Disabled));

    // 6. Malformed plist rejected by SMAppService surfaces Failed (never silently succeeds).
    backend.set_service(
        RecordedTarget::AgentPlist(job_plist.into()),
        FakeSmServiceState {
            status: LoginItemStatus::NotFound,
            register_result: Err((
                LoginItemStatus::NotFound,
                SmError { code: 22, description: "Invalid property list".into() },
            )),
            unregister_result: Err((
                LoginItemStatus::NotFound,
                SmError { code: 22, description: "Invalid property list".into() },
            )),
        },
    );
    assert_eq!(
        dispatch_enable(&backend, &agent_opts),
        Err(LoginItemError::Failed("Invalid property list".into()))
    );
    assert_eq!(
        dispatch_disable(&backend, &agent_opts),
        Err(LoginItemError::Failed("Invalid property list".into()))
    );

    std::fs::remove_dir_all(&temp_bundle).ok();
}

#[test]
fn macos_dispatch_handles_pre_macos13_unbundled_and_nil_service() {
    let agent_opts = LoginItemOptions::new().macos_agent_plist("com.example.job.plist");
    let main_opts = LoginItemOptions::new();

    // Older macOS (< 13) where SMAppService selector is unavailable.
    let mut old_macos = FakeSmBackend::new(Some(PathBuf::from("/Applications/Rune.app")));
    old_macos.supports_main = false;
    old_macos.supports_agent = false;
    assert_eq!(dispatch_status(&old_macos, &main_opts), LoginItemStatus::Unsupported);
    assert_eq!(dispatch_status(&old_macos, &agent_opts), LoginItemStatus::Unsupported);
    assert!(matches!(dispatch_enable(&old_macos, &agent_opts), Err(LoginItemError::Unsupported(_))));
    assert!(matches!(dispatch_disable(&old_macos, &agent_opts), Err(LoginItemError::Unsupported(_))));

    // Unbundled binary on macOS 13+.
    let unbundled = FakeSmBackend::new(None);
    assert_eq!(dispatch_status(&unbundled, &main_opts), LoginItemStatus::NotFound);
    assert_eq!(dispatch_status(&unbundled, &agent_opts), LoginItemStatus::NotFound);
    assert!(matches!(dispatch_enable(&unbundled, &agent_opts), Err(LoginItemError::Unsupported(_))));
    assert!(matches!(dispatch_disable(&unbundled, &agent_opts), Err(LoginItemError::Unsupported(_))));

    // SMAppService returning nil for an existing plist never falls back to MainApp.
    let bundle = PathBuf::from("/Applications/Rune.app");
    let mut nil_backend = FakeSmBackend::new(Some(bundle.clone()));
    nil_backend
        .existing_plists
        .push(agent_plist_path(&bundle, "com.example.job.plist"));
    nil_backend
        .nil_targets
        .push(RecordedTarget::AgentPlist("com.example.job.plist".into()));
    assert_eq!(dispatch_status(&nil_backend, &agent_opts), LoginItemStatus::NotFound);
    assert!(matches!(
        dispatch_enable(&nil_backend, &agent_opts),
        Err(LoginItemError::Failed(msg)) if msg.contains("com.example.job.plist")
    ));
    assert!(matches!(
        dispatch_disable(&nil_backend, &agent_opts),
        Err(LoginItemError::Failed(msg)) if msg.contains("com.example.job.plist")
    ));
    assert_eq!(
        nil_backend.take_opened(),
        vec![
            RecordedTarget::AgentPlist("com.example.job.plist".into()),
            RecordedTarget::AgentPlist("com.example.job.plist".into()),
            RecordedTarget::AgentPlist("com.example.job.plist".into()),
        ]
    );
}

#[test]
fn open_settings_is_noop_in_headless_mode() {
    assert_eq!(open_settings(), Ok(()));
    assert_eq!(open_settings(), Ok(()));
}

#[test]
fn macos_dispatch_open_settings_invokes_backend_and_gates_pre_macos13() {
    let bundled = FakeSmBackend::new(Some(PathBuf::from("/Applications/Rune.app")));
    assert_eq!(dispatch_open_settings(&bundled), Ok(()));
    assert_eq!(bundled.open_settings_calls(), 1);
    assert!(bundled.take_opened().is_empty());

    // Opening System Settings is a class-level action and does not require a .app bundle.
    let unbundled = FakeSmBackend::new(None);
    assert_eq!(dispatch_open_settings(&unbundled), Ok(()));
    assert_eq!(unbundled.open_settings_calls(), 1);
    assert!(unbundled.take_opened().is_empty());

    // Older macOS (< 13) where +[SMAppService openSystemSettingsLoginItems] is unavailable.
    let mut old_macos = FakeSmBackend::new(Some(PathBuf::from("/Applications/Rune.app")));
    old_macos.supports_open_settings = false;
    assert!(matches!(
        dispatch_open_settings(&old_macos),
        Err(LoginItemError::Unsupported(msg)) if msg.contains("macOS 13")
    ));
    assert_eq!(old_macos.open_settings_calls(), 0);
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_live_open_settings_returns_unsupported() {
    assert!(matches!(super::system::open_settings(), Err(LoginItemError::Unsupported(_))));
}
