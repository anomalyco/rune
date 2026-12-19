//! Bounded 2 MiB `PageCache`, seeking `PagedBaseReader`, and 16 KiB dirty sub-block CoW writer.

#![forbid(unsafe_code)]

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

#[cfg(unix)]
use crate::crypto::{DigestProvider, finish_sha256};

#[cfg(unix)]
use super::format;

/// Size of each direct-mapped cache page in [`PageCache`] (8 KiB).
pub const CACHE_PAGE_SIZE: usize = 8 * 1024;
/// Number of direct-mapped slots in [`PageCache`] (256 slots = 2 MiB total).
pub const CACHE_SLOTS: usize = 256;
/// Exact byte ceiling of [`PageCache`] (`2 MiB`).
pub const PAGE_CACHE_BYTES: usize = CACHE_PAGE_SIZE * CACHE_SLOTS;
/// Sub-block granularity for dirty `pwrite` updates onto a CoW-cloned target file (16 KiB).
pub const DIRTY_BLOCK_BYTES: usize = 16 * 1024;

const _: () = {
    assert!(CACHE_SLOTS.is_power_of_two());
    assert!(PAGE_CACHE_BYTES == 2 * 1024 * 1024);
};

/// Optional OS-level copy-on-write file clone hook (e.g. `fclonefileat` on APFS or `FICLONE` on Linux).
///
/// Given an open regular source file, a non-existent destination path whose parent directory
/// already exists, and normalized file permissions (`format::safe_file_mode`), returns:
/// - `Ok(Some(file))`: cloned and opened read-write at `dst`, with normalized mode.
/// - `Ok(None)`: copy-on-write cloning is unsupported (`EOPNOTSUPP`); the applier latches cloning
///   off for the rest of the patch in one shot and falls back to buffered writes.
/// - `Err(err)`: a hard I/O error (`AlreadyExists`, `ENOSPC`, `EIO`, etc.).
pub type CloneFileFn<'a> = &'a dyn Fn(&File, &Path, u32) -> io::Result<Option<File>>;

/// Reusable 2 MiB direct-mapped page cache shared across all `Entry::Patch` operations in a
/// single `apply_patch` run so client memory stays strictly O(1).
pub(crate) struct PageCache {
    tags: [u64; CACHE_SLOTS],
    lens: [usize; CACHE_SLOTS],
    data: Vec<u8>,
}

impl PageCache {
    pub(crate) fn new() -> Self {
        Self {
            tags: [u64::MAX; CACHE_SLOTS],
            lens: [0; CACHE_SLOTS],
            data: vec![0u8; PAGE_CACHE_BYTES],
        }
    }

    pub(crate) fn reset(&mut self) {
        self.tags.fill(u64::MAX);
        self.lens.fill(0);
    }

    #[cfg(all(test, feature = "diff"))]
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.data.len()
    }
}

#[cfg(unix)]
pub(crate) fn read_at_exact_or_eof(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read_at(&mut buf[filled..], offset + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Seeking reader backed by [`PageCache`] for `rune_patch::Reader`'s random reads over the base file.
pub(crate) struct PagedBaseReader<'a> {
    #[cfg(unix)]
    file: &'a File,
    #[cfg(not(unix))]
    file: File,
    len: u64,
    pos: u64,
    #[cfg(not(unix))]
    file_pos: u64,
    cache: &'a mut PageCache,
}

impl<'a> PagedBaseReader<'a> {
    #[cfg(unix)]
    pub(crate) fn new(file: &'a File, len: u64, cache: &'a mut PageCache) -> Self {
        cache.reset();
        Self {
            file,
            len,
            pos: 0,
            cache,
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn new(file: File, len: u64, cache: &'a mut PageCache) -> Self {
        cache.reset();
        Self {
            file,
            len,
            pos: 0,
            file_pos: 0,
            cache,
        }
    }

    fn load_page(&mut self, page: u64) -> io::Result<usize> {
        let slot = (page as usize) & (CACHE_SLOTS - 1);
        if self.cache.tags[slot] == page {
            return Ok(slot);
        }
        let offset = page * CACHE_PAGE_SIZE as u64;
        let start = slot * CACHE_PAGE_SIZE;
        #[cfg(unix)]
        let filled = read_at_exact_or_eof(
            self.file,
            &mut self.cache.data[start..start + CACHE_PAGE_SIZE],
            offset,
        )?;
        #[cfg(not(unix))]
        let filled = {
            if self.file_pos != offset {
                self.file.seek(SeekFrom::Start(offset))?;
                self.file_pos = offset;
            }
            let mut filled = 0usize;
            while filled < CACHE_PAGE_SIZE {
                match self
                    .file
                    .read(&mut self.cache.data[start + filled..start + CACHE_PAGE_SIZE])
                {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            self.file_pos = offset + filled as u64;
            filled
        };
        self.cache.tags[slot] = page;
        self.cache.lens[slot] = filled;
        Ok(slot)
    }
}

impl Read for PagedBaseReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let remaining = self.len.saturating_sub(self.pos);
        let page = self.pos / CACHE_PAGE_SIZE as u64;
        let within = (self.pos % CACHE_PAGE_SIZE as u64) as usize;
        let slot = self.load_page(page)?;
        let avail = (self.cache.lens[slot].saturating_sub(within) as u64).min(remaining) as usize;
        if avail == 0 {
            return Ok(0);
        }
        let n = avail.min(buf.len());
        let start = slot * CACHE_PAGE_SIZE + within;
        buf[..n].copy_from_slice(&self.cache.data[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for PagedBaseReader<'_> {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let next = match style {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        let Some(pos) = next else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of base file",
            ));
        };
        self.pos = pos;
        Ok(pos)
    }
}

/// Counts reconstructed bundle bytes written so far for `ApplyHooks::on_progress`.
pub(crate) struct Tally<'p> {
    pub(crate) done: u64,
    pub(crate) total: u64,
    pub(crate) progress: Option<&'p mut dyn FnMut(u64, u64)>,
}

impl Tally<'_> {
    pub(crate) fn add(&mut self, n: u64) {
        self.done = self.done.saturating_add(n);
        if let Some(progress) = self.progress.as_deref_mut() {
            progress(self.done.min(self.total), self.total);
        }
    }
}

#[cold]
#[inline(never)]
pub(crate) fn failed(args: fmt::Arguments<'_>) -> String {
    fmt::format(args)
}

#[cold]
#[inline(never)]
pub(crate) fn io_failed(path: &str, op: &str, e: io::Error) -> String {
    format!("{path}: {op} failed: {e}")
}

#[cfg(unix)]
fn read_full_window(reader: &mut impl Read, buf: &mut [u8], path: &str) -> Result<usize, String> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_failed(path, "read", e)),
        }
    }
    Ok(filled)
}

/// Streams reconstructed bytes from `patcher`, writing only 16 KiB sub-blocks that differ from
/// `old_file` onto the CoW-cloned `dst_file` via coalesced `pwrite` (`write_all_at`).
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_hash_patch_cow(
    patcher: &mut impl Read,
    old_file: &File,
    actual_base_len: u64,
    dst_file: &File,
    max_bytes: u64,
    path: &str,
    out_buf: &mut [u8],
    base_buf: &mut Vec<u8>,
    tally: &mut Tally<'_>,
    digest: &dyn DigestProvider,
) -> Result<(u64, String, u64, u64), String> {
    use std::os::unix::fs::FileExt as _;

    if base_buf.len() < out_buf.len() {
        base_buf.resize(out_buf.len(), 0);
    }
    let mut hasher = digest
        .sha256()
        .map_err(|e| failed(format_args!("{path}: {e}")))?;
    let mut chunk_offset = 0u64;
    let mut cow_reused = 0u64;
    let mut dirty_written = 0u64;

    loop {
        let filled = read_full_window(patcher, out_buf, path)?;
        if filled == 0 {
            break;
        }
        let next_offset = chunk_offset
            .checked_add(filled as u64)
            .ok_or_else(|| format!("{path}: output size overflow"))?;
        if next_offset > max_bytes {
            return Err(failed(format_args!(
                "{path}: output exceeded expected {max_bytes} bytes"
            )));
        }
        hasher.update(&out_buf[..filled]);

        let overlap = actual_base_len
            .saturating_sub(chunk_offset)
            .min(filled as u64) as usize;
        let base_avail = if overlap > 0 {
            read_at_exact_or_eof(old_file, &mut base_buf[..overlap], chunk_offset)
                .map_err(|e| io_failed(path, "base read", e))?
        } else {
            0
        };

        let mut dirty_start: Option<usize> = None;
        let mut sub_start = 0usize;
        while sub_start < filled {
            let sub_end = (sub_start + DIRTY_BLOCK_BYTES).min(filled);
            let clean = sub_end <= base_avail
                && out_buf[sub_start..sub_end] == base_buf[sub_start..sub_end];
            if clean {
                if let Some(run_start) = dirty_start.take() {
                    dst_file
                        .write_all_at(
                            &out_buf[run_start..sub_start],
                            chunk_offset + run_start as u64,
                        )
                        .map_err(|e| io_failed(path, "write", e))?;
                    dirty_written += (sub_start - run_start) as u64;
                }
                cow_reused += (sub_end - sub_start) as u64;
            } else if dirty_start.is_none() {
                dirty_start = Some(sub_start);
            }
            sub_start = sub_end;
        }
        if let Some(run_start) = dirty_start {
            dst_file
                .write_all_at(&out_buf[run_start..filled], chunk_offset + run_start as u64)
                .map_err(|e| io_failed(path, "write", e))?;
            dirty_written += (filled - run_start) as u64;
        }

        chunk_offset = next_offset;
        tally.add(filled as u64);
    }

    let sum = finish_sha256(hasher).map_err(|e| failed(format_args!("{path}: {e}")))?;
    Ok((
        chunk_offset,
        format::hex_encode(&sum),
        cow_reused,
        dirty_written,
    ))
}
