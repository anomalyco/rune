//! Persistent updater state abstraction (`UpdateStore`) with atomic `FileUpdateStore` (`0600`
//! temp + `sync_data` + `rename`) and in-memory `MemoryUpdateStore`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static STORE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static FILE_STORE_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn canonical_lock_key(path: &Path) -> PathBuf {
    let resolved = if let Ok(canon) = std::fs::canonicalize(path) {
        canon
    } else if let Some(parent) = path.parent()
        && let Some(name) = path.file_name()
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        canon_parent.join(name)
    } else {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let mut out = PathBuf::new();
        for comp in abs.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    };
    #[cfg(windows)]
    {
        PathBuf::from(resolved.to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

fn shared_file_store_lock(path: &Path) -> Arc<Mutex<()>> {
    let key = canonical_lock_key(path);
    let registry = FILE_STORE_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = registry.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

use crate::model::UpdateError;
use crate::trust::SequenceState;

/// Classified cause of a failed update apply attempt, persisted across launches to drive
/// crash quarantine (`ReplacementCrashed`) and the 2-strike installer escape hatch
/// (`MechanismBlocked`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ApplyFailureKind {
    #[default]
    MechanismBlocked,
    ReplacementCrashed,
    VerificationFailed,
    RollbackFailed,
}

/// Persisted counter and classification for the most recent failed apply target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedApply {
    pub version: String,
    pub digest: Option<String>,
    pub count: u8,
    pub kind: ApplyFailureKind,
}

impl FailedApply {
    /// Returns `true` when this record targets `version` and (when both carry non-empty digests)
    /// matches `digest` case-insensitively.
    ///
    /// When either side lacks a digest (for example a legacy `v1` receipt or digest-less backend),
    /// matching conservatively falls back to `version` alone so a crashed build cannot loop.
    pub fn matches_build(&self, version: &str, digest: Option<&str>) -> bool {
        if self.version != version {
            return false;
        }
        let query = digest.map(str::trim).filter(|s| !s.is_empty());
        match (self.digest.as_deref().filter(|s| !s.is_empty()), query) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => true,
        }
    }

    /// Returns `true` when this exact build is quarantined after a replacement crash.
    ///
    /// If `self.digest` is `None`, conservatively quarantines that `version` string until a newer
    /// version or explicit store clear arrives.
    pub fn is_quarantined(&self, version: &str, digest: Option<&str>) -> bool {
        self.kind == ApplyFailureKind::ReplacementCrashed
            && self.count >= 1
            && self.matches_build(version, digest)
    }

    /// Returns `true` when the in-place apply mechanism has failed at least twice for `version`
    /// with an intact previous install, qualifying for manual installer fallback.
    pub fn is_mechanism_blocked(&self, version: &str) -> bool {
        self.kind == ApplyFailureKind::MechanismBlocked
            && self.count >= 2
            && self.version == version
    }
}

/// Metadata recording the release currently installed at the target path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledRelease {
    pub version: String,
    pub sha256: String,
    pub sequence: Option<u64>,
}

/// Persisted post-update quiet-period state tracked across launches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuietState {
    /// Running version most recently observed while tracking quiet periods.
    pub version: String,
    /// Optional installed-release SHA-256 digest observed for `version` (distinguishes
    /// same-version rebuilds when known).
    pub sha256: Option<String>,
    /// Active quiet-period deadline as Unix epoch milliseconds, or `None` when inactive.
    pub quiet_until_epoch_ms: Option<u64>,
}

impl crate::json::JsonEncode for QuietState {
    fn encode(
        &self,
        w: &mut rune_json::JsonWriter<'_, dyn rune_json::JsonSink>,
    ) -> Result<(), String> {
        w.begin_object().map_err(crate::json::jerr)?;
        crate::json::field(w, "version", &self.version)?;
        crate::json::field_opt(w, "sha256", &self.sha256)?;
        crate::json::field_opt(w, "quiet_until_epoch_ms", &self.quiet_until_epoch_ms)?;
        w.end_object().map_err(crate::json::jerr)
    }
}

impl crate::json::JsonDecode for QuietState {
    fn decode(node: rune_json::Node<'_>) -> Result<Self, String> {
        let obj = crate::json::Obj::from_node(node, "QuietState")?;
        Ok(Self {
            version: obj.req("version")?,
            sha256: obj.opt("sha256")?,
            quiet_until_epoch_ms: obj.opt("quiet_until_epoch_ms")?,
        })
    }
}

/// Persisted updater key-value state shared across launches.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoreData {
    pub ready_version: Option<String>,
    pub rollout_bucket: Option<u8>,
    pub installed_release: Option<InstalledRelease>,
    pub last_sequence: Option<SequenceState>,
    pub sequences_by_channel: BTreeMap<String, SequenceState>,
    pub staged_bundle: Option<rune_json::Value>,
    pub installed_bundle: Option<rune_json::Value>,
    pub failed_apply: Option<FailedApply>,
}

impl StoreData {
    /// Returns the persisted installed archive SHA-256 **if and only if** the recorded
    /// `installed_release` matches `current_version` and carries a non-empty digest.
    pub fn installed_sha256_for(&self, current_version: &str) -> Option<&str> {
        self.installed_release
            .as_ref()
            .filter(|r| r.version == current_version && !r.sha256.is_empty())
            .map(|r| r.sha256.as_str())
    }

    /// Returns the monotonic sequence high-water mark for `channel`, falling back to legacy
    /// [`Self::last_sequence`] only when `sequences_by_channel` is still empty and `channel`
    /// matches `startup_channel`.
    pub fn sequence_for_channel(
        &self,
        channel: &str,
        startup_channel: &str,
    ) -> Option<&SequenceState> {
        if let Some(seq) = self.sequences_by_channel.get(channel) {
            return Some(seq);
        }
        if self.sequences_by_channel.is_empty() && channel == startup_channel {
            return self.last_sequence.as_ref();
        }
        None
    }

    /// Migrates a legacy top-level [`Self::last_sequence`] into [`Self::sequences_by_channel`] for
    /// `startup_channel` when `sequences_by_channel` is still empty. Returns `true` if persisted
    /// state changed.
    pub fn seed_legacy_sequence(&mut self, startup_channel: &str) -> bool {
        let ch = startup_channel.trim();
        if ch.is_empty() || !self.sequences_by_channel.is_empty() {
            return false;
        }
        let Some(legacy) = self.last_sequence.clone() else {
            return false;
        };
        self.sequences_by_channel.insert(ch.to_owned(), legacy);
        true
    }

    /// Records a verified monotonic sequence high-water mark for `channel`.
    ///
    /// When upgrading from a legacy store (`sequences_by_channel` empty and `last_sequence` set),
    /// seeds `startup_channel` from `last_sequence` first so anti-rollback protection is retained
    /// on the original channel even after switching to another channel. Returns `true` if any
    /// persisted field changed.
    pub fn record_channel_sequence(
        &mut self,
        channel: &str,
        startup_channel: &str,
        seq: SequenceState,
    ) -> bool {
        let mut dirty = self.seed_legacy_sequence(startup_channel);
        if self.sequences_by_channel.get(channel) != Some(&seq) {
            self.sequences_by_channel
                .insert(channel.to_owned(), seq.clone());
            dirty = true;
        }
        if channel == startup_channel && self.last_sequence.as_ref() != Some(&seq) {
            self.last_sequence = Some(seq);
            dirty = true;
        }
        dirty
    }

    /// Records or increments `failed_apply` for `(version, digest, kind)`, resetting `count` to
    /// `1` whenever the target version, non-empty digest, or failure kind changes.
    pub fn record_apply_failure(
        &mut self,
        version: &str,
        digest: Option<&str>,
        kind: ApplyFailureKind,
    ) {
        let norm_digest = digest
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        match &mut self.failed_apply {
            Some(prev)
                if prev.version == version
                    && prev.kind == kind
                    && match (
                        prev.digest.as_deref().filter(|s| !s.is_empty()),
                        norm_digest.as_deref(),
                    ) {
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        _ => true,
                    } =>
            {
                prev.count = prev.count.saturating_add(1);
                if prev.digest.is_none() && norm_digest.is_some() {
                    prev.digest = norm_digest;
                }
            }
            slot => {
                *slot = Some(FailedApply {
                    version: version.to_owned(),
                    digest: norm_digest,
                    count: 1,
                    kind,
                });
            }
        }
    }

    /// Returns `true` when a failed-apply target `(failure_version, failure_digest)` already
    /// matches the currently running release.
    ///
    /// Same-version rebuilds (`failure_version == running_version`) whose non-empty digest differs
    /// from [`Self::installed_sha256_for`] return `false` so crashed same-version rebuilds stay
    /// quarantined.
    pub fn is_failure_already_running(
        &self,
        running_version: &str,
        failure_version: &str,
        failure_digest: Option<&str>,
    ) -> bool {
        if failure_version != running_version {
            return false;
        }
        let fd = failure_digest.map(str::trim).filter(|s| !s.is_empty());
        let inst = self
            .installed_sha256_for(running_version)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (fd, inst) {
            (Some(fd), Some(inst)) => fd.eq_ignore_ascii_case(inst),
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// Clears `failed_apply` when `current_version` (and installed digest, when both are known)
    /// matches the previously failed release, meaning that build succeeded on launch. Returns
    /// `true` if cleared.
    pub fn clear_failed_apply_if_succeeded(&mut self, current_version: &str) -> bool {
        if self.failed_apply.as_ref().is_some_and(|f| {
            self.is_failure_already_running(current_version, &f.version, f.digest.as_deref())
        }) {
            self.failed_apply = None;
            return true;
        }
        false
    }

    /// Clears obsolete `failed_apply` state when a new release is confirmed installed.
    /// Returns `true` if cleared.
    pub fn clear_failed_apply_on_install(&mut self) -> bool {
        self.failed_apply.take().is_some()
    }

    /// Returns `true` when `(version, digest)` is quarantined after a replacement crash.
    pub fn is_quarantined(&self, version: &str, digest: Option<&str>) -> bool {
        self.failed_apply
            .as_ref()
            .is_some_and(|f| f.is_quarantined(version, digest))
    }

    /// Returns `true` when `version` hit 2+ `MechanismBlocked` failures with an intact install.
    pub fn is_mechanism_blocked(&self, version: &str) -> bool {
        self.failed_apply
            .as_ref()
            .is_some_and(|f| f.is_mechanism_blocked(version))
    }
}

/// Persistence backend used by the updater service and platform engines.
pub trait UpdateStore: Send + Sync {
    fn load(&self) -> Result<StoreData, UpdateError>;
    fn save(&self, data: &StoreData) -> Result<(), UpdateError>;

    /// Atomically loads, mutates, and (when `f` returns `true`) persists [`StoreData`].
    ///
    /// Never overwrites persisted state if [`Self::load`] fails.
    fn modify(&self, f: &mut dyn FnMut(&mut StoreData) -> bool) -> Result<bool, UpdateError> {
        let mut data = self.load()?;
        if !f(&mut data) {
            return Ok(false);
        }
        self.save(&data)?;
        Ok(true)
    }

    fn read_ready(&self) -> Option<String> {
        self.load()
            .ok()
            .and_then(|d| d.ready_version)
            .filter(|v| !v.is_empty())
    }

    fn write_ready(&self, version: &str) -> Result<(), UpdateError> {
        self.modify(&mut |data| {
            data.ready_version = Some(version.to_owned());
            true
        })
        .map(|_| ())
    }

    fn clear_ready(&self) -> Result<(), UpdateError> {
        self.modify(&mut |data| data.ready_version.take().is_some())
            .map(|_| ())
    }

    /// Reads the persisted post-update quiet-period state, if supported by this store.
    fn read_quiet_state(&self) -> Result<Option<QuietState>, UpdateError> {
        Ok(None)
    }

    /// Persists the post-update quiet-period state, if supported by this store.
    fn write_quiet_state(&self, _state: &QuietState) -> Result<(), UpdateError> {
        Ok(())
    }
}

/// Thread-safe in-memory [`UpdateStore`] for tests and ephemeral hosts.
#[derive(Debug, Default)]
pub struct MemoryUpdateStore {
    data: Mutex<StoreData>,
    quiet: Mutex<Option<QuietState>>,
}

impl MemoryUpdateStore {
    pub fn new(initial: StoreData) -> Self {
        Self {
            data: Mutex::new(initial),
            quiet: Mutex::new(None),
        }
    }
}

impl UpdateStore for MemoryUpdateStore {
    fn load(&self) -> Result<StoreData, UpdateError> {
        self.data
            .lock()
            .map(|g| g.clone())
            .map_err(|_| UpdateError::io("memory update store lock poisoned"))
    }

    fn save(&self, data: &StoreData) -> Result<(), UpdateError> {
        let mut guard = self
            .data
            .lock()
            .map_err(|_| UpdateError::io("memory update store lock poisoned"))?;
        *guard = data.clone();
        Ok(())
    }

    fn modify(&self, f: &mut dyn FnMut(&mut StoreData) -> bool) -> Result<bool, UpdateError> {
        let mut guard = self
            .data
            .lock()
            .map_err(|_| UpdateError::io("memory update store lock poisoned"))?;
        Ok(f(&mut guard))
    }

    fn read_quiet_state(&self) -> Result<Option<QuietState>, UpdateError> {
        self.quiet
            .lock()
            .map(|g| g.clone())
            .map_err(|_| UpdateError::io("memory update store quiet lock poisoned"))
    }

    fn write_quiet_state(&self, state: &QuietState) -> Result<(), UpdateError> {
        let mut guard = self
            .quiet
            .lock()
            .map_err(|_| UpdateError::io("memory update store quiet lock poisoned"))?;
        *guard = Some(state.clone());
        Ok(())
    }
}

/// Atomic file-backed [`UpdateStore`] writing `0600` temp files with `sync_data` + `rename`,
/// serialized in-process by an internal lock so concurrent `modify` calls never lose updates.
#[derive(Clone, Debug)]
pub struct FileUpdateStore {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl FileUpdateStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let lock = shared_file_store_lock(&path);
        Self { path, lock }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_unlocked(&self) -> Result<StoreData, UpdateError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => crate::json::from_str(&text)
                .map_err(|e| UpdateError::format(format!("corrupt updater store JSON: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StoreData::default()),
            Err(e) => Err(UpdateError::io(format!(
                "reading updater store {}: {e}",
                self.path.display()
            ))),
        }
    }

    fn quiet_path(&self) -> PathBuf {
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("updater-store.json");
        self.path.with_file_name(format!("{name}.quiet.json"))
    }

    fn save_unlocked(&self, data: &StoreData) -> Result<(), UpdateError> {
        let bytes = crate::json::to_vec_pretty(data)
            .map_err(|e| UpdateError::format(format!("serializing updater store: {e}")))?;
        write_atomic_file(&self.path, &bytes)
    }
}

impl UpdateStore for FileUpdateStore {
    fn load(&self) -> Result<StoreData, UpdateError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| UpdateError::io("file update store lock poisoned"))?;
        self.load_unlocked()
    }

    fn save(&self, data: &StoreData) -> Result<(), UpdateError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| UpdateError::io("file update store lock poisoned"))?;
        self.save_unlocked(data)
    }

    fn modify(&self, f: &mut dyn FnMut(&mut StoreData) -> bool) -> Result<bool, UpdateError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| UpdateError::io("file update store lock poisoned"))?;
        let mut data = self.load_unlocked()?;
        if !f(&mut data) {
            return Ok(false);
        }
        self.save_unlocked(&data)?;
        Ok(true)
    }

    fn read_quiet_state(&self) -> Result<Option<QuietState>, UpdateError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| UpdateError::io("file update store lock poisoned"))?;
        let path = self.quiet_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => crate::json::from_str(&text)
                .map(Some)
                .map_err(|e| UpdateError::format(format!("corrupt updater quiet state JSON: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(UpdateError::io(format!(
                "reading updater quiet state {}: {e}",
                path.display()
            ))),
        }
    }

    fn write_quiet_state(&self, state: &QuietState) -> Result<(), UpdateError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| UpdateError::io("file update store lock poisoned"))?;
        let bytes = crate::json::to_vec_pretty(state)
            .map_err(|e| UpdateError::format(format!("serializing updater quiet state: {e}")))?;
        write_atomic_file(&self.quiet_path(), &bytes)
    }
}

fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<(), UpdateError> {
    use std::io::Write as _;

    let parent = path
        .parent()
        .ok_or_else(|| UpdateError::io("updater store path has no parent directory"))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| UpdateError::io(format!("creating store dir {}: {e}", parent.display())))?;

    let seq = STORE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}-{seq}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("updater-store.json"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);

    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }

    let mut file = opts.open(&tmp_path).map_err(|e| {
        UpdateError::io(format!(
            "opening temporary store file {}: {e}",
            tmp_path.display()
        ))
    })?;
    file.write_all(bytes)
        .map_err(|e| UpdateError::io(format!("writing temporary store file: {e}")))?;
    file.sync_data()
        .map_err(|e| UpdateError::io(format!("syncing temporary store file: {e}")))?;
    drop(file);

    std::fs::rename(&tmp_path, path).map_err(|e| {
        std::fs::remove_file(&tmp_path).ok();
        UpdateError::io(format!(
            "renaming updater store into {}: {e}",
            path.display()
        ))
    })?;
    Ok(())
}
