use super::*;

#[test]
fn write_atomic_creates_parents_replaces_and_leaves_no_tmp() {
    let dir = std::env::temp_dir().join(format!(
        "rune-core-fs-test-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let path = dir.join("nested").join("state.bin");
    write_atomic(&path, b"first").expect("initial atomic write");
    assert_eq!(std::fs::read(&path).unwrap(), b"first");

    write_atomic_nosync(&path, b"second-payload").expect("nosync overwrite");
    assert_eq!(std::fs::read(&path).unwrap(), b"second-payload");

    let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1, "no lingering .tmp files: {entries:?}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn write_atomic_with_cleans_up_temp_file_on_writer_error() {
    let dir = std::env::temp_dir().join(format!(
        "rune-core-fs-err-test-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let path = dir.join("fail.bin");
    let err = write_atomic_with(&path, false, |_| Err(io::Error::other("boom")))
        .expect_err("writer failure must propagate");
    assert_eq!(err.kind(), io::ErrorKind::Other);
    assert!(!path.exists(), "destination must not be created on error");
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(leftovers.is_empty(), "temp file must be removed: {leftovers:?}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn write_atomic_skips_preexisting_sibling_temp_files_without_clobbering_them() {
    let dir = std::env::temp_dir().join(format!(
        "rune-core-fs-excl-test-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("target.bin");
    let pid = std::process::id();

    // Pre-populate a small range of sibling temp names so `create_unique_temp` must skip any
    // colliding entry via `create_new(true)` instead of truncating or deleting it.
    let mut preseeded = Vec::new();
    for seq in 0u64..16 {
        let mut p = path.as_os_str().to_owned();
        p.push(format!(".{pid}.{seq}.tmp"));
        let p = std::path::PathBuf::from(p);
        std::fs::write(&p, b"do-not-touch").unwrap();
        preseeded.push(p);
    }

    write_atomic_nosync(&path, b"fresh-data").expect("atomic write skips colliding temps");
    assert_eq!(std::fs::read(&path).unwrap(), b"fresh-data");
    for existing in &preseeded {
        assert_eq!(
            std::fs::read(existing).unwrap(),
            b"do-not-touch",
            "pre-existing sibling temp must never be overwritten or removed: {}",
            existing.display()
        );
    }

    #[cfg(unix)]
    {
        // Also verify a symlink at a colliding temp slot is never followed or removed.
        let target_victim = dir.join("victim.txt");
        std::fs::write(&target_victim, b"untouched").unwrap();
        let mut links = Vec::new();
        for seq in 16u64..32 {
            let mut p = path.as_os_str().to_owned();
            p.push(format!(".{pid}.{seq}.tmp"));
            let p = std::path::PathBuf::from(p);
            std::os::unix::fs::symlink(&target_victim, &p).unwrap();
            links.push(p);
        }
        write_atomic_nosync(&path, b"after-symlink").expect("atomic write skips symlinks");
        assert_eq!(std::fs::read(&path).unwrap(), b"after-symlink");
        assert_eq!(std::fs::read(&target_victim).unwrap(), b"untouched");
        for link in &links {
            assert!(std::fs::symlink_metadata(link).is_ok(), "symlink must not be unlinked");
        }
    }

    std::fs::remove_dir_all(&dir).ok();
}