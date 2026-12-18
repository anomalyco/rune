//! Bundle-level binary delta generator supporting both `rnpatch-v1` and `ocpatch-v1`.
//!
//! Walks `old_dir` and `new_dir` deterministically, classifies every entry as `Copy`, `Patch`
//! (`rune-patch`, or `bidiff` with `fast-diff`, plus Gear-anchor `>= 1 MiB` shift-skip), `Replace`, or `Symlink`, compresses all
//! payloads in one Zstd frame, and writes the final self-verifying patch file.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

#[cfg(not(unix))]
use super::format::DEFAULT_FILE_MODE;
use super::format::{self, DIFF_WINDOW_LOG, Entry, PatchManifest};
use crate::model::PatchFormat;

#[cfg(feature = "fast-diff")]
type DiffParams = bidiff::DiffParams;
#[cfg(not(feature = "fast-diff"))]
type DiffParams = rune_patch::DiffParams;

const IO_BUF_BYTES: usize = 64 * 1024;
const DEFAULT_ZSTD_LEVEL: i32 = 19;
const DEFAULT_MIN_PATCH_BYTES: u64 = 4096;
const DEFAULT_SCAN_CHUNK_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct DiffOptions {
    pub format: PatchFormat,
    pub zstd_level: i32,
    pub zstd_threads: Option<u32>,
    pub sort_partitions: usize,
    pub scan_chunk_size: Option<usize>,
    pub min_patch_bytes: u64,
    pub from_sha256: Option<String>,
    pub to_sha256: Option<String>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            format: PatchFormat::RunePatchV1,
            zstd_level: DEFAULT_ZSTD_LEVEL,
            zstd_threads: None,
            sort_partitions: 1,
            scan_chunk_size: Some(DEFAULT_SCAN_CHUNK_BYTES),
            min_patch_bytes: DEFAULT_MIN_PATCH_BYTES,
            from_sha256: None,
            to_sha256: None,
        }
    }
}

impl DiffOptions {
    /// Returns diff options configured for the legacy `ocpatch-v1` (`OCPTCH01`) wire format.
    pub fn ocpatch_v1() -> Self {
        Self {
            format: PatchFormat::OcPatchV1,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffStats {
    pub copied_files: usize,
    pub patched_files: usize,
    pub replaced_files: usize,
    pub symlinks: usize,
    pub raw_payload_bytes: u64,
    pub patch_file_bytes: u64,
    pub patch_sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReheaderStats {
    pub patch_file_bytes: u64,
    pub patch_sha256: String,
}

/// Rewrites `from_sha256` and `to_sha256` in an existing `rnpatch-v1` or `ocpatch-v1` patch header
/// without decompressing or recompressing the Zstd payload stream, preserving its wire format.
pub fn reheader_patch(
    in_path: &Path,
    out_path: &Path,
    from_sha256: String,
    to_sha256: String,
) -> Result<ReheaderStats, String> {
    format::validate_sha256(&from_sha256, "from_sha256")?;
    format::validate_sha256(&to_sha256, "to_sha256")?;
    if let (Ok(cin), Ok(cout)) = (fs::canonicalize(in_path), fs::canonicalize(out_path))
        && cin == cout
    {
        return Err("reheader input and output paths must differ".to_owned());
    }
    let in_file =
        File::open(in_path).map_err(|e| format!("could not open {}: {e}", in_path.display()))?;
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, in_file);
    let (wire_format, mut manifest) = format::read_header_with_format(&mut reader)?;
    manifest.from_sha256 = Some(from_sha256);
    manifest.to_sha256 = Some(to_sha256);
    let manifest_bytes = encode_manifest(&manifest, wire_format)?;
    let parent = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("could not create output dir: {e}"))?;
    let tmp_name = format!(
        ".{}.reheader-{}.tmp",
        out_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("patch"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let moved = write_patch_archive(&tmp_path, wire_format, &manifest_bytes, &mut reader)
        .and_then(|copied| {
            if copied == 0 {
                Err("reheader input has empty zstd payload".to_owned())
            } else {
                Ok(())
            }
        })
        .and_then(|()| {
            fs::rename(&tmp_path, out_path).map_err(|err| {
                format!(
                    "could not move reheadered patch into {}: {err}",
                    out_path.display()
                )
            })
        });
    if let Err(err) = moved {
        fs::remove_file(&tmp_path).ok();
        return Err(err);
    }
    let (patch_file_bytes, patch_sha256) = format::sha256_file(out_path)?;
    Ok(ReheaderStats {
        patch_file_bytes,
        patch_sha256,
    })
}

fn encode_manifest(manifest: &PatchManifest, wire_format: PatchFormat) -> Result<Vec<u8>, String> {
    format::validate_manifest_for(manifest, wire_format)?;
    let bytes =
        crate::json::to_vec(manifest).map_err(|e| format!("manifest serialize failed: {e}"))?;
    if bytes.len() > format::MAX_MANIFEST_BYTES {
        return Err(format!(
            "manifest exceeds {} bytes",
            format::MAX_MANIFEST_BYTES
        ));
    }
    Ok(bytes)
}

fn write_patch_archive(
    out_path: &Path,
    wire_format: PatchFormat,
    manifest_bytes: &[u8],
    payload: &mut impl Read,
) -> Result<u64, String> {
    let manifest_len = u32::try_from(manifest_bytes.len())
        .map_err(|_| "manifest exceeds u32::MAX bytes".to_owned())?;
    let out_file = File::create(out_path)
        .map_err(|e| format!("could not create {}: {e}", out_path.display()))?;
    let mut out = BufWriter::with_capacity(IO_BUF_BYTES, out_file);
    out.write_all(wire_format.magic())
        .map_err(|e| format!("write magic failed: {e}"))?;
    out.write_all(&manifest_len.to_le_bytes())
        .map_err(|e| format!("write manifest len failed: {e}"))?;
    out.write_all(manifest_bytes)
        .map_err(|e| format!("write manifest failed: {e}"))?;
    let copied = io::copy(payload, &mut out).map_err(|e| format!("copy payload failed: {e}"))?;
    out.flush()
        .map_err(|e| format!("flush output failed: {e}"))?;
    Ok(copied)
}

fn copy_entry(rel: &str, source: String, new_file: &ScannedFile) -> Entry {
    Entry::Copy {
        path: rel.to_owned(),
        source,
        size: new_file.size,
        sha256: new_file.sha256.clone(),
        mode: new_file.mode,
    }
}

fn add_payload_bytes(total: &mut u64, delta: u64) -> Result<(), String> {
    *total = total
        .checked_add(delta)
        .ok_or_else(|| "raw payload byte overflow".to_owned())?;
    Ok(())
}

struct ScannedFile {
    full: PathBuf,
    size: u64,
    sha256: String,
    mode: u32,
}

enum ScannedEntry {
    File(ScannedFile),
    Symlink(String),
}

struct ScannedTree {
    dirs: Vec<String>,
    entries: BTreeMap<String, ScannedEntry>,
}

pub fn create_patch(
    old_dir: &Path,
    new_dir: &Path,
    out_path: &Path,
    opts: &DiffOptions,
) -> Result<DiffStats, String> {
    for (sha, label) in [
        (&opts.from_sha256, "from_sha256"),
        (&opts.to_sha256, "to_sha256"),
    ] {
        if let Some(sha) = sha {
            format::validate_sha256(sha, label)?;
        }
    }
    let diff_params = DiffParams::new(opts.sort_partitions, opts.scan_chunk_size)
        .map_err(|e| format!("invalid bidiff params: {e}"))?;
    let old_tree = scan_tree(old_dir)?;
    let new_tree = scan_tree(new_dir)?;
    let mut old_by_path: BTreeMap<&str, &ScannedFile> = BTreeMap::new();
    let mut old_by_sha: BTreeMap<&str, &str> = BTreeMap::new();
    for (rel, entry) in &old_tree.entries {
        if let ScannedEntry::File(f) = entry {
            old_by_path.insert(rel.as_str(), f);
            old_by_sha.entry(f.sha256.as_str()).or_insert(rel.as_str());
        }
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("could not create output dir: {e}"))?;
    }

    let tmp_payload = out_path.with_extension(format!("payload-{}.tmp", std::process::id()));
    let result = build_patch_files(
        &old_by_path,
        &old_by_sha,
        &new_tree,
        &diff_params,
        opts,
        &tmp_payload,
        out_path,
    );
    fs::remove_file(&tmp_payload).ok();
    result
}

#[allow(clippy::too_many_arguments)]
fn build_patch_files(
    old_by_path: &BTreeMap<&str, &ScannedFile>,
    old_by_sha: &BTreeMap<&str, &str>,
    new_tree: &ScannedTree,
    diff_params: &DiffParams,
    opts: &DiffOptions,
    tmp_payload: &Path,
    out_path: &Path,
) -> Result<DiffStats, String> {
    let payload_file =
        File::create(tmp_payload).map_err(|e| format!("could not create temp payload: {e}"))?;
    #[cfg(feature = "fast-diff")]
    let mut encoder = {
        let mut enc = zstd::stream::write::Encoder::new(
            BufWriter::with_capacity(IO_BUF_BYTES, payload_file),
            opts.zstd_level,
        )
        .map_err(|e| format!("could not create zstd encoder: {e}"))?;
        enc.window_log(DIFF_WINDOW_LOG)
            .map_err(|e| format!("could not set zstd window_log: {e}"))?;
        enc.include_checksum(true)
            .map_err(|e| format!("could not enable zstd checksum: {e}"))?;
        match opts.zstd_threads {
            Some(workers) if workers > 1 => enc
                .multithread(workers)
                .map_err(|e| format!("could not enable {workers} zstd threads: {e}"))?,
            Some(_) => {}
            None => {
                let workers = std::thread::available_parallelism()
                    .map(|n| u32::try_from(n.get().min(8)).unwrap_or(1))
                    .unwrap_or(1);
                if workers > 1 {
                    enc.multithread(workers).ok();
                }
            }
        }
        enc
    };
    #[cfg(not(feature = "fast-diff"))]
    let mut encoder = {
        // Match libzstd's convention where level 0 selects the default level rather than raw/RLE.
        let level = if opts.zstd_level == 0 {
            rune_zstd::DEFAULT_LEVEL
        } else {
            opts.zstd_level
        };
        let mut enc =
            rune_zstd::Encoder::new(BufWriter::with_capacity(IO_BUF_BYTES, payload_file), level);
        enc.window_log(DIFF_WINDOW_LOG)
            .map_err(|e| format!("could not set zstd window_log: {e}"))?;
        // `rune-zstd` is strictly single-threaded; retain `DiffOptions::zstd_threads` for API
        // compatibility without enabling multi-threaded libzstd (`zstdmt`).
        let _ = opts.zstd_threads;
        enc
    };

    let mut entries = Vec::with_capacity(new_tree.entries.len());
    let mut stats = DiffStats::default();
    let mut io_buf = vec![0u8; IO_BUF_BYTES];

    for (rel, scanned) in &new_tree.entries {
        match scanned {
            ScannedEntry::Symlink(target) => {
                format::validate_symlink_syntax(rel, target)?;
                entries.push(Entry::Symlink {
                    path: rel.clone(),
                    target: target.clone(),
                });
                stats.symlinks += 1;
            }
            ScannedEntry::File(new_file) => {
                let copy_source = old_by_path
                    .get(rel.as_str())
                    .filter(|old_same| old_same.sha256 == new_file.sha256)
                    .map(|_| rel.clone())
                    .or_else(|| {
                        old_by_sha
                            .get(new_file.sha256.as_str())
                            .map(|&r| r.to_owned())
                    });
                if let Some(source) = copy_source {
                    entries.push(copy_entry(rel, source, new_file));
                    stats.copied_files += 1;
                    continue;
                }
                if let Some(old_same) = old_by_path.get(rel.as_str())
                    && new_file.size >= opts.min_patch_bytes
                    && old_same.size >= opts.min_patch_bytes
                {
                    let old_bytes = fs::read(&old_same.full)
                        .map_err(|e| format!("could not read {}: {e}", old_same.full.display()))?;
                    let new_bytes = fs::read(&new_file.full)
                        .map_err(|e| format!("could not read {}: {e}", new_file.full.display()))?;
                    let mut raw_patch = Vec::with_capacity(new_bytes.len().saturating_add(4096));
                    super::gear::diff_file_bytes(
                        &old_bytes,
                        &new_bytes,
                        &mut raw_patch,
                        diff_params,
                    )
                    .map_err(|e| format!("bidiff failed for {rel}: {e}"))?;
                    let payload_size = raw_patch.len() as u64;
                    if patch_is_worthwhile(&raw_patch, new_file.size) {
                        encoder
                            .write_all(&raw_patch)
                            .map_err(|e| format!("zstd write failed for {rel}: {e}"))?;
                        let (base_size, base_sha256) = (old_same.size, old_same.sha256.clone());
                        entries.push(Entry::Patch {
                            path: rel.clone(),
                            source: rel.clone(),
                            base_size,
                            base_sha256,
                            size: new_file.size,
                            sha256: new_file.sha256.clone(),
                            payload_size,
                            mode: new_file.mode,
                        });
                        stats.patched_files += 1;
                        add_payload_bytes(&mut stats.raw_payload_bytes, payload_size)?;
                        continue;
                    }
                }
                stream_file_exact(&new_file.full, new_file.size, &mut encoder, &mut io_buf)?;
                entries.push(Entry::Replace {
                    path: rel.clone(),
                    size: new_file.size,
                    sha256: new_file.sha256.clone(),
                    mode: new_file.mode,
                });
                stats.replaced_files += 1;
                add_payload_bytes(&mut stats.raw_payload_bytes, new_file.size)?;
            }
        }
    }

    let mut payload_writer = encoder
        .finish()
        .map_err(|e| format!("zstd finish failed: {e}"))?;
    payload_writer
        .flush()
        .map_err(|e| format!("temp payload flush failed: {e}"))?;
    drop(payload_writer);
    let manifest = PatchManifest {
        format: opts.format.as_str().to_owned(),
        from_sha256: opts.from_sha256.clone(),
        to_sha256: opts.to_sha256.clone(),
        dirs: new_tree.dirs.clone(),
        entries,
    };
    let manifest_bytes = encode_manifest(&manifest, opts.format)?;
    let payload = File::open(tmp_payload).map_err(|e| format!("open temp payload failed: {e}"))?;
    write_patch_archive(
        out_path,
        opts.format,
        &manifest_bytes,
        &mut BufReader::with_capacity(IO_BUF_BYTES, payload),
    )?;
    let (patch_bytes, patch_sha) = format::sha256_file_with_buf(out_path, &mut io_buf)?;
    stats.patch_file_bytes = patch_bytes;
    stats.patch_sha256 = patch_sha;
    Ok(stats)
}

fn patch_is_worthwhile(raw_patch: &[u8], new_size: u64) -> bool {
    let payload_size = raw_patch.len() as u64;
    if payload_size == 0 || payload_size > format::max_patch_payload_bytes(new_size) {
        return false;
    }
    if payload_size < new_size {
        return true;
    }
    let zeros = raw_patch.iter().filter(|&&b| b == 0).count();
    zeros.saturating_mul(100) >= raw_patch.len().saturating_mul(15)
}

fn stream_file_exact(
    path: &Path,
    expected_size: u64,
    dst: &mut impl Write,
    buf: &mut [u8],
) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut written = 0u64;
    loop {
        let n = match file.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read {}: {e}", path.display())),
        };
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| format!("size overflow streaming {}", path.display()))?;
        dst.write_all(&buf[..n])
            .map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    if written != expected_size {
        return Err(format!(
            "{} changed on disk during diff ({written} != {expected_size})",
            path.display()
        ));
    }
    Ok(())
}

fn scan_tree(root: &Path) -> Result<ScannedTree, String> {
    let meta =
        fs::metadata(root).map_err(|e| format!("could not inspect {}: {e}", root.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }
    let mut dirs = Vec::new();
    let mut entries = BTreeMap::new();
    let mut hash_buf = vec![0u8; IO_BUF_BYTES];
    walk_dir(root, "", &mut dirs, &mut entries, &mut hash_buf)?;
    dirs.sort_unstable();
    Ok(ScannedTree { dirs, entries })
}

fn walk_dir(
    current: &Path,
    prefix: &str,
    dirs: &mut Vec<String>,
    entries: &mut BTreeMap<String, ScannedEntry>,
    hash_buf: &mut [u8],
) -> Result<(), String> {
    let mut children: Vec<(std::ffi::OsString, fs::DirEntry)> = fs::read_dir(current)
        .map_err(|e| format!("could not read dir {}: {e}", current.display()))?
        .map(|entry| entry.map(|e| (e.file_name(), e)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("could not list {}: {e}", current.display()))?;
    children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (name, child) in children {
        let Some(name_str) = name.to_str() else {
            return Err(format!("non-UTF-8 file name under {}", current.display()));
        };
        let rel = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        let full = child.path();
        let meta = fs::symlink_metadata(&full)
            .map_err(|e| format!("could not stat {}: {e}", full.display()))?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&full)
                .map_err(|e| format!("could not read symlink {}: {e}", full.display()))?;
            let Some(target_str) = target.to_str() else {
                return Err(format!("non-UTF-8 symlink target for {rel}"));
            };
            entries.insert(rel, ScannedEntry::Symlink(target_str.to_owned()));
        } else if meta.is_dir() {
            dirs.push(rel.clone());
            walk_dir(&full, &rel, dirs, entries, hash_buf)?;
        } else if meta.is_file() {
            let (size, sha256) = format::sha256_file_with_buf(&full, hash_buf)?;
            entries.insert(
                rel,
                ScannedEntry::File(ScannedFile {
                    full,
                    size,
                    sha256,
                    mode: file_mode(&meta),
                }),
            );
        } else {
            return Err(format!("unsupported special file in bundle: {rel}"));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn file_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    format::safe_file_mode(meta.permissions().mode())
}

#[cfg(not(unix))]
fn file_mode(_meta: &fs::Metadata) -> u32 {
    DEFAULT_FILE_MODE
}
