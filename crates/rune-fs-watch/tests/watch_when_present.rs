use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rune_fs_watch::{Error, EventKind, PollWatcher, RecursiveMode, Result, WatchEvent, Watcher};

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
            "rune-fs-watch-pending-{label}-{}-{}-{id}",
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

fn has_file_name(event: &WatchEvent, expected: &str) -> bool {
    event
        .paths
        .iter()
        .any(|p| p.file_name().and_then(std::ffi::OsStr::to_str) == Some(expected))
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
fn watch_when_present_nested_create_filters_siblings_and_observes_children() {
    let tmp = TempDir::new("nested");
    let root = tmp.path();
    let target = root.join("a").join("b").join("mods");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |ev| {
        tx.send(ev).ok();
    })
    .expect("create watcher");

    // Plain `watch` still rejects missing paths.
    assert!(watcher.watch(&target, RecursiveMode::Recursive).is_err());
    // Empty path is rejected.
    assert!(
        watcher
            .watch_when_present(Path::new(""), RecursiveMode::NonRecursive)
            .is_err()
    );

    watcher
        .watch_when_present(&target, RecursiveMode::Recursive)
        .expect("register deferred watch");

    // Sibling activity in the watched ancestor must not leak to the caller.
    fs::write(root.join("sibling.txt"), "ignore").expect("write root sibling");
    fs::create_dir(root.join("other_dir")).expect("mkdir other_dir");

    // Create intermediate directory first, plus a sibling inside it.
    let dir_a = root.join("a");
    fs::create_dir(&dir_a).expect("mkdir a");
    fs::write(dir_a.join("a_sibling.txt"), "ignore").expect("write a sibling");

    // Create the remaining nested directories and an immediate file.
    fs::create_dir_all(&target).expect("mkdir a/b/mods");
    fs::write(target.join("initial.txt"), "1").expect("write initial.txt");

    let created = wait_for(&rx, Duration::from_secs(5), |ev| {
        assert!(
            !has_file_name(ev, "sibling.txt")
                && !has_file_name(ev, "other_dir")
                && !has_file_name(ev, "a_sibling.txt"),
            "leaked unrelated sibling event: {ev:?}"
        );
        ev.kind == EventKind::Create && ev.paths.iter().any(|p| p == &target)
    });
    assert_eq!(created.kind, EventKind::Create);

    // Because the real watch is registered before `Create(target)` is emitted, a file written
    // right after receiving it is observed (including recursively).
    let sub = target.join("sub");
    fs::create_dir(&sub).expect("mkdir mods/sub");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind.is_create() && has_file_name(ev, "sub")
    });
    fs::write(sub.join("after.txt"), "2").expect("write mods/sub/after.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        (ev.kind.is_create() || ev.kind.is_modify()) && has_file_name(ev, "after.txt")
    });

    drop(watcher);
    assert_disconnected(&rx, Duration::from_secs(2));
}

#[test]
fn watch_when_present_reattaches_after_remove_and_rename() {
    let tmp = TempDir::new("reattach");
    let root = tmp.path();
    let target = root.join("mods");
    let moved = root.join("mods_old");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |ev| {
        tx.send(ev).ok();
    })
    .expect("create watcher");

    watcher
        .watch_when_present(&target, RecursiveMode::NonRecursive)
        .expect("watch_when_present");

    fs::create_dir(&target).expect("mkdir mods #1");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind == EventKind::Create && ev.paths.iter().any(|p| p == &target)
    });

    // Remove and recreate.
    fs::remove_dir_all(&target).expect("remove mods #1");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.need_rescan() || (ev.kind.is_remove() && ev.paths.iter().any(|p| p == &target))
    });
    // Give the reconciler a moment to settle into Pending before recreating.
    std::thread::sleep(Duration::from_millis(80));
    while rx.try_recv().is_ok() {}

    fs::create_dir(&target).expect("mkdir mods #2");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind == EventKind::Create && ev.paths.iter().any(|p| p == &target)
    });
    fs::write(target.join("second.txt"), "v2").expect("write second.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        (ev.kind.is_create() || ev.kind.is_modify()) && has_file_name(ev, "second.txt")
    });

    // Rename away and recreate.
    fs::rename(&target, &moved).expect("rename mods -> mods_old");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        assert!(
            !has_file_name(ev, "mods_old"),
            "leaked sibling rename destination: {ev:?}"
        );
        ev.need_rescan()
            || ((ev.kind.is_rename() || ev.kind.is_remove())
                && ev.paths.iter().any(|p| p == &target))
    });
    std::thread::sleep(Duration::from_millis(80));
    while rx.try_recv().is_ok() {}

    fs::create_dir(&target).expect("mkdir mods #3");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        ev.kind == EventKind::Create && ev.paths.iter().any(|p| p == &target)
    });
    fs::write(moved.join("stale.txt"), "nope").expect("write stale.txt in moved dir");
    fs::write(target.join("third.txt"), "v3").expect("write third.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        assert!(
            !has_file_name(ev, "stale.txt"),
            "received stale event from renamed-away dir: {ev:?}"
        );
        (ev.kind.is_create() || ev.kind.is_modify()) && has_file_name(ev, "third.txt")
    });

    drop(watcher);
    assert_disconnected(&rx, Duration::from_secs(2));
}

#[test]
fn watch_when_present_unwatch_pending_active_and_preserves_explicit_parent() {
    let tmp = TempDir::new("unwatch");
    let root = tmp.path();
    let pending = root.join("never_kept");
    let active = root.join("kept");

    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |ev| {
        tx.send(ev).ok();
    })
    .expect("create watcher");

    // Unwatching a pending target works; the implicit ancestor is not exposed as a user watch.
    watcher
        .watch_when_present(&pending, RecursiveMode::NonRecursive)
        .expect("watch pending");
    assert!(matches!(watcher.unwatch(root), Err(Error::WatchNotFound(_))));
    watcher.unwatch(&pending).expect("unwatch pending");
    assert!(matches!(
        watcher.unwatch(&pending),
        Err(Error::WatchNotFound(_))
    ));

    // Existing target works without blocking `unwatch` while active.
    fs::create_dir(&active).expect("mkdir kept");
    watcher
        .watch_when_present(&active, RecursiveMode::NonRecursive)
        .expect("watch existing via watch_when_present");
    fs::write(active.join("live.txt"), "ok").expect("write live.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        (ev.kind.is_create() || ev.kind.is_modify()) && has_file_name(ev, "live.txt")
    });
    watcher.unwatch(&active).expect("unwatch active");
    assert!(matches!(
        watcher.unwatch(&active),
        Err(Error::WatchNotFound(_))
    ));

    // An explicit recursive watch on `root` is preserved when a deferred child is added and
    // removed.
    let sub = root.join("existing_sub");
    fs::create_dir(&sub).expect("mkdir existing_sub");
    watcher
        .watch(root, RecursiveMode::Recursive)
        .expect("explicit watch root");
    let child = root.join("optional_child");
    watcher
        .watch_when_present(&child, RecursiveMode::NonRecursive)
        .expect("deferred child");
    watcher.unwatch(&child).expect("unwatch deferred child");

    fs::write(sub.join("still_watched.txt"), "yes").expect("write still_watched.txt");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        (ev.kind.is_create() || ev.kind.is_modify()) && has_file_name(ev, "still_watched.txt")
    });

    drop(watcher);
    assert_disconnected(&rx, Duration::from_secs(2));
}

#[test]
fn watch_when_present_single_file_and_polling_backends() {
    let tmp = TempDir::new("file-and-poll");
    let root = tmp.path();

    // Single file on the native watcher.
    let file = root.join("cfg").join("settings.toml");
    let (tx, rx) = mpsc::channel();
    let mut watcher = Watcher::new(move |ev| {
        tx.send(ev).ok();
    })
    .expect("create watcher");
    watcher
        .watch_when_present(&file, RecursiveMode::NonRecursive)
        .expect("watch missing file");
    fs::create_dir(root.join("cfg")).expect("mkdir cfg");
    fs::write(root.join("cfg").join("other.toml"), "x = 0").expect("write sibling file");
    fs::write(&file, "x = 1").expect("write settings.toml");
    wait_for(&rx, Duration::from_secs(5), |ev| {
        assert!(
            !has_file_name(ev, "other.toml"),
            "leaked sibling file event: {ev:?}"
        );
        ev.kind == EventKind::Create && ev.paths.iter().any(|p| p == &file)
    });
    drop(watcher);
    assert_disconnected(&rx, Duration::from_secs(2));

    // `Watcher::new_polling` deferred watch.
    let poll_target = root.join("poll_a").join("poll_b");
    let (ptx, prx) = mpsc::channel();
    let mut polling = Watcher::new_polling(
        move |ev| {
            ptx.send(ev).ok();
        },
        Duration::from_millis(25),
    )
    .expect("create polling watcher");
    polling
        .watch_when_present(&poll_target, RecursiveMode::NonRecursive)
        .expect("poll watch_when_present");
    fs::write(root.join("poll_sibling.txt"), "nope").expect("write poll sibling");
    fs::create_dir_all(&poll_target).expect("mkdir poll_a/poll_b");
    wait_for(&prx, Duration::from_secs(5), |ev| {
        assert!(
            !has_file_name(ev, "poll_sibling.txt"),
            "polling watcher leaked sibling: {ev:?}"
        );
        ev.kind == EventKind::Create && ev.paths.iter().any(|p| p == &poll_target)
    });
    drop(polling);
    assert_disconnected(&prx, Duration::from_secs(2));

    // Direct `PollWatcher::watch_when_present`.
    let direct_target = root.join("direct_later");
    let (dtx, drx) = mpsc::channel();
    let mut direct = PollWatcher::new(
        move |ev| {
            dtx.send(ev).ok();
        },
        Duration::from_millis(25),
    )
    .expect("create direct PollWatcher");
    assert!(
        direct
            .watch_when_present(Path::new(""), RecursiveMode::NonRecursive)
            .is_err()
    );
    direct
        .watch_when_present(&direct_target, RecursiveMode::NonRecursive)
        .expect("direct watch_when_present");
    fs::create_dir(&direct_target).expect("mkdir direct_later");
    wait_for(&drx, Duration::from_secs(5), |ev| {
        ev.kind == EventKind::Create && ev.paths.iter().any(|p| p == &direct_target)
    });
    direct.unwatch(&direct_target).expect("unwatch direct_later");
    drop(direct);
    assert_disconnected(&drx, Duration::from_secs(2));
}
