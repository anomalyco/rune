//! Persistent updater state abstraction (`UpdateStore`) with atomic `FileUpdateStore` (`0600`
//! temp + `sync_data` + `rename`) and in-memory `MemoryUpdateStore`.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::model::UpdateError;
use crate::trust::SequenceState;

/// Metadata recording the release currently installed at the target path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledRelease {
    pub version: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
}

/// Persisted updater key-value state shared across launches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_bucket: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_release: Option<InstalledRelease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sequence: Option<SequenceState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_bundle: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_bundle: Option<serde_json::Value>,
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
}

/// Persistence backend used by the updater service and platform engines.
pub trait UpdateStore: Send + Sync {
    fn load(&self) -> Result<StoreData, UpdateError>;
    fn save(&self, data: &StoreData) -> Result<(), UpdateError>;

    fn read_ready(&self) -> Option<String> {
        self.load()
            .ok()
            .and_then(|d| d.ready_version)
            .filter(|v| !v.is_empty())
    }

    fn write_ready(&self, version: &str) -> Result<(), UpdateError> {
        let mut data = self.load()?;
        data.ready_version = Some(version.to_owned());
        self.save(&data)
    }

    fn clear_ready(&self) -> Result<(), UpdateError> {
        let mut data = self.load()?;
        data.ready_version = None;
        self.save(&data)
    }
}

/// Thread-safe in-memory [`UpdateStore`] for tests and ephemeral hosts.
#[derive(Debug, Default)]
pub struct MemoryUpdateStore {
    data: Mutex<StoreData>,
}

impl MemoryUpdateStore {
    pub fn new(initial: StoreData) -> Self {
        Self {
            data: Mutex::new(initial),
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
}

/// Atomic file-backed [`UpdateStore`] writing `0600` temp files with `sync_data` + `rename`.
#[derive(Clone, Debug)]
pub struct FileUpdateStore {
    path: PathBuf,
}

impl FileUpdateStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl UpdateStore for FileUpdateStore {
    fn load(&self) -> Result<StoreData, UpdateError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| UpdateError::format(format!("corrupt updater store JSON: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StoreData::default()),
            Err(e) => Err(UpdateError::io(format!(
                "reading updater store {}: {e}",
                self.path.display()
            ))),
        }
    }

    fn save(&self, data: &StoreData) -> Result<(), UpdateError> {
        use std::io::Write as _;

        let parent = self
            .path
            .parent()
            .ok_or_else(|| UpdateError::io("updater store path has no parent directory"))?;
        std::fs::create_dir_all(parent).map_err(|e| {
            UpdateError::io(format!("creating store dir {}: {e}", parent.display()))
        })?;

        let bytes = serde_json::to_vec_pretty(data)
            .map_err(|e| UpdateError::format(format!("serializing updater store: {e}")))?;

        let tmp_name = format!(
            ".{}.tmp.{}",
            self.path
                .file_name()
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
        file.write_all(&bytes)
            .map_err(|e| UpdateError::io(format!("writing temporary store file: {e}")))?;
        file.sync_data()
            .map_err(|e| UpdateError::io(format!("syncing temporary store file: {e}")))?;
        drop(file);

        std::fs::rename(&tmp_path, &self.path).map_err(|e| {
            std::fs::remove_file(&tmp_path).ok();
            UpdateError::io(format!(
                "renaming updater store into {}: {e}",
                self.path.display()
            ))
        })?;
        Ok(())
    }
}
