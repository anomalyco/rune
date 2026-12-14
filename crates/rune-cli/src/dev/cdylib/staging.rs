//! Shadow-copy staging and loopback reload notification for `rune dev --cdylib`.

use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::CliError;
use crate::args::error_fmt;
use crate::dev::mirror::atomic_write;

/// Environment variable naming the staging directory where shadow-copied `cdylib` generations
/// (`gen-<N>.{dll,dylib,so}` and `current.json`) are published.
pub const CDYLIB_DIR_ENV: &str = "RUNE_HOT_CDYLIB_DIR";

/// Environment variable naming the loopback `127.0.0.1:<port>` notification listener that pushes
/// `RELOAD <generation> <path>\n` lines to connected host processes.
pub const CDYLIB_CONTROL_ENV: &str = "RUNE_HOT_CDYLIB_CONTROL";

/// Number of most recent shadow-copied generations retained in the staging directory.
pub const KEEP_GENERATIONS: usize = 2;

/// Formats a shadow-copied library filename (`gen-<N>.{dll,dylib,so}`).
pub fn shadow_filename(generation: u64, ext: &str) -> String {
    format!("gen-{generation}.{ext}")
}

/// Parses the generation number from a shadow-copied filename (`gen-<N>.{dll,dylib,so}`).
pub fn parse_shadow_generation(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("gen-")?;
    let (digits, ext) = rest.split_once('.')?;
    if !matches!(ext, "dll" | "dylib" | "so") || digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Scans `staging_dir` for any existing `gen-<N>.{dll,dylib,so}` files and returns
/// `max_existing + 1` (or `1` when none exist), preventing reused staging directories from
/// colliding with or pruning freshly staged libraries.
pub fn next_generation_in_dir(staging_dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(staging_dir) else {
        return 1;
    };
    let mut max_existing = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(generation) = parse_shadow_generation(name)
        {
            max_existing = max_existing.max(generation);
        }
    }
    max_existing.saturating_add(1)
}

/// Removes stale `gen-<N>.{dll,dylib,so}` shadow copies in `staging_dir`, keeping the newest
/// `keep_latest` generations. Locked or already-deleted files are skipped safely.
pub fn cleanup_stale_generations(staging_dir: &Path, keep_latest: usize) -> usize {
    let Ok(entries) = fs::read_dir(staging_dir) else {
        return 0;
    };
    let mut gens: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(generation) = parse_shadow_generation(name)
        {
            gens.push((generation, path));
        }
    }
    if gens.len() <= keep_latest {
        return 0;
    }
    gens.sort_by_key(|(generation, _)| *generation);
    let remove_count = gens.len() - keep_latest;
    let mut removed = 0usize;
    for (_, path) in gens.into_iter().take(remove_count) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Atomically copies `built_lib` into `staging_dir/gen-<generation>.<ext>` via a sibling
/// temporary file rename so connected hosts can load it immediately.
pub fn copy_and_rename_shadow(
    built_lib: &Path,
    staging_dir: &Path,
    generation: u64,
    ext: &str,
) -> Result<PathBuf, CliError> {
    fs::create_dir_all(staging_dir).map_err(|err| {
        error_fmt(format_args!(
            "failed to create cdylib staging dir {}: {err}",
            staging_dir.display()
        ))
    })?;
    let dest = staging_dir.join(shadow_filename(generation, ext));
    let temp = staging_dir.join(format!(".gen-{generation}.tmp"));
    fs::copy(built_lib, &temp).map_err(|err| {
        error_fmt(format_args!(
            "failed to shadow-copy {} to {}: {err}",
            built_lib.display(),
            temp.display()
        ))
    })?;
    if let Err(err) = fs::rename(&temp, &dest) {
        fs::remove_file(&dest).ok();
        fs::rename(&temp, &dest).map_err(|err2| {
            fs::remove_file(&temp).ok();
            error_fmt(format_args!(
                "failed to finalize shadow copy {} ({err}; retry: {err2})",
                dest.display()
            ))
        })?;
    }
    Ok(dest)
}

/// Atomically updates `staging_dir/current.json` and prunes stale generations beyond
/// [`KEEP_GENERATIONS`].
pub fn finalize_staged_metadata(
    staging_dir: &Path,
    generation: u64,
    staged: &Path,
) -> Result<(), CliError> {
    let manifest = serde_json::json!({
        "generation": generation,
        "path": staged.to_string_lossy(),
    });
    let manifest_bytes = serde_json::to_vec(&manifest)
        .map_err(|err| error_fmt(format_args!("failed to serialize cdylib manifest: {err}")))?;
    atomic_write(&staging_dir.join("current.json"), &manifest_bytes)?;
    let _ = cleanup_stale_generations(staging_dir, KEEP_GENERATIONS);
    Ok(())
}

/// Shadow-copies `built_lib` into `staging_dir/gen-<generation>.<ext>`, invokes `on_staged`
/// immediately after the atomic rename (before writing `current.json` or pruning stale files),
/// then updates `current.json` and prunes stale generations keeping [`KEEP_GENERATIONS`].
pub fn stage_shadow_copy_and_notify<F>(
    built_lib: &Path,
    staging_dir: &Path,
    generation: u64,
    ext: &str,
    on_staged: F,
) -> Result<PathBuf, CliError>
where
    F: FnOnce(&Path),
{
    let dest = copy_and_rename_shadow(built_lib, staging_dir, generation, ext)?;
    on_staged(&dest);
    finalize_staged_metadata(staging_dir, generation, &dest)?;
    Ok(dest)
}

/// Shadow-copies `built_lib` into `staging_dir/gen-<generation>.<ext>` via a temporary file
/// rename, updates `staging_dir/current.json` atomically, and prunes stale generations keeping
/// the last [`KEEP_GENERATIONS`].
pub fn stage_shadow_copy(
    built_lib: &Path,
    staging_dir: &Path,
    generation: u64,
    ext: &str,
) -> Result<PathBuf, CliError> {
    stage_shadow_copy_and_notify(built_lib, staging_dir, generation, ext, |_| {})
}

#[derive(Clone)]
struct StagedReload {
    generation: u64,
    payload: String,
}

pub(super) struct ControlState {
    pub(super) clients: Vec<(u64, TcpStream)>,
    latest: Option<StagedReload>,
}

pub(super) struct ControlInner {
    pub(super) state: Mutex<ControlState>,
    next_id: AtomicU64,
    closed: AtomicBool,
}

/// Manages a per-session `cdylib` staging directory and loopback notification server.
///
/// Tracks the latest published reload generation alongside the connected client list under one
/// lock and replays it immediately on newly accepted TCP connections (outside the lock) so a host
/// connecting after broadcast and before `current.json` publication never misses a reload.
pub struct CdylibControl {
    staging_dir: PathBuf,
    owned_dir: Option<PathBuf>,
    control_addr: SocketAddr,
    pub(super) inner: Arc<ControlInner>,
}

impl CdylibControl {
    /// Creates a new staging session, honoring an existing `RUNE_HOT_CDYLIB_DIR` when set.
    pub fn from_env() -> io::Result<Self> {
        let preset = std::env::var_os(CDYLIB_DIR_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::new(preset)
    }

    /// Creates a staging session backed by `preset` (if `Some`) or a fresh owned temp directory.
    pub fn new(preset: Option<PathBuf>) -> io::Result<Self> {
        let (staging_dir, owned_dir) = match preset {
            Some(dir) => {
                fs::create_dir_all(&dir)?;
                (dir, None)
            }
            None => {
                let dir = create_staging_dir()?;
                (dir.clone(), Some(dir))
            }
        };

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let control_addr = listener.local_addr()?;
        let inner = Arc::new(ControlInner {
            state: Mutex::new(ControlState {
                clients: Vec::new(),
                latest: None,
            }),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        });
        let accept_inner = Arc::clone(&inner);
        thread::Builder::new()
            .name("rune-cli-cdylib-control".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if accept_inner.closed.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        break;
                    };
                    stream.set_nodelay(true).ok();
                    let id = accept_inner.next_id.fetch_add(1, Ordering::Relaxed);
                    let (replay_payload, replay_stream, rejected) = {
                        let Ok(mut guard) = accept_inner.state.lock() else {
                            continue;
                        };
                        if accept_inner.closed.load(Ordering::Acquire) {
                            (None, None, Some(stream))
                        } else {
                            let replay = guard.latest.as_ref().map(|r| r.payload.clone());
                            let clone_stream =
                                replay.as_ref().and_then(|_| stream.try_clone().ok());
                            guard.clients.push((id, stream));
                            (replay, clone_stream, None)
                        }
                    };
                    if rejected.is_some() {
                        break;
                    }
                    if let (Some(payload), Some(mut stream)) = (replay_payload, replay_stream) {
                        stream
                            .set_write_timeout(Some(Duration::from_millis(250)))
                            .ok();
                        let ok =
                            stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok();
                        if !ok && let Ok(mut guard) = accept_inner.state.lock() {
                            guard.clients.retain(|(cid, _)| *cid != id);
                        }
                    }
                }
            })
            .ok();

        Ok(Self {
            staging_dir,
            owned_dir,
            control_addr,
            inner,
        })
    }

    pub fn staging_dir(&self) -> &Path {
        &self.staging_dir
    }

    pub fn control_addr(&self) -> SocketAddr {
        self.control_addr
    }

    /// Exports `RUNE_HOT_CDYLIB_DIR`, `RUNE_HOT_CDYLIB_CONTROL`, `RUNE_DEV_GUARDED=1`, and
    /// `RUNE_HOT=1` onto `cmd`.
    pub fn apply_env(&self, cmd: &mut Command) {
        cmd.env(CDYLIB_DIR_ENV, &self.staging_dir)
            .env(CDYLIB_CONTROL_ENV, self.control_addr.to_string())
            .env("RUNE_DEV_GUARDED", "1")
            .env("RUNE_HOT", "1");
    }

    /// Atomically records the latest published reload and snapshots connected client sockets out
    /// of the mutex before performing blocking TCP writes, pushes `RELOAD <generation> <path>\n`
    /// to each client, and prunes disconnected clients.
    pub fn notify_reload(&self, generation: u64, staged_path: &Path) -> usize {
        let payload = format!("RELOAD {generation} {}\n", staged_path.display());
        let snapshot: Vec<(u64, Option<TcpStream>)> = {
            let Ok(mut guard) = self.inner.state.lock() else {
                return 0;
            };
            if guard
                .latest
                .as_ref()
                .is_none_or(|prev| generation >= prev.generation)
            {
                guard.latest = Some(StagedReload {
                    generation,
                    payload: payload.clone(),
                });
            }
            guard
                .clients
                .iter()
                .map(|(id, stream)| (*id, stream.try_clone().ok()))
                .collect()
        };

        let mut notified = 0usize;
        let mut dead_ids: Vec<u64> = Vec::new();
        for (id, maybe_stream) in snapshot {
            let Some(mut stream) = maybe_stream else {
                dead_ids.push(id);
                continue;
            };
            stream
                .set_write_timeout(Some(Duration::from_millis(250)))
                .ok();
            let ok = stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok();
            if ok {
                notified += 1;
            } else {
                dead_ids.push(id);
            }
        }

        if !dead_ids.is_empty()
            && let Ok(mut guard) = self.inner.state.lock()
        {
            guard.clients.retain(|(id, _)| !dead_ids.contains(id));
        }
        notified
    }
}

impl Drop for CdylibControl {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::Release);
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.clients.clear();
        }
        TcpStream::connect_timeout(&self.control_addr, Duration::from_millis(50)).ok();
        if let Some(dir) = self.owned_dir.take() {
            fs::remove_dir_all(dir).ok();
        }
    }
}

fn create_staging_dir() -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    for _ in 0..32 {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("rune-hot-cdylib-{}-{seq}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create unique rune-hot-cdylib directory",
    ))
}
