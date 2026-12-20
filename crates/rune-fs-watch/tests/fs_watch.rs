use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rune_fs_watch::{
    Error, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, Result, WalkDir, WatchEvent,
    Watcher, recommended_watcher,
};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[allow(clippy::disallowed_methods)]
fn monotonic_now() -> Instant {
    Instant::now()
}

#[allow(clippy::disallowed_methods)]
fn unique_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "rune-fs-watch-{label}-{}-{}-{id}",
            std::process::id(),
            unique_nanos()
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).expect("create temp directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).ok();
    }
}

fn rel_posix(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut parts = Vec::new();
    for comp in rel.components() {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    parts.join("/")
}

fn wait_for<F>(rx: &Receiver<Result<WatchEvent>>, timeout: Duration, mut pred: F) -> WatchEvent
where
    F: FnMut(&WatchEvent) -> bool,
{
    let deadline = monotonic_now() + timeout;
    let mut seen = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(monotonic_now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for expected watch event; saw: {seen:?}"
        );
        match rx.recv_timeout(remaining) {
            Ok(Ok(event)) => {
                if pred(&event) {
                    return event;
                }
                seen.push(event);
            }
            Ok(Err(err)) => panic!("unexpected watcher error: {err}"),
            Err(RecvTimeoutError::Timeout) => {
                panic!("timed out waiting for expected watch event; saw: {seen:?}");
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("watcher channel disconnected unexpectedly; saw: {seen:?}");
            }
        }
    }
}

fn has_file_name(event: &WatchEvent, expected: &str) -> bool {
    event
        .paths
        .iter()
        .any(|p| p.file_name().and_then(std::ffi::OsStr::to_str) == Some(expected))
}

fn assert_disconnected(rx: &Receiver<Result<WatchEvent>>, timeout: Duration) {
    let deadline = monotonic_now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(monotonic_now());
        match rx.recv_timeout(remaining) {
            Ok(_) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                panic!("watcher channel did not disconnect after drop");
            }
        }
    }
}

#[test]
fn public_types_are_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Watcher>();
    assert_send::<RecommendedWatcher>();
    assert_send::<PollWatcher>();
    assert_send::<WalkDir>();
    assert_send::<WatchEvent>();
    assert_send::<Error>();
}

#[test]
fn walkdir_depth_and_sorting() {
    let tmp = TempDir::new("walk-depth");
    let root = tmp.path();
    fs::create_dir_all(root.join("b_dir/deep")).expect("mkdir b_dir/deep");
    fs::create_dir_all(root.join("a_dir")).expect("mkdir a_dir");
    fs::write(root.join("z.txt"), "z").expect("write z");
    fs::write(root.join("a.txt"), "a").expect("write a");
    fs::write(root.join("a_dir/inner.txt"), "i").expect("write inner");
    fs::write(root.join("b_dir/deep/leaf.txt"), "l").expect("write leaf");

    let all: Vec<String> = WalkDir::new(root)
        .sorted(true)
        .into_iter()
        .map(|e| rel_posix(root, e.expect("walk entry").path()))
        .collect();
    assert_eq!(
        all,
        vec![
            "",
            "a.txt",
            "a_dir",
            "a_dir/inner.txt",
            "b_dir",
            "b_dir/deep",
            "b_dir/deep/leaf.txt",
            "z.txt",
        ]
    );

    let depth0: Vec<String> = WalkDir::new(root)
        .max_depth(0)
        .sorted(true)
        .into_iter()
        .map(|e| rel_posix(root, e.expect("walk entry").path()))
        .collect();
    assert_eq!(depth0, vec![""]);

    let depth1: Vec<String> = WalkDir::new(root)
        .min_depth(1)
        .max_depth(1)
        .sort_by_file_name()
        .into_iter()
        .map(|e| rel_posix(root, e.expect("walk entry").path()))
        .collect();
    assert_eq!(depth1, vec!["a.txt", "a_dir", "b_dir", "z.txt"]);

    let depth2: Vec<String> = WalkDir::new(root)
        .min_depth(1)
        .max_depth(2)
        .sorted(true)
        .into_iter()
        .map(|e| rel_posix(root, e.expect("walk entry").path()))
        .collect();
    assert_eq!(
        depth2,
        vec!["a.txt", "a_dir", "a_dir/inner.txt", "b_dir", "b_dir/deep", "z.txt"]
    );
}

#[test]
fn walkdir_filter_entry_prunes_subtrees_and_respects_max_depth() {
    let tmp = TempDir::new("walk-filter");
    let root = tmp.path();
    fs::create_dir_all(root.join("target/debug")).expect("mkdir target");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(root.join("target/debug/bin"), "x").expect("write target file");
    fs::write(root.join("src/lib.rs"), "pub fn f() {}").expect("write lib.rs");
    fs::write(root.join("Cargo.toml"), "[package]").expect("write Cargo.toml");

    let mut visited = Vec::new();
    let kept: Vec<String> = WalkDir::new(root)
        .min_depth(1)
        .sorted(true)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            visited.push(name.clone());
            name != "target"
        })
        .map(|e| rel_posix(root, e.expect("walk entry").path()))
        .collect();

    assert_eq!(kept, vec!["Cargo.toml", "src", "src/lib.rs"]);
    assert!(!visited.iter().any(|n| n == "debug" || n == "bin"));

    // Rejecting a directory right at `max_depth` must not skip its following sibling.
    let at_cap: Vec<String> = WalkDir::new(root)
        .min_depth(1)
        .max_depth(1)
        .sorted(true)
        .filter_entry(|entry| entry.file_name() != "src")
        .map(|e| rel_posix(root, e.expect("walk entry").path()))
        .collect();
    assert_eq!(at_cap, vec!["Cargo.toml", "target"]);
}

#[test]
fn walkdir_single_file_and_missing_root() {
    let tmp = TempDir::new("walk-single");
    let file = tmp.path().join("only.txt");
    fs::write(&file, "hello").expect("write file");

    let entries: Vec<_> = WalkDir::new(&file)
        .into_iter()
        .map(|e| e.expect("file entry"))
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].path(), file.as_path());
    assert_eq!(entries[0].depth(), 0);
    assert!(entries[0].file_type().is_file());

    let missing = tmp.path().join("does-not-exist");
    let mut iter = WalkDir::new(&missing).into_iter();
    assert!(iter.next().expect("error item").is_err());
    assert!(iter.next().is_none());
}

#[cfg(unix)]
#[test]
fn walkdir_unix_symlink_cycle_guard() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("walk-symlink");
    let root = tmp.path();
    fs::create_dir_all(root.join("sub")).expect("mkdir sub");
    fs::write(root.join("sub/file.txt"), "ok").expect("write file");
    symlink(root, root.join("sub/loop")).expect("create symlink loop");

    let no_follow: Vec<String> = WalkDir::new(root)
        .min_depth(1)
        .sorted(true)
        .into_iter()
        .map(|e| rel_posix(root, e.expect("entry").path()))
        .collect();
    assert_eq!(no_follow, vec!["sub", "sub/file.txt", "sub/loop"]);

    let mut saw_loop_err = false;
    let mut count = 0usize;
    for item in WalkDir::new(root).follow_links(true).sorted(true) {
        count += 1;
        assert!(count < 32, "symlink loop was not halted");
        if item.is_err() {
            saw_loop_err = true;
        }
    }
    assert!(saw_loop_err, "expected cycle guard error on symlink loop");
}

#[test]
fn watcher_create_modify_delete_and_shutdown() {
    let tmp = TempDir::new("live");
    let root = tmp.path();
    let (tx, rx) = mpsc::channel();
    let mut watcher = recommended_watcher(move |event| {
        tx.send(event).ok();
    })
    .expect("create watcher");

    assert!(watcher.watch(&root.join("missing"), RecursiveMode::Recursive).is_err());
    assert!(matches!(watcher.unwatch(root), Err(Error::WatchNotFound(_))));

    watcher
        .watch(root, RecursiveMode::Recursive)
        .expect("watch root");

    let file = root.join("alpha.txt");
    fs::write(&file, "v1").expect("create alpha.txt");
    let created = wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind.is_create() && has_file_name(ev, "alpha.txt")
    });
    assert_eq!(created.kind, EventKind::Create);

    fs::write(&file, "version-two-longer").expect("modify alpha.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind.is_modify() && has_file_name(ev, "alpha.txt")
    });

    fs::remove_file(&file).expect("remove alpha.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind.is_remove() && has_file_name(ev, "alpha.txt")
    });

    let nested_dir = root.join("nested");
    fs::create_dir(&nested_dir).expect("mkdir nested");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind.is_create() && has_file_name(ev, "nested")
    });
    let nested_file = nested_dir.join("beta.txt");
    fs::write(&nested_file, "hi").expect("create nested/beta.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        (ev.kind.is_create() || ev.kind.is_modify()) && has_file_name(ev, "beta.txt")
    });

    // Drop while the watch is still active (no `unwatch`) so Windows exercises overlapped
    // `CancelIoEx` + `GetOverlappedResult` teardown and Linux exercises active `eventfd` wake.
    let drop_start = monotonic_now();
    drop(watcher);
    assert!(
        drop_start.elapsed() < Duration::from_secs(2),
        "watcher drop blocked too long"
    );
    assert_disconnected(&rx, Duration::from_millis(500));
}

#[test]
fn watcher_unwatch_and_unknown_path() {
    let tmp = TempDir::new("unwatch");
    let root = tmp.path();
    let (tx, _rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |event| {
        tx.send(event).ok();
    })
    .expect("create watcher");

    watcher.watch(root, RecursiveMode::NonRecursive).expect("watch root");
    watcher.unwatch(root).expect("unwatch root");
    assert!(matches!(watcher.unwatch(root), Err(Error::WatchNotFound(_))));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_alias_unwatch_and_moved_out_subtree_retirement() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("linux-edge");
    let root = tmp.path();
    let real = root.join("real");
    let alias_a = root.join("alias_a");
    let alias_b = root.join("alias_b");
    let watched = root.join("watched");
    let moving = watched.join("moving");
    let outside = root.join("outside");
    fs::create_dir_all(&real).expect("mkdir real");
    fs::create_dir_all(&moving).expect("mkdir moving");
    fs::create_dir_all(&outside).expect("mkdir outside");
    symlink(&real, &alias_a).expect("symlink alias_a");
    symlink(&real, &alias_b).expect("symlink alias_b");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |event| {
        tx.send(event).ok();
    })
    .expect("create watcher");
    watcher.watch(&alias_a, RecursiveMode::NonRecursive).expect("watch alias_a");
    watcher.watch(&alias_b, RecursiveMode::NonRecursive).expect("watch alias_b");
    watcher.watch(&watched, RecursiveMode::Recursive).expect("watch watched");

    // Unwatching alias_a must keep alias_b active on the shared inotify descriptor.
    watcher.unwatch(&alias_a).expect("unwatch alias_a");
    fs::write(real.join("shared.txt"), "ok").expect("write shared.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.paths.iter().any(|p| p.starts_with(&alias_b) && has_file_name(ev, "shared.txt"))
    });

    // Moving a subdir outside the watched root must retire its watch after cookie expiry
    // (wait past the 50 ms `IN_MOVED_FROM` TTL so an immediate `IN_MOVE_SELF` does not race).
    let moved_dest = outside.join("moving");
    fs::rename(&moving, &moved_dest).expect("move dir outside");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind.is_rename() && has_file_name(ev, "moving")
    });
    std::thread::sleep(Duration::from_millis(120));
    while rx.try_recv().is_ok() {}
    fs::write(moved_dest.join("leaked.txt"), "nope").expect("write leaked.txt");
    fs::write(watched.join("sentinel.txt"), "yes").expect("write sentinel.txt");
    let mut saw_sentinel = false;
    let deadline = monotonic_now() + Duration::from_secs(3);
    while !saw_sentinel {
        let remaining = deadline.saturating_duration_since(monotonic_now());
        assert!(!remaining.is_zero(), "timed out waiting for sentinel.txt");
        let ev = rx.recv_timeout(remaining).expect("recv").expect("ok event");
        assert!(!has_file_name(&ev, "leaked.txt"), "received stale event from moved-out dir");
        if has_file_name(&ev, "sentinel.txt") {
            saw_sentinel = true;
        }
    }
}

#[test]
fn event_and_error_helpers() {
    let rename = WatchEvent::new(EventKind::Rename, vec![PathBuf::from("a")]);
    assert!(rename.kind.is_rename());
    assert!(rename.kind.is_modify());
    assert!(!rename.need_rescan());

    let rescan = WatchEvent::rescan();
    assert!(rescan.kind.is_other());
    assert!(rescan.need_rescan());
    assert!(rescan.paths.is_empty());

    let err = Error::io(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"));
    assert!(err.io_error().is_some());
    assert!(err.to_string().contains("gone"));
}

#[test]
fn poll_watcher_create_modify_delete_and_shutdown() {
    let tmp = TempDir::new("poll");
    let root = tmp.path();
    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new_polling(
        move |event| {
            tx.send(event).ok();
        },
        Duration::from_millis(25),
    )
    .expect("create poll watcher");

    watcher
        .watch(root, RecursiveMode::Recursive)
        .expect("watch root");

    let file = root.join("item.txt");
    fs::write(&file, "a").expect("create item.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind == EventKind::Create && has_file_name(ev, "item.txt")
    });

    fs::write(&file, "much-longer-payload").expect("modify item.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind == EventKind::Modify && has_file_name(ev, "item.txt")
    });

    fs::remove_file(&file).expect("remove item.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind == EventKind::Remove && has_file_name(ev, "item.txt")
    });

    assert!(!watcher.is_event_driven());

    let drop_start = monotonic_now();
    drop(watcher);
    assert!(drop_start.elapsed() < Duration::from_secs(2));
    assert_disconnected(&rx, Duration::from_millis(500));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_follow_symlinks_watches_linked_dir_and_skips_cycles() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("linux-follow-symlinks");
    let root = tmp.path().join("root");
    let shared = tmp.path().join("shared");
    let added = tmp.path().join("added");
    fs::create_dir_all(&root).expect("mkdir root");
    fs::create_dir_all(&shared).expect("mkdir shared");
    fs::create_dir_all(&added).expect("mkdir added");
    symlink(&shared, root.join("shared")).expect("symlink shared");
    symlink(&root, shared.join("cycle")).expect("symlink cycle");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::with_config(
        move |event| {
            tx.send(event).ok();
        },
        rune_fs_watch::WatchConfig::new().follow_symlinks(true),
    )
    .expect("create watcher");
    assert!(watcher.is_event_driven());
    watcher
        .watch(&root, RecursiveMode::Recursive)
        .expect("watch root with symlink cycle");

    fs::write(shared.join("hello.ts"), "export const x = 1;\n").expect("write hello.ts");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        has_file_name(ev, "hello.ts")
    });

    symlink(&added, root.join("added")).expect("symlink added");
    fs::write(added.join("later.ts"), "export const y = 2;\n").expect("write later.ts");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        has_file_name(ev, "later.ts")
    });
}

#[cfg(target_os = "linux")]
#[test]
fn linux_rename_over_watched_dir_relocates_subtree_and_detaches_target() {
    let tmp = TempDir::new("linux-rename-overwrite");
    let root = tmp.path();
    let src = root.join("src");
    let src_nested = src.join("nested");
    let dst = root.join("dst");
    fs::create_dir_all(&src_nested).expect("mkdir src/nested");
    fs::create_dir(&dst).expect("mkdir dst");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |event| {
        tx.send(event).ok();
    })
    .expect("create watcher");
    watcher
        .watch(root, RecursiveMode::Recursive)
        .expect("watch root");

    fs::rename(&src, &dst).expect("rename src over empty dst");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind == EventKind::Rename
            && ev.paths.len() == 2
            && ev.paths[0].ends_with("src")
            && ev.paths[1].ends_with("dst")
    });

    fs::write(dst.join("nested/after.txt"), "ok").expect("write dst/nested/after.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        assert!(
            !ev.paths.iter().any(|p| p.ends_with("src/nested/after.txt")),
            "received stale source path after rename overwrite: {ev:?}"
        );
        assert!(
            !(ev.kind.is_remove() && ev.paths.iter().any(|p| p.ends_with("dst"))),
            "received stale remove from overwritten target directory: {ev:?}"
        );
        ev.paths.iter().any(|p| p.ends_with("dst/nested/after.txt"))
    });
}

#[cfg(target_os = "linux")]
#[test]
fn linux_follow_symlinks_dual_aliases_survive_first_symlink_removal() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("linux-dual-symlinks");
    let root = tmp.path().join("root");
    let shared = tmp.path().join("shared");
    let shared_nested = shared.join("nested");
    let shared2 = tmp.path().join("shared2");
    let outside_pair = tmp.path().join("outside_pair");
    fs::create_dir_all(&root).expect("mkdir root");
    fs::create_dir_all(&shared_nested).expect("mkdir shared/nested");
    fs::create_dir_all(&shared2).expect("mkdir shared2");
    fs::create_dir_all(&outside_pair).expect("mkdir outside_pair");

    let link_a = root.join("link_a");
    let link_b = root.join("link_b");
    symlink(&shared, &link_a).expect("symlink link_a");
    symlink(&shared, &link_b).expect("symlink link_b");
    symlink(&root, shared.join("cycle")).expect("symlink cycle");
    symlink(&shared2, outside_pair.join("d1")).expect("symlink d1");
    symlink(&shared2, outside_pair.join("d2")).expect("symlink d2");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::with_config(
        move |event| {
            tx.send(event).ok();
        },
        rune_fs_watch::WatchConfig::new().follow_symlinks(true),
    )
    .expect("create watcher");
    watcher
        .watch(&root, RecursiveMode::Recursive)
        .expect("watch root");

    // While both aliases exist, nested changes must dispatch under both link_a and link_b.
    fs::write(shared_nested.join("before_a.txt"), "both").expect("write before_a.txt");
    let mut saw_before_a = false;
    let mut saw_before_b = false;
    wait_for(&rx, Duration::from_secs(3), |ev| {
        saw_before_a |= ev.paths.iter().any(|p| p.ends_with("link_a/nested/before_a.txt"));
        saw_before_b |= ev.paths.iter().any(|p| p.ends_with("link_b/nested/before_a.txt"));
        saw_before_a && saw_before_b
    });

    // Adding a recursive symlink to a directory already watched non-recursively must still walk
    // and attach its descendants.
    let flat_target = tmp.path().join("flat_target");
    let flat_deep = flat_target.join("deep");
    fs::create_dir_all(&flat_deep).expect("mkdir flat_target/deep");
    watcher
        .watch(&flat_target, RecursiveMode::NonRecursive)
        .expect("watch flat_target non-recursively");
    symlink(&flat_target, root.join("link_flat")).expect("symlink link_flat");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind.is_create() && has_file_name(ev, "link_flat")
    });
    fs::write(flat_deep.join("nested.txt"), "ok").expect("write flat_target/deep/nested.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.paths.iter().any(|p| p.ends_with("link_flat/deep/nested.txt"))
    });

    fs::remove_file(&link_a).expect("remove link_a");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind.is_remove() && has_file_name(ev, "link_a")
    });

    fs::write(shared.join("after_a.txt"), "ok").expect("write after_a.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.paths.iter().any(|p| p.ends_with("link_b/after_a.txt"))
    });
    fs::write(shared_nested.join("after_a_nested.txt"), "ok").expect("write after_a_nested.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.paths
            .iter()
            .any(|p| p.ends_with("link_b/nested/after_a_nested.txt"))
    });

    // Dynamic subtree registration via moved-in directory with dual symlinks.
    let pair = root.join("pair");
    fs::rename(&outside_pair, &pair).expect("rename outside_pair into root");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind.is_rename() && has_file_name(ev, "pair")
    });
    fs::remove_file(pair.join("d1")).expect("remove pair/d1");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind.is_remove() && has_file_name(ev, "d1")
    });
    fs::write(shared2.join("pair_ok.txt"), "ok").expect("write pair_ok.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.paths.iter().any(|p| p.ends_with("pair/d2/pair_ok.txt"))
    });

    // Removing the last surviving alias drops its watch descriptor.
    fs::remove_file(&link_b).expect("remove link_b");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        ev.kind.is_remove() && has_file_name(ev, "link_b")
    });
    fs::write(shared.join("after_b.txt"), "nope").expect("write after_b.txt");
    fs::write(shared_nested.join("after_b_nested.txt"), "nope").expect("write after_b_nested.txt");
    fs::write(root.join("sentinel.txt"), "done").expect("write sentinel.txt");
    wait_for(&rx, Duration::from_secs(3), |ev| {
        assert!(!has_file_name(ev, "after_b.txt"), "unexpected event after last alias removed: {ev:?}");
        assert!(
            !has_file_name(ev, "after_b_nested.txt"),
            "unexpected nested event after last alias removed: {ev:?}"
        );
        has_file_name(ev, "sentinel.txt")
    });
}

#[cfg(target_os = "macos")]
#[test]
fn macos_fsevents_is_event_driven_and_filters_non_recursive_and_single_file() {
    let tmp = TempDir::new("macos-fsevents");
    let root = tmp.path();
    let sub = root.join("sub");
    fs::create_dir(&sub).expect("mkdir sub");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |event| {
        tx.send(event).ok();
    })
    .expect("create macos watcher");
    assert!(watcher.is_event_driven());

    watcher
        .watch(root, RecursiveMode::NonRecursive)
        .expect("watch root non-recursively");
    std::thread::sleep(Duration::from_millis(50));
    while rx.try_recv().is_ok() {}

    fs::write(sub.join("ignored.txt"), "deep").expect("write grandchild");
    fs::write(root.join("direct.txt"), "top").expect("write direct child");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        assert!(
            !has_file_name(ev, "ignored.txt"),
            "non-recursive watch delivered grandchild event: {ev:?}"
        );
        has_file_name(ev, "direct.txt")
    });
    watcher.unwatch(root).expect("unwatch root");

    let target = root.join("target.txt");
    let sibling = root.join("sibling.txt");
    fs::write(&target, "v1").expect("create target");
    fs::write(&sibling, "s1").expect("create sibling");
    watcher
        .watch(&target, RecursiveMode::NonRecursive)
        .expect("watch single file");
    std::thread::sleep(Duration::from_millis(50));
    while rx.try_recv().is_ok() {}

    fs::write(&sibling, "s2").expect("modify sibling");
    fs::write(&target, "v2").expect("modify target");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        assert!(
            !has_file_name(ev, "sibling.txt"),
            "single-file watch delivered sibling event: {ev:?}"
        );
        has_file_name(ev, "target.txt")
    });

    fs::remove_file(&target).expect("remove target");
    watcher.unwatch(&target).expect("unwatch removed target");
    assert!(matches!(watcher.unwatch(&target), Err(Error::WatchNotFound(_))));

    drop(watcher);
    assert_disconnected(&rx, Duration::from_millis(500));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_follow_symlinks_selects_poll_backend() {
    let default_watcher = Watcher::with_config(
        |_| {},
        rune_fs_watch::WatchConfig::new().follow_symlinks(false),
    )
    .expect("create default macos watcher");
    assert!(default_watcher.is_event_driven());
    assert!(format!("{default_watcher:?}").contains("macos-fsevents"));

    let symlink_watcher = Watcher::with_config(
        |_| {},
        rune_fs_watch::WatchConfig::new().follow_symlinks(true),
    )
    .expect("create follow_symlinks macos watcher");
    assert!(!symlink_watcher.is_event_driven());
    assert!(format!("{symlink_watcher:?}").contains("poll"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_reentrant_unwatch_and_drop_do_not_deadlock() {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    let tmp = TempDir::new("macos-reentrant");
    let root = tmp.path();

    // (i) Callback calls `unwatch` on its own `Watcher`.
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let did_unwatch = Arc::new(AtomicBool::new(false));
    let unwatch_slot: Arc<Mutex<Option<Watcher>>> = Arc::new(Mutex::new(None));
    let cb_slot = Arc::clone(&unwatch_slot);
    let cb_did = Arc::clone(&did_unwatch);
    let cb_root = root.to_path_buf();
    let watcher = Watcher::new(move |event| {
        if let Ok(ref ev) = event
            && has_file_name(ev, "unwatch.txt")
            && !cb_did.swap(true, Ordering::SeqCst)
        {
            {
                let mut guard = cb_slot.lock().expect("lock unwatch_slot");
                if let Some(w) = guard.as_mut() {
                    w.unwatch(&cb_root).expect("reentrant unwatch");
                }
            }
            done_tx.send(()).ok();
        }
    })
    .expect("create watcher for reentrant unwatch");
    {
        let mut guard = unwatch_slot.lock().expect("lock unwatch_slot");
        guard
            .insert(watcher)
            .watch(root, RecursiveMode::NonRecursive)
            .expect("watch root for reentrant unwatch");
    }
    fs::write(root.join("unwatch.txt"), "go").expect("write unwatch.txt");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reentrant unwatch timed out or deadlocked");
    let leftover = unwatch_slot.lock().expect("lock unwatch_slot").take();
    drop(leftover);

    // (ii) Callback drops its own `Watcher`.
    let (drop_done_tx, drop_done_rx) = mpsc::channel::<()>();
    let (life_tx, life_rx) = mpsc::channel::<Result<WatchEvent>>();
    let drop_slot: Arc<Mutex<Option<Watcher>>> = Arc::new(Mutex::new(None));
    let cb_drop_slot = Arc::clone(&drop_slot);
    let watcher = Watcher::new(move |event| {
        let is_drop = event.as_ref().is_ok_and(|ev| has_file_name(ev, "drop.txt"));
        life_tx.send(event).ok();
        if is_drop {
            let owned = cb_drop_slot.lock().expect("lock drop_slot").take();
            if owned.is_some() {
                drop(owned);
                drop_done_tx.send(()).ok();
            }
        }
    })
    .expect("create watcher for reentrant drop");
    {
        let mut guard = drop_slot.lock().expect("lock drop_slot");
        guard
            .insert(watcher)
            .watch(root, RecursiveMode::NonRecursive)
            .expect("watch root for reentrant drop");
    }
    fs::write(root.join("drop.txt"), "bye").expect("write drop.txt");
    drop_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reentrant drop timed out or deadlocked");
    assert_disconnected(&life_rx, Duration::from_secs(2));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_callback_panic_does_not_silence_watcher() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new("macos-panic");
    let root = tmp.path();
    let panicked = Arc::new(AtomicBool::new(false));
    let cb_panicked = Arc::clone(&panicked);
    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |event| {
        if let Ok(ref ev) = event
            && has_file_name(ev, "panic.txt")
            && !cb_panicked.swap(true, Ordering::SeqCst)
        {
            panic!("intentional watcher callback panic");
        }
        tx.send(event).ok();
    })
    .expect("create watcher");
    watcher
        .watch(root, RecursiveMode::NonRecursive)
        .expect("watch root");

    fs::write(root.join("panic.txt"), "boom").expect("write panic.txt");
    let deadline = monotonic_now() + Duration::from_secs(5);
    while !panicked.load(Ordering::SeqCst) {
        assert!(
            monotonic_now() < deadline,
            "timed out waiting for panicking callback invocation"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    fs::write(root.join("after.txt"), "alive").expect("write after.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        has_file_name(ev, "after.txt")
    });

    drop(watcher);
    assert_disconnected(&rx, Duration::from_millis(500));
}
