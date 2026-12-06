use std::ffi::{CStr, OsStr};

use super::linux::{format_prereqs, is_x11_only_session, probe_first_soname};

#[test]
fn linux_prereqs_report_ok_for_primary_and_fallback_sonames() {
    let lines = format_prereqs("x86_64-unknown-linux-gnu", false, false, |soname| {
        soname == c"libxkbcommon.so.0" || soname == c"libwayland-client.so"
    });
    assert_eq!(
        lines,
        vec![
            "[ok]   linux library: libxkbcommon found (libxkbcommon.so.0)".to_string(),
            "[ok]   linux library: libwayland-client found (libwayland-client.so)".to_string(),
        ]
    );
}

#[test]
fn linux_prereqs_warn_with_runtime_packages_never_dev_or_pkg_config() {
    let lines = format_prereqs("x86_64-unknown-linux-gnu", false, false, |_| false);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("[warn] linux library: libxkbcommon not found (libxkbcommon.so.0)"));
    assert!(lines[0].contains("libxkbcommon0"));
    assert!(lines[1].starts_with("[warn] linux library: libwayland-client not found (libwayland-client.so.0)"));
    assert!(lines[1].contains("libwayland-client0"));
    for line in &lines {
        assert!(!line.contains("pkg-config"), "unexpected pkg-config hint: {line}");
        assert!(!line.contains("-dev"), "unexpected -dev package hint: {line}");
    }
}

#[test]
fn linux_prereqs_check_xkbcommon_x11_only_in_x11_only_sessions() {
    assert!(!is_x11_only_session(None, None));
    assert!(!is_x11_only_session(Some(OsStr::new("")), None));
    assert!(!is_x11_only_session(
        Some(OsStr::new(":0")),
        Some(OsStr::new("wayland-0"))
    ));
    assert!(is_x11_only_session(Some(OsStr::new(":0")), None));
    assert!(is_x11_only_session(
        Some(OsStr::new(":0")),
        Some(OsStr::new(""))
    ));

    let x11_lines = format_prereqs("x86_64-unknown-linux-gnu", true, false, |_| false);
    assert_eq!(x11_lines.len(), 3);
    assert!(x11_lines[2].starts_with("[warn] linux library: libxkbcommon-x11 not found (libxkbcommon-x11.so.0)"));
    assert!(x11_lines[2].contains("libxkbcommon-x11-0"));
}

#[test]
fn linux_prereqs_note_crt_static_caveat_on_musl_hosts() {
    let musl_lines = format_prereqs("x86_64-unknown-linux-musl", false, false, |_| true);
    assert_eq!(musl_lines.len(), 3);
    assert!(musl_lines[2].starts_with("[info] linux musl:"));
    assert!(musl_lines[2].contains("-crt-static"));

    let gnu_lines = format_prereqs("x86_64-unknown-linux-gnu", false, false, |_| true);
    assert_eq!(gnu_lines.len(), 2);
}

#[test]
fn linux_prereqs_skip_dlopen_with_info_for_static_binary() {
    let mut probed = false;
    let lines = format_prereqs("x86_64-unknown-linux-musl", false, true, |_| {
        probed = true;
        false
    });
    assert!(!probed, "static binary should not invoke dlopen probe");
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("[info] linux libraries: skipped runtime dlopen probe"));
    assert!(lines[0].contains("libxkbcommon0"));
    assert!(lines[0].contains("libwayland-client0"));
    assert!(!lines[0].contains("-dev"));
    assert!(lines[1].starts_with("[info] linux musl:"));
}

#[test]
fn probe_first_soname_prefers_versioned_before_unversioned() {
    let mut tried = Vec::new();
    let hit = probe_first_soname(
        &[c"libxkbcommon.so.0", c"libxkbcommon.so"],
        |s: &CStr| {
            tried.push(s.to_str().unwrap().to_string());
            s == c"libxkbcommon.so"
        },
    );
    assert_eq!(hit, Some("libxkbcommon.so"));
    assert_eq!(tried, vec!["libxkbcommon.so.0", "libxkbcommon.so"]);
}

#[cfg(all(
    target_os = "linux",
    not(all(target_env = "musl", target_feature = "crt-static"))
))]
#[test]
fn linux_runtime_probe_rejects_missing_soname() {
    assert!(!super::linux::runtime_probe(
        c"libnonexistent_rune_doctor_probe_3996.so.0"
    ));
}

#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    not(target_feature = "crt-static")
))]
#[test]
fn linux_runtime_probe_finds_system_shared_library() {
    assert!(super::linux::runtime_probe(c"libc.so.6"));
}
