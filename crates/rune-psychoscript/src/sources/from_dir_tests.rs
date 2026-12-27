//! Security and resource-bound regression tests for `Sources::from_dir`.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{DirLimits, MAX_MODULE_BYTES, Sources};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-ps-from-dir-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[cfg(unix)]
#[test]
fn from_dir_rejects_symlinks_cycles_and_diamond_dags() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlinks");
    let outside_file = tmp.path().join("outside.json");
    std::fs::write(&outside_file, r#"{"secret":"nope"}"#).unwrap();
    let outside_dir = tmp.path().join("outside_dir");
    std::fs::create_dir(&outside_dir).unwrap();
    std::fs::write(outside_dir.join("leak.js"), "module.exports = 1;").unwrap();

    // File symlink escaping root.
    let p_file = tmp.path().join("p_file");
    std::fs::create_dir(&p_file).unwrap();
    symlink(&outside_file, p_file.join("leak.json")).unwrap();
    assert_eq!(Sources::from_dir(&p_file).unwrap_err().kind(), ErrorKind::InvalidInput);

    // Directory symlink escaping root.
    let p_dir = tmp.path().join("p_dir");
    std::fs::create_dir(&p_dir).unwrap();
    symlink(&outside_dir, p_dir.join("sub")).unwrap();
    assert_eq!(Sources::from_dir(&p_dir).unwrap_err().kind(), ErrorKind::InvalidInput);

    // Self-referential directory symlink cycle.
    let p_loop = tmp.path().join("p_loop");
    std::fs::create_dir(&p_loop).unwrap();
    symlink(".", p_loop.join("loop")).unwrap();
    assert_eq!(Sources::from_dir(&p_loop).unwrap_err().kind(), ErrorKind::InvalidInput);

    // Symlink diamond DAG inside root.
    let dag = tmp.path().join("dag");
    let leaf = dag.join("leaf");
    std::fs::create_dir_all(&leaf).unwrap();
    std::fs::write(leaf.join("x.json"), "{}").unwrap();
    let mut prev = leaf;
    for level in 0..10 {
        let cur = dag.join(format!("d{level}"));
        std::fs::create_dir(&cur).unwrap();
        symlink(&prev, cur.join("a")).unwrap();
        symlink(&prev, cur.join("b")).unwrap();
        prev = cur;
    }
    assert_eq!(Sources::from_dir(&dag).unwrap_err().kind(), ErrorKind::InvalidInput);

    // Symlinked plugin root itself.
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("init.js"), "module.exports = {};").unwrap();
    let root_link = tmp.path().join("root_link");
    symlink(&real, &root_link).unwrap();
    assert_eq!(Sources::from_dir(&root_link).unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(
        Sources::from_dir(&real).unwrap().get("init.js"),
        Some("module.exports = {};")
    );
}

#[cfg(unix)]
#[test]
fn from_dir_rejects_fifo_without_blocking() {
    let tmp = TempDir::new("fifo");
    let fifo = tmp.path().join("hang.json");
    let created = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .is_ok_and(|s| s.success());
    if !created {
        return;
    }
    let err = Sources::from_dir(tmp.path()).expect_err("FIFO must be rejected");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
}

#[test]
fn from_dir_enforces_depth_file_count_and_byte_limits() {
    let tmp = TempDir::new("limits");
    let nested = tmp.path().join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(tmp.path().join("init.js"), "1234").unwrap();
    std::fs::write(nested.join("data.json"), "5678").unwrap();
    std::fs::write(tmp.path().join("README.md"), "ignored").unwrap();

    let exact = DirLimits {
        max_depth: 2,
        max_files: 2,
        max_file_bytes: 4,
        max_total_bytes: 8,
    };
    let ok = Sources::from_dir_with_limits(tmp.path(), exact).expect("exact limits fit");
    assert_eq!(ok.get("init.js"), Some("1234"));
    assert_eq!(ok.get("a/b/data.json"), Some("5678"));
    assert!(ok.get("README.md").is_none());

    assert_eq!(
        Sources::from_dir_with_limits(tmp.path(), DirLimits { max_depth: 1, ..exact })
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        Sources::from_dir_with_limits(tmp.path(), DirLimits { max_files: 1, ..exact })
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        Sources::from_dir_with_limits(tmp.path(), DirLimits { max_file_bytes: 3, ..exact })
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        Sources::from_dir_with_limits(tmp.path(), DirLimits { max_total_bytes: 7, ..exact })
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );

    // Default `Sources::from_dir` rejects `.json` files larger than `MAX_MODULE_BYTES`.
    let big = TempDir::new("big-json");
    let big_file = std::fs::File::create(big.path().join("huge.json")).unwrap();
    big_file.set_len((MAX_MODULE_BYTES + 1) as u64).unwrap();
    drop(big_file);
    assert_eq!(
        Sources::from_dir(big.path()).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}
