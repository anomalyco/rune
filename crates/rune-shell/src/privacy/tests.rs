use std::sync::{Arc, Mutex};

use super::macos::{
    is_valid_usage_description, map_av_authorization_status, usage_description_key,
};
use super::{
    Permission, PermissionStatus, PrivacyError, SystemSettingsPane, clear_headless_state,
    clear_headless_status, macos_settings_uri, open_app_settings, open_privacy_settings,
    open_settings_supported, open_system_settings, request, set_headless_request_result,
    set_headless_status, status, take_open_settings_requests, windows_settings_uri,
};

static TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn settings_uris_and_permission_conversion_match_platform_contracts() {
    assert_eq!(
        SystemSettingsPane::from(Permission::Accessibility),
        SystemSettingsPane::Accessibility
    );
    assert_eq!(
        SystemSettingsPane::from_permission(Permission::ScreenRecording),
        SystemSettingsPane::ScreenRecording
    );
    assert_eq!(
        SystemSettingsPane::from_permission(Permission::InputMonitoring),
        SystemSettingsPane::InputMonitoring
    );
    assert_eq!(
        SystemSettingsPane::from_permission(Permission::Microphone),
        SystemSettingsPane::Microphone
    );
    assert_eq!(
        SystemSettingsPane::from_permission(Permission::Camera),
        SystemSettingsPane::Camera
    );

    assert_eq!(
        macos_settings_uri(SystemSettingsPane::Accessibility),
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
    );
    assert_eq!(
        macos_settings_uri(SystemSettingsPane::ScreenRecording),
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
    );
    assert_eq!(
        macos_settings_uri(SystemSettingsPane::InputMonitoring),
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")
    );
    assert_eq!(
        macos_settings_uri(SystemSettingsPane::Microphone),
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
    );
    assert_eq!(
        macos_settings_uri(SystemSettingsPane::Camera),
        Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Camera")
    );
    assert_eq!(
        macos_settings_uri(SystemSettingsPane::Storage),
        Some("x-apple.systempreferences:com.apple.settings.Storage")
    );
    assert_eq!(macos_settings_uri(SystemSettingsPane::App), None);

    assert_eq!(
        windows_settings_uri(SystemSettingsPane::Microphone),
        Some("ms-settings:privacy-microphone")
    );
    assert_eq!(
        windows_settings_uri(SystemSettingsPane::Camera),
        Some("ms-settings:privacy-webcam")
    );
    assert_eq!(
        windows_settings_uri(SystemSettingsPane::Storage),
        Some("ms-settings:storagesense")
    );
    assert_eq!(
        windows_settings_uri(SystemSettingsPane::Accessibility),
        None
    );
    assert_eq!(
        windows_settings_uri(SystemSettingsPane::ScreenRecording),
        None
    );
    assert_eq!(
        windows_settings_uri(SystemSettingsPane::InputMonitoring),
        None
    );
    assert_eq!(windows_settings_uri(SystemSettingsPane::App), None);

    for pane in [
        SystemSettingsPane::Accessibility,
        SystemSettingsPane::ScreenRecording,
        SystemSettingsPane::InputMonitoring,
        SystemSettingsPane::Microphone,
        SystemSettingsPane::Camera,
        SystemSettingsPane::Storage,
        SystemSettingsPane::App,
    ] {
        #[cfg(target_os = "macos")]
        assert_eq!(
            open_settings_supported(pane),
            macos_settings_uri(pane).is_some()
        );
        #[cfg(target_os = "windows")]
        assert_eq!(
            open_settings_supported(pane),
            windows_settings_uri(pane).is_some()
        );
        #[cfg(any(target_os = "ios", target_os = "android"))]
        assert_eq!(
            open_settings_supported(pane),
            matches!(pane, SystemSettingsPane::App)
        );
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "ios",
            target_os = "android",
        )))]
        assert!(!open_settings_supported(pane));
    }
}

#[test]
fn macos_status_mapping_and_usage_keys_and_helpers() {
    assert_eq!(
        map_av_authorization_status(0),
        PermissionStatus::NotDetermined
    );
    assert_eq!(map_av_authorization_status(1), PermissionStatus::Restricted);
    assert_eq!(map_av_authorization_status(2), PermissionStatus::Denied);
    assert_eq!(map_av_authorization_status(3), PermissionStatus::Granted);
    assert_eq!(
        map_av_authorization_status(99),
        PermissionStatus::Unsupported
    );

    assert_eq!(
        usage_description_key(Permission::Microphone),
        Some("NSMicrophoneUsageDescription")
    );
    assert_eq!(
        usage_description_key(Permission::Camera),
        Some("NSCameraUsageDescription")
    );
    assert_eq!(usage_description_key(Permission::Accessibility), None);
    assert_eq!(usage_description_key(Permission::ScreenRecording), None);
    assert_eq!(usage_description_key(Permission::InputMonitoring), None);

    assert!(PermissionStatus::Granted.is_granted());
    assert!(PermissionStatus::Granted.is_supported());
    assert!(!PermissionStatus::Denied.is_granted());
    assert!(PermissionStatus::Denied.is_supported());
    assert!(!PermissionStatus::Unsupported.is_granted());
    assert!(!PermissionStatus::Unsupported.is_supported());

    assert!(
        PrivacyError::Unsupported("none".into())
            .to_string()
            .contains("none")
    );
    assert!(
        PrivacyError::Failed("boom".into())
            .to_string()
            .contains("boom")
    );
}

#[test]
fn headless_overrides_request_and_settings_recording() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_headless_state();

    assert_eq!(
        status(Permission::ScreenRecording),
        PermissionStatus::Unsupported
    );
    assert!(take_open_settings_requests().is_empty());

    set_headless_status(Permission::Microphone, PermissionStatus::NotDetermined);
    assert_eq!(
        status(Permission::Microphone),
        PermissionStatus::NotDetermined
    );

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_a = Arc::clone(&seen);
    request(Permission::Microphone, move |s| {
        seen_a.lock().unwrap().push(s);
    });
    assert_eq!(*seen.lock().unwrap(), vec![PermissionStatus::NotDetermined]);

    set_headless_request_result(Permission::Microphone, PermissionStatus::Granted);
    let seen_b = Arc::clone(&seen);
    request(Permission::Microphone, move |s| {
        seen_b.lock().unwrap().push(s);
    });
    assert_eq!(
        *seen.lock().unwrap(),
        vec![PermissionStatus::NotDetermined, PermissionStatus::Granted]
    );
    assert_eq!(status(Permission::Microphone), PermissionStatus::Granted);

    clear_headless_status(Permission::Microphone);
    assert_eq!(
        status(Permission::Microphone),
        PermissionStatus::Unsupported
    );

    assert_eq!(open_system_settings(SystemSettingsPane::Storage), Ok(()));
    assert_eq!(open_privacy_settings(Permission::Accessibility), Ok(()));
    assert_eq!(open_system_settings(SystemSettingsPane::App), Ok(()));
    assert_eq!(open_app_settings(), Ok(()));
    assert_eq!(
        take_open_settings_requests(),
        vec![
            SystemSettingsPane::Storage,
            SystemSettingsPane::Accessibility,
            SystemSettingsPane::App,
            SystemSettingsPane::App,
        ]
    );
    assert!(take_open_settings_requests().is_empty());

    clear_headless_state();
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[test]
fn app_settings_pane_reports_unsupported_live_off_mobile() {
    assert!(!open_settings_supported(SystemSettingsPane::App));
    let err = super::open_system_settings_live(SystemSettingsPane::App)
        .expect_err("App settings pane is only supported on iOS and Android");
    assert!(matches!(err, PrivacyError::Unsupported(ref msg) if msg.contains("App")));
}

#[test]
fn usage_description_validation_rejects_missing_and_blank() {
    // Non-`NSString` `Info.plist` entries are rejected via `isKindOfClass:` in `macos::live`
    // before reaching `is_valid_usage_description`.
    assert!(!is_valid_usage_description(None));
    assert!(!is_valid_usage_description(Some("")));
    assert!(!is_valid_usage_description(Some("   \n\t")));
    assert!(!is_valid_usage_description(Some("\u{00A0}\u{2003}")));
    assert!(is_valid_usage_description(Some("Needed for voice")));
    assert!(is_valid_usage_description(Some("  Needed for voice  ")));
}
