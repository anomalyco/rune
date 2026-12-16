//! Linux `inotify` filesystem watcher with recursive subdirectory registration, same-inode alias
//! tracking, bounded drain batches, moved-out subtree retirement, overflow/failure repair, and an
//! `eventfd` wakeup for immediate worker shutdown.

#![allow(unsafe_code)]

mod table;

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::event::{Error, EventKind, RecursiveMode, Result, WatchEvent};
use crate::{EventCallback, monotonic_now, normalize_path};

use self::table::WatchTable;

/// Size of the aligned `inotify` read buffer (well above `size_of::<inotify_event>() + NAME_MAX + 1`).
const READ_BUF_BYTES: usize = 16 * 1024;

/// Maximum `read(2)` calls per poll tick so sustained churn cannot starve `Drop` or `unwatch()`.
const MAX_READS_PER_TICK: usize = 16;

/// How long an unmatched `IN_MOVED_FROM` cookie waits for a paired `IN_MOVED_TO` before the move
/// is treated as leaving the watched tree and its subtree watches are retired.
const PENDING_MOVE_TTL: Duration = Duration::from_millis(50);

/// Hard cap on tracked unmatched `IN_MOVED_FROM` cookies so pathological rename storms stay bounded.
const MAX_PENDING_MOVES: usize = 256;

/// Size of the fixed `libc::inotify_event` header in bytes.
const HEADER_SIZE: usize = std::mem::size_of::<libc::inotify_event>();

enum Command {
    Watch {
        path: PathBuf,
        mode: RecursiveMode,
        reply: SyncSender<Result<()>>,
    },
    Unwatch {
        path: PathBuf,
        reply: SyncSender<Result<()>>,
    },
}

struct CommandQueue {
    pending: VecDeque<Command>,
    stopping: bool,
    closed: bool,
}

/// Marks the queue closed and drops all queued `SyncSender`s on any exit path (including panic)
/// so callers waiting in `watch()`/`unwatch()` can never deadlock.
struct QueueCloseGuard {
    commands: Arc<Mutex<CommandQueue>>,
}

impl Drop for QueueCloseGuard {
    fn drop(&mut self) {
        let drained = {
            let mut queue = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
            queue.closed = true;
            std::mem::take(&mut queue.pending)
        };
        drop(drained);
    }
}

struct PendingMove {
    paths: Vec<PathBuf>,
    is_dir: bool,
    generation: u64,
    deadline: Instant,
}

/// Linux `inotify` watcher owning a single background thread and `eventfd` wake descriptor.
pub(crate) struct LinuxWatcher {
    wake_fd: Arc<OwnedFd>,
    commands: Arc<Mutex<CommandQueue>>,
    thread: Option<JoinHandle<()>>,
}

impl LinuxWatcher {
    pub(crate) fn new(callback: EventCallback, follow_symlinks: bool) -> Result<Self> {
        // SAFETY: `inotify_init1` takes only flags and returns a new descriptor or `-1`.
        let raw_inotify = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw_inotify < 0 {
            return Err(Error::io(io::Error::last_os_error()));
        }
        // SAFETY: `raw_inotify` is a newly created, exclusively owned descriptor.
        let inotify_fd = unsafe { OwnedFd::from_raw_fd(raw_inotify) };

        // SAFETY: `eventfd` takes initial count and flags and returns a new descriptor or `-1`.
        let raw_wake = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if raw_wake < 0 {
            return Err(Error::io(io::Error::last_os_error()));
        }
        // SAFETY: `raw_wake` is a newly created, exclusively owned descriptor.
        let wake_fd = unsafe { OwnedFd::from_raw_fd(raw_wake) };
        let wake_fd = Arc::new(wake_fd);
        let commands = Arc::new(Mutex::new(CommandQueue {
            pending: VecDeque::new(),
            stopping: false,
            closed: false,
        }));

        let worker_wake = Arc::clone(&wake_fd);
        let worker_commands = Arc::clone(&commands);
        let thread = thread::Builder::new()
            .name("rune-fs-watch".into())
            .spawn(move || {
                watch_loop(
                    inotify_fd,
                    worker_wake,
                    worker_commands,
                    follow_symlinks,
                    callback,
                )
            })
            .map_err(Error::io)?;

        Ok(Self { wake_fd, commands, thread: Some(thread) })
    }

    pub(crate) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<()> {
        self.call(|reply| Command::Watch { path: normalize_path(path), mode, reply })
    }

    pub(crate) fn unwatch(&mut self, path: &Path) -> Result<()> {
        self.call(|reply| Command::Unwatch { path: normalize_path(path), reply })
    }

    fn call(&self, build: impl FnOnce(SyncSender<Result<()>>) -> Command) -> Result<()> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.enqueue(build(reply))?;
        rx.recv().map_err(|_| Error::generic("watcher stopped"))?
    }

    fn enqueue(&self, cmd: Command) -> Result<()> {
        let pushed = {
            let guard = self.commands.lock();
            match guard {
                Ok(mut queue) if !queue.stopping && !queue.closed => {
                    queue.pending.push_back(cmd);
                    true
                }
                _ => false,
            }
        };
        if !pushed {
            return Err(Error::generic("watcher stopped"));
        }
        signal_eventfd(&self.wake_fd);
        Ok(())
    }
}

impl Drop for LinuxWatcher {
    fn drop(&mut self) {
        {
            let guard = self.commands.lock();
            if let Ok(mut queue) = guard {
                queue.stopping = true;
            }
        }
        signal_eventfd(&self.wake_fd);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

fn watch_loop(
    inotify_fd: OwnedFd,
    wake_fd: Arc<OwnedFd>,
    commands: Arc<Mutex<CommandQueue>>,
    follow_symlinks: bool,
    mut callback: EventCallback,
) {
    let _close_guard = QueueCloseGuard { commands: Arc::clone(&commands) };
    let mut table = WatchTable::new(follow_symlinks);
    let mut raw_buf = vec![0u64; READ_BUF_BYTES / std::mem::size_of::<u64>()];
    let mut pending_moves: HashMap<u32, PendingMove> = HashMap::new();
    let mut events = Vec::new();
    let mut batch = VecDeque::new();
    let mut fds = [
        libc::pollfd { fd: wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: inotify_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];

    loop {
        fds[0].revents = 0;
        fds[1].revents = 0;
        let timeout_ms = next_poll_timeout_ms(&pending_moves);
        // SAFETY: `fds` holds 2 initialized `pollfd` structs referencing live owned descriptors.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            callback(Err(Error::io(err)));
            return;
        }

        if fds[0].revents != 0 {
            // Drain `eventfd` before reading the queue so a concurrent enqueue + write never
            // loses a wakeup.
            drain_eventfd(&wake_fd);
            let stopping = {
                let guard = commands.lock();
                match guard {
                    Ok(mut queue) => {
                        std::mem::swap(&mut batch, &mut queue.pending);
                        queue.stopping || queue.closed
                    }
                    Err(_) => true,
                }
            };
            if stopping {
                return;
            }
            for cmd in batch.drain(..) {
                match cmd {
                    Command::Watch { path, mode, reply } => {
                        let res = table.add_root(inotify_fd.as_raw_fd(), path, mode);
                        reply.send(res).ok();
                    }
                    Command::Unwatch { path, reply } => {
                        let res = table.remove_root(inotify_fd.as_raw_fd(), &path);
                        reply.send(res).ok();
                    }
                }
            }
        }

        if (fds[1].revents & libc::POLLIN) != 0 {
            if let Err(err) = read_inotify_events(
                inotify_fd.as_raw_fd(),
                &mut raw_buf,
                &mut table,
                &mut pending_moves,
                &mut events,
            ) {
                callback(Err(err));
                return;
            }
        }

        if !pending_moves.is_empty() {
            expire_pending_moves(inotify_fd.as_raw_fd(), &mut table, &mut pending_moves, &mut events);
        }

        for event in events.drain(..) {
            callback(Ok(event));
        }

        if (fds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            callback(Err(Error::generic("inotify descriptor closed unexpectedly")));
            return;
        }
    }
}

fn next_poll_timeout_ms(pending_moves: &HashMap<u32, PendingMove>) -> libc::c_int {
    let Some(earliest) = pending_moves.values().map(|pm| pm.deadline).min() else {
        return -1;
    };
    let remaining = earliest.saturating_duration_since(monotonic_now());
    let ms = remaining.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
    if remaining.is_zero() { 0 } else { ms }
}

fn read_inotify_events(
    inotify_fd: RawFd,
    raw_buf: &mut [u64],
    table: &mut WatchTable,
    pending_moves: &mut HashMap<u32, PendingMove>,
    events: &mut Vec<WatchEvent>,
) -> Result<()> {
    let mut needs_repair = false;
    let mut reads = 0usize;
    while reads < MAX_READS_PER_TICK {
        reads += 1;
        // SAFETY: `inotify_fd` is a live non-blocking descriptor and `raw_buf` provides
        // `READ_BUF_BYTES` writable bytes.
        let n = unsafe { libc::read(inotify_fd, raw_buf.as_mut_ptr().cast(), READ_BUF_BYTES) };
        if n < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(code) if code == libc::EINTR => continue,
                Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => break,
                Some(code) if code == libc::EINVAL => {
                    events.push(WatchEvent::rescan());
                    needs_repair = true;
                    break;
                }
                _ => return Err(Error::io(err)),
            }
        }
        if n == 0 {
            break;
        }
        let valid = (n as usize).min(READ_BUF_BYTES);
        // SAFETY: `raw_buf` is zero-initialized `u64` storage, `read(2)` wrote `valid` bytes, and
        // no mutable alias is live while `bytes` is borrowed.
        let bytes = unsafe { std::slice::from_raw_parts(raw_buf.as_ptr().cast::<u8>(), valid) };
        parse_inotify_bytes(
            inotify_fd,
            bytes,
            table,
            pending_moves,
            events,
            &mut needs_repair,
        );
    }
    if needs_repair {
        table.repair_recursive_roots(inotify_fd);
    }
    Ok(())
}

fn parse_inotify_bytes(
    inotify_fd: RawFd,
    bytes: &[u8],
    table: &mut WatchTable,
    pending_moves: &mut HashMap<u32, PendingMove>,
    events: &mut Vec<WatchEvent>,
    needs_repair: &mut bool,
) {
    let mut offset = 0usize;
    while bytes.len().saturating_sub(offset) >= HEADER_SIZE {
        // SAFETY: `offset + HEADER_SIZE <= bytes.len()` and `libc::inotify_event` is plain data.
        let raw = unsafe {
            ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<libc::inotify_event>())
        };
        let Some(next) = offset
            .checked_add(HEADER_SIZE)
            .and_then(|n| n.checked_add(raw.len as usize))
        else {
            break;
        };
        if next > bytes.len() {
            break;
        }

        let name_field = &bytes[offset + HEADER_SIZE..next];
        let nul_pos = name_field.iter().position(|&b| b == 0).unwrap_or(name_field.len());
        let name_bytes = &name_field[..nul_pos];
        offset = next;

        if (raw.mask & (libc::IN_Q_OVERFLOW | libc::IN_UNMOUNT)) != 0 {
            events.push(WatchEvent::rescan());
            *needs_repair = true;
            continue;
        }
        if (raw.mask & libc::IN_IGNORED) != 0 {
            table.remove_ignored(raw.wd);
            continue;
        }

        let targets = table.resolve_targets(raw.wd, OsStr::from_bytes(name_bytes));
        if targets.is_empty() {
            continue;
        }

        let is_dir = (raw.mask & libc::IN_ISDIR) != 0;
        let follow = table.follow_symlinks();
        if raw.cookie != 0 && (raw.mask & libc::IN_MOVED_FROM) != 0 {
            let paths: Vec<PathBuf> = targets.into_iter().map(|(p, _)| p).collect();
            let watched_subtree = is_dir || (follow && paths.iter().any(|p| table.has_watch_path(p)));
            let generation = table.generation();
            let deadline = monotonic_now() + PENDING_MOVE_TTL;
            let entry = PendingMove {
                paths,
                is_dir: watched_subtree,
                generation,
                deadline,
            };
            if pending_moves.len() >= MAX_PENDING_MOVES {
                retire_oldest_move(inotify_fd, table, pending_moves, events);
            }
            if let Some(prev) = pending_moves.insert(raw.cookie, entry) {
                retire_pending_move(inotify_fd, table, prev, events);
            }
            continue;
        }

        if raw.cookie != 0 && (raw.mask & libc::IN_MOVED_TO) != 0 {
            if let Some(prev) = pending_moves.remove(&raw.cookie) {
                for (to_path, is_recursive) in targets {
                    let target_is_dir = prev.is_dir || is_watchable_dir(&to_path, is_dir, follow);
                    for from_path in &prev.paths {
                        events.push(WatchEvent::new(
                            EventKind::Rename,
                            vec![from_path.clone(), to_path.clone()],
                        ));
                        if target_is_dir {
                            if is_recursive {
                                if !table.rename_subtree(from_path, &to_path)
                                    && table.register_recursive_tree(inotify_fd, &to_path, events)
                                {
                                    *needs_repair = true;
                                    events.push(WatchEvent::rescan());
                                }
                            } else {
                                table.retire_subtree(inotify_fd, from_path, prev.generation);
                            }
                        }
                    }
                }
            } else {
                for (to_path, is_recursive) in targets {
                    events.push(WatchEvent::new(EventKind::Rename, vec![to_path.clone()]));
                    if is_recursive
                        && is_watchable_dir(&to_path, is_dir, follow)
                        && table.register_recursive_tree(inotify_fd, &to_path, events)
                    {
                        *needs_repair = true;
                        events.push(WatchEvent::rescan());
                    }
                }
            }
            continue;
        }

        let Some(kind) = classify_mask(raw.mask) else {
            continue;
        };
        let is_created = (raw.mask & libc::IN_CREATE) != 0;
        let is_deleted = (raw.mask & libc::IN_DELETE) != 0;
        for (full_path, is_recursive) in targets {
            events.push(WatchEvent::new(kind, vec![full_path.clone()]));
            if is_created
                && is_recursive
                && is_watchable_dir(&full_path, is_dir, follow)
                && table.register_recursive_tree(inotify_fd, &full_path, events)
            {
                *needs_repair = true;
                events.push(WatchEvent::rescan());
            } else if is_deleted && follow && !is_dir && table.has_watch_path(&full_path) {
                table.retire_subtree(inotify_fd, &full_path, table.generation());
            }
        }
    }
}

fn expire_pending_moves(
    inotify_fd: RawFd,
    table: &mut WatchTable,
    pending_moves: &mut HashMap<u32, PendingMove>,
    events: &mut Vec<WatchEvent>,
) {
    let now = monotonic_now();
    let expired: Vec<u32> = pending_moves
        .iter()
        .filter_map(|(&cookie, pm)| (pm.deadline <= now).then_some(cookie))
        .collect();
    for cookie in expired {
        if let Some(pm) = pending_moves.remove(&cookie) {
            retire_pending_move(inotify_fd, table, pm, events);
        }
    }
}

fn retire_oldest_move(
    inotify_fd: RawFd,
    table: &mut WatchTable,
    pending_moves: &mut HashMap<u32, PendingMove>,
    events: &mut Vec<WatchEvent>,
) {
    let oldest = pending_moves
        .iter()
        .min_by_key(|(_, pm)| pm.deadline)
        .map(|(&cookie, _)| cookie);
    if let Some(cookie) = oldest {
        if let Some(pm) = pending_moves.remove(&cookie) {
            retire_pending_move(inotify_fd, table, pm, events);
        }
    }
}

fn retire_pending_move(
    inotify_fd: RawFd,
    table: &mut WatchTable,
    pm: PendingMove,
    events: &mut Vec<WatchEvent>,
) {
    for path in pm.paths {
        if pm.is_dir {
            table.retire_subtree(inotify_fd, &path, pm.generation);
        }
        events.push(WatchEvent::new(EventKind::Rename, vec![path]));
    }
}

fn is_watchable_dir(path: &Path, is_dir: bool, follow_symlinks: bool) -> bool {
    is_dir || (follow_symlinks && std::fs::metadata(path).is_ok_and(|m| m.is_dir()))
}

fn classify_mask(mask: u32) -> Option<EventKind> {
    if (mask & libc::IN_CREATE) != 0 {
        Some(EventKind::Create)
    } else if (mask & (libc::IN_DELETE | libc::IN_DELETE_SELF)) != 0 {
        Some(EventKind::Remove)
    } else if (mask & (libc::IN_MOVED_FROM | libc::IN_MOVED_TO | libc::IN_MOVE_SELF)) != 0 {
        Some(EventKind::Rename)
    } else if (mask & (libc::IN_MODIFY | libc::IN_CLOSE_WRITE | libc::IN_ATTRIB)) != 0 {
        Some(EventKind::Modify)
    } else {
        None
    }
}

fn signal_eventfd(fd: &OwnedFd) {
    let one: u64 = 1;
    // SAFETY: `fd` is a live `eventfd`; writing 8 bytes wakes `poll(2)` (`EAGAIN` = already set).
    let written = unsafe { libc::write(fd.as_raw_fd(), ptr::from_ref(&one).cast(), 8) };
    _ = written;
}

fn drain_eventfd(fd: &OwnedFd) {
    let mut count: u64 = 0;
    // SAFETY: `fd` is a live non-blocking `eventfd` and `count` is 8 writable bytes.
    while unsafe { libc::read(fd.as_raw_fd(), ptr::from_mut(&mut count).cast(), 8) } > 0 {}
}
