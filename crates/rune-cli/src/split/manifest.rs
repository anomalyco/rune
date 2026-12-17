//! Deterministic BLAKE3 content hashing, JSON manifest schema, and `--finalize-manifest`.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::blake3;
use rune_json::{Node, Value};

use crate::CliError;
use crate::args::error_fmt;
use crate::json::{json, sorted_object};
use crate::split::abi::{
    MAIN_MODULE_NAME, SHARED_CHUNK_NAME, is_valid_blake3_hex, is_valid_build_id,
};
use crate::split::emit::{stamp_build_id, strip_build_id_section, validate_wasm};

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

/// Optionally measures brotli-11 compressed byte length via the `brotli` CLI when on `PATH`.
///
/// Writes stdin on a scoped background thread while draining stdout on the current thread so
/// large `.wasm` payloads never deadlock on OS pipe buffers.
pub fn measure_brotli_bytes(data: &[u8], skip: bool) -> Option<u64> {
    if skip {
        return None;
    }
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

    // 1. Load & validate `main.wasm` (stripping old `rune_build_id` for idempotency).
    let main_path = dir.join(&prev.main.file);
    let main_canon = strip_build_id_section(&read_wasm_file(&main_path)?)?;
    validate_wasm(&main_canon, MAIN_MODULE_NAME)?;
    let main_hash = chunk_hash_hex(MAIN_MODULE_NAME, &main_canon);

    // 2. Load & validate `shared` and each feature chunk as-is (exact delivered bytes).
    let shared_loaded = match &prev.shared {
        Some(s) => {
            let bytes = read_wasm_file(&dir.join(&s.file))?;
            validate_wasm(&bytes, SHARED_CHUNK_NAME)?;
            let hash = chunk_hash_hex(SHARED_CHUNK_NAME, &bytes);
            let new_file = format_chunk_filename(SHARED_CHUNK_NAME, &hash, chunk_tag);
            Some((s.clone(), bytes, hash, new_file))
        }
        None => None,
    };

    let mut chunks_loaded = Vec::with_capacity(prev.chunks.len());
    for c in &prev.chunks {
        let bytes = read_wasm_file(&dir.join(&c.file))?;
        validate_wasm(&bytes, &c.name)?;
        let hash = chunk_hash_hex(&c.name, &bytes);
        let new_file = format_chunk_filename(&c.name, &hash, chunk_tag);
        chunks_loaded.push((c.clone(), bytes, hash, new_file));
    }
    chunks_loaded.sort_by(|a, b| a.0.name.cmp(&b.0.name));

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

    // 4. Stamp `rune_build_id` into `main.wasm`; rename any chunks whose post-opt hash changed.
    let main_stamped = stamp_build_id(&main_canon, &build_id, MAIN_MODULE_NAME)?;
    write_wasm_file(&main_path, &main_stamped)?;
    let main_artifact = MainArtifact {
        file: prev.main.file.clone(),
        hash: main_hash,
        raw_bytes: main_stamped.len() as u64,
        brotli_bytes: measure_brotli_bytes(&main_stamped, false),
    };

    let shared_artifact = match shared_loaded {
        Some((old_meta, bytes, hash, new_file)) => {
            rename_if_changed(dir, &old_meta.file, &new_file)?;
            Some(ChunkArtifact {
                name: SHARED_CHUNK_NAME.to_string(),
                file: new_file,
                hash,
                raw_bytes: bytes.len() as u64,
                brotli_bytes: measure_brotli_bytes(&bytes, false),
                imports: old_meta.imports,
                split_points: old_meta.split_points,
            })
        }
        None => None,
    };

    let mut chunk_artifacts = Vec::with_capacity(chunks_loaded.len());
    for (old_meta, bytes, hash, new_file) in chunks_loaded {
        rename_if_changed(dir, &old_meta.file, &new_file)?;
        chunk_artifacts.push(ChunkArtifact {
            name: old_meta.name,
            file: new_file,
            hash,
            raw_bytes: bytes.len() as u64,
            brotli_bytes: measure_brotli_bytes(&bytes, false),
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
    if is_case_only_rename(&old_path, &new_path) {
        return rename_case_only(dir, &old_path, &new_path);
    }
    if let Err(err) = fs::rename(&old_path, &new_path) {
        #[cfg(windows)]
        if err.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(&old_path).is_ok() {
            fs::remove_file(&new_path).map_err(|rm_err| {
                error_fmt(format_args!(
                    "failed to replace existing chunk {}: {rm_err}",
                    new_path.display()
                ))
            })?;
            return fs::rename(&old_path, &new_path)
                .map_err(|retry_err| rename_err(&old_path, &new_path, retry_err));
        }
        return Err(rename_err(&old_path, &new_path, err));
    }
    Ok(())
}

fn rename_case_only(dir: &Path, old_path: &Path, new_path: &Path) -> Result<(), CliError> {
    #[cfg(unix)]
    if !is_same_inode(old_path, new_path) {
        return fs::rename(old_path, new_path).map_err(|err| rename_err(old_path, new_path, err));
    }
    let parent = old_path.parent().unwrap_or(dir);
    let temp_path = unique_rename_temp_path(parent)?;
    fs::rename(old_path, &temp_path).map_err(|err| rename_err(old_path, new_path, err))?;
    if let Err(err) = fs::rename(&temp_path, new_path) {
        fs::rename(&temp_path, old_path).ok();
        return Err(rename_err(old_path, new_path, err));
    }
    #[cfg(unix)]
    if is_same_inode(&temp_path, new_path) {
        fs::remove_file(&temp_path).ok();
    }
    Ok(())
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

fn is_case_only_rename(old_path: &Path, new_path: &Path) -> bool {
    if old_path.parent() != new_path.parent() {
        return false;
    }
    let (Some(old_name), Some(new_name)) = (
        old_path.file_name().and_then(OsStr::to_str),
        new_path.file_name().and_then(OsStr::to_str),
    ) else {
        return false;
    };
    old_name != new_name && eq_simple_uppercase(old_name, new_name)
}

fn simple_uppercase(ch: char) -> char {
    let mut upper = ch.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(single), None) => single,
        _ => ch,
    }
}

fn eq_simple_uppercase(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    a.chars().map(simple_uppercase).eq(b.chars().map(simple_uppercase))
}

#[cfg(unix)]
fn is_same_inode(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(meta_a), Ok(meta_b)) => meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino(),
        _ => false,
    }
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