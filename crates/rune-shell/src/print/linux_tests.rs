use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::live::TempPdfFile;

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-print-linux-test-{}-{}-{label}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create test base dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn temp_pdf_uses_private_0700_dir_0600_file_and_unpredictable_names() {
    let base = TestDir::new("perms");
    let payload = b"%PDF-1.4\n%secret-invoice\n";

    let t1 = TempPdfFile::create_in_base(base.path(), payload).expect("create first temp PDF");
    let t2 = TempPdfFile::create_in_base(base.path(), payload).expect("create second temp PDF");

    assert_ne!(t1.path, t2.path);

    let parent = t1.path.parent().expect("temp PDF has parent dir");
    let dir_meta = fs::symlink_metadata(parent).expect("stat parent dir");
    assert!(dir_meta.file_type().is_dir());
    assert!(!dir_meta.file_type().is_symlink());
    assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);

    let file_meta = fs::symlink_metadata(&t1.path).expect("stat temp PDF");
    assert!(file_meta.file_type().is_file());
    assert_eq!(file_meta.uid(), dir_meta.uid());
    assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);

    // Filename has a 32-hex-char random suffix after pid and seq.
    let name = t1.path.file_name().and_then(|n| n.to_str()).expect("utf8 filename");
    let stem = name.strip_prefix("rune-print-").and_then(|s| s.strip_suffix(".pdf")).expect("pattern");
    let parts: Vec<&str> = stem.split('-').collect();
    assert_eq!(parts.len(), 3, "expected pid-seq-randomhex, got {name}");
    assert_eq!(parts[2].len(), 32);
    assert!(parts[2].bytes().all(|b| b.is_ascii_hexdigit()));

    // Open file handle is rewound to offset 0 for XDG portal fd passing.
    let mut read_back = Vec::new();
    let mut f = &t1.file;
    f.read_to_end(&mut read_back).expect("read rewound fd");
    assert_eq!(read_back, payload);

    let p1 = t1.path.clone();
    let p2 = t2.path.clone();
    drop(t1);
    drop(t2);
    assert!(!p1.exists(), "Drop must delete first temp PDF");
    assert!(!p2.exists(), "Drop must delete second temp PDF");
}

#[test]
fn temp_pdf_retries_on_already_exists_without_clobbering() {
    let base = TestDir::new("collide");
    let dir = base.path().join("private");
    fs::create_dir(&dir).expect("mkdir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");

    let decoy_name = "rune-print-collide-1.pdf";
    let decoy_path = dir.join(decoy_name);
    fs::write(&decoy_path, b"pre-existing-decoy").expect("write decoy");

    let mut attempt = 0u32;
    let temp = TempPdfFile::create_in_resolved_dir(dir.clone(), false, b"%PDF-new", || {
        attempt += 1;
        if attempt == 1 {
            Ok(decoy_name.to_owned())
        } else {
            Ok(format!("rune-print-collide-{attempt}.pdf"))
        }
    })
    .expect("must retry past colliding filename");

    assert_eq!(attempt, 2);
    assert_ne!(temp.path, decoy_path);
    assert_eq!(fs::read(&decoy_path).expect("read decoy"), b"pre-existing-decoy");
    assert_eq!(fs::read(&temp.path).expect("read new pdf"), b"%PDF-new");
}

#[test]
fn temp_pdf_rejects_world_accessible_or_symlink_primary_dir() {
    let base = TestDir::new("unsafe-dir");
    let uid = fs::symlink_metadata(base.path()).expect("stat base").uid();
    let primary = base.path().join(format!("rune-print-{uid}"));

    // Pre-create the primary directory with insecure 0755 permissions.
    fs::create_dir(&primary).expect("mkdir primary");
    fs::set_permissions(&primary, fs::Permissions::from_mode(0o755)).expect("chmod 0755");

    let temp = TempPdfFile::create_in_base(base.path(), b"%PDF-safe")
        .expect("must fall back to fresh 0700 dir");
    let actual_dir = temp.path.parent().expect("parent").to_path_buf();
    assert_ne!(actual_dir, primary, "must not write into non-0700 primary dir");

    let meta = fs::symlink_metadata(&actual_dir).expect("stat fallback dir");
    assert_eq!(meta.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::symlink_metadata(&temp.path).expect("stat file").permissions().mode() & 0o777,
        0o600
    );

    drop(temp);
    assert!(!actual_dir.exists(), "ephemeral fallback dir must be removed on Drop");

    // Pre-created symlink at primary path must also be rejected without writing into its target.
    let base2 = TestDir::new("symlink-dir");
    let target = base2.path().join("decoy-target");
    fs::create_dir(&target).expect("mkdir target");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).expect("chmod 0700 target");
    let link = base2.path().join(format!("rune-print-{uid}"));
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");

    let temp2 = TempPdfFile::create_in_base(base2.path(), b"%PDF-symlink-safe")
        .expect("must fall back past symlink primary dir");
    let actual_dir2 = temp2.path.parent().expect("parent").to_path_buf();
    assert_ne!(actual_dir2, link);
    assert_ne!(actual_dir2, target);
    assert_eq!(fs::read_dir(&target).expect("read target").count(), 0);
    drop(temp2);
    assert!(!actual_dir2.exists());
}
