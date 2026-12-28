//! Unit tests for typed macOS bundle replaceability checks.

#![forbid(unsafe_code)]

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::bundle::{
    ReplaceableError, check_replaceable, check_replaceable_reason, classify_write_error,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    root: PathBuf,
    restore_writable: Vec<PathBuf>,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "rune-update-replaceable-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp test dir");
        Self {
            root,
            restore_writable: Vec::new(),
        }
    }

    fn set_mode(&mut self, path: &Path, mode: u32) {
        self.restore_writable.push(path.to_path_buf());
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod test path");
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for path in self.restore_writable.iter().rev() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).ok();
        }
        fs::remove_dir_all(&self.root).ok();
    }
}

fn is_root() -> bool {
    Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .ok()
        .is_some_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "0")
}

#[test]
fn classify_write_error_distinguishes_rofs_permission_and_other() {
    let p = Path::new("/Applications/Example.app");

    let erofs = classify_write_error(p, &io::Error::from_raw_os_error(libc::EROFS), false);
    assert_eq!(erofs, ReplaceableError::ReadOnlyVolume { path: p.to_path_buf() });
    assert!(erofs.is_read_only_volume());
    assert!(!erofs.is_permission_denied());
    assert!(!erofs.is_translocated());

    let eacces = classify_write_error(p, &io::Error::from_raw_os_error(libc::EACCES), false);
    assert_eq!(eacces, ReplaceableError::PermissionDenied { path: p.to_path_buf() });
    assert!(eacces.is_permission_denied());
    assert!(!eacces.is_read_only_volume());

    let eperm = classify_write_error(p, &io::Error::from_raw_os_error(libc::EPERM), false);
    assert_eq!(eperm, ReplaceableError::PermissionDenied { path: p.to_path_buf() });

    // A 0555 directory on a read-only mount (e.g. a DMG) must report ReadOnlyVolume, never
    // PermissionDenied, so callers do not offer a privileged helper for an immutable volume.
    let eacces_ro = classify_write_error(p, &io::Error::from_raw_os_error(libc::EACCES), true);
    assert_eq!(eacces_ro, ReplaceableError::ReadOnlyVolume { path: p.to_path_buf() });

    let kind_ro = classify_write_error(p, &io::Error::from(io::ErrorKind::ReadOnlyFilesystem), false);
    assert_eq!(kind_ro, ReplaceableError::ReadOnlyVolume { path: p.to_path_buf() });

    let kind_perm = classify_write_error(p, &io::Error::from(io::ErrorKind::PermissionDenied), false);
    assert_eq!(kind_perm, ReplaceableError::PermissionDenied { path: p.to_path_buf() });

    let enoent = classify_write_error(p, &io::Error::from_raw_os_error(libc::ENOENT), false);
    assert!(matches!(enoent, ReplaceableError::NotWritable { ref path, .. } if path == p));
    assert!(!enoent.is_permission_denied());
    assert!(!enoent.is_read_only_volume());
}

#[test]
fn check_replaceable_reason_reports_translocated_and_no_parent() {
    let translocated = Path::new("/var/folders/xx/AppTranslocation/UUID/d/Example.app");
    let err = check_replaceable_reason(translocated, "Example").unwrap_err();
    assert_eq!(
        err,
        ReplaceableError::Translocated {
            app_name: "Example".to_owned(),
        }
    );
    assert!(err.is_translocated());
    assert_eq!(
        err.to_string(),
        "Move Example to Applications so it can update itself."
    );
    assert_eq!(check_replaceable(translocated, "Example"), Err(err.to_string()));

    let no_parent = check_replaceable_reason(Path::new("/"), "Example").unwrap_err();
    assert_eq!(no_parent, ReplaceableError::NoParent);
    assert_eq!(no_parent.to_string(), "App bundle has no parent folder.");
}

#[test]
fn check_replaceable_reason_writable_and_missing_bundle() {
    let tmp = TempDirGuard::new("writable");
    let app = tmp.root.join("Example.app");
    fs::create_dir_all(app.join("Contents/MacOS")).expect("create app dir");

    assert_eq!(check_replaceable_reason(&app, "Example"), Ok(()));
    assert_eq!(check_replaceable(&app, "Example"), Ok(()));

    let missing = tmp.root.join("Missing.app");
    let err = check_replaceable_reason(&missing, "Missing").unwrap_err();
    assert!(matches!(err, ReplaceableError::NotWritable { ref path, .. } if path == &missing));
}

#[test]
fn check_replaceable_reason_permission_denied_parent_and_bundle() {
    if is_root() {
        return;
    }

    let mut tmp = TempDirGuard::new("perm");
    let ro_parent = tmp.root.join("locked-parent");
    let app_in_ro_parent = ro_parent.join("Example.app");
    fs::create_dir_all(&app_in_ro_parent).expect("create app in locked parent");
    tmp.set_mode(&ro_parent, 0o555);

    let err = check_replaceable_reason(&app_in_ro_parent, "Example").unwrap_err();
    assert_eq!(err, ReplaceableError::PermissionDenied { path: ro_parent.clone() });
    assert!(err.is_permission_denied());
    assert_eq!(err.to_string(), format!("{} is not writable.", ro_parent.display()));

    let rw_parent = tmp.root.join("open-parent");
    let ro_app = rw_parent.join("Locked.app");
    fs::create_dir_all(&ro_app).expect("create locked app");
    tmp.set_mode(&ro_app, 0o555);

    let err = check_replaceable_reason(&ro_app, "Locked").unwrap_err();
    assert_eq!(err, ReplaceableError::PermissionDenied { path: ro_app.clone() });
    assert!(err.is_permission_denied());
    assert_eq!(check_replaceable(&ro_app, "Locked"), Err(err.to_string()));
}

#[test]
fn check_replaceable_reason_system_volume_is_read_only() {
    let finder = Path::new("/System/Library/CoreServices/Finder.app");
    if !finder.exists() {
        return;
    }
    let err = check_replaceable_reason(finder, "Finder").unwrap_err();
    assert_eq!(
        err,
        ReplaceableError::ReadOnlyVolume {
            path: PathBuf::from("/System/Library/CoreServices"),
        }
    );
    assert!(err.is_read_only_volume());
    assert!(!err.is_permission_denied());
}
