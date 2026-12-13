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
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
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
    assert!(!ReadySource::Headless.captures_image_pages());
}
