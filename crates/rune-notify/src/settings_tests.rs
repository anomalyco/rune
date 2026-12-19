use std::sync::{Mutex, OnceLock};

use crate::settings::{
    ANDROID_ACTION_APP_NOTIFICATION_SETTINGS, ANDROID_ACTION_APPLICATION_DETAILS_SETTINGS,
    ANDROID_EXTRA_APP_PACKAGE, AndroidLaunchOutcome, AndroidSettingsIntent, MACOS_SETTINGS_URL,
    WINDOWS_SETTINGS_URI, android_settings_intent_flags, android_settings_intents,
    dispatch_android_open_settings, dispatch_macos_open_settings, macos_settings_candidates,
    macos_settings_url, percent_encode_query_value, select_ios_settings_url,
    swap_headless_for_thread, unsupported_for_platform, windows_shell_execute_result,
};
use crate::{
    MEMORY_ENV, OpenSettingsError, is_headless, open_settings, open_settings_supported,
    take_open_settings_requests,
};

fn headless_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[test]
fn macos_settings_url_handles_bundle_id_absent_empty_and_special_chars() {
    assert_eq!(macos_settings_url(None), MACOS_SETTINGS_URL);
    assert_eq!(macos_settings_url(Some("")), MACOS_SETTINGS_URL);
    assert_eq!(macos_settings_url(Some("   \t ")), MACOS_SETTINGS_URL);
    assert_eq!(macos_settings_url(Some("com.example\0bad")), MACOS_SETTINGS_URL);
    assert_eq!(macos_settings_url(Some("com.example\nbad")), MACOS_SETTINGS_URL);
    assert_eq!(macos_settings_url(Some("com.example\rbad")), MACOS_SETTINGS_URL);

    // Typical reverse-DNS bundle identifiers stay unescaped.
    assert_eq!(
        macos_settings_url(Some("com.example.MyApp")),
        "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.example.MyApp"
    );
    assert_eq!(
        macos_settings_url(Some("  ai.opencode.rune-app_1~beta  ")),
        "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=ai.opencode.rune-app_1~beta"
    );

    // Query delimiters, spaces, percent signs, and non-ASCII UTF-8 bytes are percent-encoded.
    assert_eq!(
        macos_settings_url(Some("com.example.My App&x=1#frag?q=%20")),
        "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.example.My%20App%26x%3D1%23frag%3Fq%3D%2520"
    );
    assert_eq!(
        macos_settings_url(Some("com.example.café")),
        "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.example.caf%C3%A9"
    );
    assert_eq!(percent_encode_query_value("a+b/c:d"), "a%2Bb%2Fc%3Ad");
}

#[test]
fn macos_settings_candidates_and_fallback_dispatch() {
    assert_eq!(
        macos_settings_candidates(Some("com.example.app")),
        vec![
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.example.app"
                .to_owned(),
            MACOS_SETTINGS_URL.to_owned(),
        ]
    );
    assert_eq!(macos_settings_candidates(None), vec![MACOS_SETTINGS_URL.to_owned()]);

    // Stops immediately when the app-specific URL opens.
    let mut tried = Vec::new();
    let res = dispatch_macos_open_settings(Some("com.example.app"), |url| {
        tried.push(url.to_owned());
        Ok(())
    });
    assert_eq!(res, Ok(()));
    assert_eq!(
        tried,
        vec![
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.example.app"
        ]
    );

    // Falls back to the Notifications pane URL when the app-specific URL fails.
    let mut tried = Vec::new();
    let res = dispatch_macos_open_settings(Some("com.example.app"), |url| {
        tried.push(url.to_owned());
        if url.contains("?id=") {
            Err(OpenSettingsError::Failed("specific entry refused".into()))
        } else {
            Ok(())
        }
    });
    assert_eq!(res, Ok(()));
    assert_eq!(
        tried,
        vec![
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=com.example.app",
            MACOS_SETTINGS_URL,
        ]
    );

    // Propagates failure if both the specific URL and fallback fail.
    let mut tried = Vec::new();
    let res = dispatch_macos_open_settings(Some("com.example.app"), |url| {
        tried.push(url.to_owned());
        Err(OpenSettingsError::Failed(format!("refused {url}")))
    });
    assert!(matches!(res, Err(OpenSettingsError::Failed(msg)) if msg.contains(MACOS_SETTINGS_URL)));
    assert_eq!(tried.len(), 2);

    // Does not retry when the backend reports Unsupported.
    let mut tried = Vec::new();
    let res = dispatch_macos_open_settings(Some("com.example.app"), |url| {
        tried.push(url.to_owned());
        Err(OpenSettingsError::Unsupported("older macOS".into()))
    });
    assert!(matches!(res, Err(OpenSettingsError::Unsupported(_))));
    assert_eq!(tried.len(), 1);
}

#[test]
fn windows_settings_uri_and_shell_execute_result_mapping() {
    assert_eq!(WINDOWS_SETTINGS_URI, "ms-settings:notifications");
    assert_eq!(windows_shell_execute_result(33), Ok(()));
    assert_eq!(windows_shell_execute_result(42), Ok(()));
    assert_eq!(
        windows_shell_execute_result(32),
        Err(OpenSettingsError::Failed("ShellExecuteW returned 32".into()))
    );
    assert_eq!(
        windows_shell_execute_result(0),
        Err(OpenSettingsError::Failed("ShellExecuteW returned 0".into()))
    );
    assert_eq!(
        windows_shell_execute_result(2),
        Err(OpenSettingsError::Failed("ShellExecuteW returned 2".into()))
    );
}

#[test]
fn ios_settings_url_selection_prefers_notification_settings_then_app_settings() {
    assert_eq!(
        select_ios_settings_url(Some("app-settings:notif"), Some("app-settings:")),
        Some("app-settings:notif")
    );
    assert_eq!(
        select_ios_settings_url(None, Some("app-settings:")),
        Some("app-settings:")
    );
    assert_eq!(
        select_ios_settings_url(Some(""), Some("app-settings:")),
        Some("app-settings:")
    );
    assert_eq!(select_ios_settings_url(None, None), None);
    assert_eq!(select_ios_settings_url(Some(""), Some("")), None);
}

#[test]
fn open_settings_error_display_and_unsupported_helper() {
    let unsupported = unsupported_for_platform();
    assert!(unsupported.is_unsupported());
    assert!(unsupported.to_string().contains("unsupported"));

    let failed = OpenSettingsError::Failed("no handler".into());
    assert!(!failed.is_unsupported());
    assert!(failed.to_string().contains("no handler"));
    assert_eq!(MEMORY_ENV, "RUNE_NOTIFY");
}

#[test]
fn headless_open_settings_records_and_drains_requests() {
    let _guard = headless_lock();
    assert!(is_headless());
    let _ = take_open_settings_requests();

    assert_eq!(open_settings(), Ok(()));
    assert_eq!(open_settings(), Ok(()));
    assert_eq!(take_open_settings_requests(), 2);
    assert_eq!(take_open_settings_requests(), 0);
}

#[test]
fn android_settings_intents_flags_and_fallback_dispatch() {
    assert_eq!(
        ANDROID_ACTION_APP_NOTIFICATION_SETTINGS,
        "android.settings.APP_NOTIFICATION_SETTINGS"
    );
    assert_eq!(
        ANDROID_EXTRA_APP_PACKAGE,
        "android.provider.extra.APP_PACKAGE"
    );
    assert_eq!(
        ANDROID_ACTION_APPLICATION_DETAILS_SETTINGS,
        "android.settings.APPLICATION_DETAILS_SETTINGS"
    );
    assert_eq!(
        AndroidSettingsIntent::AppNotificationSettings.action(),
        ANDROID_ACTION_APP_NOTIFICATION_SETTINGS
    );
    assert_eq!(
        AndroidSettingsIntent::ApplicationDetailsSettings.action(),
        ANDROID_ACTION_APPLICATION_DETAILS_SETTINGS
    );

    assert_eq!(android_settings_intent_flags(true), 0);
    assert_eq!(
        android_settings_intent_flags(false),
        crate::android_format::INTENT_FLAG_ACTIVITY_NEW_TASK
    );

    for api in [0, 21, 25] {
        assert_eq!(
            android_settings_intents(api),
            &[AndroidSettingsIntent::ApplicationDetailsSettings]
        );
    }
    for api in [26, 33, 35] {
        assert_eq!(
            android_settings_intents(api),
            &[
                AndroidSettingsIntent::AppNotificationSettings,
                AndroidSettingsIntent::ApplicationDetailsSettings,
            ]
        );
    }

    // API 33+: stops immediately when APP_NOTIFICATION_SETTINGS starts.
    let mut tried = Vec::new();
    let res = dispatch_android_open_settings(33, |intent| {
        tried.push(intent);
        AndroidLaunchOutcome::Started
    });
    assert_eq!(res, Ok(()));
    assert_eq!(tried, vec![AndroidSettingsIntent::AppNotificationSettings]);

    // API 26+: falls back to APPLICATION_DETAILS_SETTINGS on ActivityNotFoundException.
    let mut tried = Vec::new();
    let res = dispatch_android_open_settings(26, |intent| {
        tried.push(intent);
        match intent {
            AndroidSettingsIntent::AppNotificationSettings => {
                AndroidLaunchOutcome::ActivityNotFound("missing notification screen".into())
            }
            AndroidSettingsIntent::ApplicationDetailsSettings => AndroidLaunchOutcome::Started,
        }
    });
    assert_eq!(res, Ok(()));
    assert_eq!(
        tried,
        vec![
            AndroidSettingsIntent::AppNotificationSettings,
            AndroidSettingsIntent::ApplicationDetailsSettings,
        ]
    );

    // Does not fall back on non-ActivityNotFound errors (for example SecurityException).
    let mut tried = Vec::new();
    let res = dispatch_android_open_settings(33, |intent| {
        tried.push(intent);
        AndroidLaunchOutcome::Failed("java.lang.SecurityException: denied".into())
    });
    assert_eq!(
        res,
        Err(OpenSettingsError::Failed(
            "java.lang.SecurityException: denied".into()
        ))
    );
    assert_eq!(tried, vec![AndroidSettingsIntent::AppNotificationSettings]);

    // Propagates failure if every candidate reports ActivityNotFound.
    let mut tried = Vec::new();
    let res = dispatch_android_open_settings(33, |intent| {
        tried.push(intent);
        AndroidLaunchOutcome::ActivityNotFound(format!("missing {}", intent.action()))
    });
    assert!(
        matches!(res, Err(OpenSettingsError::Failed(msg)) if msg.contains(ANDROID_ACTION_APPLICATION_DETAILS_SETTINGS))
    );
    assert_eq!(tried.len(), 2);

    // API < 26: skips APP_NOTIFICATION_SETTINGS and tries APPLICATION_DETAILS_SETTINGS only.
    let mut tried = Vec::new();
    let res = dispatch_android_open_settings(25, |intent| {
        tried.push(intent);
        AndroidLaunchOutcome::Started
    });
    assert_eq!(res, Ok(()));
    assert_eq!(
        tried,
        vec![AndroidSettingsIntent::ApplicationDetailsSettings]
    );
}

#[test]
fn open_settings_supported_matches_target_platform() {
    let expected = cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    ));
    assert_eq!(open_settings_supported(), expected);
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "ios",
    target_os = "android"
)))]
#[test]
fn unsupported_platform_live_open_settings_returns_unsupported() {
    let _guard = headless_lock();
    let prev = swap_headless_for_thread(Some(false));
    let res = open_settings();
    swap_headless_for_thread(prev);
    assert!(matches!(res, Err(OpenSettingsError::Unsupported(_))));
}

#[cfg(target_os = "android")]
#[test]
fn android_uninitialized_live_open_settings_returns_failed() {
    let _guard = headless_lock();
    let prev = swap_headless_for_thread(Some(false));
    let res = open_settings();
    swap_headless_for_thread(prev);
    assert!(matches!(res, Err(OpenSettingsError::Failed(_))));
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "ios",
    target_os = "android"
))]
#[test]
fn thread_local_headless_override_toggles_cleanly() {
    let _guard = headless_lock();
    let prev = swap_headless_for_thread(Some(false));
    assert!(!is_headless());
    let mid = swap_headless_for_thread(Some(true));
    assert_eq!(mid, Some(false));
    assert!(is_headless());
    swap_headless_for_thread(prev);
}

#[test]
fn rune_core_headless_signal_automatically_engages_recording() {
    let _guard = headless_lock();
    assert!(!crate::settings::is_headless_with(None, false, false, false, false, false));
    assert!(crate::settings::is_headless_with(None, false, false, true, false, false));
    assert!(crate::settings::is_headless_with(None, false, false, false, true, false));
    assert!(crate::settings::is_headless_with(None, false, false, false, false, true));

    // Live `rune_core::headless` thread-local signal flows into `is_headless_with` even when
    // `cfg!(test)` is treated as false (matching downstream app integration tests).
    let prev = rune_core::headless::swap_headless_for_thread(Some(false));
    assert!(!crate::settings::is_headless_with(
        None,
        false,
        false,
        rune_core::headless::is_headless(),
        false,
        false,
    ));
    let mid = rune_core::headless::swap_headless_for_thread(Some(true));
    assert_eq!(mid, Some(false));
    assert!(crate::settings::is_headless_with(
        None,
        false,
        false,
        rune_core::headless::is_headless(),
        false,
        false,
    ));
    rune_core::headless::set_headless_for_thread(prev);

    // Scoped headless guard counter also suppresses host OS launches on worker threads.
    rune_core::headless::enter_scoped_headless();
    assert!(crate::settings::is_headless_with(
        None,
        false,
        false,
        false,
        rune_core::headless::any_scoped_headless_active(),
        false,
    ));
    rune_core::headless::exit_scoped_headless();
}
