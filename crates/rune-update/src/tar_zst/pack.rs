//! Deterministic `.tar.zst` directory packer (`feature = "packaging"`).
//!
//! Walks the source directory in lexicographical order, normalizes timestamps (`mtime = 0`),
//! ownership (`uid = gid = 0`), and permissions (`0o755` dirs and executables, `0o644` non-executable files),
//! emits PAX `x` headers only when paths/links/sizes exceed POSIX `ustar` limits, and compresses
//! into a single Zstandard frame with `window_log <= MAX_WINDOW_LOG` (8 MiB).

#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
#[cfg(feature = "fast-diff")]
use std::num::NonZeroUsize;
use std::path::Path;

use super::symlink::SymlinkTracker;
use super::unpack::safe_component;
use super::{Error, MAX_WINDOW_LOG};

const PACK_IO_BUF_BYTES: usize = 64 * 1024;
const MAX_USTAR_OCTAL_SIZE: u64 = 0o77_777_777_777;
#[cfg(feature = "fast-diff")]
const MAX_PACK_WORKERS: usize = 8;

#[cfg(feature = "fast-diff")]
fn default_pack_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .min(MAX_PACK_WORKERS)
}

/// Options controlling deterministic `.tar.zst` archive creation.
#[derive(Clone, Debug)]
pub struct PackOptions<'a> {
    /// Optional single top-level directory prefix prepended to every archive entry.
    pub root_prefix: Option<&'a str>,
    /// Zstandard compression level (default `19`; lower levels like `3` are faster in tests).
    pub zstd_level: i32,
    /// Zstandard window log (clamped to `MAX_WINDOW_LOG = 23`).
    pub window_log: u32,
    /// Include symbolic links when walking `src_dir` (errors on symlink if `false`).
    pub symlinks: bool,
    /// Enforce portable component names on every OS while packing.
    pub portable_names: bool,
}

impl Default for PackOptions<'_> {
    fn default() -> Self {
        Self {
            root_prefix: None,
            zstd_level: 19,
            window_log: MAX_WINDOW_LOG,
            symlinks: true,
            portable_names: true,
        }
    }
}

/// Summary statistics returned by [`pack_dir`] and [`pack_dir_to_writer`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackStats {
    pub dirs: usize,
    pub files: usize,
    pub symlinks: usize,
    pub uncompressed_bytes: u64,
}

/// Deterministically packs `src_dir` into a `.tar.zst` file at `archive_path`.
pub fn pack_dir(
    src_dir: &Path,
    archive_path: &Path,
    opts: &PackOptions<'_>,
) -> Result<PackStats, Error> {
    pack_dir_with_threads(src_dir, archive_path, opts, None)
}

/// Deterministically packs `src_dir` into a `.tar.zst` file at `archive_path`, optionally
/// overriding the `zstdmt` worker count used under `feature = "fast-diff"`.
///
/// `None` uses available parallelism capped at `8`; `Some(n)` is clamped to `1..=8`. The thread
/// count only affects compression speed, never the output bytes. Ignored when `fast-diff` is
/// disabled (pure-Rust `rune-zstd` is single-threaded).
pub fn pack_dir_with_threads(
    src_dir: &Path,
    archive_path: &Path,
    opts: &PackOptions<'_>,
    zstd_threads: Option<u32>,
) -> Result<PackStats, Error> {
    if let Some(parent) = archive_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| Error::write("could not create archive parent dir", e))?;
    }
    let file =
        File::create(archive_path).map_err(|e| Error::write("could not create archive file", e))?;
    let mut writer = BufWriter::with_capacity(PACK_IO_BUF_BYTES, file);
    let stats = pack_dir_to_writer_inner(src_dir, &mut writer, opts, zstd_threads)?;
    writer
        .flush()
        .map_err(|e| Error::write("could not flush archive file", e))?;
    Ok(stats)
}

/// Deterministically packs `src_dir` into any [`Write`] sink as a `.tar.zst` stream.
pub fn pack_dir_to_writer<W: Write>(
    src_dir: &Path,
    writer: W,
    opts: &PackOptions<'_>,
) -> Result<PackStats, Error> {
    pack_dir_to_writer_with_threads(src_dir, writer, opts, None)
}

/// Deterministically packs `src_dir` into any [`Write`] sink as a `.tar.zst` stream, optionally
/// overriding the `zstdmt` worker count used under `feature = "fast-diff"` (clamped to `1..=8`).
///
/// The thread count only affects compression speed, never the output bytes.
pub fn pack_dir_to_writer_with_threads<W: Write>(
    src_dir: &Path,
    mut writer: W,
    opts: &PackOptions<'_>,
    zstd_threads: Option<u32>,
) -> Result<PackStats, Error> {
    pack_dir_to_writer_inner(src_dir, &mut writer, opts, zstd_threads)
}

#[inline(never)]
fn pack_dir_to_writer_inner(
    src_dir: &Path,
    writer: &mut dyn Write,
    opts: &PackOptions<'_>,
    zstd_threads: Option<u32>,
) -> Result<PackStats, Error> {
    let meta = fs::symlink_metadata(src_dir)
        .map_err(|e| Error::write("could not inspect pack source dir", e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(Error::format("pack source is not a real directory"));
    }
    if let Some(root) = opts.root_prefix
        && !safe_component(root, opts.portable_names)
    {
        return Err(Error::format(format!("invalid pack root prefix: {root:?}")));
    }

    // Never pass window_log == 0 to libzstd (which would allow level-default windows > 23,
    // such as 128 MiB at level 22, that pure-Rust `tar_zst::unpack` rejects).
    let wlog = if opts.window_log == 0 {
        rune_zstd::DEFAULT_WINDOW_LOG.min(MAX_WINDOW_LOG)
    } else {
        opts.window_log.min(MAX_WINDOW_LOG)
    };

    #[cfg(feature = "fast-diff")]
    let mut encoder = {
        let mut enc = zstd::stream::write::Encoder::new(writer, opts.zstd_level)
            .map_err(|e| Error::format(format!("could not create zstd encoder: {e}")))?;
        enc.window_log(wlog)
            .map_err(|e| Error::format(format!("could not set zstd window_log: {e}")))?;
        enc.include_checksum(true)
            .map_err(|e| Error::format(format!("could not enable zstd checksum: {e}")))?;
        // Always enable `zstdmt` clamped to `1..=MAX_PACK_WORKERS` (matching `delta::diff`) so
        // values > `i32::MAX` never wrap negative in `c_int` and silently drop to non-MT mode,
        // memory stays bounded, and output bytes are identical across all `--threads` / CPU counts.
        let workers = zstd_threads
            .unwrap_or_else(|| u32::try_from(default_pack_workers()).unwrap_or(1))
            .clamp(1, MAX_PACK_WORKERS as u32);
        enc.multithread(workers).map_err(|e| {
            Error::format(format!("could not enable {workers} zstd threads: {e}"))
        })?;
        enc
    };
    #[cfg(not(feature = "fast-diff"))]
    let mut encoder = {
        // `rune-zstd` is strictly single-threaded.
        let _ = zstd_threads;
        // Match libzstd's convention where level 0 selects the default level rather than raw/RLE.
        let level = if opts.zstd_level == 0 {
            rune_zstd::DEFAULT_LEVEL
        } else {
            opts.zstd_level
        };
        let mut enc = rune_zstd::Encoder::new(writer, level);
        enc.window_log(wlog)
            .map_err(|e| Error::format(format!("could not set zstd window_log: {e}")))?;
        enc.include_checksum(true)
            .map_err(|e| Error::format(format!("could not enable zstd checksum: {e}")))?;
        enc
    };

    let mut stats = PackStats::default();
    let mut io_buf = vec![0u8; PACK_IO_BUF_BYTES];
    let mut symlinks = SymlinkTracker::new();

    let base_prefix = if let Some(root) = opts.root_prefix {
        write_entry_header(&mut encoder, &format!("{root}/"), "", 0o755, 0, b'5')?;
        stats.dirs += 1;
        root.to_owned()
    } else {
        String::new()
    };

    walk_and_pack(
        src_dir,
        &base_prefix,
        opts,
        &mut symlinks,
        &mut encoder,
        &mut io_buf,
        &mut stats,
    )?;
    symlinks.validate_pack_chains(src_dir, opts.root_prefix)?;

    // Two 512-byte zero blocks mark POSIX tar EOF.
    let eof = [0u8; 1024];
    encoder
        .write_all(&eof)
        .map_err(|e| Error::write("could not write tar EOF blocks", e))?;
    let inner = encoder
        .finish()
        .map_err(|e| Error::write("could not finish zstd stream", e))?;
    inner
        .flush()
        .map_err(|e| Error::write("could not flush zstd stream", e))?;
    Ok(stats)
}

fn walk_and_pack(
    dir: &Path,
    prefix: &str,
    opts: &PackOptions<'_>,
    symlinks: &mut SymlinkTracker,
    out: &mut dyn Write,
    io_buf: &mut [u8],
    stats: &mut PackStats,
) -> Result<(), Error> {
    let mut entries: Vec<(String, fs::DirEntry)> = Vec::new();
    for item in fs::read_dir(dir).map_err(|e| Error::write("could not read source dir", e))? {
        let entry = item.map_err(|e| Error::write("could not list source dir", e))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err(Error::format(
                "source directory contains non-UTF-8 file name",
            ));
        };
        if !safe_component(name_str, opts.portable_names) {
            return Err(Error::format(format!(
                "source directory contains unsafe name {name_str:?}"
            )));
        }
        entries.push((name_str.to_owned(), entry));
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    for (name, entry) in entries {
        let full = entry.path();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs::symlink_metadata(&full)
            .map_err(|e| Error::write(format!("could not stat {}", full.display()), e))?;
        let rel_path = Path::new(&rel);
        if meta.file_type().is_symlink() {
            if !opts.symlinks {
                return Err(Error::format(format!(
                    "disallowed symlink while packing: {rel}"
                )));
            }
            let target = fs::read_link(&full).map_err(|e| {
                Error::write(format!("could not read symlink {}", full.display()), e)
            })?;
            let Some(target_str) = target.to_str() else {
                return Err(Error::format(format!("non-UTF-8 symlink target at {rel}")));
            };
            symlinks.record_for_pack(rel_path, target_str, opts.root_prefix)?;
            write_entry_header(out, &rel, target_str, 0o777, 0, b'2')?;
            stats.symlinks += 1;
        } else if meta.is_dir() {
            symlinks.check_not_under_symlink(rel_path)?;
            write_entry_header(out, &format!("{rel}/"), "", 0o755, 0, b'5')?;
            stats.dirs += 1;
            walk_and_pack(&full, &rel, opts, symlinks, out, io_buf, stats)?;
        } else if meta.is_file() {
            symlinks.check_not_under_symlink(rel_path)?;
            let size = meta.len();
            let mode = normalized_file_mode(&meta);
            write_entry_header(out, &rel, "", mode, size, b'0')?;
            stream_file(&full, size, out, io_buf)?;
            write_padding(out, size)?;
            stats.files += 1;
            stats.uncompressed_bytes = stats.uncompressed_bytes.saturating_add(size);
        } else {
            return Err(Error::format(format!(
                "unsupported special file while packing: {rel}"
            )));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn normalized_file_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    if meta.permissions().mode() & 0o111 != 0 {
        0o755
    } else {
        0o644
    }
}

#[cfg(not(unix))]
fn normalized_file_mode(_meta: &fs::Metadata) -> u32 {
    0o644
}

fn stream_file(
    path: &Path,
    expected_size: u64,
    out: &mut dyn Write,
    buf: &mut [u8],
) -> Result<(), Error> {
    let mut file = File::open(path)
        .map_err(|e| Error::write(format!("could not open {}", path.display()), e))?;
    let mut written = 0u64;
    loop {
        let n = match file.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(Error::write(
                    format!("could not read {}", path.display()),
                    e,
                ));
            }
        };
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| Error::format("file size overflow while packing"))?;
        out.write_all(&buf[..n])
            .map_err(|e| Error::write(format!("could not write {}", path.display()), e))?;
    }
    if written != expected_size {
        return Err(Error::format(format!(
            "file {} changed size while packing ({written} != {expected_size})",
            path.display()
        )));
    }
    Ok(())
}

fn write_padding(out: &mut dyn Write, size: u64) -> Result<(), Error> {
    let pad = ((512 - size % 512) % 512) as usize;
    if pad > 0 {
        let zeros = [0u8; 512];
        out.write_all(&zeros[..pad])
            .map_err(|e| Error::write("could not write tar padding", e))?;
    }
    Ok(())
}

fn split_ustar_path(path: &str) -> Option<(&str, &str)> {
    if path.len() <= 100 {
        return Some(("", path));
    }
    // Split on '/' so prefix <= 155 and name <= 100.
    let min_split = path.len().saturating_sub(100);
    for (idx, b) in path.bytes().enumerate() {
        if b == b'/' && idx >= min_split && idx > 0 && idx <= 155 {
            let prefix = &path[..idx];
            let name = &path[idx + 1..];
            if !name.is_empty() && name.len() <= 100 {
                return Some((prefix, name));
            }
        }
    }
    None
}

fn format_pax_record(key: &str, val: &str) -> String {
    let body = format!(" {key}={val}\n");
    let mut total = body.len() + 1;
    loop {
        let len_digits = total.to_string().len();
        let next = len_digits + body.len();
        if next == total {
            return format!("{total}{body}");
        }
        total = next;
    }
}

fn write_entry_header(
    out: &mut dyn Write,
    path: &str,
    linkpath: &str,
    mode: u32,
    size: u64,
    typeflag: u8,
) -> Result<(), Error> {
    let ustar_split = split_ustar_path(path);
    let need_pax_path = ustar_split.is_none();
    let need_pax_link = linkpath.len() > 100;
    let need_pax_size = size > MAX_USTAR_OCTAL_SIZE;

    if need_pax_path || need_pax_link || need_pax_size {
        let mut pax = String::new();
        if need_pax_path {
            pax.push_str(&format_pax_record("path", path));
        }
        if need_pax_link {
            pax.push_str(&format_pax_record("linkpath", linkpath));
        }
        if need_pax_size {
            pax.push_str(&format_pax_record("size", &size.to_string()));
        }
        let pax_bytes = pax.as_bytes();
        let pax_header =
            build_ustar_header("", "PaxHeader", "", 0o644, pax_bytes.len() as u64, b'x');
        out.write_all(&pax_header)
            .map_err(|e| Error::write("could not write PAX header", e))?;
        out.write_all(pax_bytes)
            .map_err(|e| Error::write("could not write PAX body", e))?;
        write_padding(out, pax_bytes.len() as u64)?;
    }

    let (prefix, name) = ustar_split.unwrap_or(("", "pax_long_name"));
    let link_field = if need_pax_link {
        "pax_long_link"
    } else {
        linkpath
    };
    let header_size = if need_pax_size { 0 } else { size };
    let header = build_ustar_header(prefix, name, link_field, mode, header_size, typeflag);
    out.write_all(&header)
        .map_err(|e| Error::write("could not write tar header", e))
}

fn build_ustar_header(
    prefix: &str,
    name: &str,
    linkpath: &str,
    mode: u32,
    size: u64,
    typeflag: u8,
) -> [u8; 512] {
    let mut h = [0u8; 512];
    let name_bytes = name.as_bytes();
    h[..name_bytes.len().min(100)].copy_from_slice(&name_bytes[..name_bytes.len().min(100)]);
    write_octal(&mut h[100..108], u64::from(mode));
    write_octal(&mut h[108..116], 0);
    write_octal(&mut h[116..124], 0);
    write_octal(&mut h[124..136], size);
    write_octal(&mut h[136..148], 0);
    h[148..156].fill(b' ');
    h[156] = typeflag;
    let link_bytes = linkpath.as_bytes();
    h[157..157 + link_bytes.len().min(100)]
        .copy_from_slice(&link_bytes[..link_bytes.len().min(100)]);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let prefix_bytes = prefix.as_bytes();
    h[345..345 + prefix_bytes.len().min(155)]
        .copy_from_slice(&prefix_bytes[..prefix_bytes.len().min(155)]);

    let checksum: u64 = h.iter().map(|&b| u64::from(b)).sum();
    let sum_str = format!("{checksum:06o}\0 ");
    h[148..156].copy_from_slice(sum_str.as_bytes());
    h
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let s = format!("{value:0width$o}");
    let bytes = s.as_bytes();
    let start = bytes.len().saturating_sub(width);
    let slice = &bytes[start..];
    field[..slice.len()].copy_from_slice(slice);
    field[width] = 0;
}
