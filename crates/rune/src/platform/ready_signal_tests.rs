use super::*;

fn scratch(name: &str) -> PathBuf {
    let nanos = crate::time::system_now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("rune-{name}-{}-{nanos}", std::process::id()))
}

/// The first readiness event writes `<bundle id>.<pid>` as one line of JSON into a directory it
/// makes private; later ones write nothing; exiting removes it.
#[test]
fn a_launcher_can_wait_for_the_ready_file() {
    let root = scratch("ready");
    let dir = root.join("ready");
    note_ready_in(ReadySource::Presented, Some(dir.as_os_str()));
    assert!(is_ready());
    let path = dir.join(format!("{}.{}", bundle_id(), std::process::id()));
    let text = std::fs::read_to_string(&path).expect("the ready file");
    assert!(
        text.ends_with('\n') && text.lines().count() == 1,
        "{text:?}"
    );
    let json: rune_json::Value = rune_json::parse_owned(&text).unwrap();
    assert_eq!(json["pid"], std::process::id());
    assert_eq!(json["bundle_id"], bundle_id());
    assert_eq!(json["rune"], env!("CARGO_PKG_VERSION"));
    assert!(json["ready_ms"].is_u64());
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "no temporary file is left"
    );
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    let other = root.join("other");
    note_ready_in(ReadySource::WindowlessTurn, Some(other.as_os_str()));
    assert!(
        !other.exists(),
        "once per process: subsequent readiness sources write nothing"
    );

    clear();
    assert!(!path.exists(), "exiting removes it");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn without_the_variable_nothing_is_written() {
    let receipt = ReadyReceipt::new(7, "com.example.app", 412, env!("CARGO_PKG_VERSION"));
    assert!(receipt.write_in(None).is_none());
    assert!(receipt.write_in(Some(OsStr::new(""))).is_none());
    assert_eq!(
        receipt.to_json(),
        format!(
            r#"{{"pid":7,"bundle_id":"com.example.app","ready_ms":412,"rune":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn only_presented_frames_trigger_image_pages_snapshot() {
    assert!(ReadySource::Presented.captures_image_pages());
    assert!(!ReadySource::WindowlessTurn.captures_image_pages());
    assert!(!ReadySource::SkippedOrMinimized.captures_image_pages());
    assert!(!ReadySource::Forwarded.captures_image_pages());
    assert!(!ReadySource::Headless.captures_image_pages());

    assert!(ReadySource::Presented.clears_on_exit());
    assert!(ReadySource::WindowlessTurn.clears_on_exit());
    assert!(ReadySource::SkippedOrMinimized.clears_on_exit());
    assert!(!ReadySource::Forwarded.clears_on_exit());
    assert!(ReadySource::Headless.clears_on_exit());
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
#[test]
fn presented_after_windowless_still_triggers_image_pages_first_frame() {
    const CHILD_MODE: &str = "RUNE_READY_SIGNAL_ORDER_CHILD";
    if rune_core::env::var(CHILD_MODE).as_deref() == Some("order") {
        assert!(!is_ready());
        assert!(!crate::platform::image_pages::is_first_frame_presented());
        note_ready(ReadySource::WindowlessTurn);
        assert!(is_ready());
        assert!(
            !crate::platform::image_pages::is_first_frame_presented(),
            "windowless turn must not trigger image_pages::first_frame"
        );
        note_ready(ReadySource::Presented);
        assert!(
            crate::platform::image_pages::is_first_frame_presented(),
            "a later Presented frame must still trigger image_pages::first_frame even when READY is already true"
        );
        return;
    }
    if rune_core::env::var(CHILD_MODE).as_deref() == Some("forwarded") {
        let dir = PathBuf::from(rune_core::env::var_os("RUNE_READY_SIGNAL_DIR").unwrap());
        note_ready_in(ReadySource::Forwarded, Some(dir.as_os_str()));
        assert!(is_ready());
        clear();
        let path = dir.join(format!("{}.{}", bundle_id(), std::process::id()));
        assert!(
            path.is_file(),
            "Forwarded receipt must remain on disk across clear/exit for supervisor polling"
        );
        return;
    }

    let exe = std::env::current_exe().expect("current test exe");
    let test_name = "platform::ready_signal::tests::presented_after_windowless_still_triggers_image_pages_first_frame";
    let out = std::process::Command::new(&exe)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .env(CHILD_MODE, "order")
        .env_remove(rune_core::handoff::READY_DIR_ENV)
        .output()
        .expect("spawn order child");
    assert!(
        out.status.success(),
        "order child failed: {} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    let root = scratch("forwarded");
    let dir = root.join("ready");
    let out_fwd = std::process::Command::new(&exe)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .env(CHILD_MODE, "forwarded")
        .env("RUNE_READY_SIGNAL_DIR", &dir)
        .env_remove(rune_core::handoff::READY_DIR_ENV)
        .output()
        .expect("spawn forwarded child");
    assert!(
        out_fwd.status.success(),
        "forwarded child failed: {} stderr={}",
        out_fwd.status,
        String::from_utf8_lossy(&out_fwd.stderr)
    );
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "forwarded receipt must survive child process exit"
    );
    std::fs::remove_dir_all(&root).ok();
}
