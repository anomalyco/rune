//! A small store for an app's settings (text size, last-used options): JSON in the platform's
//! config directory, read and written with serde.
//!
//! ```no_run
//! # #[cfg(feature = "json")]
//! # {
//! let mut prefs = rune_core::prefs::Prefs::open("com.example.notes");
//! let size: f32 = prefs.get("text_size").unwrap_or(14.0);
//! prefs.set("text_size", &(size + 1.0)).ok();
//! # }
//! ```
//!
//! The file is `prefs.json` in `~/Library/Application Support/<app id>` on macOS and iOS,
//! `%APPDATA%\<app id>` on Windows, `<filesDir>/config/<app id>` on Android, and
//! `$XDG_CONFIG_HOME/<app id>` (else `~/.config/<app id>`) elsewhere:
//! [`crate::dirs::AppDirs::config`]. `RUNE_PREFS_DIR` replaces the config directory,
//! and `RUNE_DIRS_ROOT` puts it at `<root>/config`, so a headless run or a test script keeps its
//! settings apart from the real ones. [`Prefs::memory`] keeps nothing on disk.
//!
//! Every `set` and `remove` reloads the latest persisted settings under an advisory sibling lock
//! (`prefs.json.lock`), applies only that key, refreshes
//! this handle's in-memory snapshot, and rewrites the file through a temporary file and a rename
//! so a crash leaves the old settings or the new, never half. Two processes or handles editing
//! different keys keep each other's changes; `clear` removes every key, and `reload` pulls in
//! changes without writing. Nothing runs in the background and nothing watches the file. A file
//! that doesn't parse is moved to `prefs.json.bad` and the store starts empty.
//!
//! On the web the settings are the same JSON in the page's `localStorage`, under the key
//! `rune.prefs.<app id>`. Because browsers expose no synchronous cross-tab mutex for
//! `localStorage`, each `set` and `remove` uses read-modify-write merging (reading the latest
//! entry before applying its key and writing it back) so sibling browser tabs keep keys they
//! wrote; an entry that doesn't parse is kept under `rune.prefs.<app id>.bad` and the store
//! starts empty. Where there is no storage (a worker, storage turned off), no config directory
//! can be found, or storage reports [`PrefsError::StorageBlocked`] (at open time or on a later
//! operation), `is_persistent` reports `false` while keeping the web storage backend attached so
//! later saves still surface [`PrefsError::StorageBlocked`] and can recover once storage becomes
//! available. On the web, [`storage_persist`], [`storage_persisted`], and [`storage_estimate`]
//! expose `navigator.storage` durability and quota queries (returning `None` natively).
#[cfg(feature = "json")]
use std::{
    collections::BTreeMap,
    fmt, io,
    path::{Path, PathBuf},
};
#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "json")]
use serde::{Serialize, de::DeserializeOwned};
#[cfg(feature = "json")]
use serde_json::Value;

mod storage;
#[cfg(feature = "json")]
mod store;

pub use storage::{StorageEstimate, storage_estimate, storage_persist, storage_persisted};
#[cfg(feature = "json")]
pub(crate) use store::StringStore;

#[cfg(feature = "json")]
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
const FILE: &str = "prefs.json";
#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "json")]
/// Why a change couldn't be saved. The value is still set in memory.
#[derive(Debug)]
pub enum PrefsError {
    /// The value can't be written as JSON.
    Serialize(String),
    /// The backing store is out of space (`QuotaExceededError` / `NS_ERROR_DOM_QUOTA_REACHED`
    /// on the web, or a full disk / exceeded disk quota natively).
    QuotaExceeded(String),
    /// Persistent storage is blocked or unavailable (for example `SecurityError`, disabled
    /// storage, or a private browsing window that denies storage access).
    StorageBlocked(String),
    /// Another backing-store or filesystem error occurred.
    Io(io::Error),
}

#[cfg(feature = "json")]
impl fmt::Display for PrefsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serialize(why) => write!(f, "can't store the value: {why}"),
            Self::QuotaExceeded(why) => write!(f, "preferences storage quota exceeded: {why}"),
            Self::StorageBlocked(why) => write!(f, "preferences storage blocked: {why}"),
            Self::Io(e) => write!(f, "can't save preferences: {e}"),
        }
    }
}

#[cfg(feature = "json")]
impl std::error::Error for PrefsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Serialize(_) | Self::QuotaExceeded(_) | Self::StorageBlocked(_) => None,
        }
    }
}

#[cfg(feature = "json")]
/// An app's settings, keyed by name. See the [module docs](self).
#[derive(Debug)]
pub struct Prefs {
    values: BTreeMap<String, Value>,
    backend: Backend,
    storage_blocked: bool,
    last_save_ok: bool,
}

#[cfg(feature = "json")]
/// Where a store's changes go.
#[derive(Debug)]
enum Backend {
    /// Nowhere: [`Prefs::memory`], or no place to keep them.
    Memory,
    /// A JSON file, merged and rewritten atomically on each change.
    File(PathBuf),
    /// A key in a string store: the page's `localStorage` on the web.
    Store(store::Keyed),
}

#[cfg(feature = "json")]
impl Prefs {
    /// The settings of the app with this id (a reverse-DNS name is conventional), loaded from
    /// its config directory. Slashes and other characters a folder name can't hold become `_`.
    /// On the web they're kept in the page's `localStorage` instead (see the [module docs](self)).
    pub fn open(app_id: &str) -> Prefs {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Prefs::in_store(Box::new(store::LocalStorage), app_id)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            match config_dir(|k| std::env::var_os(k)) {
                Some(dir) => Prefs::at(dir.join(sanitize(app_id)).join(FILE)),
                None => Prefs::memory(),
            }
        }
    }

    /// The settings of the app with this id kept in `store` under `rune.prefs.<app id>`: the
    /// web's `localStorage`, or a stand-in for one in tests.
    ///
    /// When initial loading hits [`PrefsError::StorageBlocked`], the keyed store backend is
    /// retained with `is_persistent() == false` and `last_save_ok() == false` so subsequent
    /// writes still attempt the store, surface [`PrefsError::StorageBlocked`], and recover if
    /// storage becomes available later.
    #[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
    pub(crate) fn in_store(store: Box<dyn StringStore + Send + Sync>, app_id: &str) -> Prefs {
        let keyed = store::Keyed::new(store, app_id);
        let (values, storage_blocked, last_save_ok) = match keyed.try_load() {
            Ok(values) => (values.unwrap_or_default(), false, true),
            Err(PrefsError::StorageBlocked(_)) => (BTreeMap::new(), true, false),
            Err(_) => (BTreeMap::new(), false, true),
        };
        Prefs { values, backend: Backend::Store(keyed), storage_blocked, last_save_ok }
    }

    /// Settings kept in this file, which need not exist yet; its folder is made on the first save.
    pub fn at(path: impl Into<PathBuf>) -> Prefs {
        let path = path.into();
        let values = load(&path);
        Prefs { values, backend: Backend::File(path), storage_blocked: false, last_save_ok: true }
    }

    /// Settings that live only as long as this value, for tests and headless runs.
    pub fn memory() -> Prefs {
        Prefs {
            values: BTreeMap::new(),
            backend: Backend::Memory,
            storage_blocked: false,
            last_save_ok: true,
        }
    }

    /// The file this store saves to, if it has one.
    pub fn path(&self) -> Option<&Path> {
        match &self.backend {
            Backend::File(path) => Some(path),
            Backend::Memory | Backend::Store(_) => None,
        }
    }

    /// Whether changes currently reach a persistent backing store (a file on native platforms, or
    /// the page's storage on the web). Flips to `false` if storage reports
    /// [`PrefsError::StorageBlocked`], while remaining `true` on [`PrefsError::QuotaExceeded`]
    /// where freeing space allows later saves to persist.
    pub fn is_persistent(&self) -> bool {
        !matches!(self.backend, Backend::Memory) && !self.storage_blocked
    }

    /// Whether the most recent write (`set`, `remove`, or `clear`) persisted cleanly. Returns
    /// `true` before any write has been attempted, unless opening the backing store hit
    /// [`PrefsError::StorageBlocked`].
    pub fn last_save_ok(&self) -> bool { self.last_save_ok }

    /// The value under `key`, or `None` if it is unset or isn't a `T` (a setting written by
    /// another version of the app).
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        T::deserialize(self.values.get(key)?).ok()
    }

    /// Sets `key` and saves. Reloads the latest persisted settings before applying `key` so
    /// concurrent tabs or processes keep keys they wrote. On an error the value is still set for
    /// this run.
    pub fn set<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> Result<(), PrefsError> {
        let value = match serde_json::to_value(value) {
            Ok(value) => value,
            Err(e) => {
                self.last_save_ok = false;
                return Err(PrefsError::Serialize(e.to_string()));
            }
        };
        self.mutate(Mutation::Set(key, value))
    }

    /// Unsets `key` and saves. Reloads the latest persisted settings before removing `key` so
    /// concurrent tabs or processes keep sibling keys they wrote.
    pub fn remove(&mut self, key: &str) -> Result<(), PrefsError> {
        self.mutate(Mutation::Remove(key))
    }

    /// Removes every key and saves, moving any corrupt backing data to `.bad` first. On an error
    /// the store is still empty for this run.
    pub fn clear(&mut self) -> Result<(), PrefsError> {
        self.values.clear();
        let res = match &self.backend {
            Backend::Memory => Ok(()),
            Backend::Store(keyed) => keyed.clear(&self.values),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Backend::File(_) => Err(unsupported_file_error()),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Backend::File(path) => clear_file(path, &self.values),
        };
        self.record_write_result(&res);
        res
    }

    /// Reloads settings from the backing store, returning `true` if any value changed.
    pub fn reload(&mut self) -> bool {
        match &self.backend {
            Backend::Memory => false,
            Backend::Store(keyed) => match keyed.try_load() {
                Ok(existing) => {
                    self.storage_blocked = false;
                    let fresh = existing.unwrap_or_default();
                    let changed = fresh != self.values;
                    self.values = fresh;
                    changed
                }
                Err(PrefsError::StorageBlocked(_)) => {
                    self.storage_blocked = true;
                    false
                }
                Err(_) => false,
            },
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Backend::File(_) => false,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Backend::File(path) => match try_load_shared(path) {
                Ok(existing) => {
                    self.storage_blocked = false;
                    let fresh = existing.unwrap_or_default();
                    let changed = fresh != self.values;
                    self.values = fresh;
                    changed
                }
                Err(_) => false,
            },
        }
    }

    /// Whether `key` has a value of any type.
    pub fn contains(&self, key: &str) -> bool { self.values.contains_key(key) }

    fn mutate(&mut self, op: Mutation<'_>) -> Result<(), PrefsError> {
        let res = match &self.backend {
            Backend::Memory => {
                op.apply(&mut self.values);
                Ok(())
            }
            Backend::Store(keyed) => {
                let existing = match keyed.try_load() {
                    Ok(existing) => existing,
                    Err(err) => {
                        op.apply(&mut self.values);
                        self.record_write_error(&err);
                        return Err(err);
                    }
                };
                let mut merged = match existing {
                    Some(values) => values,
                    None => {
                        if matches!(&op, Mutation::Remove(_)) {
                            self.values.clear();
                            self.storage_blocked = false;
                            self.last_save_ok = true;
                            return Ok(());
                        }
                        BTreeMap::new()
                    }
                };
                let key = op.key();
                let is_set = matches!(&op, Mutation::Set(..));
                if !op.apply(&mut merged) {
                    self.values = merged;
                    self.storage_blocked = false;
                    self.last_save_ok = true;
                    return Ok(());
                }
                match keyed.save(&merged) {
                    Ok(()) => {
                        self.values = merged;
                        Ok(())
                    }
                    Err(err) => {
                        apply_fallback(is_set, key, &mut merged, &mut self.values);
                        Err(err)
                    }
                }
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            Backend::File(_) => {
                op.apply(&mut self.values);
                Err(unsupported_file_error())
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Backend::File(path) => mutate_file(path, &mut self.values, op),
        };
        self.record_write_result(&res);
        res
    }

    fn record_write_result(&mut self, res: &Result<(), PrefsError>) {
        match res {
            Ok(()) => {
                self.storage_blocked = false;
                self.last_save_ok = true;
            }
            Err(err) => self.record_write_error(err),
        }
    }

    fn record_write_error(&mut self, err: &PrefsError) {
        self.last_save_ok = false;
        if matches!(err, PrefsError::StorageBlocked(_)) {
            self.storage_blocked = true;
        }
    }
}

#[cfg(feature = "json")]
enum Mutation<'a> {
    Set(&'a str, Value),
    Remove(&'a str),
}

#[cfg(feature = "json")]
impl<'a> Mutation<'a> {
    fn key(&self) -> &'a str {
        match self {
            Self::Set(key, _) | Self::Remove(key) => key,
        }
    }

    /// Applies this single-key delta to `values`, returning `true` when the map needs saving.
    fn apply(self, values: &mut BTreeMap<String, Value>) -> bool {
        match self {
            Self::Set(key, value) => {
                insert_key(values, key, value);
                true
            }
            Self::Remove(key) => values.remove(key).is_some(),
        }
    }
}

#[cfg(feature = "json")]
fn insert_key(values: &mut BTreeMap<String, Value>, key: &str, value: Value) {
    // Overwriting an existing key reuses its owned `String` instead of allocating a new one.
    if let Some(slot) = values.get_mut(key) {
        *slot = value;
    } else {
        values.insert(key.to_owned(), value);
    }
}

#[cfg(feature = "json")]
fn apply_fallback(
    is_set: bool,
    key: &str,
    merged: &mut BTreeMap<String, Value>,
    values: &mut BTreeMap<String, Value>,
) {
    if is_set {
        if let Some(value) = merged.remove(key) {
            insert_key(values, key, value);
        }
    } else {
        values.remove(key);
    }
}

#[cfg(feature = "json")]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn unsupported_file_error() -> PrefsError {
    PrefsError::Io(io::Error::new(
        io::ErrorKind::Unsupported,
        "prefs files are unsupported on web",
    ))
}

#[cfg(feature = "json")]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn load(_path: &Path) -> BTreeMap<String, Value> { BTreeMap::new() }

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn load(path: &Path) -> BTreeMap<String, Value> {
    try_load_shared(path).ok().flatten().unwrap_or_default()
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct SharedLock(std::fs::File);

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Drop for SharedLock {
    fn drop(&mut self) { self.0.unlock().ok(); }
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct WriteLock(std::fs::File);

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Drop for WriteLock {
    fn drop(&mut self) { self.0.unlock().ok(); }
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn lock_path_for(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    PathBuf::from(lock)
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn acquire_write_lock(path: &Path) -> io::Result<WriteLock> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path_for(path))?;
    loop {
        match file.lock() {
            Ok(()) => return Ok(WriteLock(file)),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn acquire_read_lock(path: &Path) -> io::Result<Option<SharedLock>> {
    let file = match std::fs::File::open(lock_path_for(path)) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    loop {
        match file.lock_shared() {
            Ok(()) => return Ok(Some(SharedLock(file))),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn quarantine_corrupt_file(path: &Path, bytes: &[u8], _lock: &WriteLock) -> io::Result<()> {
    let mut bad = path.as_os_str().to_owned();
    bad.push(".bad");
    let bad = PathBuf::from(bad);
    if rename_replace(path, &bad).is_ok() {
        return Ok(());
    }
    write_atomic(&bad, bytes)?;
    std::fs::remove_file(path).ok();
    Ok(())
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn read_file_map_locked(
    path: &Path,
    lock: &WriteLock,
) -> io::Result<Option<BTreeMap<String, Value>>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if let Ok(values) = serde_json::from_slice(&bytes) {
        return Ok(Some(values));
    }
    quarantine_corrupt_file(path, &bytes, lock)?;
    Ok(None)
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn try_load_shared(path: &Path) -> io::Result<Option<BTreeMap<String, Value>>> {
    let lock = acquire_read_lock(path)?;
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if let Ok(values) = serde_json::from_slice(&bytes) {
        return Ok(Some(values));
    }
    drop(lock);
    let write_lock = acquire_write_lock(path)?;
    read_file_map_locked(path, &write_lock)
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn classify_io_error(err: io::Error) -> PrefsError {
    if is_quota_io_error(&err) {
        return PrefsError::QuotaExceeded(err.to_string());
    }
    PrefsError::Io(err)
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn is_quota_io_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::StorageFull {
        return true;
    }
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(code) if code == libc::ENOSPC || code == libc::EDQUOT) {
        return true;
    }
    false
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn mutate_file(
    path: &Path,
    values: &mut BTreeMap<String, Value>,
    op: Mutation<'_>,
) -> Result<(), PrefsError> {
    if matches!(&op, Mutation::Remove(_))
        && values.is_empty()
        && matches!(path.try_exists(), Ok(false))
    {
        return Ok(());
    }
    let lock = match acquire_write_lock(path) {
        Ok(lock) => lock,
        Err(err) => {
            op.apply(values);
            return Err(classify_io_error(err));
        }
    };
    let existing = match read_file_map_locked(path, &lock) {
        Ok(existing) => existing,
        Err(err) => {
            op.apply(values);
            return Err(classify_io_error(err));
        }
    };
    let mut merged = match existing {
        Some(values) => values,
        None => {
            if matches!(&op, Mutation::Remove(_)) {
                values.clear();
                return Ok(());
            }
            BTreeMap::new()
        }
    };
    let key = op.key();
    let is_set = matches!(&op, Mutation::Set(..));
    if !op.apply(&mut merged) {
        *values = merged;
        return Ok(());
    }
    let json = match serde_json::to_vec_pretty(&merged) {
        Ok(json) => json,
        Err(e) => {
            apply_fallback(is_set, key, &mut merged, values);
            return Err(PrefsError::Serialize(e.to_string()));
        }
    };
    match write_atomic(path, &json) {
        Ok(()) => {
            *values = merged;
            Ok(())
        }
        Err(err) => {
            apply_fallback(is_set, key, &mut merged, values);
            Err(classify_io_error(err))
        }
    }
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn clear_file(path: &Path, values: &BTreeMap<String, Value>) -> Result<(), PrefsError> {
    if matches!(path.try_exists(), Ok(false)) {
        return Ok(());
    }
    let lock = acquire_write_lock(path).map_err(classify_io_error)?;
    if matches!(path.try_exists(), Ok(false)) {
        return Ok(());
    }
    drop(read_file_map_locked(path, &lock).map_err(classify_io_error)?);
    let json =
        serde_json::to_vec_pretty(values).map_err(|e| PrefsError::Serialize(e.to_string()))?;
    write_atomic(path, &json).map_err(classify_io_error)
}

#[cfg(feature = "json")]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    use std::fmt::Write as _;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    #[cfg(not(target_os = "wasi"))]
    let pid = std::process::id();
    #[cfg(target_os = "wasi")]
    let pid = 0u32;
    // Formats straight into the `OsString`, with no temporary `String`.
    write!(tmp, ".{pid}.{seq}.tmp").ok();
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        rename_replace(&tmp, path)
    })();
    if result.is_err() { std::fs::remove_file(&tmp).ok(); }
    result
}

#[cfg(feature = "json")]
#[cfg(windows)]
fn rename_replace(tmp: &Path, path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    // On Windows, renaming over an existing file fails transiently with ERROR_ACCESS_DENIED while
    // a concurrent rename's replaced target is delete-pending or another reader holds the file,
    // and with ERROR_SHARING_VIOLATION when another handle lacks delete sharing. Retry a bounded
    // number of times (7 attempts, <= 31 ms sleep) on those two errors only.
    const DELAYS_MS: [u64; 6] = [0, 1, 2, 4, 8, 16];
    for delay in DELAYS_MS {
        match std::fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(err)
                if err.kind() == io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) =>
            {
                if delay == 0 {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                }
            }
            Err(err) => return Err(err),
        }
    }
    std::fs::rename(tmp, path)
}

#[cfg(feature = "json")]
#[cfg(all(not(windows), not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn rename_replace(tmp: &Path, path: &Path) -> io::Result<()> {
    std::fs::rename(tmp, path)
}

pub(crate) fn sanitize(app_id: &str) -> String {
    let src = app_id.trim();
    let mut id = String::with_capacity(src.len());
    for c in src.chars() {
        if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            id.push('_');
        } else {
            id.push(c);
        }
    }
    let new_len = id
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
        .len();
    id.truncate(new_len);
    if id.is_empty() { "app".into() } else { id }
}

#[cfg(feature = "json")]
/// The directory app folders live in, from an environment lookup.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
fn config_dir(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let set = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = set("RUNE_PREFS_DIR") { return Some(dir); }
    crate::dirs::config_base(&var)
}

#[cfg(feature = "json")]
#[cfg(test)]
#[path = "prefs_tests.rs"]
mod tests;

#[cfg(feature = "json")]
#[cfg(test)]
#[path = "prefs_storage_tests.rs"]
mod storage_tests;
