use std::ffi::OsString;
use std::path::PathBuf;

use super::linux::{
    autostart_dir_from_env, autostart_exe_from_env, desktop_filename, disable_in_dir,
    enable_in_dir, escape_desktop_string, format_desktop_entry, format_exec_arg,
    format_exec_line, parse_desktop_entry_status, status_in_dir,
};
use super::macos::{
    SM_ERROR_OPERATION_NOT_PERMITTED, SM_STATUS_ENABLED, SM_STATUS_NOT_FOUND,
    SM_STATUS_NOT_REGISTERED, SM_STATUS_REQUIRES_APPROVAL, classify_register_error,
    classify_unregister_error, map_sm_status,
};
use super::windows::{
    HRESULT_ACCESS_DENIED, HRESULT_FILE_NOT_FOUND, HRESULT_PATH_NOT_FOUND,
    classify_registry_state, format_command, is_hresult_access_denied, is_hresult_not_found,
    parse_command_exe, quote_win32_arg, startup_approved_disabled,
};
use super::{
    LoginItemError, LoginItemOptions, LoginItemStatus, clear_memory_for_test, disable_with,
    enable_with, login_item_status, resolve_app_id, resolve_display_name, set_enabled_with,
    set_login_item, status_with,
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
    assert_eq!(desktop_filename("dev.rune.app.desktop"), "dev.rune.app.desktop");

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
    assert_eq!(status_in_dir(&temp_dir, id), LoginItemStatus::Disabled);
    assert_eq!(
        enable_in_dir(&temp_dir, id, "Rune Test", "/opt/Rune Test/app", &["--minimized".into()]),
        Ok(LoginItemStatus::Enabled)
    );
    assert_eq!(status_in_dir(&temp_dir, id), LoginItemStatus::Enabled);
    let written = std::fs::read_to_string(temp_dir.join("dev.rune.test-app.desktop")).unwrap();
    assert!(written.contains("Name=Rune Test\n"));
    assert!(written.contains("Exec=\"/opt/Rune Test/app\" --minimized\n"));

    assert_eq!(disable_in_dir(&temp_dir, id), Ok(LoginItemStatus::Disabled));
    assert_eq!(status_in_dir(&temp_dir, id), LoginItemStatus::Disabled);
    assert!(!temp_dir.join("dev.rune.test-app.desktop").exists());
    // Idempotent second disable.
    assert_eq!(disable_in_dir(&temp_dir, id), Ok(LoginItemStatus::Disabled));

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
