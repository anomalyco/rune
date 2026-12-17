use super::*;

#[test]
fn portal_tokens_are_monotonic_and_never_collide() {
    let a = next_token("shortcuts_create");
    let b = next_token("shortcuts_create");
    let c = next_token("file_dialog");
    assert_ne!(a, b, "repeated requests for the same prefix must get distinct tokens");
    assert_ne!(b, c);
    assert!(a.starts_with("rune_shortcuts_create_"));
    assert!(c.starts_with("rune_file_dialog_"));
}

#[test]
fn portal_request_path_sanitizes_sender_and_rejects_invalid_inputs() {
    assert_eq!(
        request_path(":1.42", "rune_shortcuts_1").as_deref(),
        Some("/org/freedesktop/portal/desktop/request/1_42/rune_shortcuts_1")
    );
    assert_eq!(
        request_path("1.99", "tok_2").as_deref(),
        Some("/org/freedesktop/portal/desktop/request/1_99/tok_2")
    );
    assert_eq!(request_path("", "tok"), None);
    assert_eq!(request_path(":", "tok"), None);
    assert_eq!(request_path(":1.42", ""), None);
    assert_eq!(request_path(":1.42", "bad-token"), None, "XDG request tokens must be [A-Za-z0-9_]");
    assert_eq!(request_path(":1.42", "bad/token"), None);
}

#[test]
fn settings_portal_watcher_exits_when_portal_is_absent() {
    assert!(should_watch_settings(true, false));
    assert!(should_watch_settings(false, false), "live portal with unset key still watches changes");
    assert!(!should_watch_settings(false, true), "absent portal must not keep watcher thread alive forever");
}

#[test]
fn registry_app_id_trims_and_skips_missing_or_blank_ids() {
    assert_eq!(REGISTRY_INTERFACE, "org.freedesktop.host.portal.Registry");
    assert_eq!(REGISTRY_METHOD, "Register");
    assert_eq!(registry_app_id(None), None);
    assert_eq!(registry_app_id(Some("")), None);
    assert_eq!(registry_app_id(Some("   \t\n")), None);
    assert_eq!(registry_app_id(Some("org.example.App")), Some("org.example.App"));
    assert_eq!(registry_app_id(Some(" org.example.App ")), Some("org.example.App"));
}

#[test]
fn unavailable_error_names_match_absent_services_and_reject_other_errors() {
    for name in [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.NameHasNoOwner",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.Spawn.ExecFailed",
        "org.freedesktop.DBus.Error.Spawn.ForkFailed",
        "org.freedesktop.DBus.Error.Spawn.ChildExited",
        "org.freedesktop.DBus.Error.Spawn.ChildSignaled",
        "org.freedesktop.DBus.Error.Spawn.Failed",
        "org.freedesktop.DBus.Error.Spawn.ServiceNotFound",
        "org.freedesktop.DBus.Error.Spawn.FileInvalid",
        "org.freedesktop.DBus.Error.Spawn.PermissionsInvalid",
    ] {
        assert!(is_unavailable_error_name(name), "expected {name} to be classified unavailable");
    }

    for name in [
        "",
        "org.freedesktop.DBus.Error.Failed",
        "org.freedesktop.DBus.Error.AccessDenied",
        "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
        "org.freedesktop.DBus.Error.InvalidArgs",
        "org.freedesktop.DBus.Error.NoReply",
        "org.freedesktop.DBus.Error.TimedOut",
        "org.freedesktop.DBus.Error.UnknownProperty",
        "org.freedesktop.DBus.Error.Spawn.NoMemory",
        "org.freedesktop.portal.Error.NotFound",
        "org.freedesktop.portal.Error.NotAllowed",
        "org.freedesktop.portal.Error.Exist",
        "org.freedesktop.portal.Error.Cancelled",
        "org.freedesktop.portal.Error.InvalidArgument",
    ] {
        assert!(
            !is_unavailable_error_name(name),
            "expected {name} not to be classified unavailable"
        );
    }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn is_unavailable_matches_method_error_replies() {
    use rune_dbus::Error;

    let method_error = |name: &str, detail: Option<&str>| Error::MethodError {
        name: name.to_owned(),
        message: detail.map(str::to_owned),
    };

    for wire_name in [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.NameHasNoOwner",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.Spawn.ExecFailed",
        "org.freedesktop.DBus.Error.Spawn.ForkFailed",
        "org.freedesktop.DBus.Error.Spawn.ChildExited",
        "org.freedesktop.DBus.Error.Spawn.ChildSignaled",
        "org.freedesktop.DBus.Error.Spawn.Failed",
        "org.freedesktop.DBus.Error.Spawn.ServiceNotFound",
        "org.freedesktop.DBus.Error.Spawn.FileInvalid",
        "org.freedesktop.DBus.Error.Spawn.PermissionsInvalid",
    ] {
        assert!(
            is_unavailable(&method_error(wire_name, Some("absent"))),
            "MethodError {wire_name} with detail should be unavailable"
        );
        assert!(
            is_unavailable(&method_error(wire_name, None)),
            "MethodError {wire_name} without detail should be unavailable"
        );
    }

    for wire_name in [
        "org.freedesktop.DBus.Error.Failed",
        "org.freedesktop.DBus.Error.AccessDenied",
        "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired",
        "org.freedesktop.DBus.Error.InvalidArgs",
        "org.freedesktop.DBus.Error.NoReply",
        "org.freedesktop.DBus.Error.TimedOut",
        "org.freedesktop.DBus.Error.UnknownProperty",
        "org.freedesktop.DBus.Error.Spawn.NoMemory",
        "org.freedesktop.portal.Error.NotFound",
        "org.freedesktop.portal.Error.NotAllowed",
        "org.freedesktop.portal.Error.Exist",
        "org.freedesktop.portal.Error.Cancelled",
        "org.freedesktop.portal.Error.InvalidArgument",
    ] {
        assert!(
            !is_unavailable(&method_error(wire_name, Some("other"))),
            "MethodError {wire_name} should not be unavailable"
        );
    }

    assert!(!is_unavailable(&Error::Protocol("other".into())));
    assert!(!is_unavailable(&Error::TimedOut));
}

#[test]
fn portal_owner_lost_tracks_active_owner_and_ignores_unrelated_signals() {
    let bus = Some("org.freedesktop.DBus");

    // Auto-activation during the RPC and restarts completed before routing do not invalidate `:1.50`.
    assert!(!portal_owner_lost(Some(":1.50"), bus, DEST, "", ":1.50"));
    assert!(!portal_owner_lost(Some(":1.49"), bus, DEST, "", ":1.49"));
    assert!(!portal_owner_lost(Some(":1.50"), bus, DEST, ":1.49", ""));
    assert!(!portal_owner_lost(Some(":1.50"), bus, DEST, ":1.49", ":1.50"));
    assert!(!portal_owner_lost(Some(":1.50"), bus, DEST, ":1.50", ":1.50"));

    // Losing or replacing the exact serving owner marks the request disconnected.
    assert!(portal_owner_lost(Some(":1.50"), bus, DEST, ":1.50", ""));
    assert!(portal_owner_lost(Some(":1.50"), bus, DEST, ":1.50", ":1.51"));

    // Wrong bus name or non-daemon sender must be ignored.
    assert!(!portal_owner_lost(Some(":1.50"), bus, "org.example.Other", ":1.50", ""));
    assert!(!portal_owner_lost(Some(":1.50"), None, DEST, ":1.50", ""));
    assert!(!portal_owner_lost(Some(":1.50"), Some(":1.99"), DEST, ":1.50", ""));

    // Missing/empty active_owner falls back to any loss or replacement of a non-empty owner.
    assert!(!portal_owner_lost(None, bus, DEST, "", ":1.50"));
    assert!(!portal_owner_lost(Some(""), bus, DEST, "", ":1.50"));
    assert!(!portal_owner_lost(None, bus, DEST, ":1.50", ":1.50"));
    assert!(portal_owner_lost(None, bus, DEST, ":1.50", ""));
    assert!(portal_owner_lost(None, bus, DEST, ":1.50", ":1.51"));
    assert!(portal_owner_lost(Some(""), bus, DEST, ":1.50", ""));
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn registry_register_body_matches_portal_signature() {
    use std::collections::HashMap;
    use rune_dbus::{EncodeBody, Value};
    assert_eq!(<(&str, HashMap<&str, Value>) as EncodeBody>::body_signature().as_str(), "sa{sv}");
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn owner_watch_rule_matches_portal_name_owner_changed() {
    assert_eq!(
        dbus::owner_watch_rule().to_rule_string(),
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',path='/org/freedesktop/DBus',arg0='org.freedesktop.portal.Desktop'"
    );
}
