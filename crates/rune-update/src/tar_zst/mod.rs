//! Safe streaming `.tar.zst` archive unpacker (and deterministic packer under `feature = "packaging"`).
//!
//! Unpacks POSIX `ustar` / restricted PAX (`paxr`) plus GNU `L`/`K` long-name/link tar streams
//! wrapped in Zstandard (bounded to an 8 MiB window, `MAX_WINDOW_LOG = 23`). Refuses path
//! traversal, absolute and drive-relative paths, Windows reserved device names, NUL/control bytes,
//! backslashes, duplicate entries, hardlinks/FIFOs/devices, truncated streams, trailing garbage,
//! oversized payloads, mid-stream writes through earlier symlinks, and symlink chains or cycles
//! that escape the destination root.

#![forbid(unsafe_code)]

use std::fmt;
use std::io;

#[cfg(feature = "packaging")]
pub mod pack;
pub(crate) mod symlink;
pub mod unpack;

#[cfg(feature = "packaging")]
pub use pack::{
    PackOptions, PackStats, pack_dir, pack_dir_to_writer, pack_dir_to_writer_with_threads,
    pack_dir_with_threads,
};
pub use unpack::{
    Hooks, Policy, is_portable_component, is_zstd, unpack, unpack_file, unpack_file_with,
    unpack_reader_with, unpack_slice, unpack_with,
};

/// Zstandard frame magic number (little-endian `0xFD2FB528`).
pub const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// Largest Zstandard window permitted (`2^23 = 8 MiB`, matching `zstd -19`).
pub const MAX_WINDOW_LOG: u32 = 23;
pub const DEFAULT_MAX_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_ENTRIES: usize = 32_768;
pub(crate) const MAX_EXTENDED_HEADER_BYTES: u64 = 64 * 1024;
pub(crate) const MAX_TRAILER_BYTES: usize = 64 * 1024;
pub(crate) const DEFAULT_IO_BUF_BYTES: usize = 256 * 1024;
pub(crate) const STREAM_IN_BUF_BYTES: usize = 128 * 1024;

/// Thin-boxed failure returned by `.tar.zst` unpacking and packing operations.
#[derive(Debug)]
pub struct Error(Box<ErrorKind>);

/// Failure classification carried inside [`Error`].
#[derive(Debug)]
pub enum ErrorKind {
    /// Archive syntax, checksum, path confinement, policy limit, duplicate entry, or decompression error.
    Format(Box<str>),
    /// Filesystem I/O failure opening the archive, inspecting `dest`, or writing entries.
    Write {
        context: Box<str>,
        source: io::Error,
    },
    /// Allocation failure initializing zstd, reserving a copy buffer, or decompressing.
    Memory(Box<str>),
}

impl Error {
    #[cold]
    #[inline(never)]
    pub fn format(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(ErrorKind::Format(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn write(context: impl Into<Box<str>>, source: io::Error) -> Self {
        Self(Box::new(ErrorKind::Write {
            context: context.into(),
            source,
        }))
    }

    #[cold]
    #[inline(never)]
    pub fn memory(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(ErrorKind::Memory(msg.into())))
    }

    #[inline]
    pub fn kind(&self) -> &ErrorKind {
        &self.0
    }

    #[inline]
    pub fn into_kind(self) -> ErrorKind {
        *self.0
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            ErrorKind::Format(msg) | ErrorKind::Memory(msg) => f.write_str(msg),
            ErrorKind::Write { context, source } => write!(f, "{context}: {source}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self.kind() {
            ErrorKind::Write { source, .. } => Some(source),
            ErrorKind::Format(_) | ErrorKind::Memory(_) => None,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Error>() == 8);
    assert!(std::mem::size_of::<Result<(), Error>>() == 8);
};
