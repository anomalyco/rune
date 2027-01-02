//! Profile-guided startup splitting (`rune split --instrument` / `--profile`).
//!
//! Partitions a `--emit-relocs` WebAssembly module into a startup `main.wasm` containing only
//! functions recorded during one or more startup runs (plus mandatory runtime roots,
//! `wasm-bindgen` descriptors, and keep-rule matches) and one or more size-bounded `cold-N`
//! chunks (default 6 MiB, below Chromium's 8 MB main-thread synchronous compile limit).
//!
//! Unlike `#[rune::split]`, `main` data segments (such as vtables) do not pull cold functions
//! into `main`. Every cold function occupying a `Table(0)` slot or called across module
//! boundaries gets a placeholder stub in `main` that calls a host-installed synchronous loader
//! via `Table(0)[__rune_split_loader_slot()]` and then re-dispatches through `Table(0)[slot]`.
//! Instantiating the owning chunk overwrites `Table(0)[slot]` with the real function.

mod pack;
mod plan;
mod wasm_edit;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use rune_core::blake3;

use crate::CliError;
use crate::args::error_fmt;
use crate::split::dense::DenseBitSet;
use crate::split::graph::SplitPlan;
use crate::split::reloc::{LinkingSymbol, ParsedModule};

pub use pack::{
    LAYOUT_HEADER, SLOTS_HEADER, SlotMapEntry, format_cold_layout, format_slot_map,
    parse_cold_layout, parse_slot_map,
};
#[cfg(test)]
pub(crate) use pack::symbol_crate_group;
pub use plan::{build_profile_split_plan, build_profile_split_plan_with_options};
pub use wasm_edit::{
    InstrumentSummary, inject_placeholder_stubs, instrument_wasm_bytes, instrument_wasm_file,
};

/// 8-byte magic header for binary startup profiles written by `captureSplitProfile`.
pub const PROFILE_MAGIC: &[u8; 8] = b"RPROF\x01\x00\x00";

/// Byte length of the binary startup profile header (magic + hash + num_defined + num_words).
pub const PROFILE_HEADER_LEN: usize = 24;

/// Exported function returning the number of defined functions in the instrumented input module.
pub const PROFILE_LEN_EXPORT: &str = "__rune_profile_len";

/// Exported function returning 32-bit execution bitset word `idx` (`(i32) -> i32`).
pub const PROFILE_WORD_EXPORT: &str = "__rune_profile_word";

/// Exported function returning the low 32 bits of the input module's 64-bit profile hash.
pub const PROFILE_HASH_LO_EXPORT: &str = "__rune_profile_hash_lo";

/// Exported function returning the high 32 bits of the input module's 64-bit profile hash.
pub const PROFILE_HASH_HI_EXPORT: &str = "__rune_profile_hash_hi";

/// Exported function on profile-split `main.wasm` returning the `Table(0)` slot reserved for the
/// synchronous early-call chunk loader callback (`(chunk_idx: i32, table_slot: i32) -> ()`).
pub const LOADER_SLOT_EXPORT: &str = "__rune_split_loader_slot";

/// Default maximum target size (in bytes, code + owned constants) for each `cold-N` chunk.
///
/// Leaves headroom below Chromium's 8 MB main-thread synchronous `new WebAssembly.Module` cap
/// for section headers, types, imports, elements, and cross-chunk trampolines.
pub const DEFAULT_MAX_CHUNK_BYTES: u64 = 6 * 1024 * 1024;

/// Chromium's main-thread synchronous `new WebAssembly.Module` ceiling (used for warnings).
pub const CHROMIUM_SYNC_COMPILE_LIMIT: u64 = 8_000_000;

/// CLI options controlling profile-guided splitting (`rune split --profile`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileOptions {
    pub profiles: Vec<PathBuf>,
    pub keep: Vec<String>,
    pub default_keep: bool,
    pub max_chunk_bytes: u64,
    pub previous_layout: Option<PathBuf>,
    pub layout_out: Option<PathBuf>,
    pub slots_out: Option<PathBuf>,
}

impl ProfileOptions {
    /// Loads all configured profile files (and optional previous layout sidecar) into an in-memory
    /// [`ProfileSpec`].
    pub fn load(&self) -> Result<ProfileSpec, CliError> {
        let mut profiles = Vec::with_capacity(self.profiles.len());
        for path in &self.profiles {
            let bytes = fs::read(path).map_err(|err| {
                error_fmt(format_args!("failed to read split profile {}: {err}", path.display()))
            })?;
            profiles.push((path.display().to_string(), bytes));
        }
        let previous_layout = match &self.previous_layout {
            Some(path) => {
                let text = fs::read_to_string(path).map_err(|err| {
                    error_fmt(format_args!(
                        "failed to read previous split layout {}: {err}",
                        path.display()
                    ))
                })?;
                Some(parse_cold_layout(&text)?)
            }
            None => None,
        };
        Ok(ProfileSpec {
            profiles,
            keep: self.keep.clone(),
            default_keep: self.default_keep,
            max_chunk_bytes: self.max_chunk_bytes,
            previous_layout,
        })
    }
}

/// In-memory profile-guided split configuration.
#[derive(Debug, Clone)]
pub struct ProfileSpec {
    /// `(label, raw_bytes)` pairs; multiple startup recordings are unioned together.
    pub profiles: Vec<(String, Vec<u8>)>,
    /// Extra glob patterns (`*`, `?`) of function names to keep in `main` (skips functions
    /// reachable only behind explicit `#[rune::split]` boundaries).
    pub keep: Vec<String>,
    /// Whether to apply built-in idle/cleanup keep rules (`shrink_*`, `compact_*`, `rest`, etc.).
    pub default_keep: bool,
    /// Target maximum byte size (code + newly claimed constants) per `cold-N` chunk.
    pub max_chunk_bytes: u64,
    /// Optional previous build's `symbol -> cold-N` assignment from `--previous-layout`.
    pub previous_layout: Option<BTreeMap<String, String>>,
}

impl Default for ProfileSpec {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            keep: Vec::new(),
            default_keep: true,
            max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
            previous_layout: None,
        }
    }
}

/// One placeholder stub placed into `main`'s `Table(0)` for an unloaded deferred function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceholderStub {
    pub slot: u32,
    /// 0-based index into `SplitManifest::chunks`.
    pub chunk_idx: u32,
    /// Type index inside the input [`ParsedModule::types`].
    pub input_type_idx: u32,
}

/// Output of [`build_profile_split_plan`].
#[derive(Debug, Clone)]
pub struct ProfileSplitPlan {
    pub plan: SplitPlan,
    pub stubs: Vec<PlaceholderStub>,
    pub loader_slot: Option<u32>,
    /// `(cold_chunk_name, sorted_symbol_names)` for optional `--layout-out` sidecar emission.
    pub cold_layout: Vec<(String, Vec<String>)>,
    /// Sorted `(slot, chunk_name, symbol)` entries for optional `--slots-out` sidecar emission.
    pub slot_map: Vec<SlotMapEntry>,
}

/// Computes a non-zero 64-bit BLAKE3 fingerprint of an uninstrumented input `.wasm` binary.
///
/// `0` is reserved in the profile format to mean "skip module hash check".
pub fn compute_profile_module_hash(wasm_bytes: &[u8]) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rune-split-profile-v1\0");
    hasher.update(wasm_bytes);
    let hex = hasher.finalize().to_hex();
    let val = u64::from_str_radix(&hex.as_str()[..16], 16).unwrap_or(1);
    if val == 0 { 1 } else { val }
}

/// Encodes a binary `RPROF` v1 startup profile from `num_defined` and 32-bit bitset `words`.
pub fn encode_binary_profile(module_hash: u64, num_defined: u32, words: &[u32]) -> Vec<u8> {
    let expected_words = num_defined.div_ceil(32) as usize;
    let mut out = Vec::with_capacity(PROFILE_HEADER_LEN + expected_words * 4);
    out.extend_from_slice(PROFILE_MAGIC);
    out.extend_from_slice(&module_hash.to_le_bytes());
    out.extend_from_slice(&num_defined.to_le_bytes());
    out.extend_from_slice(&(expected_words as u32).to_le_bytes());
    for i in 0..expected_words {
        let w = words.get(i).copied().unwrap_or(0);
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// Resolves all profile files and keep rules into a set of pre-ICF WASM function indices.
pub fn resolve_hot_funcs(
    module: &ParsedModule,
    module_hash: u64,
    spec: &ProfileSpec,
) -> Result<DenseBitSet, CliError> {
    if spec.max_chunk_bytes == 0 {
        return Err(CliError::new("--max-chunk-bytes must be at least 1"));
    }
    let total_funcs = module.total_funcs() as usize;
    let mut hot = DenseBitSet::with_capacity_bits(total_funcs);
    let mut name_index: Option<HashMap<&str, Vec<u32>>> = None;

    for (label, bytes) in &spec.profiles {
        parse_profile_into(bytes, module, module_hash, label, &mut name_index, &mut hot)?;
    }

    if spec.default_keep || !spec.keep.is_empty() {
        for def_idx in 0..module.bodies.len() {
            let f = module.num_imported_funcs + def_idx as u32;
            if hot.contains(f) {
                continue;
            }
            if let Some(name) = module.func_names.get(f)
                && ((spec.default_keep && matches_default_idle_keep(name))
                    || spec.keep.iter().any(|pat| glob_match(pat, name)))
            {
                hot.insert(f);
            }
        }
    }
    Ok(hot)
}

/// Parses a single binary (`RPROF` v1) or UTF-8 text profile into `out`.
fn parse_profile_into<'a>(
    data: &[u8],
    module: &'a ParsedModule,
    module_hash: u64,
    label: &str,
    name_index: &mut Option<HashMap<&'a str, Vec<u32>>>,
    out: &mut DenseBitSet,
) -> Result<(), CliError> {
    if data.starts_with(PROFILE_MAGIC) {
        return parse_binary_profile(data, module, module_hash, label, out);
    }
    let text = std::str::from_utf8(data).map_err(|err| {
        error_fmt(format_args!(
            "split profile `{label}` is neither a valid RPROF v1 binary profile nor UTF-8 text: {err}"
        ))
    })?;
    let num_defined = module.bodies.len() as u32;
    let total_funcs = module.total_funcs();
    for (line_idx, raw_line) in text.lines().enumerate() {
        let line_no = line_idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(hex) = line.strip_prefix("hash=") {
            let parsed = (hex.len() == 16)
                .then(|| u64::from_str_radix(hex, 16).ok())
                .flatten()
                .ok_or_else(|| {
                    error_fmt(format_args!(
                        "invalid `hash=` in split profile `{label}` line {line_no}: expected 16 hex digits"
                    ))
                })?;
            if parsed != 0 && parsed != module_hash {
                return Err(error_fmt(format_args!(
                    "split profile `{label}` hash {parsed:016x} does not match input wasm {module_hash:016x}"
                )));
            }
        } else if let Some(raw_idx) = line.strip_prefix("idx:") {
            let idx: u32 = raw_idx.parse().map_err(|_| {
                error_fmt(format_args!(
                    "invalid `idx:` entry `{raw_idx}` in split profile `{label}` line {line_no}"
                ))
            })?;
            if idx < module.num_imported_funcs || idx >= total_funcs {
                return Err(error_fmt(format_args!(
                    "function index {idx} in split profile `{label}` line {line_no} is outside defined range {}..{total_funcs}",
                    module.num_imported_funcs
                )));
            }
            out.insert(idx);
        } else if let Some(raw_def) = line.strip_prefix("def:") {
            let def: u32 = raw_def.parse().map_err(|_| {
                error_fmt(format_args!(
                    "invalid `def:` entry `{raw_def}` in split profile `{label}` line {line_no}"
                ))
            })?;
            if def >= num_defined {
                return Err(error_fmt(format_args!(
                    "defined function index {def} in split profile `{label}` line {line_no} is out of range (0..{num_defined})"
                )));
            }
            out.insert(module.num_imported_funcs + def);
        } else {
            let sym = line.strip_prefix("sym:").unwrap_or(line);
            let map = name_index.get_or_insert_with(|| build_func_name_index(module));
            // Keep EVERY defined function sharing `sym` so duplicate linker names never drop one.
            if let Some(indices) = map.get(sym) {
                for &f in indices {
                    out.insert(f);
                }
            }
        }
    }
    Ok(())
}

fn parse_binary_profile(
    data: &[u8],
    module: &ParsedModule,
    module_hash: u64,
    label: &str,
    out: &mut DenseBitSet,
) -> Result<(), CliError> {
    if data.len() < PROFILE_HEADER_LEN {
        return Err(error_fmt(format_args!(
            "truncated binary split profile `{label}`: {} bytes (need at least {PROFILE_HEADER_LEN})",
            data.len()
        )));
    }
    let hash = u64::from_le_bytes([
        data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15],
    ]);
    let num_defined = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let num_words = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    if hash != 0 && hash != module_hash {
        return Err(error_fmt(format_args!(
            "split profile `{label}` hash {hash:016x} does not match input wasm {module_hash:016x}; re-record against this exact build"
        )));
    }
    let expected_defs = module.bodies.len() as u32;
    if num_defined != expected_defs {
        return Err(error_fmt(format_args!(
            "split profile `{label}` has {num_defined} defined functions, expected {expected_defs}"
        )));
    }
    let expected_words = expected_defs.div_ceil(32);
    if num_words != expected_words {
        return Err(error_fmt(format_args!(
            "split profile `{label}` has {num_words} bitset words, expected {expected_words}"
        )));
    }
    let expected_len = PROFILE_HEADER_LEN + (expected_words as usize) * 4;
    if data.len() != expected_len {
        return Err(error_fmt(format_args!(
            "split profile `{label}` length is {} bytes, expected {expected_len}",
            data.len()
        )));
    }
    for w_idx in 0..expected_words as usize {
        let off = PROFILE_HEADER_LEN + w_idx * 4;
        let mut word = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
        while word != 0 {
            let bit = word.trailing_zeros();
            word &= word - 1;
            let def = (w_idx as u32) * 32 + bit;
            if def < expected_defs {
                out.insert(module.num_imported_funcs + def);
            }
        }
    }
    Ok(())
}

fn build_func_name_index(module: &ParsedModule) -> HashMap<&str, Vec<u32>> {
    let mut map: HashMap<&str, Vec<u32>> = HashMap::new();
    for (f, name) in module.func_names.iter() {
        if module.defined_func_offset(f).is_some() {
            map.entry(name).or_default().push(f);
        }
    }
    for sym in &module.linking.symbols {
        if let LinkingSymbol::Func { index, name: Some(name), .. } = sym
            && module.defined_func_offset(*index).is_some()
        {
            let entry = map.entry(name.as_str()).or_default();
            if !entry.contains(index) {
                entry.push(*index);
            }
        }
    }
    map
}

/// Returns `true` if `name` matches Rune's default idle/between-frame cleanup keep rules.
///
/// Covers both demangled (`rune::...::rest`) and Rust-mangled (`_ZN...4rest...`, `_R...4rest...`)
/// symbol names without matching unrelated words such as `restore` or `forest`.
pub fn matches_default_idle_keep(name: &str) -> bool {
    if name.contains("shrink_")
        || name.contains("compact_")
        || name.contains("on_rest")
        || name.contains("trim_unused")
        || name.contains("give_back")
        || name == "rest"
        || name.ends_with("::rest")
        || name.contains("::rest::")
    {
        return true;
    }
    if name.starts_with("_ZN") || name.starts_with("_R") {
        let bytes = name.as_bytes();
        let mut pos = 0usize;
        while let Some(rel) = name[pos..].find("4rest") {
            let idx = pos + rel;
            if idx == 0 || !bytes[idx - 1].is_ascii_digit() {
                return true;
            }
            pos = idx + 5;
        }
    }
    false
}

/// Iterative glob matcher supporting `*` (zero or more chars) and `?` (any single char).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return glob_match_slice(pattern.as_bytes(), text.as_bytes(), b'*', b'?');
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t, '*', '?')
}

fn glob_match_slice<T: Copy + PartialEq>(pat: &[T], text: &[T], star: T, qmark: T) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);
    while ti < text.len() {
        if pi < pat.len() && (pat[pi] == qmark || pat[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == star {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == star {
        pi += 1;
    }
    pi == pat.len()
}

/// Propagates pre-ICF hot function indices across `module.icf_redirects` (`dup -> canon`).
pub(super) fn remap_hot_after_icf(module: &ParsedModule, hot: &mut DenseBitSet) {
    for &(dup, canon) in &module.icf_redirects {
        if hot.remove(dup) {
            hot.insert(canon);
        }
    }
}

/// Warns on `stderr` when an emitted profile chunk (or `shared`) exceeds Chromium's main-thread
/// synchronous `new WebAssembly.Module` compile limit.
pub(super) fn warn_oversized_sync_chunks<'a>(
    shared: Option<(&str, u64)>,
    chunks: impl Iterator<Item = (&'a str, u64)>,
    out_dir: &Path,
) {
    if let Some((name, bytes)) = shared
        && bytes > CHROMIUM_SYNC_COMPILE_LIMIT
    {
        eprintln!(
            "warning: `{name}` in {} is {bytes} bytes (> {CHROMIUM_SYNC_COMPILE_LIMIT}); \
             Chromium cannot synchronously compile it on the main thread during an early call",
            out_dir.display()
        );
    }
    for (name, bytes) in chunks {
        if bytes > CHROMIUM_SYNC_COMPILE_LIMIT {
            eprintln!(
                "warning: chunk `{name}` in {} is {bytes} bytes (> {CHROMIUM_SYNC_COMPILE_LIMIT}); \
                 lower --max-chunk-bytes so early calls stay under Chromium's main-thread compile limit",
                out_dir.display()
            );
        }
    }
}
