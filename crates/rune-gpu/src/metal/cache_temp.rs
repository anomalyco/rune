//! Private, unpredictable temporary directory backing for Metal `MTLBinaryArchive` files.
//!
//! Follows the same atomic `0o700` private-directory pattern as `PrivateStagingDir` and
//! `TempCaptureDir`: each archive gets a freshly created owner-only directory with 128 bits of
//! OS-seeded unpredictability so a pre-created `/tmp` symlink cannot redirect writes, truncations,
//! `MTLBinaryArchive::serializeToURL:error:`, or unlinks.

#![forbid(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const TEMP_DIR_PREFIX: &str = "rune-pipeline-cache";
const ARCHIVE_FILE_NAME: &str = "archive.metalar";
const MAX_TEMP_DIR_ATTEMPTS: usize = 64;

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_dir_name(pid: u32, attempt: usize) -> String {
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(&pid.to_le_bytes());
    hasher.update(&seq.to_le_bytes());
    hasher.update(&(attempt as u64).to_le_bytes());
    // `RandomState::new()` is seeded from OS entropy once per thread in thread-local state and
    // incremented by a counter per call; mixing two hashes with `pid`, `seq`, and `attempt` keeps
    // directory names unpredictable across shared `/tmp`.
    hasher.update(&RandomState::new().hash_one(seq).to_le_bytes());
    hasher.update(&RandomState::new().hash_one(attempt).to_le_bytes());
    let hex = hasher.finalize().to_hex();
    let suffix = &hex.as_str()[..32];
    format!("{TEMP_DIR_PREFIX}-{pid}-{suffix}")
}

/// Owned private temporary directory (`0o700` on Unix) containing one `.metalar` path,
/// removed automatically on `Drop`.
#[derive(Debug)]
pub(crate) struct TempArchive {
    dir: PathBuf,
    file: PathBuf,
}

impl TempArchive {
    /// Allocates a fresh owner-only temporary directory inside `std::env::temp_dir()`.
    pub(crate) fn new() -> io::Result<Self> {
        Self::new_in(&std::env::temp_dir())
    }

    /// Allocates a fresh owner-only temporary directory inside `base`.
    pub(crate) fn new_in(base: &Path) -> io::Result<Self> {
        let pid = std::process::id();
        Self::new_in_with(base, |attempt| next_dir_name(pid, attempt))
    }

    fn new_in_with(base: &Path, mut make_name: impl FnMut(usize) -> String) -> io::Result<Self> {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for attempt in 0..MAX_TEMP_DIR_ATTEMPTS {
            let dir = base.join(make_name(attempt));
            match builder.create(&dir) {
                Ok(()) => {
                    let file = dir.join(ARCHIVE_FILE_NAME);
                    return Ok(Self { dir, file });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to allocate a unique private temporary Metal pipeline cache directory",
        ))
    }

    /// Path to the `.metalar` archive file inside the private temporary directory.
    #[inline]
    pub(crate) fn path(&self) -> &Path {
        &self.file
    }

    /// Exclusively creates (`O_CREAT | O_EXCL`, mode `0o600` on Unix) and writes `bytes` to
    /// the `.metalar` file inside this private directory.
    pub(crate) fn write_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&self.file)?;
        file.write_all(bytes)
    }
}

impl Drop for TempArchive {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).ok();
    }
}

#[cfg(test)]
#[path = "cache_temp_tests.rs"]
mod tests;
