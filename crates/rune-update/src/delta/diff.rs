//! Bundle-level binary delta generator supporting both `rnpatch-v1` and `ocpatch-v1`.
//!
//! Walks `old_dir` and `new_dir` deterministically, classifies every entry as `Copy`, `Patch`
//! (`rune-patch`, or `bidiff` with `fast-diff`, plus Gear-anchor `>= 1 MiB` shift-skip), `Replace`, or `Symlink`, compresses all
//! payloads in one Zstd frame, and writes the final self-verifying patch file.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "fast-diff")]
use zstd::stream::raw::CParameter;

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
const MAX_DIFF_WORKERS: usize = 8;
const MAX_BATCH_INPUT_BYTES: u64 = 256 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
#[cfg(any(feature = "fast-diff", test))]
const ZSTD_MT_JOB_MIN_BYTES: u32 = 4 * 1024 * 1024;
#[cfg(any(feature = "fast-diff", test))]
const ZSTD_MT_JOB_MAX_BYTES: u32 = 32 * 1024 * 1024;
#[cfg(any(feature = "fast-diff", test))]
const ZSTD_MT_OVERLAP_LARGE_JOB_BYTES: u32 = 16 * 1024 * 1024;
#[cfg(any(feature = "fast-diff", test))]
const ZSTD_MT_OVERLAP_LOG_SMALL: u32 = 8;
#[cfg(any(feature = "fast-diff", test))]
const ZSTD_MT_OVERLAP_LOG_LARGE: u32 = 7;

#[derive(Clone, Debug)]
pub struct DiffOptions {
    pub format: PatchFormat,
    pub zstd_level: i32,
    /// Worker count for `zstdmt` compression (under `fast-diff`, when `> 1`) and the cap
    /// for [`create_patch`]'s scan/diff worker pool (clamped to `1..=8`). `None` uses
    /// available parallelism capped at `8`; `Some(0)` or `Some(1)` stays single-threaded.
    pub zstd_threads: Option<u32>,
    /// Suffix-sort partitions (`>= 1`, used under `fast-diff`). Default `1` auto-scales to
    /// `(workers / batch_len).max(1)` for bases `>= 1 MiB`; explicit values `> 1` are kept.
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

type PendingFile = (String, PathBuf, u64, u32);
type PatchCandidate<'a> = (&'a str, &'a ScannedFile, &'a ScannedFile);

struct OldIndex<'a> {
    by_path: BTreeMap<&'a str, &'a ScannedFile>,
    by_sha: BTreeMap<&'a str, &'a str>,
}

enum Pending<'a> {
    Symlink(&'a str, &'a str),
    Copy(&'a str, &'a str, &'a ScannedFile),
    Replace(&'a str, &'a ScannedFile),
    Patch,
}

enum FilePlan<'a> {
    Copy(&'a str),
    Patch(&'a ScannedFile),
    Replace,
}

fn classify_file<'a>(
    old: &OldIndex<'a>, rel: &'a str, new_file: &ScannedFile, min_patch: u64,
) -> FilePlan<'a> {
    let old_same = old.by_path.get(rel).copied();
    if let Some(src) = old_same
        .filter(|s| s.sha256 == new_file.sha256)
        .map(|_| rel)
        .or_else(|| old.by_sha.get(new_file.sha256.as_str()).copied())
    {
        FilePlan::Copy(src)
    } else if let Some(s) = old_same && new_file.size >= min_patch && s.size >= min_patch {
        FilePlan::Patch(s)
    } else {
        FilePlan::Replace
    }
}

#[cfg(feature = "fast-diff")]
fn estimate_payload_bytes(old: &OldIndex<'_>, new_tree: &ScannedTree, min_patch: u64) -> u64 {
    let mut total = 0u64;
    for (rel, entry) in &new_tree.entries {
        if let ScannedEntry::File(f) = entry
            && !matches!(classify_file(old, rel.as_str(), f, min_patch), FilePlan::Copy(_))
        {
            total = total.saturating_add(f.size);
        }
    }
    total
}

struct PatchSink<'a, W: Write> {
    encoder: &'a mut W,
    entries: Vec<Entry>,
    stats: DiffStats,
    io_buf: Vec<u8>,
}

fn default_diff_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .min(MAX_DIFF_WORKERS)
}

pub(crate) fn resolve_diff_workers(zstd_threads: Option<u32>) -> usize {
    zstd_threads
        .map_or_else(default_diff_workers, |w| {
            usize::try_from(w).unwrap_or(MAX_DIFF_WORKERS)
        })
        .clamp(1, MAX_DIFF_WORKERS)
}

/// Returns per-file suffix-sort partitions (`>= 1`). Keeps explicit `requested > 1` overrides;
/// default `1` scales to `(max_workers / batch_len).max(1)` when `old_bytes >= 1 MiB` so
/// single-file large batches use the worker pool without oversubscribing parallel batches.
pub(crate) fn effective_sort_partitions(
    requested: usize, max_workers: usize, batch_len: usize, old_bytes: u64,
) -> usize {
    if requested > 1 { return requested; }
    if old_bytes < MIB { return 1; }
    (max_workers / batch_len.max(1)).max(1)
}

/// Picks `(job_size_bytes, overlap_log)` for `zstdmt` (8 MiB window), targeting `>= 3` jobs
/// per worker rounded to 1 MiB and clamped to `4 MiB..=32 MiB`.
///
/// Uses `overlap_log = 7` (2 MiB, 6.25-12.5% of job) once `job_size >= 16 MiB` to avoid
/// redundant `ZSTD_btultra2` overlap work at negligible ratio cost (`+0.023%` vs `overlap_log = 9`),
/// and `overlap_log = 8` (4 MiB) on smaller payloads so `4 MiB` jobs stay bit-identical.
#[cfg(any(feature = "fast-diff", test))]
pub(crate) fn select_zstdmt_params(est_payload_bytes: u64, workers: u32) -> (u32, u32) {
    let raw = est_payload_bytes / u64::from(workers.max(1)).saturating_mul(3);
    let rounded = (raw.saturating_add(MIB / 2) / MIB).saturating_mul(MIB);
    let job = u32::try_from(
        rounded.clamp(u64::from(ZSTD_MT_JOB_MIN_BYTES), u64::from(ZSTD_MT_JOB_MAX_BYTES)),
    )
    .unwrap_or(ZSTD_MT_JOB_MAX_BYTES);
    let overlap = if job >= ZSTD_MT_OVERLAP_LARGE_JOB_BYTES {
        ZSTD_MT_OVERLAP_LOG_LARGE
    } else {
        ZSTD_MT_OVERLAP_LOG_SMALL
    };
    (job, overlap)
}

pub fn create_patch(
    old_dir: &Path,
    new_dir: &Path,
    out_path: &Path,
    opts: &DiffOptions,
) -> Result<DiffStats, String> {
    create_patch_with_workers(
        old_dir,
        new_dir,
        out_path,
        opts,
        resolve_diff_workers(opts.zstd_threads),
    )
}

pub(crate) fn create_patch_with_workers(
    old_dir: &Path,
    new_dir: &Path,
    out_path: &Path,
    opts: &DiffOptions,
    max_workers: usize,
) -> Result<DiffStats, String> {
    for (sha, label) in [
        (&opts.from_sha256, "from_sha256"),
        (&opts.to_sha256, "to_sha256"),
    ] {
        if let Some(sha) = sha {
            format::validate_sha256(sha, label)?;
        }
    }
    let max_workers = max_workers.clamp(1, MAX_DIFF_WORKERS);
    DiffParams::new(opts.sort_partitions, opts.scan_chunk_size)
        .map_err(|e| format!("invalid bidiff params: {e}"))?;
    let old_tree = scan_tree(old_dir, max_workers)?;
    let new_tree = scan_tree(new_dir, max_workers)?;
    let mut old = OldIndex { by_path: BTreeMap::new(), by_sha: BTreeMap::new() };
    for (rel, entry) in &old_tree.entries {
        if let ScannedEntry::File(f) = entry {
            old.by_path.insert(rel.as_str(), f);
            old.by_sha.entry(f.sha256.as_str()).or_insert(rel.as_str());
        }
    }
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("could not create output dir: {e}"))?;
    }
    let tmp_payload = out_path.with_extension(format!("payload-{}.tmp", std::process::id()));
    let result = build_patch_files(&old, &new_tree, opts, max_workers, &tmp_payload, out_path);
    fs::remove_file(&tmp_payload).ok();
    result
}

fn build_patch_files(
    old: &OldIndex<'_>, new_tree: &ScannedTree, opts: &DiffOptions,
    max_workers: usize, tmp_payload: &Path, out_path: &Path,
) -> Result<DiffStats, String> {
    let payload_file =
        File::create(tmp_payload).map_err(|e| format!("could not create temp payload: {e}"))?;
    #[cfg(feature = "fast-diff")]
    let est_payload_bytes = estimate_payload_bytes(old, new_tree, opts.min_patch_bytes);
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
        let mt_workers = match opts.zstd_threads {
            Some(workers) if workers > 1 => {
                enc.multithread(workers)
                    .map_err(|e| format!("could not enable {workers} zstd threads: {e}"))?;
                workers
            }
            Some(_) => 0,
            None => {
                let w = u32::try_from(default_diff_workers()).unwrap_or(1);
                if w > 1 && enc.multithread(w).is_ok() { w } else { 0 }
            }
        };
        if mt_workers > 1 {
            let (job_size, overlap_log) = select_zstdmt_params(est_payload_bytes, mt_workers);
            // At `DIFF_WINDOW_LOG = 23` (8 MiB), unconditional 4 MiB jobs on 384-491 MB bundles
            // cause 1.60x `ZSTD_btultra2` overlap amplification ((4 + 4) / 4 vs (32 + 8) / 32) and
            // shrink `zstdmt`'s async queue from ~160 MiB to ~20 MiB, stalling `bidiff` on
            // `write_all`. Scale `JobSize` up to 32 MiB while keeping 4 MiB for small payloads,
            // and set `OverlapSizeLog` before `JobSize` so libzstd never clamps `job_size < 8 MiB`
            // up to the default 8 MiB overlap.
            enc.set_parameter(CParameter::OverlapSizeLog(overlap_log))
                .map_err(|e| format!("could not set zstd overlap log: {e}"))?;
            enc.set_parameter(CParameter::JobSize(job_size))
                .map_err(|e| format!("could not set zstd job size: {e}"))?;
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
        // `rune-zstd` is strictly single-threaded; `opts.zstd_threads` still caps `create_patch`
        // scan/diff workers without enabling multi-threaded libzstd (`zstdmt`).
        let _ = opts.zstd_threads;
        enc
    };

    let mut sink = PatchSink {
        encoder: &mut encoder,
        entries: Vec::with_capacity(new_tree.entries.len()),
        stats: DiffStats::default(),
        io_buf: vec![0u8; IO_BUF_BYTES],
    };
    let (mut pending, mut cands, mut bytes) = (Vec::new(), Vec::new(), 0u64);
    for (rel, scanned) in &new_tree.entries {
        match scanned {
            ScannedEntry::Symlink(target) => pending.push(Pending::Symlink(rel, target)),
            ScannedEntry::File(new_file) => {
                match classify_file(old, rel.as_str(), new_file, opts.min_patch_bytes) {
                    FilePlan::Copy(source) => pending.push(Pending::Copy(rel, source, new_file)),
                    FilePlan::Patch(old_same) => {
                        let pair = old_same.size.saturating_add(new_file.size);
                        if !cands.is_empty() && bytes.saturating_add(pair) > MAX_BATCH_INPUT_BYTES {
                            flush_batch(
                                &mut pending, &mut cands, &mut bytes,
                                opts, max_workers, &mut sink,
                            )?;
                        }
                        cands.push((rel.as_str(), old_same, new_file));
                        pending.push(Pending::Patch);
                        bytes = bytes.saturating_add(pair);
                        if max_workers <= 1 || bytes >= MAX_BATCH_INPUT_BYTES {
                            flush_batch(
                                &mut pending, &mut cands, &mut bytes,
                                opts, max_workers, &mut sink,
                            )?;
                        }
                    }
                    FilePlan::Replace => pending.push(Pending::Replace(rel, new_file)),
                }
            }
        }
    }
    flush_batch(&mut pending, &mut cands, &mut bytes, opts, max_workers, &mut sink)?;
    let PatchSink { entries, mut stats, mut io_buf, .. } = sink;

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

fn emit_replace(
    sink: &mut PatchSink<'_, impl Write>, rel: &str, f: &ScannedFile,
) -> Result<(), String> {
    stream_file_exact(&f.full, f.size, sink.encoder, &mut sink.io_buf)?;
    sink.entries.push(Entry::Replace {
        path: rel.to_owned(), size: f.size, sha256: f.sha256.clone(), mode: f.mode,
    });
    sink.stats.replaced_files += 1;
    add_payload_bytes(&mut sink.stats.raw_payload_bytes, f.size)
}

fn compute_patch(
    cand: &PatchCandidate<'_>, opts: &DiffOptions, max_workers: usize, batch_len: usize,
) -> Result<Option<Vec<u8>>, String> {
    let (rel, old_file, new_file) = *cand;
    let old_bytes = fs::read(&old_file.full)
        .map_err(|e| format!("could not read {}: {e}", old_file.full.display()))?;
    let new_bytes = fs::read(&new_file.full)
        .map_err(|e| format!("could not read {}: {e}", new_file.full.display()))?;
    let partitions = effective_sort_partitions(
        opts.sort_partitions, max_workers, batch_len, old_bytes.len() as u64,
    );
    let params = DiffParams::new(partitions, opts.scan_chunk_size)
        .map_err(|e| format!("invalid bidiff params: {e}"))?;
    let mut raw = Vec::with_capacity(new_bytes.len().saturating_add(4096));
    super::gear::diff_file_bytes(&old_bytes, &new_bytes, &mut raw, &params)
        .map_err(|e| format!("bidiff failed for {rel}: {e}"))?;
    if !patch_is_worthwhile(&raw, new_file.size) {
        return Ok(None);
    }
    if raw.capacity() > raw.len().saturating_mul(2) {
        raw.shrink_to_fit();
    }
    Ok(Some(raw))
}

fn flush_batch<W: Write>(
    pending: &mut Vec<Pending<'_>>,
    cands: &mut Vec<PatchCandidate<'_>>,
    bytes: &mut u64,
    opts: &DiffOptions,
    max_workers: usize,
    sink: &mut PatchSink<'_, W>,
) -> Result<(), String> {
    if pending.is_empty() {
        return Ok(());
    }
    let batch_len = cands.len();
    let results = run_lpt_with_state(
        cands,
        max_workers,
        || (),
        |&(_, old_f, new_f)| old_f.size.saturating_add(new_f.size),
        |_, cand| compute_patch(cand, opts, max_workers, batch_len),
    );
    let mut patches = cands.iter().zip(results);
    for item in pending.drain(..) {
        match item {
            Pending::Symlink(rel, target) => {
                format::validate_symlink_syntax(rel, target)?;
                let (path, target) = (rel.to_owned(), target.to_owned());
                sink.entries.push(Entry::Symlink { path, target });
                sink.stats.symlinks += 1;
            }
            Pending::Copy(rel, source, new_file) => {
                sink.entries.push(copy_entry(rel, source.to_owned(), new_file));
                sink.stats.copied_files += 1;
            }
            Pending::Replace(rel, new_file) => emit_replace(sink, rel, new_file)?,
            Pending::Patch => {
                let (&(rel, old_f, new_f), res) = patches
                    .next()
                    .ok_or_else(|| "internal patch batch mismatch".to_owned())?;
                match res? {
                    Some(raw) => {
                        let payload_size = raw.len() as u64;
                        sink.encoder
                            .write_all(&raw)
                            .map_err(|e| format!("zstd write failed for {rel}: {e}"))?;
                        sink.entries.push(Entry::Patch {
                            path: rel.to_owned(), source: rel.to_owned(),
                            base_size: old_f.size, base_sha256: old_f.sha256.clone(),
                            size: new_f.size, sha256: new_f.sha256.clone(),
                            payload_size, mode: new_f.mode,
                        });
                        sink.stats.patched_files += 1;
                        add_payload_bytes(&mut sink.stats.raw_payload_bytes, payload_size)?;
                    }
                    None => emit_replace(sink, rel, new_f)?,
                }
            }
        }
    }
    cands.clear();
    *bytes = 0;
    Ok(())
}

/// Runs `work` over `items` largest-weight-first (LPT) across at most `max_workers` scoped
/// threads with per-worker scratch state from `init`, returning results in original input order.
fn run_lpt_with_state<T: Sync, S, R: Send>(
    items: &[T],
    max_workers: usize,
    init: impl Fn() -> S + Sync,
    weight: impl Fn(&T) -> u64,
    work: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    if items.is_empty() {
        return Vec::new();
    }
    let workers = max_workers.min(items.len());
    if workers <= 1 {
        let mut state = init();
        return items.iter().map(|item| work(&mut state, item)).collect();
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_unstable_by(|&a, &b| {
        weight(&items[b]).cmp(&weight(&items[a])).then_with(|| a.cmp(&b))
    });
    let (order_ref, next) = (order.as_slice(), AtomicUsize::new(0));
    let (next_ref, init_ref, work_ref) = (&next, &init, &work);
    let mut slots = Vec::with_capacity(items.len());
    slots.resize_with(items.len(), Option::default);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(move || {
                let (mut state, mut local) = (init_ref(), Vec::new());
                while let Some(&idx) = order_ref.get(next_ref.fetch_add(1, Ordering::Relaxed)) {
                    local.push((idx, work_ref(&mut state, &items[idx])));
                }
                local
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok(pairs) => pairs.into_iter().for_each(|(idx, val)| slots[idx] = Some(val)),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
    });
    slots.into_iter().flatten().collect()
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

fn scan_tree(root: &Path, max_workers: usize) -> Result<ScannedTree, String> {
    let meta =
        fs::metadata(root).map_err(|e| format!("could not inspect {}: {e}", root.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }
    let (mut dirs, mut entries, mut files) = (Vec::new(), BTreeMap::new(), Vec::new());
    let walk_err = walk_dir(root, "", &mut dirs, &mut entries, &mut files).err();
    let hashed = run_lpt_with_state(
        &files,
        max_workers,
        || vec![0u8; IO_BUF_BYTES],
        |file| file.2,
        |hash_buf, file| format::sha256_file_with_buf(&file.1, hash_buf),
    );
    for ((rel, full, _, mode), digest) in files.into_iter().zip(hashed) {
        let (size, sha256) = digest?;
        entries.insert(rel, ScannedEntry::File(ScannedFile { full, size, sha256, mode }));
    }
    if let Some(err) = walk_err {
        return Err(err);
    }
    dirs.sort_unstable();
    Ok(ScannedTree { dirs, entries })
}

fn walk_dir(
    current: &Path,
    prefix: &str,
    dirs: &mut Vec<String>,
    entries: &mut BTreeMap<String, ScannedEntry>,
    files: &mut Vec<PendingFile>,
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
            walk_dir(&full, &rel, dirs, entries, files)?;
        } else if meta.is_file() {
            files.push((rel, full, meta.len(), file_mode(&meta)));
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
