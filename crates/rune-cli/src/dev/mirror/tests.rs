use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use crate::dev::cdylib::copy_and_rename_shadow;
#[cfg(unix)]
use crate::dev::mirror::fs_safe::{private_temp_cache_root, private_temp_cache_root_with_attempts};
use crate::dev::mirror::fs_safe::{
    checked_join_posix, remove_mirror_file_no_symlink_with, validate_private_dir_metadata,
};
#[cfg(unix)]
use crate::dev::mirror::{ProjectLayout, atomic_write, sync_generated_lockfile, touch_bin_entries};
use crate::dev::mirror::{cache_root_from, sync_mirror};

struct MirrorTempDir(PathBuf);

impl MirrorTempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-mirror-test-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for MirrorTempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn snap(entries: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.to_vec()))
        .collect()
}

#[test]
fn checked_join_posix_rejects_traversal_and_unsafe_paths() {
    let base = Path::new("/mirror-root");
    let invalid = [
        "",
        "/",
        "/etc/passwd",
        "external/",
        "external//app",
        ".",
        "./main.rs",
        "external/./main.rs",
        "external/.",
        "..",
        "../victim.txt",
        "external/../victim.txt",
        "external/..",
        "a\\b",
        "..\\victim.txt",
        "\\\\server\\share\\file",
        "C:file.txt",
        "C:/file.txt",
        "external/D:file.txt",
        "foo\0bar.rs",
    ];
    for raw in invalid {
        assert!(
            checked_join_posix(base, raw).is_err(),
            "expected checked_join_posix to reject {raw:?}"
        );
    }

    assert_eq!(
        checked_join_posix(base, "external").unwrap(),
        base.join("external")
    );
    assert_eq!(
        checked_join_posix(base, "external/app/src/main.rs").unwrap(),
        base.join("external").join("app").join("src").join("main.rs")
    );
    assert_eq!(
        checked_join_posix(base, ".cargo/config.toml").unwrap(),
        base.join(".cargo").join("config.toml")
    );
}

#[test]
fn sync_mirror_blocks_inputs_json_path_traversal_deletion() {
    let tmp = MirrorTempDir::new("inputs-traversal");
    let mirror = tmp.path().join("mirror");
    fs::create_dir_all(&mirror).unwrap();

    let victim = tmp.path().join("victim.txt");
    fs::write(&victim, b"precious").unwrap();

    let cases = [
        r#"["../victim.txt"]"#,
        r#"["sub/../../victim.txt"]"#,
        r#"["/victim.txt"]"#,
        r#"["..\\victim.txt"]"#,
        r#"["C:victim.txt"]"#,
        r#"["./victim.txt"]"#,
    ];
    let snapshot = snap(&[("external/src/main.rs", b"fn main() {}\n")]);

    for manifest in cases {
        fs::write(mirror.join(".inputs.json"), manifest).unwrap();
        let err = sync_mirror(&mirror, "external", &snapshot)
            .expect_err(&format!("expected traversal manifest {manifest} to fail"));
        assert!(
            err.message.contains("invalid relative mirror path"),
            "unexpected error for {manifest}: {}",
            err.message
        );
        assert_eq!(
            fs::read(&victim).unwrap(),
            b"precious",
            "victim must not be deleted for {manifest}"
        );
    }
}

#[test]
fn sync_mirror_blocks_snapshot_key_path_traversal_write() {
    let tmp = MirrorTempDir::new("snapshot-traversal");
    let mirror = tmp.path().join("mirror");
    let escaped = tmp.path().join("escaped.txt");

    let bad_keys = [
        "../escaped.txt",
        "sub/../../escaped.txt",
        "/escaped.txt",
        "..\\escaped.txt",
        "C:escaped.txt",
        "./escaped.txt",
        "bad\0key.txt",
    ];

    for key in bad_keys {
        let snapshot = snap(&[(key, b"pwned")]);
        let err = sync_mirror(&mirror, "external", &snapshot)
            .expect_err(&format!("expected snapshot key {key:?} to fail"));
        assert!(
            err.message.contains("invalid relative mirror path"),
            "unexpected error for {key:?}: {}",
            err.message
        );
        assert!(
            !escaped.exists(),
            "escaped file must not be created for {key:?}"
        );
    }
}

#[test]
fn cache_root_from_preserves_xdg_and_home_precedence() {
    let tmp = MirrorTempDir::new("cache-precedence");
    let xdg = tmp.path().join("xdg");
    let home = tmp.path().join("home");

    assert_eq!(
        cache_root_from(
            Some(OsString::from(&xdg)),
            None,
            Some(home.clone()),
            tmp.path()
        )
        .unwrap(),
        xdg.join("rune-dev")
    );
    assert_eq!(
        cache_root_from(None, None, Some(home.clone()), tmp.path()).unwrap(),
        home.join(".cache").join("rune-dev")
    );
}

#[test]
fn validate_private_dir_metadata_checks_symlink_dir_owner_and_mode() {
    assert!(validate_private_dir_metadata(false, true, 1000, 1000, 0o40700).is_ok());
    assert!(validate_private_dir_metadata(true, true, 1000, 1000, 0o40700).is_err());
    assert!(validate_private_dir_metadata(false, false, 1000, 1000, 0o100700).is_err());
    assert!(validate_private_dir_metadata(false, true, 1001, 1000, 0o40700).is_err());
    assert!(validate_private_dir_metadata(false, true, 1000, 1000, 0o40755).is_err());
    assert!(validate_private_dir_metadata(false, true, 1000, 1000, 0o40777).is_err());
}

#[cfg(unix)]
#[test]
fn atomic_write_ignores_preplanted_tmp_symlink_and_never_clobbers_symlink_dest() {
    use std::os::unix::fs::symlink;

    let tmp = MirrorTempDir::new("atomic-symlink");
    let mirror = tmp.path().join("mirror");
    fs::create_dir_all(&mirror).unwrap();

    let victim = tmp.path().join("symlink_victim.txt");
    fs::write(&victim, b"untouched").unwrap();

    // Legacy predictable sibling temp name pre-planted as a symlink.
    symlink(&victim, mirror.join(".target.txt.rune-tmp")).unwrap();
    atomic_write(&mirror.join("target.txt"), b"fresh-content").unwrap();
    assert_eq!(fs::read(mirror.join("target.txt")).unwrap(), b"fresh-content");
    assert_eq!(
        fs::read(&victim).unwrap(),
        b"untouched",
        "pre-planted .target.txt.rune-tmp symlink must not be clobbered"
    );

    // Pre-existing symlink at the destination itself is atomically replaced by rename without
    // writing through to the symlink target.
    let link_dest = mirror.join("link_dest.txt");
    symlink(&victim, &link_dest).unwrap();
    atomic_write(&link_dest, b"replaced").unwrap();
    assert!(!fs::symlink_metadata(&link_dest)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read(&link_dest).unwrap(), b"replaced");
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
}

#[cfg(unix)]
#[test]
fn copy_and_rename_shadow_ignores_preplanted_tmp_symlink() {
    use std::os::unix::fs::symlink;

    let tmp = MirrorTempDir::new("shadow-symlink");
    let staging = tmp.path().join("staging");
    fs::create_dir_all(&staging).unwrap();

    let built = tmp.path().join("libapp.so");
    fs::write(&built, b"elf-bytes").unwrap();

    let victim = tmp.path().join("symlink_victim.txt");
    fs::write(&victim, b"untouched").unwrap();

    // Legacy predictable sibling temp name pre-planted as a symlink.
    symlink(&victim, staging.join(".gen-1.tmp")).unwrap();
    let staged = copy_and_rename_shadow(&built, &staging, 1, "so").unwrap();
    assert_eq!(fs::read(&staged).unwrap(), b"elf-bytes");
    assert_eq!(
        fs::read(&victim).unwrap(),
        b"untouched",
        "pre-planted .gen-1.tmp symlink must not be clobbered"
    );
}

#[cfg(unix)]
#[test]
fn sync_mirror_refuses_symlinks_in_root_parents_leaves_and_manifest() {
    use std::os::unix::fs::symlink;

    let tmp = MirrorTempDir::new("mirror-symlinks");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let victim = outside.join("victim.txt");
    fs::write(&victim, b"keep").unwrap();

    // 1. Symlinked mirror_dir itself.
    let mirror_link = tmp.path().join("mirror-link");
    symlink(&outside, &mirror_link).unwrap();
    let basic = snap(&[("external/main.rs", b"fn main() {}")]);
    assert!(sync_mirror(&mirror_link, "external", &basic).is_err());
    assert!(!outside.join("external").exists());

    // 2. Symlinked parent directory on write.
    let mirror = tmp.path().join("mirror");
    fs::create_dir_all(&mirror).unwrap();
    symlink(&outside, mirror.join("escape")).unwrap();
    let write_escape = snap(&[("escape/pwn.txt", b"bad")]);
    assert!(sync_mirror(&mirror, "external", &write_escape).is_err());
    assert!(!outside.join("pwn.txt").exists());

    // 3. Symlinked parent directory on stale removal via .inputs.json.
    fs::write(mirror.join(".inputs.json"), r#"["escape/victim.txt"]"#).unwrap();
    assert!(sync_mirror(&mirror, "external", &basic).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
    fs::remove_file(mirror.join("escape")).unwrap();
    fs::remove_file(mirror.join(".inputs.json")).unwrap();

    // 4. Symlinked leaf file on write and on stale removal.
    fs::create_dir_all(mirror.join("external")).unwrap();
    symlink(&victim, mirror.join("external/leaf.rs")).unwrap();
    let write_leaf = snap(&[("external/leaf.rs", b"bad")]);
    assert!(sync_mirror(&mirror, "external", &write_leaf).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"keep");

    fs::write(mirror.join(".inputs.json"), r#"["external/leaf.rs"]"#).unwrap();
    assert!(sync_mirror(&mirror, "external", &basic).is_err());
    assert!(fs::symlink_metadata(mirror.join("external/leaf.rs")).is_ok());
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
    fs::remove_file(mirror.join("external/leaf.rs")).unwrap();
    fs::remove_file(mirror.join(".inputs.json")).unwrap();

    // 5. Symlinked .inputs.json manifest.
    symlink(&victim, mirror.join(".inputs.json")).unwrap();
    assert!(sync_mirror(&mirror, "external", &basic).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"keep");
}

#[cfg(unix)]
#[test]
fn cache_root_temp_fallback_scopes_by_uid_enforces_0700_and_refuses_unrecoverable_compromise() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    // Clean base: creates `<base>/rune-dev-<uid>` with mode 0700 owned by euid, and reuses it.
    let clean = MirrorTempDir::new("cache-clean");
    let uid = fs::symlink_metadata(clean.path()).unwrap().uid();
    let expected_name = format!("rune-dev-{uid}");

    let first = cache_root_from(None, None, None, clean.path()).unwrap();
    assert_eq!(first, clean.path().join(&expected_name));
    let meta = fs::symlink_metadata(&first).unwrap();
    assert!(!meta.file_type().is_symlink() && meta.is_dir());
    assert_eq!(meta.uid(), uid);
    assert_eq!(meta.mode() & 0o777, 0o700);
    assert_eq!(private_temp_cache_root(clean.path()).unwrap(), first);

    // Pre-planted symlink at `rune-dev-<uid>`: falls back to a fresh private 0700 directory.
    let sym_base = MirrorTempDir::new("cache-symlink");
    let decoy = sym_base.path().join("decoy");
    fs::create_dir_all(&decoy).unwrap();
    let planted = sym_base.path().join(&expected_name);
    symlink(&decoy, &planted).unwrap();
    let resolved = private_temp_cache_root(sym_base.path()).unwrap();
    assert_ne!(resolved, planted, "must not use pre-planted symlink dir");
    let meta = fs::symlink_metadata(&resolved).unwrap();
    assert!(!meta.file_type().is_symlink() && meta.is_dir());
    assert_eq!(meta.uid(), uid);
    assert_eq!(meta.mode() & 0o777, 0o700);

    // When primary is compromised and fallback allocation cannot succeed, refuse with an error
    // instead of returning the compromised primary path.
    assert!(
        private_temp_cache_root_with_attempts(sym_base.path(), 0).is_err(),
        "must return Err rather than falling back to compromised symlink dir"
    );

    // Pre-existing permissive (0755) directory at `rune-dev-<uid>`: refuses it and isolates,
    // and errors if no fallback can be allocated.
    let perm_base = MirrorTempDir::new("cache-perm");
    let wide = perm_base.path().join(&expected_name);
    fs::create_dir(&wide).unwrap();
    fs::set_permissions(&wide, fs::Permissions::from_mode(0o755)).unwrap();
    let resolved = private_temp_cache_root(perm_base.path()).unwrap();
    assert_ne!(resolved, wide, "must not use non-0700 cache dir");
    let meta = fs::symlink_metadata(&resolved).unwrap();
    assert!(!meta.file_type().is_symlink() && meta.is_dir());
    assert_eq!(meta.uid(), uid);
    assert_eq!(meta.mode() & 0o777, 0o700);
    assert!(
        private_temp_cache_root_with_attempts(perm_base.path(), 0).is_err(),
        "must return Err rather than falling back to non-0700 dir"
    );

    // Unusable temp_base (nonexistent dir or regular file) returns Err instead of primary.
    let missing_base = clean.path().join("missing-temp-root");
    assert!(cache_root_from(None, None, None, &missing_base).is_err());
    let file_base = clean.path().join("not-a-dir");
    fs::write(&file_base, b"x").unwrap();
    assert!(cache_root_from(None, None, None, &file_base).is_err());
}

#[cfg(unix)]
#[test]
fn touch_bin_entries_and_sync_generated_lockfile_refuse_symlinks() {
    use std::os::unix::fs::symlink;

    let tmp = MirrorTempDir::new("bins-lockfile-symlinks");
    let mirror = tmp.path().join("mirror");
    let ws = tmp.path().join("ws");
    fs::create_dir_all(mirror.join("external/app/src")).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let victim = tmp.path().join("victim.rs");
    fs::write(&victim, b"secret").unwrap();

    // Symlinked bin entry inside mirror must be refused by touch_bin_entries.
    symlink(&victim, mirror.join("external/app/src/main.rs")).unwrap();
    let snapshot = snap(&[
        (
            "external/app/Cargo.toml",
            b"[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        ),
        ("external/app/src/main.rs", b"fn main() {}\n"),
    ]);
    assert!(touch_bin_entries(&mirror, "external/app", &snapshot, Some("app"), None).is_err());
    assert_eq!(fs::read(&victim).unwrap(), b"secret");

    // Symlinked generated Cargo.lock inside mirror must be refused by sync_generated_lockfile.
    symlink(&victim, mirror.join("external/Cargo.lock")).unwrap();
    let layout = ProjectLayout {
        base: ws.clone(),
        crate_key: "external/app".to_owned(),
        package_dirs: vec!["app".to_owned()],
        top_files: Vec::new(),
    };
    assert!(sync_generated_lockfile(&mirror, &layout, &ws, &snapshot).is_err());
    assert!(!ws.join("Cargo.lock").exists());

    // Dangling symlink at workspace Cargo.lock must not be replaced.
    fs::remove_file(mirror.join("external/Cargo.lock")).unwrap();
    fs::write(mirror.join("external/Cargo.lock"), b"# lock\n").unwrap();
    symlink(tmp.path().join("nonexistent-lock"), ws.join("Cargo.lock")).unwrap();
    assert!(!sync_generated_lockfile(&mirror, &layout, &ws, &snapshot).unwrap());
    assert!(fs::symlink_metadata(ws.join("Cargo.lock"))
        .unwrap()
        .file_type()
        .is_symlink());
}

#[test]
fn sync_mirror_ignores_best_effort_stale_remove_failure() {
    let tmp = MirrorTempDir::new("stale-remove-best-effort");
    let mirror = tmp.path().join("mirror");

    let initial = snap(&[
        ("external/stale_dir/old.rs", b"pub fn old() {}\n"),
        ("external/app/main.rs", b"fn main() {}\n"),
    ]);
    sync_mirror(&mirror, "external/app", &initial).unwrap();

    // Non-NotFound unlink errors (e.g. Windows sharing violation / EACCES) are ignored once path
    // validation and symlink checks succeed, while traversal remains a hard error.
    let mut attempted = false;
    remove_mirror_file_no_symlink_with(&mirror, "external/stale_dir/old.rs", |_| {
        attempted = true;
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "simulated sharing violation",
        ))
    })
    .expect("transient remove_file failure must be best-effort");
    assert!(attempted);
    assert!(mirror.join("external/stale_dir/old.rs").exists());

    assert!(
        remove_mirror_file_no_symlink_with(&mirror, "../escape.rs", |_| Ok(())).is_err(),
        "path traversal must still be a hard error"
    );

    // End-to-end sync_mirror with a read-only parent dir for the stale entry: sync still succeeds
    // and writes new snapshot files (on non-root Unix, unlink fails with EACCES and is ignored).
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let stale_dir = mirror.join("external/stale_dir");
        let uid = fs::symlink_metadata(&stale_dir).unwrap().uid();
        fs::set_permissions(&stale_dir, fs::Permissions::from_mode(0o500)).unwrap();

        let next = snap(&[
            ("external/app/main.rs", b"fn main() {}\n"),
            ("external/app/new.rs", b"pub fn fresh() {}\n"),
        ]);
        let res = sync_mirror(&mirror, "external/app", &next);
        fs::set_permissions(&stale_dir, fs::Permissions::from_mode(0o700)).ok();

        res.expect("sync_mirror must succeed when stale file removal fails");
        assert_eq!(
            fs::read(mirror.join("external/app/new.rs")).unwrap(),
            b"pub fn fresh() {}\n"
        );
        if uid != 0 {
            assert!(
                mirror.join("external/stale_dir/old.rs").exists(),
                "stale file remains when parent dir is read-only for non-root user"
            );
        }
    }
}
