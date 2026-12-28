//! Crash-recovery JSON journal persisted atomically with mode `0600` inside the helper's
//! root-owned `0700` state directory (`/Library/Application Support/<helper_id>/journal.json`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use rune_json::{JsonSink, JsonWriter, Node};
use rune_update::privileged::HelperError;

use crate::state::FileId;

pub const JOURNAL_SCHEMA: u64 = 1;
pub const JOURNAL_FILE_NAME: &str = "journal.json";
pub const MAX_JOURNAL_BYTES: usize = 64 * 1024;

/// Durable phase written before each filesystem transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalPhase {
    Swapping,
    Swapped,
    Committing,
    RollingBack,
}

impl JournalPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Swapping => "swapping",
            Self::Swapped => "swapped",
            Self::Committing => "committing",
            Self::RollingBack => "rolling_back",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "swapping" => Some(Self::Swapping),
            "swapped" => Some(Self::Swapped),
            "committing" => Some(Self::Committing),
            "rolling_back" => Some(Self::RollingBack),
            _ => None,
        }
    }
}

/// Durable transaction journal record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub phase: JournalPhase,
    pub dest: PathBuf,
    pub old_version: String,
    pub new_version: String,
    pub stage_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub old_exe_id: FileId,
    pub new_exe_id: FileId,
    pub created_at: u64,
}

const EXPECTED_KEYS: &[&str] = &[
    "schema",
    "phase",
    "dest",
    "old_version",
    "new_version",
    "stage_dir",
    "backup_dir",
    "old_exe_dev",
    "old_exe_ino",
    "new_exe_dev",
    "new_exe_ino",
    "created_at",
];

impl Journal {
    /// Encodes the journal as compact UTF-8 JSON.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, HelperError> {
        let dest = self
            .dest
            .to_str()
            .ok_or_else(|| HelperError::io("journal dest path is not valid UTF-8"))?;
        let stage_dir = self
            .stage_dir
            .to_str()
            .ok_or_else(|| HelperError::io("journal stage_dir is not valid UTF-8"))?;
        let backup_dir = self
            .backup_dir
            .to_str()
            .ok_or_else(|| HelperError::io("journal backup_dir is not valid UTF-8"))?;

        let mut out = Vec::with_capacity(512);
        let mut w = JsonWriter::compact(&mut out as &mut dyn JsonSink);
        let map = |e: rune_json::JsonError| HelperError::io(e.to_string());
        w.begin_object().map_err(map)?;
        w.key("schema").and_then(|()| w.u64(JOURNAL_SCHEMA)).map_err(map)?;
        w.key("phase").and_then(|()| w.str(self.phase.as_str())).map_err(map)?;
        w.key("dest").and_then(|()| w.str(dest)).map_err(map)?;
        w.key("old_version").and_then(|()| w.str(&self.old_version)).map_err(map)?;
        w.key("new_version").and_then(|()| w.str(&self.new_version)).map_err(map)?;
        w.key("stage_dir").and_then(|()| w.str(stage_dir)).map_err(map)?;
        w.key("backup_dir").and_then(|()| w.str(backup_dir)).map_err(map)?;
        w.key("old_exe_dev").and_then(|()| w.u64(self.old_exe_id.dev)).map_err(map)?;
        w.key("old_exe_ino").and_then(|()| w.u64(self.old_exe_id.ino)).map_err(map)?;
        w.key("new_exe_dev").and_then(|()| w.u64(self.new_exe_id.dev)).map_err(map)?;
        w.key("new_exe_ino").and_then(|()| w.u64(self.new_exe_id.ino)).map_err(map)?;
        w.key("created_at").and_then(|()| w.u64(self.created_at)).map_err(map)?;
        w.end_object().map_err(map)?;
        w.finish().map_err(map)?;
        if out.len() > MAX_JOURNAL_BYTES {
            return Err(HelperError::io("encoded journal exceeds size limit"));
        }
        Ok(out)
    }

    /// Strictly parses a journal from UTF-8 JSON bytes, rejecting unknown/missing keys and
    /// mismatched schema versions.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, HelperError> {
        if bytes.len() > MAX_JOURNAL_BYTES {
            return Err(HelperError::io("journal exceeds 64 KiB limit"));
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| HelperError::io("journal is not valid UTF-8"))?;
        let doc = rune_json::parse(text).map_err(|e| HelperError::io(format!("journal JSON: {e}")))?;
        let iter = doc
            .root()
            .iter_object()
            .ok_or_else(|| HelperError::io("journal root is not a JSON object"))?;
        let mut fields: BTreeMap<&str, Node<'_>> = BTreeMap::new();
        for (k, v) in iter {
            if !EXPECTED_KEYS.contains(&k) {
                return Err(HelperError::io(format!("unexpected journal field '{k}'")));
            }
            if fields.insert(k, v).is_some() {
                return Err(HelperError::io(format!("duplicate journal field '{k}'")));
            }
        }
        let req_u64 = |k: &str| -> Result<u64, HelperError> {
            fields
                .get(k)
                .and_then(|n| n.as_u64())
                .ok_or_else(|| HelperError::io(format!("journal missing/invalid u64 '{k}'")))
        };
        let req_str = |k: &str| -> Result<String, HelperError> {
            let s = fields
                .get(k)
                .and_then(|n| n.as_str())
                .ok_or_else(|| HelperError::io(format!("journal missing/invalid string '{k}'")))?;
            if s.is_empty() || s.contains('\0') {
                return Err(HelperError::io(format!("journal invalid string '{k}'")));
            }
            Ok(s.to_owned())
        };
        let schema = req_u64("schema")?;
        if schema != JOURNAL_SCHEMA {
            return Err(HelperError::io(format!(
                "unsupported journal schema {schema}"
            )));
        }
        let phase_s = req_str("phase")?;
        let phase = JournalPhase::parse(&phase_s)
            .ok_or_else(|| HelperError::io(format!("unknown journal phase '{phase_s}'")))?;
        Ok(Self {
            phase,
            dest: PathBuf::from(req_str("dest")?),
            old_version: req_str("old_version")?,
            new_version: req_str("new_version")?,
            stage_dir: PathBuf::from(req_str("stage_dir")?),
            backup_dir: PathBuf::from(req_str("backup_dir")?),
            old_exe_id: FileId {
                dev: req_u64("old_exe_dev")?,
                ino: req_u64("old_exe_ino")?,
            },
            new_exe_id: FileId {
                dev: req_u64("new_exe_dev")?,
                ino: req_u64("new_exe_ino")?,
            },
            created_at: req_u64("created_at")?,
        })
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
mod io_unix {
    use std::ffi::CString;
    use std::fs::File;
    use std::io::{Read as _, Write as _};
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use rune_update::privileged::HelperError;

    use super::{JOURNAL_FILE_NAME, Journal, MAX_JOURNAL_BYTES};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    fn fsync_dir(dir: &Path) -> Result<(), HelperError> {
        let c_dir = CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| HelperError::io("state dir path contains NUL"))?;
        // SAFETY: `c_dir` is NUL-terminated; opened read-only without following symlinks.
        let raw = unsafe {
            libc::open(
                c_dir.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(HelperError::io(format!(
                "open state dir for fsync failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: `raw >= 0` is freshly opened and uniquely owned here.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `fd` is a live directory descriptor.
        if unsafe { libc::fsync(fd.as_raw_fd()) } != 0 {
            return Err(HelperError::io(format!(
                "fsync state dir failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }

    /// Atomically writes `journal` to `<state_dir>/journal.json` with mode `0600` (temp file +
    /// `fsync` + `rename` + parent-directory `fsync`).
    pub fn write_atomic(state_dir: &Path, journal: &Journal) -> Result<(), HelperError> {
        let bytes = journal.to_json_bytes()?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = state_dir.join(format!(".journal.tmp.{}.{seq}", std::process::id()));
        let final_path = state_dir.join(JOURNAL_FILE_NAME);
        let c_tmp = CString::new(tmp_path.as_os_str().as_bytes())
            .map_err(|_| HelperError::io("journal temp path contains NUL"))?;
        // SAFETY: `c_tmp` is NUL-terminated; `O_CREAT | O_EXCL | O_NOFOLLOW` prevents symlink and
        // clobber attacks, and mode `0o600` restricts access to the owner.
        let raw = unsafe {
            libc::open(
                c_tmp.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if raw < 0 {
            return Err(HelperError::io(format!(
                "create journal temp file failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        // SAFETY: `raw >= 0` is freshly created and uniquely owned here.
        let mut file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
        let write_res = (|| -> Result<(), HelperError> {
            file.write_all(&bytes)
                .map_err(|e| HelperError::io(format!("write journal failed: {e}")))?;
            file.sync_all()
                .map_err(|e| HelperError::io(format!("fsync journal failed: {e}")))?;
            drop(file);
            std::fs::rename(&tmp_path, &final_path)
                .map_err(|e| HelperError::io(format!("rename journal failed: {e}")))?;
            fsync_dir(state_dir)
        })();
        if write_res.is_err() {
            std::fs::remove_file(&tmp_path).ok();
        }
        write_res
    }

    /// Reads `<state_dir>/journal.json` if present, refusing symlinks, non-regular files,
    /// hardlinks (`st_nlink != 1`), and files larger than [`MAX_JOURNAL_BYTES`].
    pub fn read_optional(state_dir: &Path) -> Result<Option<Journal>, HelperError> {
        let path = state_dir.join(JOURNAL_FILE_NAME);
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| HelperError::io("journal path contains NUL"))?;
        // SAFETY: `c_path` is NUL-terminated; `O_NOFOLLOW | O_NONBLOCK` avoids symlinks/FIFOs.
        let raw = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENOENT) {
                return Ok(None);
            }
            return Err(HelperError::io(format!("open journal failed: {err}")));
        }
        // SAFETY: `raw >= 0` is freshly opened and uniquely owned here.
        let file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
        let meta = file
            .metadata()
            .map_err(|e| HelperError::io(format!("fstat journal failed: {e}")))?;
        if !meta.file_type().is_file() || meta.nlink() != 1 {
            return Err(HelperError::verification(
                "journal.json must be a regular file with nlink == 1",
            ));
        }
        if meta.len() > MAX_JOURNAL_BYTES as u64 {
            return Err(HelperError::io("journal.json exceeds 64 KiB limit"));
        }
        let mut buf = Vec::with_capacity(meta.len() as usize);
        file.take((MAX_JOURNAL_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| HelperError::io(format!("read journal failed: {e}")))?;
        Journal::from_json_bytes(&buf).map(Some)
    }

    /// Removes `<state_dir>/journal.json` (ignoring `ENOENT`) and `fsync`s `state_dir`.
    pub fn clear(state_dir: &Path) -> Result<(), HelperError> {
        let path = state_dir.join(JOURNAL_FILE_NAME);
        match std::fs::remove_file(&path) {
            Ok(()) => fsync_dir(state_dir),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(HelperError::io(format!("remove journal failed: {e}"))),
        }
    }
}

#[cfg(unix)]
pub use io_unix::{clear, read_optional, write_atomic};
