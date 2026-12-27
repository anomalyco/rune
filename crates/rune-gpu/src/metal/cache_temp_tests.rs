use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::TempArchive;

struct TestSandbox {
    dir: PathBuf,
}

impl TestSandbox {
    fn new() -> Self {
        let mut archive = std::mem::ManuallyDrop::new(
            TempArchive::new().expect("create test sandbox"),
        );
        // Transfer directory ownership to `TestSandbox` and release `archive.file` without
        // running `TempArchive::drop`.
        let dir = std::mem::take(&mut archive.dir);
        let _ = std::mem::take(&mut archive.file);
        Self { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TestSandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).ok();
    }
}

#[test]
fn temp_archive_creates_private_dir_and_cleans_up_on_drop() {
    let sandbox = TestSandbox::new();
    let payload = b"metal-binary-archive-bytes";
    let dir_path;
    let file_path;
    {
        let temp = TempArchive::new_in(sandbox.path()).expect("allocate TempArchive");
        dir_path = temp.path().parent().expect("archive parent dir").to_path_buf();
        file_path = temp.path().to_path_buf();
        assert_eq!(dir_path.parent(), Some(sandbox.path()));
        assert!(!file_path.exists(), "file should not exist before write_bytes");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::symlink_metadata(&dir_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "private dir must be 0o700, got {dir_mode:o}");
        }

        temp.write_bytes(payload).expect("write archive bytes");
        assert_eq!(fs::read(&file_path).unwrap(), payload);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::symlink_metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "archive file must be 0o600, got {file_mode:o}");
        }
    }

    assert!(!file_path.exists(), "archive file must be removed on drop");
    assert!(!dir_path.exists(), "private directory must be removed on drop");
}

#[test]
fn temp_archive_drops_cleanly_without_writing_file() {
    let sandbox = TestSandbox::new();
    let dir_path;
    {
        let temp = TempArchive::new_in(sandbox.path()).expect("allocate TempArchive");
        dir_path = temp.path().parent().unwrap().to_path_buf();
        assert!(dir_path.is_dir());
    }
    assert!(!dir_path.exists(), "unused private directory must be removed on drop");
}

#[test]
fn temp_archive_avoids_predictable_paths_and_existing_symlinks() {
    let sandbox = TestSandbox::new();
    let victim = sandbox.path().join("victim.txt");
    fs::write(&victim, b"do-not-clobber").unwrap();

    // Plant predictable legacy paths (`rune-pipeline-cache-{pid}-{seq}.metalar`) as symlinks.
    #[cfg(unix)]
    {
        let pid = std::process::id();
        for seq in 0..4 {
            let decoy = sandbox
                .path()
                .join(format!("rune-pipeline-cache-{pid}-{seq}.metalar"));
            std::os::unix::fs::symlink(&victim, &decoy).unwrap();
        }
    }

    let first = TempArchive::new_in(sandbox.path()).expect("first TempArchive");
    let second = TempArchive::new_in(sandbox.path()).expect("second TempArchive");
    assert_ne!(
        first.path(),
        second.path(),
        "consecutive TempArchive instances must use distinct paths"
    );
    first.write_bytes(b"first-archive").unwrap();
    second.write_bytes(b"second-archive").unwrap();
    drop(first);
    drop(second);

    assert_eq!(
        fs::read(&victim).unwrap(),
        b"do-not-clobber",
        "pre-created symlink target must remain untouched"
    );
}

#[test]
fn temp_archive_retries_past_colliding_symlink_and_refuses_file_overwrite() {
    let sandbox = TestSandbox::new();
    let victim = sandbox.path().join("victim.txt");
    fs::write(&victim, b"untouched").unwrap();

    let colliding = sandbox.path().join("colliding-dir");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&victim, &colliding).unwrap();
    #[cfg(not(unix))]
    fs::create_dir(&colliding).unwrap();

    let temp = TempArchive::new_in_with(sandbox.path(), |attempt| {
        if attempt == 0 {
            "colliding-dir".to_owned()
        } else {
            format!("fresh-dir-{attempt}")
        }
    })
    .expect("retry past colliding entry");

    assert_eq!(
        temp.path().parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
        Some("fresh-dir-1")
    );

    temp.write_bytes(b"archive-v1").unwrap();
    let err = temp
        .write_bytes(b"archive-v2")
        .expect_err("create_new(true) must reject overwriting an existing archive");
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(temp.path()).unwrap(), b"archive-v1");

    drop(temp);
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    assert!(fs::symlink_metadata(&colliding).is_ok());
}
