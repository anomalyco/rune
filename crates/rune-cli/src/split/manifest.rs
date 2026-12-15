//! Deterministic BLAKE3 content hashing, JSON manifest schema, and `--finalize-manifest`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rune_core::blake3;
use serde_json::{Value, json};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::{MAIN_MODULE_NAME, SHARED_CHUNK_NAME, is_valid_build_id};
use crate::split::emit::{stamp_build_id, strip_build_id_section, validate_wasm};

/// Default manifest filename inside `--out-dir`.
pub const DEFAULT_MANIFEST_FILE: &str = "split-manifest.json";

/// Metadata for `main.wasm` inside the split manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainArtifact {
    pub file: String,
    pub raw_bytes: u64,
    pub brotli_bytes: Option<u64>,
}

/// Metadata for `shared.<hash12>.wasm` or `<logical>.<hash12>.wasm` inside the split manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkArtifact {
    pub name: String,
    pub file: String,
    pub raw_bytes: u64,
    pub brotli_bytes: Option<u64>,
    pub imports: Vec<String>,
}

/// Top-level JSON manifest written by `rune split` and updated by `rune split --finalize-manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitManifest {
    pub build_id: String,
    pub main: MainArtifact,
    pub shared: Option<ChunkArtifact>,
    pub chunks: Vec<ChunkArtifact>,
}

impl SplitManifest {
    /// Serializes the manifest to pretty deterministic JSON.
    pub fn to_json_string(&self) -> Result<String, CliError> {
        let shared_val = match &self.shared {
            Some(s) => chunk_to_json(s),
            None => Value::Null,
        };
        let chunks_val: Vec<Value> = self.chunks.iter().map(chunk_to_json).collect();
        let root = json!({
            "build_id": self.build_id,
            "main": {
                "file": self.main.file,
                "raw_bytes": self.main.raw_bytes,
                "brotli_bytes": self.main.brotli_bytes,
            },
            "shared": shared_val,
            "chunks": chunks_val,
        });
        serde_json::to_string_pretty(&root)
            .map(|mut s| {
                s.push('\n');
                s
            })
            .map_err(|err| error_fmt(format_args!("failed to serialize split manifest: {err}")))
    }

    /// Parses a manifest JSON string written by `rune split` (pre-opt or finalized).
    pub fn from_json_str(text: &str) -> Result<Self, CliError> {
        let root: Value = serde_json::from_str(text)
            .map_err(|err| error_fmt(format_args!("invalid split manifest JSON: {err}")))?;
        let obj = root
            .as_object()
            .ok_or_else(|| CliError::new("split manifest root must be a JSON object"))?;

        let build_id = require_str(obj, "build_id")?.to_string();
        if !is_valid_build_id(&build_id) {
            return Err(error_fmt(format_args!(
                "invalid `build_id` `{build_id}` in split manifest: expected 16 lowercase hex chars"
            )));
        }

        let main_obj = obj
            .get("main")
            .and_then(Value::as_object)
            .ok_or_else(|| CliError::new("split manifest is missing `main` object"))?;
        let main = MainArtifact {
            file: validate_relative_filename(require_str(main_obj, "file")?)?,
            raw_bytes: require_u64(main_obj, "raw_bytes")?,
            brotli_bytes: optional_u64(main_obj, "brotli_bytes")?,
        };

        let shared = match obj.get("shared") {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_chunk_value(v)?),
        };

        let chunks_arr = obj
            .get("chunks")
            .and_then(Value::as_array)
            .ok_or_else(|| CliError::new("split manifest is missing `chunks` array"))?;
        let mut chunks = Vec::with_capacity(chunks_arr.len());
        for item in chunks_arr {
            chunks.push(parse_chunk_value(item)?);
        }

        Ok(Self { build_id, main, shared, chunks })
    }
}

/// Computes the deterministic 12-hex-char content hash `blake3(logical_name || "\0" || bytes)[..12]`.
pub fn chunk_hash12(logical_name: &str, canonical_wasm_bytes: &[u8]) -> String {
    let hex = chunk_hash_hex(logical_name, canonical_wasm_bytes);
    hex[..12].to_string()
}

/// Returns the deterministic chunk filename `<logical>.<hash12>.wasm`.
pub fn chunk_filename(logical_name: &str, canonical_wasm_bytes: &[u8]) -> String {
    let h12 = chunk_hash12(logical_name, canonical_wasm_bytes);
    format!("{logical_name}.{h12}.wasm")
}

/// Computes the 64-hex-char BLAKE3 digest over `logical_name || "\0" || canonical_wasm_bytes`.
pub fn chunk_hash_hex(logical_name: &str, canonical_wasm_bytes: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(logical_name.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical_wasm_bytes);
    hasher.finalize().to_hex().as_str().to_string()
}

/// Computes the 16-hex-char `rune_build_id` from all output modules' canonical hashes.
///
/// Expects `(logical_name, full_hex_hash)` pairs in deterministic order (`main`, optional
/// `shared`, then logical chunks sorted by name).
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

/// Optionally measures brotli-11 compressed byte length via the `brotli` CLI when on `PATH`.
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
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(data).ok()?;
    }
    let output = child.wait_with_output().ok()?;
    if output.status.success() {
        Some(output.stdout.len() as u64)
    } else {
        None
    }
}

/// Re-hashes, re-stamps `rune_build_id`, renames post-opt chunks, and updates the manifest in `dir`.
pub fn finalize_manifest_dir(
    dir: &Path,
    manifest_override: Option<&Path>,
) -> Result<SplitManifest, CliError> {
    let manifest_path = resolve_manifest_path(dir, manifest_override);
    let raw_manifest = fs::read_to_string(&manifest_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read split manifest {}: {err}",
            manifest_path.display()
        ))
    })?;
    let prev = SplitManifest::from_json_str(&raw_manifest)?;

    // 1. Load and canonicalize every module (strip any old `rune_build_id`, validate wasm).
    let main_old_path = dir.join(&prev.main.file);
    let main_raw = read_wasm_file(&main_old_path)?;
    let main_canon = strip_build_id_section(&main_raw)?;
    validate_wasm(&main_canon, MAIN_MODULE_NAME)?;
    let main_hash = chunk_hash_hex(MAIN_MODULE_NAME, &main_canon);

    let shared_loaded = match &prev.shared {
        Some(s) => {
            let old_path = dir.join(&s.file);
            let raw = read_wasm_file(&old_path)?;
            let canon = strip_build_id_section(&raw)?;
            validate_wasm(&canon, SHARED_CHUNK_NAME)?;
            let hash = chunk_hash_hex(SHARED_CHUNK_NAME, &canon);
            let new_file = chunk_filename(SHARED_CHUNK_NAME, &canon);
            Some((s.clone(), canon, hash, new_file))
        }
        None => None,
    };

    let mut chunks_loaded = Vec::with_capacity(prev.chunks.len());
    for c in &prev.chunks {
        let old_path = dir.join(&c.file);
        let raw = read_wasm_file(&old_path)?;
        let canon = strip_build_id_section(&raw)?;
        validate_wasm(&canon, &c.name)?;
        let hash = chunk_hash_hex(&c.name, &canon);
        let new_file = chunk_filename(&c.name, &canon);
        chunks_loaded.push((c.clone(), canon, hash, new_file));
    }
    chunks_loaded.sort_by(|a, b| a.0.name.cmp(&b.0.name));

    // 2. Compute unified post-opt 16-hex-char `build_id`.
    let mut hash_entries: Vec<(&str, &str)> = Vec::new();
    hash_entries.push((MAIN_MODULE_NAME, main_hash.as_str()));
    if let Some((_, _, ref sh, _)) = shared_loaded {
        hash_entries.push((SHARED_CHUNK_NAME, sh.as_str()));
    }
    for (meta, _, hash, _) in &chunks_loaded {
        hash_entries.push((meta.name.as_str(), hash.as_str()));
    }
    let build_id = compute_build_id(&hash_entries);

    // 3. Stamp `rune_build_id`, write finalized files, remove stale pre-opt filenames.
    let main_stamped = stamp_build_id(&main_canon, &build_id, MAIN_MODULE_NAME)?;
    write_wasm_file(&main_old_path, &main_stamped)?;
    let main_artifact = MainArtifact {
        file: prev.main.file.clone(),
        raw_bytes: main_stamped.len() as u64,
        brotli_bytes: measure_brotli_bytes(&main_stamped, false),
    };

    let shared_artifact = match shared_loaded {
        Some((old_meta, canon, _, new_file)) => {
            let stamped = stamp_build_id(&canon, &build_id, SHARED_CHUNK_NAME)?;
            replace_chunk_file(dir, &old_meta.file, &new_file, &stamped)?;
            Some(ChunkArtifact {
                name: SHARED_CHUNK_NAME.to_string(),
                file: new_file,
                raw_bytes: stamped.len() as u64,
                brotli_bytes: measure_brotli_bytes(&stamped, false),
                imports: old_meta.imports,
            })
        }
        None => None,
    };

    let mut chunk_artifacts = Vec::with_capacity(chunks_loaded.len());
    for (old_meta, canon, _, new_file) in chunks_loaded {
        let stamped = stamp_build_id(&canon, &build_id, &old_meta.name)?;
        replace_chunk_file(dir, &old_meta.file, &new_file, &stamped)?;
        chunk_artifacts.push(ChunkArtifact {
            name: old_meta.name,
            file: new_file,
            raw_bytes: stamped.len() as u64,
            brotli_bytes: measure_brotli_bytes(&stamped, false),
            imports: old_meta.imports,
        });
    }

    let finalized = SplitManifest {
        build_id,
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

fn replace_chunk_file(
    dir: &Path,
    old_file: &str,
    new_file: &str,
    bytes: &[u8],
) -> Result<(), CliError> {
    let new_path = dir.join(new_file);
    write_wasm_file(&new_path, bytes)?;
    if old_file != new_file {
        let old_path = dir.join(old_file);
        if old_path.exists() {
            fs::remove_file(&old_path).map_err(|err| {
                error_fmt(format_args!(
                    "failed to remove stale pre-opt chunk {}: {err}",
                    old_path.display()
                ))
            })?;
        }
    }
    Ok(())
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
        "raw_bytes": c.raw_bytes,
        "brotli_bytes": c.brotli_bytes,
        "imports": c.imports,
    })
}

fn parse_chunk_value(v: &Value) -> Result<ChunkArtifact, CliError> {
    let obj = v
        .as_object()
        .ok_or_else(|| CliError::new("split manifest chunk entry must be a JSON object"))?;
    let name = require_str(obj, "name")?.to_string();
    let file = validate_relative_filename(require_str(obj, "file")?)?;
    let raw_bytes = require_u64(obj, "raw_bytes")?;
    let brotli_bytes = optional_u64(obj, "brotli_bytes")?;
    let imports = obj
        .get("imports")
        .and_then(Value::as_array)
        .ok_or_else(|| CliError::new("split manifest chunk entry missing `imports` array"))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| CliError::new("split manifest `imports` must contain strings"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ChunkArtifact { name, file, raw_bytes, brotli_bytes, imports })
}

fn require_str<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<&'a str, CliError> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| error_fmt(format_args!("split manifest missing string field `{key}`")))
}

fn require_u64(obj: &serde_json::Map<String, Value>, key: &str) -> Result<u64, CliError> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| error_fmt(format_args!("split manifest missing integer field `{key}`")))
}

fn optional_u64(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, CliError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            error_fmt(format_args!(
                "split manifest field `{key}` must be an integer or null"
            ))
        }),
    }
}

fn validate_relative_filename(name: &str) -> Result<String, CliError> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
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