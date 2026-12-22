//! Deterministic BLAKE3 content hashing, JSON manifest schema, and `--finalize-manifest`.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use rune_core::blake3;
use rune_json::{Node, Value};

use crate::CliError;
use crate::args::error_fmt;
use crate::json::{json, sorted_object};
use crate::split::abi::{
    MAIN_MODULE_NAME, SHARED_CHUNK_NAME, is_valid_blake3_hex, is_valid_build_id,
};
use crate::split::emit::{append_build_id_validated_in_place, strip_build_id_section, validate_wasm};

/// Default manifest filename inside `--out-dir`.
pub const DEFAULT_MANIFEST_FILE: &str = "split-manifest.json";

/// Metadata for `main.wasm` inside the split manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainArtifact {
    pub file: String,
    pub hash: String,
    pub raw_bytes: u64,
    pub brotli_bytes: Option<u64>,
}

/// Metadata for `shared.<hash12>.wasm` or `<logical>.<hash12>.wasm` inside the split manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkArtifact {
    pub name: String,
    pub file: String,
    pub hash: String,
    pub raw_bytes: u64,
    pub brotli_bytes: Option<u64>,
    pub imports: Vec<String>,
    pub split_points: Vec<String>,
}

/// Validates an optional variant chunk tag (lowercase ASCII `[a-z0-9][a-z0-9_-]*`).
pub fn validate_chunk_tag(tag: &str) -> Result<&str, CliError> {
    let bytes = tag.as_bytes();
    let valid = !bytes.is_empty()
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
    if !valid {
        return Err(error_fmt(format_args!(
            "invalid --chunk-tag `{tag}`: expected lowercase ASCII `[a-z0-9][a-z0-9_-]*`"
        )));
    }
    Ok(tag)
}

/// Top-level JSON manifest written by `rune split` and updated by `rune split --finalize-manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitManifest {
    pub build_id: String,
    pub chunk_tag: Option<String>,
    pub main: MainArtifact,
    pub shared: Option<ChunkArtifact>,
    pub chunks: Vec<ChunkArtifact>,
}

impl SplitManifest {
    /// Serializes the manifest to pretty deterministic JSON.
    ///
    /// Omits `chunk_tag` when `None` so untagged manifests remain 100% byte-identical.
    pub fn to_json_string(&self) -> Result<String, CliError> {
        let shared_val = match &self.shared {
            Some(s) => chunk_to_json(s),
            None => Value::Null,
        };
        let chunks_val: Vec<Value> = self.chunks.iter().map(chunk_to_json).collect();
        let mut root_map = vec![
            ("build_id".to_string(), json!(self.build_id)),
            (
                "main".to_string(),
                json!({
                    "file": self.main.file,
                    "hash": self.main.hash,
                    "raw_bytes": self.main.raw_bytes,
                    "brotli_bytes": self.main.brotli_bytes,
                }),
            ),
            ("shared".to_string(), shared_val),
            ("chunks".to_string(), Value::Array(chunks_val)),
        ];
        if let Some(tag) = &self.chunk_tag {
            root_map.push(("chunk_tag".to_string(), json!(tag)));
        }
        let root = sorted_object(root_map);
        rune_json::to_string_pretty(&root)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .map_err(|err| error_fmt(format_args!("failed to serialize split manifest: {err}")))
    }

    /// Parses a manifest JSON string written by `rune split` (pre-opt or finalized).
    pub fn from_json_str(text: &str) -> Result<Self, CliError> {
        let doc = rune_json::parse(text)
            .map_err(|err| error_fmt(format_args!("invalid split manifest JSON: {err}")))?;
        let obj = doc.root();
        if !obj.is_object() {
            return Err(CliError::new("split manifest root must be a JSON object"));
        }

        let build_id = require_str(obj, "build_id")?.to_string();
        if !is_valid_build_id(&build_id) {
            return Err(error_fmt(format_args!(
                "invalid `build_id` `{build_id}` in split manifest: expected 16 lowercase hex chars"
            )));
        }

        let chunk_tag = match obj.get("chunk_tag").filter(|v| !v.is_null()) {
            None => None,
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    CliError::new("split manifest field `chunk_tag` must be a string or null")
                })?;
                Some(validate_chunk_tag(s)?.to_string())
            }
        };

        let main_obj = obj
            .get("main")
            .filter(|v| v.is_object())
            .ok_or_else(|| CliError::new("split manifest is missing `main` object"))?;
        let main_hash = require_str(main_obj, "hash")?.to_string();
        if !is_valid_blake3_hex(&main_hash) {
            return Err(error_fmt(format_args!(
                "invalid `main.hash` `{main_hash}` in split manifest: expected 64 lowercase hex chars"
            )));
        }
        let main = MainArtifact {
            file: validate_relative_filename(require_str(main_obj, "file")?)?,
            hash: main_hash,
            raw_bytes: require_u64(main_obj, "raw_bytes")?,
            brotli_bytes: optional_u64(main_obj, "brotli_bytes")?,
        };

        let shared = match obj.get("shared").filter(|v| !v.is_null()) {
            None => None,
            Some(v) => Some(parse_chunk_value(v)?),
        };

        let chunks_arr = obj
            .get("chunks")
            .and_then(Node::iter_array)
            .ok_or_else(|| CliError::new("split manifest is missing `chunks` array"))?;
        let mut chunks = Vec::with_capacity(chunks_arr.len());
        for item in chunks_arr {
            chunks.push(parse_chunk_value(item)?);
        }

        Ok(Self { build_id, chunk_tag, main, shared, chunks })
    }
}

/// Computes the deterministic 12-hex-char content hash `blake3(logical_name || "\0" || bytes)[..12]`.
pub fn chunk_hash12(logical_name: &str, chunk_wasm_bytes: &[u8]) -> String {
    let hex = chunk_hash_hex(logical_name, chunk_wasm_bytes);
    safe_prefix12(&hex).to_string()
}

fn safe_prefix12(s: &str) -> &str {
    if s.is_ascii() {
        &s[..s.len().min(12)]
    } else {
        match s.char_indices().nth(12) {
            Some((idx, _)) => &s[..idx],
            None => s,
        }
    }
}

/// Formats `<logical>.<hash12>.wasm` when `chunk_tag` is `None`, or
/// `<logical>.<tag>.<hash12>.wasm` when `chunk_tag` is `Some(tag)`.
pub fn format_chunk_filename(
    logical_name: &str,
    hash_hex: &str,
    chunk_tag: Option<&str>,
) -> String {
    let h12 = safe_prefix12(hash_hex);
    match chunk_tag {
        Some(tag) => format!("{logical_name}.{tag}.{h12}.wasm"),
        None => format!("{logical_name}.{h12}.wasm"),
    }
}

/// Returns the deterministic chunk filename `<logical>.<hash12>.wasm`.
pub fn chunk_filename(logical_name: &str, chunk_wasm_bytes: &[u8]) -> String {
    chunk_filename_with_tag(logical_name, chunk_wasm_bytes, None)
}

/// Returns the deterministic chunk filename `<logical>[.<tag>].<hash12>.wasm`.
pub fn chunk_filename_with_tag(
    logical_name: &str,
    chunk_wasm_bytes: &[u8],
    chunk_tag: Option<&str>,
) -> String {
    let hex = chunk_hash_hex(logical_name, chunk_wasm_bytes);
    format_chunk_filename(logical_name, &hex, chunk_tag)
}

/// Computes the 64-hex-char BLAKE3 digest over `logical_name || "\0" || chunk_wasm_bytes`.
pub fn chunk_hash_hex(logical_name: &str, chunk_wasm_bytes: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(logical_name.as_bytes());
    hasher.update(b"\0");
    hasher.update(chunk_wasm_bytes);
    hasher.finalize().to_hex().as_str().to_string()
}

/// Computes the 16-hex-char `rune_build_id` from all output modules' content hashes.
pub fn compute_build_id(module_hashes: &[(&str, &str)]) -> String {
    let mut hasher = blake3::Hasher::new();
    for (name, hex) in module_hashes {
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(hex.as_bytes());
        hasher.update(b"\n");
    }
    let full = hasher.finalize().to_hex();
    full.as_str()[..16].to_string()
}

/// Computes the 16-hex-char `rune_build_id` from all output modules' content hashes, folding in an
/// optional variant `chunk_tag` when present (identical to [`compute_build_id`] when `None`).
pub fn compute_build_id_with_tag(
    module_hashes: &[(&str, &str)],
    chunk_tag: Option<&str>,
) -> String {
    match chunk_tag {
        None => compute_build_id(module_hashes),
        Some(tag) => {
            let mut hasher = blake3::Hasher::new();
            hasher.update(b"__chunk_tag\0");
            hasher.update(tag.as_bytes());
            hasher.update(b"\n");
            for (name, hex) in module_hashes {
                hasher.update(name.as_bytes());
                hasher.update(b"\0");
                hasher.update(hex.as_bytes());
                hasher.update(b"\n");
            }
            let full = hasher.finalize().to_hex();
            full.as_str()[..16].to_string()
        }
    }
}

const SKIP_BROTLI_ENV: &str = "RUNE_SPLIT_SKIP_BROTLI";

fn is_skip_brotli_value(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true")
}

fn skip_brotli_env() -> bool {
    std::env::var_os(SKIP_BROTLI_ENV)
        .as_deref()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(is_skip_brotli_value)
}

/// Optionally measures brotli-11 compressed byte length via the `brotli` CLI when on `PATH`.
///
/// Returns `None` when `skip` is `true`, when `RUNE_SPLIT_SKIP_BROTLI` is set to `1` or `true`
/// (ASCII case-insensitive), or when `brotli` is unavailable or fails.
pub fn measure_brotli_bytes(data: &[u8], skip: bool) -> Option<u64> {
    if skip || skip_brotli_env() {
        return None;
    }
    measure_brotli_bytes_inner(data)
}

/// Measures brotli-11 compressed byte lengths for `items` in parallel, returning results in the
/// exact input order so manifests remain byte-identical.
///
/// Dispatches payloads largest-first (LPT) across a bounded scoped thread pool so large modules
/// such as `main.wasm` start first instead of creating a serial tail.
pub(crate) fn measure_brotli_bytes_batch(items: &[&[u8]], skip: bool) -> Vec<Option<u64>> {
    if items.is_empty() {
        return Vec::new();
    }
    if skip || skip_brotli_env() {
        return vec![None; items.len()];
    }
    if items.len() == 1 {
        return vec![measure_brotli_bytes_inner(items[0])];
    }
    let weights: Vec<u64> = items.iter().map(|data| data.len() as u64).collect();
    run_parallel_lpt(&weights, |idx| measure_brotli_bytes_inner(items[idx]))
}

/// Executes `weights.len()` indexed tasks largest-first (LPT, tie-breaking by ascending index)
/// across a bounded scoped thread pool and returns results in exact `0..weights.len()` order.
pub(super) fn run_parallel_lpt<T, F>(weights: &[u64], run: F) -> Vec<T>
where
    T: Send,
    F: Fn(usize) -> T + Sync,
{
    let count = weights.len();
    if count == 0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![run(0)];
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(count);
    if workers <= 1 {
        return (0..count).map(run).collect();
    }
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_unstable_by(|&a, &b| weights[b].cmp(&weights[a]).then_with(|| a.cmp(&b)));
    let order_ref = order.as_slice();
    let next = AtomicUsize::new(0);
    let next_ref = &next;
    let run_ref = &run;
    let mut slots: Vec<Option<T>> = std::iter::repeat_with(|| None).take(count).collect();
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                loop {
                    let pos = next_ref.fetch_add(1, Ordering::Relaxed);
                    let Some(&idx) = order_ref.get(pos) else {
                        break;
                    };
                    local.push((idx, run_ref(idx)));
                }
                local
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok(pairs) => {
                    for (idx, val) in pairs {
                        slots[idx] = Some(val);
                    }
                }
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
    });
    slots.into_iter().flatten().collect()
}

/// Fallible variant of [`run_parallel_lpt`] returning the lowest-index error deterministically.
pub(super) fn try_run_parallel_lpt<T, F>(weights: &[u64], run: F) -> Result<Vec<T>, CliError>
where
    T: Send,
    F: Fn(usize) -> Result<T, CliError> + Sync,
{
    run_parallel_lpt(weights, run).into_iter().collect()
}

/// Spawns `brotli -q 11 -c`, writing stdin on a scoped background thread while draining stdout on
/// the current thread so large `.wasm` payloads never deadlock on OS pipe buffers.
fn measure_brotli_bytes_inner(data: &[u8]) -> Option<u64> {
    let mut child = Command::new("brotli")
        .args(["-q", "11", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let (write_res, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            let res = stdin.write_all(data);
            drop(stdin);
            res
        });
        let out = child.wait_with_output();
        let write_res = match writer.join() {
            Ok(res) => res.ok(),
            Err(_) => None,
        };
        (write_res, out)
    });
    write_res?;
    let output = output.ok()?;
    if output.status.success() {
        Some(output.stdout.len() as u64)
    } else {
        None
    }
}

/// Re-hashes post-opt `.wasm` files in `dir`, renames chunks whose bytes changed, stamps
/// `rune_build_id` into `main.wasm` (keeping chunk bytes untouched & content-addressed),
/// and rewrites `split-manifest.json`.
pub fn finalize_manifest_dir(
    dir: &Path,
    manifest_override: Option<&Path>,
) -> Result<SplitManifest, CliError> {
    finalize_manifest_dir_with_tag(dir, manifest_override, None)
}

/// Re-hashes post-opt `.wasm` files in `dir`, verifying `expected_chunk_tag` (when supplied)
/// matches the manifest's `chunk_tag`, renames chunks whose bytes changed (preserving the
/// `chunk_tag` infix), stamps `rune_build_id` into `main.wasm`, and rewrites the manifest.
pub fn finalize_manifest_dir_with_tag(
    dir: &Path,
    manifest_override: Option<&Path>,
    expected_chunk_tag: Option<&str>,
) -> Result<SplitManifest, CliError> {
    if let Some(tag) = expected_chunk_tag {
        validate_chunk_tag(tag)?;
    }
    let manifest_path = resolve_manifest_path(dir, manifest_override);
    let raw_manifest = fs::read_to_string(&manifest_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read split manifest {}: {err}",
            manifest_path.display()
        ))
    })?;
    let prev = SplitManifest::from_json_str(&raw_manifest)?;
    if let Some(expected) = expected_chunk_tag {
        let actual = prev.chunk_tag.as_deref();
        if actual != Some(expected) {
            return Err(error_fmt(format_args!(
                "--chunk-tag `{expected}` does not match split manifest chunk_tag `{}`",
                actual.unwrap_or("<none>")
            )));
        }
    }
    let chunk_tag = prev.chunk_tag.as_deref();

    // 1-2. Load, validate, and hash `main.wasm` (stripping old `rune_build_id` for idempotency),
    // `shared`, and each feature chunk in parallel (largest file first), keeping `[main,
    // shared?, ..prev.chunks]` slots so output order and lowest-index errors stay identical.
    let main_path = dir.join(&prev.main.file);
    let mut tasks: Vec<(PathBuf, &str, bool)> =
        Vec::with_capacity(1 + usize::from(prev.shared.is_some()) + prev.chunks.len());
    tasks.push((main_path.clone(), MAIN_MODULE_NAME, true));
    if let Some(s) = &prev.shared {
        tasks.push((dir.join(&s.file), SHARED_CHUNK_NAME, false));
    }
    for c in &prev.chunks {
        tasks.push((dir.join(&c.file), c.name.as_str(), false));
    }
    let weights: Vec<u64> =
        tasks.iter().map(|task| fs::metadata(&task.0).map_or(0, |m| m.len())).collect();
    let tasks_ref = tasks.as_slice();
    let loaded = try_run_parallel_lpt(&weights, |idx| {
        let task = &tasks_ref[idx];
        let raw = read_wasm_file(&task.0)?;
        let bytes = if task.2 {
            let canon = strip_build_id_section(&raw)?;
            drop(raw);
            canon
        } else {
            raw
        };
        validate_wasm(&bytes, task.1)?;
        let hash = chunk_hash_hex(task.1, &bytes);
        Ok((bytes, hash))
    })?;
    let mut loaded_iter = loaded.into_iter();
    let (mut main_canon, main_hash) =
        loaded_iter.next().ok_or_else(|| CliError::new("missing loaded main module"))?;
    let shared_loaded = match &prev.shared {
        Some(s) => {
            let (bytes, hash) =
                loaded_iter.next().ok_or_else(|| CliError::new("missing loaded shared module"))?;
            let new_file = format_chunk_filename(SHARED_CHUNK_NAME, &hash, chunk_tag);
            Some((s.clone(), bytes, hash, new_file))
        }
        None => None,
    };
    let mut chunks_loaded = Vec::with_capacity(prev.chunks.len());
    for (c, (bytes, hash)) in prev.chunks.iter().zip(loaded_iter) {
        let new_file = format_chunk_filename(&c.name, &hash, chunk_tag);
        chunks_loaded.push((c.clone(), bytes, hash, new_file));
    }
    rune_core::sort::small_sort_unstable_by(&mut chunks_loaded, |a, b| a.0.name < b.0.name);

    // 3. Compute unified post-opt 16-hex-char `build_id`.
    let mut hash_entries: Vec<(&str, &str)> = Vec::new();
    hash_entries.push((MAIN_MODULE_NAME, main_hash.as_str()));
    if let Some((_, _, ref sh, _)) = shared_loaded {
        hash_entries.push((SHARED_CHUNK_NAME, sh.as_str()));
    }
    for (meta, _, hash, _) in &chunks_loaded {
        hash_entries.push((meta.name.as_str(), hash.as_str()));
    }
    let build_id = compute_build_id_with_tag(&hash_entries, chunk_tag);

    // 4. Stamp `rune_build_id` into `main.wasm`; rename any chunks whose post-opt hash changed
    // before running brotli sizing so a rename failure returns early.
    append_build_id_validated_in_place(&mut main_canon, &build_id);
    let main_stamped = main_canon;
    write_wasm_file(&main_path, &main_stamped)?;
    if let Some((old_meta, _, _, new_file)) = &shared_loaded {
        rename_if_changed(dir, &old_meta.file, new_file)?;
    }
    for (old_meta, _, _, new_file) in &chunks_loaded {
        rename_if_changed(dir, &old_meta.file, new_file)?;
    }

    let brotli_sizes = {
        let mut payloads = Vec::with_capacity(
            1 + usize::from(shared_loaded.is_some()) + chunks_loaded.len(),
        );
        payloads.push(main_stamped.as_slice());
        if let Some((_, bytes, _, _)) = &shared_loaded {
            payloads.push(bytes.as_slice());
        }
        for (_, bytes, _, _) in &chunks_loaded {
            payloads.push(bytes.as_slice());
        }
        measure_brotli_bytes_batch(&payloads, false)
    };
    let mut brotli_iter = brotli_sizes.into_iter();

    let main_artifact = MainArtifact {
        file: prev.main.file.clone(),
        hash: main_hash,
        raw_bytes: main_stamped.len() as u64,
        brotli_bytes: brotli_iter.next().flatten(),
    };

    let shared_artifact = shared_loaded.map(|(old_meta, bytes, hash, new_file)| ChunkArtifact {
        name: SHARED_CHUNK_NAME.to_string(),
        file: new_file,
        hash,
        raw_bytes: bytes.len() as u64,
        brotli_bytes: brotli_iter.next().flatten(),
        imports: old_meta.imports,
        split_points: old_meta.split_points,
    });

    let mut chunk_artifacts = Vec::with_capacity(chunks_loaded.len());
    for (old_meta, bytes, hash, new_file) in chunks_loaded {
        chunk_artifacts.push(ChunkArtifact {
            name: old_meta.name,
            file: new_file,
            hash,
            raw_bytes: bytes.len() as u64,
            brotli_bytes: brotli_iter.next().flatten(),
            imports: old_meta.imports,
            split_points: old_meta.split_points,
        });
    }

    let finalized = SplitManifest {
        build_id,
        chunk_tag: prev.chunk_tag,
        main: main_artifact,
        shared: shared_artifact,
        chunks: chunk_artifacts,
    };
    let json_text = finalized.to_json_string()?;
    fs::write(&manifest_path, json_text).map_err(|err| {
        error_fmt(format_args!(
            "failed to write finalized split manifest {}: {err}",
            manifest_path.display()
        ))
    })?;
    Ok(finalized)
}

/// Resolves the manifest path (`manifest_override` or `<out_dir>/split-manifest.json`).
pub fn resolve_manifest_path(out_dir: &Path, manifest_override: Option<&Path>) -> PathBuf {
    match manifest_override {
        Some(p) => p.to_path_buf(),
        None => out_dir.join(DEFAULT_MANIFEST_FILE),
    }
}

static RENAME_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn rename_if_changed(
    dir: &Path,
    old_file: &str,
    new_file: &str,
) -> Result<(), CliError> {
    if old_file == new_file {
        return Ok(());
    }
    let old_path = dir.join(old_file);
    let new_path = dir.join(new_file);
    if needs_two_step_rename(&old_path, &new_path) {
        let parent = old_path.parent().unwrap_or(dir);
        let temp_path = unique_rename_temp_path(parent)?;
        fs::rename(&old_path, &temp_path).map_err(|err| rename_err(&old_path, &new_path, err))?;
        if let Err(err) = fs::rename(&temp_path, &new_path) {
            fs::rename(&temp_path, &old_path).ok();
            return Err(rename_err(&old_path, &new_path, err));
        }
        return Ok(());
    }
    fs::rename(&old_path, &new_path).map_err(|err| rename_err(&old_path, &new_path, err))
}

#[cfg(unix)]
fn needs_two_step_rename(old_path: &Path, new_path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    if old_path == new_path || old_path.parent() != new_path.parent() {
        return false;
    }
    match (fs::symlink_metadata(old_path), fs::symlink_metadata(new_path)) {
        (Ok(old_meta), Ok(new_meta)) => {
            old_meta.nlink() == 1
                && old_meta.dev() == new_meta.dev()
                && old_meta.ino() == new_meta.ino()
        }
        _ => false,
    }
}

#[cfg(not(unix))]
fn needs_two_step_rename(old_path: &Path, new_path: &Path) -> bool {
    use std::ffi::OsStr;
    if old_path.parent() != new_path.parent() {
        return false;
    }
    let (Some(old_name), Some(new_name)) = (
        old_path.file_name().and_then(OsStr::to_str),
        new_path.file_name().and_then(OsStr::to_str),
    ) else {
        return false;
    };
    if old_name == new_name || fs::symlink_metadata(new_path).is_err() {
        return false;
    }
    if old_name.is_ascii() && new_name.is_ascii() {
        return old_name.eq_ignore_ascii_case(new_name);
    }
    old_name
        .chars()
        .flat_map(char::to_uppercase)
        .eq(new_name.chars().flat_map(char::to_uppercase))
}

fn unique_rename_temp_path(dir: &Path) -> Result<PathBuf, CliError> {
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = RENAME_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".rune-rename-{pid}-{seq}.tmp"));
        match fs::symlink_metadata(&candidate) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Ok(_) => continue,
            Err(err) => {
                return Err(error_fmt(format_args!(
                    "failed to stage rename temp file {}: {err}",
                    candidate.display()
                )));
            }
        }
    }
    Err(error_fmt(format_args!(
        "failed to allocate unique rename temp file in {}",
        dir.display()
    )))
}

fn rename_err(old_path: &Path, new_path: &Path, err: io::Error) -> CliError {
    error_fmt(format_args!(
        "failed to rename chunk {} -> {}: {err}",
        old_path.display(),
        new_path.display()
    ))
}

fn read_wasm_file(path: &Path) -> Result<Vec<u8>, CliError> {
    fs::read(path)
        .map_err(|err| error_fmt(format_args!("failed to read wasm {}: {err}", path.display())))
}

fn write_wasm_file(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    fs::write(path, bytes)
        .map_err(|err| error_fmt(format_args!("failed to write wasm {}: {err}", path.display())))
}

fn chunk_to_json(c: &ChunkArtifact) -> Value {
    json!({
        "name": c.name,
        "file": c.file,
        "hash": c.hash,
        "raw_bytes": c.raw_bytes,
        "brotli_bytes": c.brotli_bytes,
        "imports": c.imports,
        "split_points": c.split_points,
    })
}

fn parse_chunk_value(obj: Node<'_>) -> Result<ChunkArtifact, CliError> {
    if !obj.is_object() {
        return Err(CliError::new("split manifest chunk entry must be a JSON object"));
    }
    let name = require_str(obj, "name")?.to_string();
    let file = validate_relative_filename(require_str(obj, "file")?)?;
    let hash = require_str(obj, "hash")?.to_string();
    if !is_valid_blake3_hex(&hash) {
        return Err(error_fmt(format_args!(
            "invalid chunk `{name}` hash `{hash}` in split manifest: expected 64 lowercase hex chars"
        )));
    }
    let raw_bytes = require_u64(obj, "raw_bytes")?;
    let brotli_bytes = optional_u64(obj, "brotli_bytes")?;
    let imports = require_str_array(obj, "imports")?;
    let split_points = require_str_array(obj, "split_points")?;
    Ok(ChunkArtifact { name, file, hash, raw_bytes, brotli_bytes, imports, split_points })
}

fn require_str<'a>(obj: Node<'a>, key: &str) -> Result<&'a str, CliError> {
    obj.get(key)
        .and_then(Node::as_str)
        .ok_or_else(|| error_fmt(format_args!("split manifest missing string field `{key}`")))
}

fn require_u64(obj: Node<'_>, key: &str) -> Result<u64, CliError> {
    obj.get(key)
        .and_then(Node::as_u64)
        .ok_or_else(|| error_fmt(format_args!("split manifest missing integer field `{key}`")))
}

fn optional_u64(obj: Node<'_>, key: &str) -> Result<Option<u64>, CliError> {
    match obj.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            error_fmt(format_args!("split manifest field `{key}` must be an integer or null"))
        }),
    }
}

fn require_str_array(obj: Node<'_>, key: &str) -> Result<Vec<String>, CliError> {
    obj.get(key)
        .and_then(Node::iter_array)
        .ok_or_else(|| error_fmt(format_args!("split manifest missing `{key}` array")))?
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| error_fmt(format_args!("split manifest `{key}` must contain strings")))
        })
        .collect()
}

fn validate_relative_filename(name: &str) -> Result<String, CliError> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.chars().any(char::is_control)
        || name == "."
        || name == ".."
        || name.contains("..")
    {
        return Err(error_fmt(format_args!(
            "unsafe filename `{name}` in split manifest: must be a plain relative filename"
        )));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::{is_skip_brotli_value, measure_brotli_bytes, measure_brotli_bytes_batch};

    #[test]
    fn skip_brotli_env_value_parsing() {
        for truthy in ["1", "true", "TRUE", "True"] {
            assert!(is_skip_brotli_value(truthy), "{truthy}");
        }
        for falsy in ["", "0", "false", "FALSE", "yes", "2"] {
            assert!(!is_skip_brotli_value(falsy), "{falsy}");
        }
    }

    #[test]
    fn measure_brotli_bytes_batch_handles_empty_skip_and_matches_single() {
        assert!(measure_brotli_bytes_batch(&[], false).is_empty());
        assert!(measure_brotli_bytes_batch(&[], true).is_empty());
        assert_eq!(
            measure_brotli_bytes_batch(&[b"a".as_slice(), b"bb".as_slice()], true),
            vec![None, None]
        );

        let repeated = vec![b'r'; 4096];
        let medium: Vec<u8> = (0..1024usize).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        let large: Vec<u8> = (0..8192usize).map(|i| ((i * 17) ^ (i >> 3)) as u8).collect();
        let payloads: [&[u8]; 6] = [
            b"".as_slice(),
            &repeated,
            b"tiny".as_slice(),
            &large,
            &medium,
            b"word".as_slice(),
        ];
        let expected: Vec<Option<u64>> =
            payloads.iter().copied().map(|data| measure_brotli_bytes(data, false)).collect();
        assert_eq!(measure_brotli_bytes_batch(&payloads, false), expected);
        assert_eq!(measure_brotli_bytes_batch(&[payloads[2]], false), vec![expected[2]]);
    }
}
