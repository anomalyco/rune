use super::*;
use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

const ALL: Caps = Caps { actions: true, markup: true };

#[test]
fn caps_come_from_the_server_list() {
    let caps = Caps::from_list(&["body".into(), "actions".into(), "body-markup".into()]);
    assert_eq!(caps, ALL);
    assert_eq!(Caps::from_list(&["body".into()]), Caps::default());
}

#[test]
fn actions_list_the_default_then_buttons_but_no_text_boxes() {
    let n = Notification::new("m-1", "New mail")
        .action("archive", "Archive")
        .reply("answer", "Reply…", "Send");
    assert_eq!(actions_for(&n, ALL), ["default", "", "archive", "Archive"]);
    assert!(actions_for(&n, Caps { actions: false, markup: true }).is_empty());
}

#[test]
fn body_is_escaped_only_for_a_markup_server() {
    assert_eq!(body_for("a <b> & c", ALL), "a &lt;b&gt; &amp; c");
    assert_eq!(body_for("a <b> & c", Caps::default()), "a <b> & c");
}

#[test]
fn a_click_carries_the_posted_info_its_button_and_token() {
    let info = vec![("message".to_owned(), "42".to_owned())];
    let click = click_for("m-1", &info, "default", None);
    assert_eq!(click, Click { id: "m-1".into(), info: info.clone() });
    assert_eq!(click.action(), None);
    let click = click_for("m-1", &info, "archive", Some("tok".into()));
    assert_eq!(click.get("message"), Some("42"));
    assert_eq!(click.action(), Some("archive"));
    assert_eq!(click.activation_token(), Some("tok"));
}

#[test]
fn backend_status_maps_to_permission_and_availability() {
    assert_eq!(BackendStatus::Ready.permission(), Permission::Allowed);
    assert!(BackendStatus::Ready.is_available());
    assert_eq!(BackendStatus::Denied.permission(), Permission::Denied);
    assert!(!BackendStatus::Denied.is_available());
    assert_eq!(BackendStatus::Unavailable.permission(), Permission::Unavailable);
    assert!(!BackendStatus::Unavailable.is_available());
}

#[test]
fn status_transitions_emit_only_on_initial_probe_or_change() {
    let mut slot = None;
    assert_eq!(
        apply_status_transition(&mut slot, BackendStatus::Unavailable),
        Some(Permission::Unavailable)
    );
    assert_eq!(apply_status_transition(&mut slot, BackendStatus::Unavailable), None);
    assert_eq!(apply_status_transition(&mut slot, BackendStatus::Ready), Some(Permission::Allowed));
    assert_eq!(apply_status_transition(&mut slot, BackendStatus::Ready), None);
    assert_eq!(apply_status_transition(&mut slot, BackendStatus::Denied), Some(Permission::Denied));
    assert_eq!(apply_status_transition(&mut slot, BackendStatus::Denied), None);
    assert_eq!(apply_status_transition(&mut slot, BackendStatus::Ready), Some(Permission::Allowed));
}

#[test]
fn dbus_error_names_distinguish_access_denied_from_unavailable_and_other() {
    assert_eq!(
        classify_dbus_error_name("org.freedesktop.DBus.Error.AccessDenied"),
        DbusErrorKind::AccessDenied
    );
    assert_eq!(
        classify_dbus_error_name("org.freedesktop.DBus.Error.InteractiveAuthorizationRequired"),
        DbusErrorKind::AccessDenied
    );
    assert_eq!(
        classify_dbus_error_name("org.freedesktop.portal.Error.NotAllowed"),
        DbusErrorKind::AccessDenied
    );
    assert_eq!(status_from_error_kind(DbusErrorKind::AccessDenied), BackendStatus::Denied);
    assert_eq!(
        portal_probe_fallback(DbusErrorKind::AccessDenied),
        PortalProbeFallback::ReportDenied
    );

    for name in [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.NameHasNoOwner",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.Spawn.ServiceNotFound",
        "org.freedesktop.DBus.Error.Spawn.ExecFailed",
    ] {
        assert_eq!(classify_dbus_error_name(name), DbusErrorKind::ServiceUnavailable, "{name}");
    }
    assert_eq!(
        status_from_error_kind(DbusErrorKind::ServiceUnavailable),
        BackendStatus::Unavailable
    );
    assert_eq!(
        portal_probe_fallback(DbusErrorKind::ServiceUnavailable),
        PortalProbeFallback::TryFdo
    );

    assert_eq!(
        classify_dbus_error_name("org.freedesktop.DBus.Error.InvalidArgs"),
        DbusErrorKind::Other
    );
    assert_eq!(status_from_error_kind(DbusErrorKind::Other), BackendStatus::Unavailable);
    assert_eq!(portal_probe_fallback(DbusErrorKind::Other), PortalProbeFallback::TryFdo);
}

#[test]
fn owner_change_classifies_acquire_replace_loss_and_unrelated_names() {
    const FDO: &str = "org.freedesktop.Notifications";
    assert_eq!(classify_owner_change("org.example.Other", "", ":1.1", FDO), OwnerChange::Ignored);
    assert_eq!(classify_owner_change(FDO, ":1.1", ":1.1", FDO), OwnerChange::Ignored);
    assert_eq!(classify_owner_change(FDO, "", "", FDO), OwnerChange::Ignored);
    assert_eq!(classify_owner_change(FDO, "", ":1.42", FDO), OwnerChange::Acquired);
    assert_eq!(classify_owner_change(FDO, ":1.42", ":1.99", FDO), OwnerChange::Replaced);
    assert_eq!(classify_owner_change(FDO, ":1.99", "", FDO), OwnerChange::Lost);
}

#[test]
fn reconnect_backoff_doubles_and_clamps_at_max() {
    let max = Duration::from_secs(60);
    assert_eq!(next_backoff(Duration::from_secs(2), max), Duration::from_secs(4));
    assert_eq!(next_backoff(Duration::from_secs(16), max), Duration::from_secs(32));
    assert_eq!(next_backoff(Duration::from_secs(32), max), max);
    assert_eq!(next_backoff(max, max), max);
    assert_eq!(next_backoff(Duration::MAX, max), max);
}

#[test]
fn probe_retry_schedules_bounded_backoff_on_transient_timeout_and_stops_at_cap() {
    let mut retry =
        ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS);
    let mut delays = Vec::new();
    while let Some(delay) = retry.on_outcome(ProbeOutcome::Transient) {
        delays.push(delay);
    }
    assert_eq!(
        delays,
        vec![
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(8),
        ]
    );
    assert_eq!(delays.len() as u32, PROBE_RETRY_MAX_ATTEMPTS);
    assert_eq!(retry.on_outcome(ProbeOutcome::Transient), None);

    let mut clamped = ProbeRetry::new(Duration::from_secs(10), Duration::from_secs(4), 2);
    assert_eq!(clamped.on_outcome(ProbeOutcome::Transient), Some(Duration::from_secs(4)));
    assert_eq!(clamped.on_outcome(ProbeOutcome::Transient), Some(Duration::from_secs(4)));
    assert_eq!(clamped.on_outcome(ProbeOutcome::Transient), None);

    let mut zero = ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, 0);
    assert_eq!(zero.on_outcome(ProbeOutcome::Transient), None);
}

#[test]
fn probe_retry_stops_immediately_on_access_denied_and_service_unavailable() {
    assert_eq!(ProbeOutcome::from_error_kind(DbusErrorKind::AccessDenied), ProbeOutcome::Denied);
    assert_eq!(ProbeOutcome::Denied.status(), BackendStatus::Denied);
    assert_eq!(
        ProbeOutcome::from_error_kind(DbusErrorKind::ServiceUnavailable),
        ProbeOutcome::ServiceUnavailable
    );
    assert_eq!(ProbeOutcome::ServiceUnavailable.status(), BackendStatus::Unavailable);
    assert_eq!(ProbeOutcome::from_error_kind(DbusErrorKind::Other), ProbeOutcome::Transient);
    assert_eq!(ProbeOutcome::Transient.status(), BackendStatus::Unavailable);

    let mut denied =
        ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS);
    assert_eq!(denied.on_outcome(ProbeOutcome::Denied), None);
    assert_eq!(denied.on_outcome(ProbeOutcome::Transient), None);

    let mut after_timeout =
        ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS);
    assert_eq!(after_timeout.on_outcome(ProbeOutcome::Transient), Some(PROBE_RETRY_INITIAL));
    assert_eq!(after_timeout.on_outcome(ProbeOutcome::Denied), None);
    assert_eq!(after_timeout.on_outcome(ProbeOutcome::Transient), None);

    let mut absent =
        ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS);
    assert_eq!(absent.on_outcome(ProbeOutcome::ServiceUnavailable), None);

    assert_eq!(
        combine_sandboxed_probe(ProbeOutcome::Transient, ProbeOutcome::ServiceUnavailable),
        ProbeOutcome::Transient
    );
    assert_eq!(
        combine_sandboxed_probe(ProbeOutcome::Transient, ProbeOutcome::Denied),
        ProbeOutcome::Denied
    );
    assert_eq!(
        combine_sandboxed_probe(ProbeOutcome::Denied, ProbeOutcome::Transient),
        ProbeOutcome::Denied
    );
    assert_eq!(
        combine_sandboxed_probe(ProbeOutcome::Transient, ProbeOutcome::Ready),
        ProbeOutcome::Ready
    );
    assert_eq!(
        combine_sandboxed_probe(ProbeOutcome::ServiceUnavailable, ProbeOutcome::ServiceUnavailable),
        ProbeOutcome::ServiceUnavailable
    );
    assert_eq!(
        combine_sandboxed_probe(ProbeOutcome::ServiceUnavailable, ProbeOutcome::Transient),
        ProbeOutcome::Transient
    );

    // FDO owner changes must be ignored whenever portal is active or explicitly denied access.
    assert!(!should_ignore_fdo_owner(false, false));
    assert!(should_ignore_fdo_owner(true, false));
    assert!(should_ignore_fdo_owner(false, true));
    assert!(should_ignore_fdo_owner(true, true));
}

#[test]
fn probe_retry_flips_readiness_and_stops_once_retry_succeeds() {
    let mut slot = None;
    let mut retry =
        ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS);

    // Initial GetCapabilities timeout publishes Unavailable and schedules the first retry.
    assert_eq!(
        apply_status_transition(&mut slot, ProbeOutcome::Transient.status()),
        Some(Permission::Unavailable)
    );
    assert!(!slot.unwrap().is_available());
    assert_eq!(retry.on_outcome(ProbeOutcome::Transient), Some(Duration::from_secs(1)));

    // A second transient timeout suppresses duplicate permission events and doubles backoff.
    assert_eq!(apply_status_transition(&mut slot, ProbeOutcome::Transient.status()), None);
    assert_eq!(retry.on_outcome(ProbeOutcome::Transient), Some(Duration::from_secs(2)));

    // Retry succeeds: stops retrying and emits Allowed so availability flips to true.
    assert_eq!(retry.on_outcome(ProbeOutcome::Ready), None);
    assert_eq!(
        apply_status_transition(&mut slot, ProbeOutcome::Ready.status()),
        Some(Permission::Allowed)
    );
    assert!(slot.unwrap().is_available());

    // Subsequent denial transitions to Denied immediately without scheduling retries.
    let mut denied_retry =
        ProbeRetry::new(PROBE_RETRY_INITIAL, PROBE_RETRY_MAX, PROBE_RETRY_MAX_ATTEMPTS);
    assert_eq!(denied_retry.on_outcome(ProbeOutcome::Denied), None);
    assert_eq!(
        apply_status_transition(&mut slot, ProbeOutcome::Denied.status()),
        Some(Permission::Denied)
    );
    assert!(!slot.unwrap().is_available());
}

#[test]
fn themed_icon_names_accept_valid_freedesktop_names_and_reject_unsafe_inputs() {
    for valid in [
        "dialog-information",
        "mail-unread-symbolic",
        "com.example.CodeNomad",
        "org.gnome.Terminal",
        "io.github.foo_bar.App",
        "1password",
        "text-x-c++src",
        "audio-volume-high",
    ] {
        assert!(is_valid_themed_icon_name(valid), "expected valid icon name: {valid}");
    }

    let too_long = "a".repeat(256);
    for invalid in [
        "",
        " ",
        ".",
        "..",
        ".hidden",
        "trailing.",
        "-leading-hyphen",
        "../etc/passwd",
        "foo..bar",
        "dir/icon",
        r"dir\icon",
        r"C:\Users\app.ico",
        "http://example.com/icon.png",
        "file:///usr/share/icon.png",
        "icon with spaces",
        "icon\nnewline",
        "icon\0nul",
        "app.png",
        "app.PNG",
        "app.svg",
        "app.ico",
        "app.exe",
        too_long.as_str(),
    ] {
        assert!(!is_valid_themed_icon_name(invalid), "expected invalid icon name: {invalid:?}");
    }
}

#[test]
fn resolve_fdo_app_icon_accepts_themed_names_without_filesystem_lookup() {
    let panic_if_stat = |p: &Path| -> bool {
        panic!("themed icon resolution must not stat filesystem for {}", p.display());
    };

    assert_eq!(
        resolve_fdo_app_icon(Some("com.example.App"), None, panic_if_stat),
        "com.example.App"
    );
    // Explicit icon_name wins over a Windows-style file path on `Identity::icon`.
    assert_eq!(
        resolve_fdo_app_icon(
            Some("dialog-information"),
            Some(Path::new(r"C:\app\icon.ico")),
            panic_if_stat
        ),
        "dialog-information"
    );
    // Invalid explicit icon_name resolves to empty string instead of falling through.
    assert_eq!(
        resolve_fdo_app_icon(Some("../escape"), Some(Path::new("dialog-information")), panic_if_stat),
        ""
    );
    // Themed name passed directly via `Identity::icon` is accepted without treating it as a
    // missing filesystem path.
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("mail-unread-symbolic")), panic_if_stat),
        "mail-unread-symbolic"
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("com.example.CodeNomad")), panic_if_stat),
        "com.example.CodeNomad"
    );
    assert_eq!(resolve_fdo_app_icon(None, None, panic_if_stat), "");
}

#[test]
fn resolve_fdo_app_icon_validates_absolute_paths_and_file_uris() {
    let exists = |p: &Path| p == Path::new("/usr/share/icons/app.png");

    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("/usr/share/icons/app.png")), exists),
        "/usr/share/icons/app.png"
    );
    assert_eq!(resolve_fdo_app_icon(None, Some(Path::new("/usr/share/icons/missing.png")), exists), "");
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("/usr/share/../etc/passwd")), |_| true),
        ""
    );
    assert_eq!(resolve_fdo_app_icon(None, Some(Path::new("relative/app.png")), |_| true), "");
    assert_eq!(resolve_fdo_app_icon(None, Some(Path::new("app.png")), |_| true), "");
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file:///usr/share/icons/app.png")), exists),
        "file:///usr/share/icons/app.png"
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file:///usr/share/icons/missing.png")), exists),
        ""
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file://remote-host/share/app.png")), |_| true),
        ""
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file:///usr/share/my%20app/icon.png")), |_| false),
        "file:///usr/share/my%20app/icon.png"
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file:///usr/share/%2e%2e/passwd")), |_| true),
        ""
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file:///usr/share/bad%2fslash.png")), |_| true),
        ""
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file:///usr/share/bad%00nul.png")), |_| true),
        ""
    );
    assert_eq!(
        resolve_fdo_app_icon(None, Some(Path::new("file:///usr/share/dangling%2")), |_| true),
        ""
    );
}

#[test]
fn flatpak_detection_checks_env_and_marker_file() {
    assert!(!in_flatpak(None, false));
    assert!(!in_flatpak(Some(OsStr::new("")), false));
    assert!(in_flatpak(Some(OsStr::new("com.example.App")), false));
    assert!(in_flatpak(None, true));
    assert!(in_flatpak(Some(OsStr::new("")), true));
}

#[test]
fn fdo_sound_defaults_to_suppress_and_opts_into_sound_name() {
    assert_eq!(fdo_sound(false), FdoSound::Suppress);
    assert_eq!(fdo_sound(true), FdoSound::Name("message-new-instant"));
}

#[test]
fn portal_sound_is_gated_on_portal_v2() {
    assert_eq!(portal_sound(1, false), None);
    assert_eq!(portal_sound(1, true), None);
    assert_eq!(portal_sound(2, false), Some("silent"));
    assert_eq!(portal_sound(2, true), Some("default"));
    assert_eq!(portal_sound(3, true), Some("default"));
}

#[test]
fn portal_payload_carries_plain_body_buttons_and_version_gated_sound() {
    let n = Notification::new("m-2", "New message")
        .body("a <b> & c")
        .action("archive", "Archive")
        .action("app.open", "Open")
        .reply("answer", "Reply…", "Send")
        .sound(true);

    let v1 = portal_payload(&n, 1);
    assert_eq!(v1.id, "m-2");
    assert_eq!(v1.title, "New message");
    assert_eq!(v1.body, Some("a <b> & c"));
    assert_eq!(v1.default_action, "default");
    assert_eq!(v1.sound, None);
    assert_eq!(
        v1.buttons,
        vec![
            PortalButton { label: "Archive", action: Cow::Borrowed("archive") },
            PortalButton { label: "Open", action: Cow::Owned("rune.action.app.open".into()) },
        ]
    );
    assert_eq!(portal_action_unwire(&v1.buttons[0].action), Some("archive"));
    assert_eq!(portal_action_unwire(&v1.buttons[1].action), Some("app.open"));

    let v2 = portal_payload(&n, 2);
    assert_eq!(v2.sound, Some("default"));

    let silent = Notification::new("m-3", "Quiet");
    let v2_silent = portal_payload(&silent, 2);
    assert_eq!(v2_silent.body, None);
    assert!(v2_silent.buttons.is_empty());
    assert_eq!(v2_silent.sound, Some("silent"));
}

#[test]
fn portal_shown_replaces_removes_and_bounds_entries() {
    let mut shown = PortalShown::with_cap(2);
    shown.record("a".into(), vec![("k".into(), "1".into())]);
    shown.record("b".into(), vec![("k".into(), "2".into())]);
    // Updating "a" refreshes it so "b" is evicted next.
    shown.record("a".into(), vec![("k".into(), "1b".into())]);
    shown.record("c".into(), vec![("k".into(), "3".into())]);
    assert_eq!(shown.info("a"), &[("k".to_owned(), "1b".to_owned())]);
    assert!(shown.info("b").is_empty());
    assert_eq!(shown.info("c"), &[("k".to_owned(), "3".to_owned())]);
    shown.remove("a");
    assert!(shown.info("a").is_empty());
}

#[test]
fn fdo_shown_evicts_oldest_refreshes_on_replace_and_deduplicates_server_ids() {
    let mut shown = FdoShown::with_cap(2);
    assert!(shown.is_empty());
    shown.record("a".into(), 10, vec![("k".into(), "1".into())]);
    shown.set_token(10, "stale-tok".into());
    shown.record("b".into(), 20, vec![("k".into(), "2".into())]);
    assert_eq!(shown.len(), 2);

    // Replacing "a" refreshes its recency and clears any stale activation token.
    shown.record("a".into(), 10, vec![("k".into(), "1b".into())]);
    assert_eq!(shown.len(), 2);
    let click = shown.take_click(10, "default").expect("a is still tracked");
    assert_eq!(click.get("k"), Some("1b"));
    assert_eq!(click.activation_token(), None);

    // Inserting "c" deterministically evicts oldest entry "b".
    shown.record("c".into(), 30, vec![("k".into(), "3".into())]);
    assert_eq!(shown.len(), 2);
    assert_eq!(shown.replaces_id("b"), 0);
    assert_eq!(shown.take_click(20, "default"), None);
    assert_eq!(shown.replaces_id("a"), 10);
    assert_eq!(shown.replaces_id("c"), 30);

    // ActivationToken attaches to the matching notification and is consumed once on ActionInvoked.
    shown.set_token(30, "xdg-tok-30".into());
    let first = shown.take_click(30, "open").expect("c click");
    assert_eq!(first.id, "c");
    assert_eq!(first.action(), Some("open"));
    assert_eq!(first.activation_token(), Some("xdg-tok-30"));
    let second = shown.take_click(30, "default").expect("c still present before NotificationClosed");
    assert_eq!(second.activation_token(), None);

    // A recycled server id replaces the stale app-id mapping so ids never alias.
    shown.record("d".into(), 10, vec![("k".into(), "4".into())]);
    assert_eq!(shown.len(), 2);
    assert_eq!(shown.replaces_id("a"), 0);
    assert_eq!(shown.replaces_id("d"), 10);

    // Explicit removal and NotificationClosed removal.
    assert_eq!(shown.remove_by_id("c"), Some(30));
    assert_eq!(shown.remove_by_id("c"), None);
    shown.remove_by_server(10);
    assert!(shown.is_empty());

    // Zero-cap never stores entries.
    let mut zero = FdoShown::with_cap(0);
    zero.record("x".into(), 1, Vec::new());
    assert!(zero.is_empty());
    assert_eq!(zero.replaces_id("x"), 0);

    // Clear resets all entries (as on daemon restart).
    shown.record("e".into(), 50, Vec::new());
    shown.clear();
    assert!(shown.is_empty());
}

#[test]
fn fdo_shown_bounds_long_session_without_notification_closed() {
    let mut shown = FdoShown::with_cap(FDO_KEEP);
    for i in 1..=(FDO_KEEP as u32 + 50) {
        shown.record(format!("n-{i}"), i, Vec::new());
    }
    assert_eq!(shown.len(), FDO_KEEP);
    assert_eq!(shown.replaces_id("n-1"), 0);
    assert_eq!(shown.replaces_id("n-50"), 0);
    assert_eq!(shown.replaces_id("n-51"), 51);
    assert_eq!(shown.replaces_id(&format!("n-{}", FDO_KEEP + 50)), FDO_KEEP as u32 + 50);
}

#[test]
fn identity_icon_name_stores_themed_name_without_mutating_icon_path() {
    let id = crate::Identity::new("com.example.App", "Example")
        .icon("/tmp/app.png")
        .icon_name("com.example.App");
    assert_eq!(id.icon.as_deref(), Some(Path::new("/tmp/app.png")));
    assert_eq!(id.icon_name.as_deref(), Some("com.example.App"));
}

#[test]
fn permission_change_delivery_catches_panics_and_reports_updates() {
    use std::sync::{Arc, Mutex};

    let _exclusive = crate::tests::exclusive();
    *crate::permission_handler().lock().unwrap_or_else(|e| e.into_inner()) =
        Some(Arc::new(|_| panic!("permission handler panic must not unwind")));
    crate::deliver_permission(Permission::Denied);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    *crate::permission_handler().lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(move |p| {
        sink.lock().unwrap_or_else(|e| e.into_inner()).push(p);
    }));
    crate::deliver_permission(Permission::Allowed);
    crate::deliver_permission(Permission::Unavailable);
    *crate::permission_handler().lock().unwrap_or_else(|e| e.into_inner()) = None;

    assert_eq!(
        *seen.lock().unwrap_or_else(|e| e.into_inner()),
        vec![Permission::Allowed, Permission::Unavailable]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_dbus_hints_errors_and_portal_vardict_behave_as_expected() {
    use crate::linux::{classify_dbus_error, fdo_hints, portal_activation_token, portal_notification};
    use rune_dbus::{Error, Value, VarDict};

    let method_err = |name: &str, msg: &str| Error::MethodError {
        name: name.to_owned(),
        message: Some(msg.to_owned()),
    };

    assert_eq!(
        classify_dbus_error(&method_err("org.freedesktop.DBus.Error.AccessDenied", "denied")),
        DbusErrorKind::AccessDenied
    );
    assert_eq!(
        classify_dbus_error(&method_err(
            "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
            "auth"
        )),
        DbusErrorKind::AccessDenied
    );
    assert_eq!(
        classify_dbus_error(&method_err("org.freedesktop.DBus.Error.ServiceUnknown", "missing")),
        DbusErrorKind::ServiceUnavailable
    );
    assert_eq!(
        classify_dbus_error(&method_err("org.freedesktop.DBus.Error.NameHasNoOwner", "gone")),
        DbusErrorKind::ServiceUnavailable
    );
    assert_eq!(classify_dbus_error(&Error::Protocol("other".into())), DbusErrorKind::Other);

    let silent = Notification::new("n-1", "Silent");
    let hints = fdo_hints(&silent, Some("com.example.App"));
    assert_eq!(hints.get("suppress-sound").and_then(Value::as_bool), Some(true));
    assert!(!hints.contains_key("sound-name"));
    assert_eq!(hints.get("desktop-entry").and_then(Value::as_str), Some("com.example.App"));

    let loud = Notification::new("n-2", "Loud").body("Ping").action("open", "Open").sound(true);
    let hints = fdo_hints(&loud, None);
    assert!(!hints.contains_key("suppress-sound"));
    assert_eq!(hints.get("sound-name").and_then(Value::as_str), Some("message-new-instant"));
    assert!(!hints.contains_key("desktop-entry"));

    let v1 = portal_notification(&loud, 1);
    assert_eq!(v1.get("title").and_then(Value::as_str), Some("Loud"));
    assert_eq!(v1.get("body").and_then(Value::as_str), Some("Ping"));
    assert_eq!(v1.get("default-action").and_then(Value::as_str), Some("default"));
    assert_eq!(v1.get("buttons").unwrap().value_signature().unwrap().as_str(), "aa{sv}");
    assert!(!v1.contains_key("sound"));

    let v2 = portal_notification(&loud, 2);
    assert_eq!(v2.get("sound").and_then(Value::as_str), Some("default"));
    let v2_silent = portal_notification(&silent, 2);
    assert_eq!(v2_silent.get("sound").and_then(Value::as_str), Some("silent"));
    assert!(!v2_silent.contains_key("body"));
    assert!(!v2_silent.contains_key("buttons"));

    let mut platform_data = VarDict::new();
    platform_data.insert("activation-token".into(), Value::from("xdg-tok-1"));
    let params = vec![Value::from("ignored-target"), Value::from(platform_data)];
    assert_eq!(portal_activation_token(&params).as_deref(), Some("xdg-tok-1"));
    assert_eq!(portal_activation_token(&[]), None);
}

#[test]
fn fdo_urgency_and_portal_priority_and_category_map_cleanly() {
    assert_eq!(fdo_urgency(Urgency::Low), 0);
    assert_eq!(fdo_urgency(Urgency::Normal), 1);
    assert_eq!(fdo_urgency(Urgency::TimeSensitive), 2);
    assert_eq!(fdo_urgency(Urgency::Critical), 2);

    assert_eq!(fdo_sound_for(true, Urgency::Low), FdoSound::Suppress);
    assert_eq!(fdo_sound_for(true, Urgency::Normal), FdoSound::Name(FDO_SOUND_NAME));
    assert_eq!(fdo_sound_for(false, Urgency::Critical), FdoSound::Suppress);

    assert_eq!(portal_priority(Urgency::Low), "low");
    assert_eq!(portal_priority(Urgency::Normal), "normal");
    assert_eq!(portal_priority(Urgency::TimeSensitive), "high");
    assert_eq!(portal_priority(Urgency::Critical), "urgent");

    assert_eq!(portal_category(1, Some("chat.im")), None);
    assert_eq!(portal_category(2, Some("chat.im")), Some("chat.im"));
    assert_eq!(portal_category(2, Some("")), None);
    assert_eq!(portal_category(2, None), None);

    let note = Notification::new("n-u", "Alert")
        .group("team.builds")
        .urgency(Urgency::TimeSensitive)
        .sound(true);
    let p1 = portal_payload(&note, 1);
    assert_eq!(p1.priority, "high");
    assert_eq!(p1.category, None);
    assert_eq!(p1.sound, None);

    let p2 = portal_payload(&note, 2);
    assert_eq!(p2.priority, "high");
    assert_eq!(p2.category, Some("team.builds"));
    assert_eq!(p2.sound, Some("default"));

    let low = Notification::new("n-l", "Quiet")
        .urgency(Urgency::Low)
        .sound(true);
    assert_eq!(portal_payload(&low, 2).sound, Some("silent"));
}

#[test]
fn fdo_and_portal_shown_list_delivered_and_confirm_group_removals() {
    let mut fdo = FdoShown::with_cap(8);
    fdo.record_with_meta("n-1".into(), 10, Some("g-1".into()), "One".into(), Vec::new());
    fdo.record_with_meta("n-2".into(), 20, Some("g-1".into()), "Two".into(), Vec::new());
    fdo.record_with_meta("n-3".into(), 30, None, "Three".into(), Vec::new());
    assert_eq!(
        fdo.delivered(),
        vec![
            DeliveredNotification { id: "n-1".into(), group: Some("g-1".into()), title: "One".into() },
            DeliveredNotification { id: "n-2".into(), group: Some("g-1".into()), title: "Two".into() },
            DeliveredNotification { id: "n-3".into(), group: None, title: "Three".into() },
        ]
    );

    // Listing group members must not drop entries before D-Bus confirms CloseNotification.
    let members = fdo.group_members("g-1");
    assert_eq!(members, vec![("n-1".to_owned(), 10), ("n-2".to_owned(), 20)]);
    assert_eq!(fdo.len(), 3);

    // Confirm only the first member; the failed/unconfirmed second member stays tracked.
    fdo.remove_entry("n-1", 10);
    fdo.remove_entry("n-2", 999);
    assert_eq!(fdo.len(), 2);
    assert_eq!(fdo.group_members("g-1"), vec![("n-2".to_owned(), 20)]);
    assert_eq!(
        fdo.delivered(),
        vec![
            DeliveredNotification { id: "n-2".into(), group: Some("g-1".into()), title: "Two".into() },
            DeliveredNotification { id: "n-3".into(), group: None, title: "Three".into() },
        ]
    );
    fdo.remove_entry("n-2", 20);
    assert_eq!(fdo.len(), 1);
    assert_eq!(fdo.delivered()[0].id, "n-3");

    let mut portal = PortalShown::with_cap(8);
    portal.record_with_meta("p-1".into(), Some("g-a".into()), "Alpha".into(), Vec::new());
    portal.record_with_meta("p-2".into(), Some("g-a".into()), "Alpha Two".into(), Vec::new());
    portal.record_with_meta("p-3".into(), Some("g-b".into()), "Beta".into(), Vec::new());
    assert_eq!(portal.group_ids("g-a"), vec!["p-1".to_owned(), "p-2".to_owned()]);
    assert_eq!(portal.delivered().len(), 3);

    // Confirm only p-1; unconfirmed p-2 remains tracked for retry.
    portal.remove("p-1");
    assert_eq!(portal.group_ids("g-a"), vec!["p-2".to_owned()]);
    portal.remove("p-2");
    assert_eq!(
        portal.delivered(),
        vec![DeliveredNotification { id: "p-3".into(), group: Some("g-b".into()), title: "Beta".into() }]
    );
}

#[test]
fn fdo_expire_timeout_clamps_and_defaults_to_server_policy() {
    assert_eq!(fdo_expire_timeout(None), -1);
    assert_eq!(fdo_expire_timeout(Some(Duration::ZERO)), -1);
    assert_eq!(fdo_expire_timeout(Some(Duration::from_nanos(1))), 1);
    assert_eq!(fdo_expire_timeout(Some(Duration::from_secs(7))), 7_000);
    assert_eq!(fdo_expire_timeout(Some(Duration::MAX)), i32::MAX);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_dbus_hints_and_portal_vardict_include_urgency_and_group() {
    use crate::linux::{fdo_hints, portal_notification};
    use rune_dbus::Value;

    let grouped = Notification::new("n-g", "Deploy")
        .group("ci.builds")
        .urgency(Urgency::TimeSensitive)
        .sound(true);
    let hints = fdo_hints(&grouped, None);
    assert_eq!(hints.get("urgency").and_then(Value::as_u8), Some(2));
    assert_eq!(hints.get("category").and_then(Value::as_str), Some("ci.builds"));
    assert_eq!(
        hints.get("x-canonical-private-synchronous").and_then(Value::as_str),
        Some("ci.builds")
    );

    let low = Notification::new("n-low", "Info")
        .urgency(Urgency::Low)
        .sound(true);
    let low_hints = fdo_hints(&low, None);
    assert_eq!(low_hints.get("urgency").and_then(Value::as_u8), Some(0));
    assert_eq!(low_hints.get("suppress-sound").and_then(Value::as_bool), Some(true));
    assert!(!low_hints.contains_key("category"));
    assert!(!low_hints.contains_key("x-canonical-private-synchronous"));

    let v1 = portal_notification(&grouped, 1);
    assert_eq!(v1.get("priority").and_then(Value::as_str), Some("high"));
    assert!(!v1.contains_key("category"));

    let v2 = portal_notification(&grouped, 2);
    assert_eq!(v2.get("priority").and_then(Value::as_str), Some("high"));
    assert_eq!(v2.get("category").and_then(Value::as_str), Some("ci.builds"));
}

#[cfg(target_os = "linux")]
#[test]
fn fdo_hints_attaches_image_data_for_rgba_and_image_path_for_encoded() {
    use crate::NotificationImage;
    use crate::linux::fdo_hints;
    use rune_dbus::Value;

    let rgba_note = Notification::new("n-img", "Photo")
        .avatar(NotificationImage::rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]));
    let hints = fdo_hints(&rgba_note, None);
    let data = hints.get("image-data").expect("RGBA sets image-data hint");
    assert_eq!(data.value_signature().unwrap().as_str(), "(iiibiiay)");
    assert!(!hints.contains_key("image-path"));

    let valid_png = crate::image::encode_rgba_as_png(1, 1, &[255, 0, 0, 255])
        .expect("1x1 RGBA encodes to PNG");
    let png_note = Notification::new("n-png", "Avatar").image(NotificationImage::png(valid_png));
    let hints = fdo_hints(&png_note, None);
    let path = hints
        .get("image-path")
        .and_then(Value::as_str)
        .expect("image-path is a string");
    assert!(path.ends_with(".png"));
    assert!(std::path::Path::new(path).exists());
    std::fs::remove_file(path).ok();
}

#[cfg(target_os = "linux")]
#[test]
fn initial_auto_activation_owner_change_does_not_wipe_shown_notifications() {
    use crate::linux::session::should_apply_owner_change;

    let mut shown = FdoShown::new();
    shown.record("n-1".into(), 77, vec![("msg".into(), "hi".into())]);
    let active_owner = Some(":1.42");

    // Stale Acquired emitted during D-Bus auto-activation for the same owner is ignored.
    assert!(!should_apply_owner_change(active_owner, "", ":1.42", OwnerChange::Acquired));
    // Stale Replaced naming the already-connected owner is ignored.
    assert!(!should_apply_owner_change(active_owner, ":1.10", ":1.42", OwnerChange::Replaced));
    // Stale Lost for a previous owner does not clear the live backend.
    assert!(!should_apply_owner_change(active_owner, ":1.10", "", OwnerChange::Lost));
    // Ignored transitions never reprobe.
    assert!(!should_apply_owner_change(active_owner, ":1.42", ":1.42", OwnerChange::Ignored));
    assert_eq!(shown.replaces_id("n-1"), 77);
    assert_eq!(shown.take_click(77, "open").unwrap().id, "n-1");

    // Genuine owner loss or replacement to a new unique owner triggers reprobe/clear.
    assert!(should_apply_owner_change(active_owner, ":1.42", "", OwnerChange::Lost));
    assert!(should_apply_owner_change(active_owner, ":1.42", ":1.99", OwnerChange::Replaced));
    assert!(should_apply_owner_change(active_owner, "", ":1.99", OwnerChange::Acquired));
    // When no backend is connected yet (owner None), any non-ignored transition applies.
    assert!(should_apply_owner_change(None, "", ":1.42", OwnerChange::Acquired));
    assert!(should_apply_owner_change(None, ":1.42", "", OwnerChange::Lost));
}

#[test]
fn portal_action_wire_round_trips_and_distinguishes_body_from_default_button() {
    use std::collections::HashSet;

    let ids = [
        "default",
        "reply",
        "app.open",
        "rune.action.",
        "rune.action.foo",
        "rune.action.default",
        "rune.action.app.open",
        "rune.action.rune.action.foo",
    ];
    let mut seen = HashSet::from([DEFAULT_ACTION.to_owned()]);
    for id in ids {
        let wire = portal_action_wire(id);
        assert!(!wire.starts_with("app."), "wire action must not start with app.: {wire}");
        assert_ne!(wire.as_ref(), DEFAULT_ACTION, "button {id} must not collide with body click");
        assert_eq!(portal_action_unwire(&wire), Some(id));
        assert!(seen.insert(wire.into_owned()), "wire action collided for {id}");
    }
    assert_eq!(portal_action_wire("default").as_ref(), "rune.action.default");
    assert_eq!(portal_action_wire("rune.action.foo").as_ref(), "rune.action.rune.action.foo");
    assert_eq!(portal_action_wire("rune.action.default").as_ref(), "rune.action.rune.action.default");
    assert_eq!(portal_action_unwire(DEFAULT_ACTION), None);

    let note = Notification::new("n", "Title").action("default", "Default");
    let payload = portal_payload(&note, 2);
    let body_click = click_with_action("n", &[], portal_action_unwire(payload.default_action), None);
    let btn_click = click_with_action("n", &[], portal_action_unwire(&payload.buttons[0].action), None);
    let prefixed_wire = portal_action_wire("rune.action.default");
    let prefixed_click = click_with_action("n", &[], portal_action_unwire(&prefixed_wire), None);
    assert_eq!(body_click.action(), None);
    assert_eq!(btn_click.action(), Some("default"));
    assert_eq!(prefixed_click.action(), Some("rune.action.default"));
}

#[test]
fn fdo_and_portal_shown_treat_empty_id_as_untagged() {
    let mut fdo = FdoShown::with_cap(8);
    fdo.record_with_meta(String::new(), 10, Some("g".into()), "First".into(), vec![("k".into(), "1".into())]);
    assert_eq!(fdo.replaces_id(""), 0);
    fdo.record_with_meta(String::new(), 20, Some("g".into()), "Second".into(), vec![("k".into(), "2".into())]);
    assert_eq!((fdo.len(), fdo.replaces_id("")), (2, 0));
    assert_eq!(fdo.take_click(10, "default").expect("first").get("k"), Some("1"));
    assert_eq!(fdo.take_click(20, "open").expect("second").get("k"), Some("2"));
    assert_eq!((fdo.remove_by_id(""), fdo.len()), (None, 2));
    assert_eq!(fdo.group_members("g"), vec![(String::new(), 10), (String::new(), 20)]);
    fdo.remove_entry("", 10);
    assert_eq!((fdo.len(), fdo.take_click(10, "default")), (1, None));
    assert_eq!(fdo.take_click(20, "default").expect("second remains").get("k"), Some("2"));
    fdo.remove_by_server(20);
    assert!(fdo.is_empty());
    fdo.record(String::new(), 30, vec![("k".into(), "old".into())]);
    fdo.record(String::new(), 30, vec![("k".into(), "new".into())]);
    assert_eq!((fdo.len(), fdo.take_click(30, "default").expect("recycled").get("k")), (1, Some("new")));

    let mut portal = PortalShown::with_cap(8);
    let w1 = portal.record_with_meta(String::new(), Some("g".into()), "First".into(), vec![("k".into(), "1".into())]);
    let w2 = portal.record_with_meta(String::new(), Some("g".into()), "Second".into(), vec![("k".into(), "2".into())]);
    let w_lit = portal.record_with_meta(w1.clone(), Some("g".into()), "Literal".into(), vec![("k".into(), "3".into())]);
    assert_ne!(w1, w2);
    assert_ne!(w1, w_lit);
    assert_eq!(portal_id_wire(&w1).as_ref(), w_lit.as_str());
    assert_eq!(portal_id_unwire(&w1), "");
    assert_eq!(portal_id_unwire(&w_lit), w1.as_str());
    assert_eq!(portal_id_unwire(&portal_id_wire("rune-id:x")), "rune-id:x");
    assert_eq!(portal.info(&w1), &[("k".to_owned(), "1".to_owned())]);
    assert_eq!(portal.info(&w2), &[("k".to_owned(), "2".to_owned())]);
    assert_eq!(portal.info(&w_lit), &[("k".to_owned(), "3".to_owned())]);
    assert!(portal.info("").is_empty());
    assert_eq!(
        portal.delivered(),
        vec![
            DeliveredNotification { id: String::new(), group: Some("g".into()), title: "First".into() },
            DeliveredNotification { id: String::new(), group: Some("g".into()), title: "Second".into() },
            DeliveredNotification { id: w1.clone(), group: Some("g".into()), title: "Literal".into() },
        ]
    );
    portal.remove("");
    assert_eq!(portal.group_ids("g"), vec![w1.clone(), w2.clone(), w_lit.clone()]);
    portal.remove(&w1);
    portal.remove(&w2);
    assert_eq!(portal.group_ids("g"), vec![w_lit.clone()]);
    let lit_click = portal.take_click(&w_lit, portal_action_unwire(&portal_action_wire("default")), Some("tok".into()));
    assert_eq!((lit_click.id.as_str(), lit_click.get("k"), lit_click.action(), lit_click.activation_token()), (w1.as_str(), Some("3"), Some("default"), Some("tok")));
    assert!(portal.delivered().is_empty());

    let w3 = portal.record_with_meta(String::new(), Some("g".into()), "Third".into(), vec![("k".into(), "4".into())]);
    let anon_click = portal.take_click(&w3, portal_action_unwire(DEFAULT_ACTION), None);
    assert_eq!((anon_click.id.as_str(), anon_click.get("k"), anon_click.action()), ("", Some("4"), None));
    assert!(portal.delivered().is_empty());
    assert_eq!(portal.take_click(&w3, None, None).id, "");
    let wt1 = portal.record("rune-id:x".into(), vec![("v".into(), "1".into())]);
    let wt2 = portal.record("rune-id:x".into(), vec![("v".into(), "2".into())]);
    assert_eq!((&wt1, portal.delivered().len(), portal.info(&wt2)), (&wt2, 1, &[("v".to_owned(), "2".to_owned())][..]));
}
