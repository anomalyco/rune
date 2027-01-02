#![forbid(unsafe_code)]

//! In-tree WebAssembly code splitter (`rune split`).
//!
//! Splits a single `--emit-relocs` WebAssembly module annotated with `.rune_split_points`
//! custom section(s) into `main.wasm` (stamped with a 16-hex-char `rune_build_id`), an optional
//! auto-extracted `shared.<hash12>.wasm` chunk (for functions/data reachable from `>= 2` logical
//! chunks and unreachable from `main`), and strictly content-addressed `<logical>.<hash12>.wasm`
//! feature chunks described by a deterministic JSON manifest.

pub mod abi;
mod bridge;
mod data;
pub mod dense;
pub mod emit;
pub mod graph;
mod icf;
pub mod manifest;
pub mod names;
pub mod patch;
pub mod plan;
pub mod profile;
pub mod reloc;
mod shared_guard;
mod shared_prune;

#[cfg(test)]
mod bridge_tests;
#[cfg(test)]
mod data_tests;
#[cfg(test)]
mod dense_tests;
#[cfg(test)]
mod icf_tests;
#[cfg(test)]
mod reachability_tests;
#[cfg(test)]
mod shared_prune_tests;
#[cfg(test)]
mod stable_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod variant_tests;
#[cfg(test)]
mod wbindgen_tests;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::{MAIN_MODULE_NAME, SHARED_CHUNK_NAME};
use crate::split::emit::{append_build_id_validated_in_place, emit_module_with_names};
use crate::split::graph::build_split_plan_with_options;
use crate::split::manifest::{
    ChunkArtifact, MainArtifact, SplitManifest, chunk_hash_hex, compute_build_id_with_tag,
    finalize_manifest_dir_with_tag, format_chunk_filename, measure_brotli_bytes_batch,
    resolve_manifest_path, try_run_parallel_lpt, validate_chunk_tag,
};
use crate::split::plan::ModulePlan;
use crate::split::profile::{
    ProfileOptions, ProfileSpec, SlotMapEntry, build_profile_split_plan_with_options,
    compute_profile_module_hash, format_cold_layout, format_slot_map, inject_placeholder_stubs,
    instrument_wasm_file, remap_hot_after_icf, resolve_hot_funcs, warn_oversized_sync_chunks,
};
use crate::split::reloc::parse_wasm_module_owned;

/// Help text for `rune split`.
pub const SPLIT_HELP: &str = "Split a `--emit-relocs` WebAssembly module into main, shared, and feature chunks.

Usage:
  rune split <input.wasm> --out-dir <dir> [--pre-opt] [--stable-names] [--manifest <path>] [--chunk-tag <tag>]
  rune split <input.wasm> --out-dir <dir> --profile <path>... [--keep <glob>...] [--no-default-keep] [--max-chunk-bytes <n>] [--previous-layout <path>] [--layout-out <path>] [--slots-out <path>] [--pre-opt] [--stable-names] [--manifest <path>] [--chunk-tag <tag>]
  rune split --instrument <input.wasm> -o <out.wasm>
  rune split --finalize-manifest <dir> [--manifest <path>] [--chunk-tag <tag>]

Options:
  -o, --out-dir <dir>         Output directory for emitted .wasm files and manifest (or output file with --instrument)
  --out <file>                Output .wasm file for --instrument
  --instrument                Instrument a pre-wasm-bindgen .wasm to record executed functions (no Binaryen needed)
  --profile <path>            Keep functions recorded in a startup profile in main (repeatable; RPROF v1 or text)
  --keep <glob>               Extra function-name glob (*, ?) to keep in main with --profile (repeatable; skips #[rune::split]-only funcs)
  --no-default-keep           Disable default idle/cleanup keep rules (shrink_*, compact_*, rest) with --profile
  --max-chunk-bytes <n>       Target max bytes (code + constants) per cold chunk with --profile (default: 6291456)
  --previous-layout <path>    Keep cold functions in their prior cold-N chunk when they still fit (with --profile)
  --layout-out <path>         Write build-only cold-N symbol layout sidecar for future --previous-layout runs
  --slots-out <path>          Write build-only placeholder-stub slot map sidecar (<slot>\\t<chunk>\\t<symbol>)
  --stable-names              Hash bridge export names from symbols instead of importer rank (less churn on redeploy)
  --pre-opt                   Emit pre-optimization chunks and manifest before `wasm-opt`
  --manifest <path>           Override manifest path (default: <out-dir>/split-manifest.json)
  --chunk-tag <tag>           Tag chunk filenames as <name>.<tag>.<hash12>.wasm ([a-z0-9][a-z0-9_-]*)
  --finalize-manifest <dir>   Re-hash post-opt chunks in <dir>, re-stamp `main.wasm` build ID, and rewrite manifest
  -h, --help                  Show this help message
";

/// Execution mode for `rune split`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitMode {
    Split {
        input: PathBuf,
        out_dir: PathBuf,
        pre_opt: bool,
    },
    SplitTagged {
        input: PathBuf,
        out_dir: PathBuf,
        pre_opt: bool,
        chunk_tag: String,
    },
    FinalizeManifest {
        dir: PathBuf,
    },
    SplitProfile {
        input: PathBuf,
        out_dir: PathBuf,
        pre_opt: bool,
        chunk_tag: Option<String>,
        profile: ProfileOptions,
    },
    Instrument {
        input: PathBuf,
        output: PathBuf,
    },
    FinalizeManifestTagged {
        dir: PathBuf,
        chunk_tag: String,
    },
}

/// Parsed command-line options for `rune split`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitArgs {
    pub mode: SplitMode,
    pub manifest: Option<PathBuf>,
    pub stable_names: bool,
}

/// Options controlling in-memory WebAssembly splitting via [`split_wasm_bytes_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitOptions {
    pub pre_opt: bool,
    pub chunk_tag: Option<String>,
    pub stable_names: bool,
}

impl SplitArgs {
    /// Returns the optional `--chunk-tag` configured on this split command.
    pub fn chunk_tag(&self) -> Option<&str> {
        match &self.mode {
            SplitMode::Split { .. }
            | SplitMode::Instrument { .. }
            | SplitMode::FinalizeManifest { .. } => None,
            SplitMode::SplitProfile { chunk_tag, .. } => chunk_tag.as_deref(),
            SplitMode::SplitTagged { chunk_tag, .. }
            | SplitMode::FinalizeManifestTagged { chunk_tag, .. } => Some(chunk_tag.as_str()),
        }
    }
}

/// In-memory output of splitting a WebAssembly module.
#[derive(Debug, Clone)]
pub struct SplitOutput {
    pub manifest: SplitManifest,
    /// Filename (e.g. `main.wasm`, `shared[.<tag>].<hash12>.wasm`, `<slug>[.<tag>].<hash12>.wasm`) -> wasm bytes.
    pub files: BTreeMap<String, Vec<u8>>,
}

/// CLI entry point for `rune split`.
pub fn run(args: &SplitArgs) -> Result<(), CliError> {
    match &args.mode {
        SplitMode::Split { input, out_dir, pre_opt } => {
            let manifest = split_wasm_file_inner(
                input, out_dir, *pre_opt, args.manifest.as_deref(), None, args.stable_names, None,
            )?;
            println!(
                "split {} -> {} (build_id={}, chunks={}{})",
                input.display(),
                out_dir.display(),
                manifest.build_id,
                manifest.chunks.len(),
                if manifest.shared.is_some() { ", shared=yes" } else { "" },
            );
            Ok(())
        }
        SplitMode::SplitTagged { input, out_dir, pre_opt, chunk_tag } => {
            let manifest = split_wasm_file_inner(
                input,
                out_dir,
                *pre_opt,
                args.manifest.as_deref(),
                Some(chunk_tag.as_str()),
                args.stable_names,
                None,
            )?;
            println!(
                "split {} -> {} (build_id={}, tag={}, chunks={}{})",
                input.display(),
                out_dir.display(),
                manifest.build_id,
                chunk_tag,
                manifest.chunks.len(),
                if manifest.shared.is_some() { ", shared=yes" } else { "" },
            );
            Ok(())
        }
        SplitMode::SplitProfile { input, out_dir, pre_opt, chunk_tag, profile } => {
            let manifest = split_wasm_file_inner(
                input,
                out_dir,
                *pre_opt,
                args.manifest.as_deref(),
                chunk_tag.as_deref(),
                args.stable_names,
                Some(profile),
            )?;
            warn_oversized_sync_chunks(
                manifest.shared.as_ref().map(|s| (s.name.as_str(), s.raw_bytes)),
                manifest.chunks.iter().map(|c| (c.name.as_str(), c.raw_bytes)),
                out_dir,
            );
            println!(
                "split {} -> {} (build_id={}, profile=yes, chunks={}{})",
                input.display(),
                out_dir.display(),
                manifest.build_id,
                manifest.chunks.len(),
                if manifest.shared.is_some() { ", shared=yes" } else { "" },
            );
            Ok(())
        }
        SplitMode::Instrument { input, output } => {
            let summary = instrument_wasm_file(input, output)?;
            println!(
                "instrumented {} -> {} (hash={:016x}, funcs={}/{}, words={})",
                input.display(),
                output.display(),
                summary.module_hash,
                summary.instrumented_funcs,
                summary.defined_funcs,
                summary.bitset_words,
            );
            Ok(())
        }
        SplitMode::FinalizeManifest { dir } => {
            let manifest = finalize_manifest_dir_with_tag(dir, args.manifest.as_deref(), None)?;
            println!(
                "finalized {} (build_id={}, chunks={}{})",
                dir.display(),
                manifest.build_id,
                manifest.chunks.len(),
                if manifest.shared.is_some() { ", shared=yes" } else { "" },
            );
            Ok(())
        }
        SplitMode::FinalizeManifestTagged { dir, chunk_tag } => {
            let manifest = finalize_manifest_dir_with_tag(
                dir,
                args.manifest.as_deref(),
                Some(chunk_tag.as_str()),
            )?;
            println!(
                "finalized {} (build_id={}, tag={}, chunks={}{})",
                dir.display(),
                manifest.build_id,
                chunk_tag,
                manifest.chunks.len(),
                if manifest.shared.is_some() { ", shared=yes" } else { "" },
            );
            Ok(())
        }
    }
}

/// Splits an in-memory WebAssembly module into `main.wasm`, optional `shared.<hash12>.wasm`,
/// `<logical>.<hash12>.wasm` chunks, and a [`SplitManifest`].
pub fn split_wasm_bytes(bytes: &[u8], pre_opt: bool) -> Result<SplitOutput, CliError> {
    split_wasm_bytes_with_tag(bytes, pre_opt, None)
}

/// Splits an in-memory WebAssembly module with an optional variant `chunk_tag` (emitting
/// `shared.<tag>.<hash12>.wasm` and `<logical>.<tag>.<hash12>.wasm` and folding `tag` into
/// `build_id`).
pub fn split_wasm_bytes_with_tag(
    bytes: &[u8],
    pre_opt: bool,
    chunk_tag: Option<&str>,
) -> Result<SplitOutput, CliError> {
    if let Some(tag) = chunk_tag {
        validate_chunk_tag(tag)?;
    }
    split_wasm_owned_with_tag(bytes.to_vec(), pre_opt, chunk_tag)
}

/// Splits an in-memory WebAssembly module using one or more recorded startup profiles.
pub fn split_wasm_bytes_with_profile(
    bytes: &[u8],
    pre_opt: bool,
    chunk_tag: Option<&str>,
    spec: &ProfileSpec,
) -> Result<SplitOutput, CliError> {
    if let Some(tag) = chunk_tag {
        validate_chunk_tag(tag)?;
    }
    Ok(split_wasm_owned_inner(bytes.to_vec(), pre_opt, chunk_tag, false, Some(spec))?.0)
}

/// Splits an in-memory WebAssembly module with explicit [`SplitOptions`] and optional startup
/// profile configuration.
pub fn split_wasm_bytes_with_options(
    bytes: &[u8],
    options: &SplitOptions,
    profile: Option<&ProfileSpec>,
) -> Result<SplitOutput, CliError> {
    if let Some(tag) = options.chunk_tag.as_deref() {
        validate_chunk_tag(tag)?;
    }
    Ok(split_wasm_owned_inner(
        bytes.to_vec(),
        options.pre_opt,
        options.chunk_tag.as_deref(),
        options.stable_names,
        profile,
    )?
    .0)
}

/// Splits an owned WebAssembly binary without copying `bytes` into `ParsedModule::raw`.
fn split_wasm_owned_with_tag(
    bytes: Vec<u8>,
    pre_opt: bool,
    chunk_tag: Option<&str>,
) -> Result<SplitOutput, CliError> {
    Ok(split_wasm_owned_inner(bytes, pre_opt, chunk_tag, false, None)?.0)
}

#[derive(Default)]
struct ProfileSidecars {
    cold_layout: Vec<(String, Vec<String>)>,
    slot_map: Vec<SlotMapEntry>,
}

fn split_wasm_owned_inner(
    bytes: Vec<u8>,
    pre_opt: bool,
    chunk_tag: Option<&str>,
    stable_names: bool,
    profile: Option<&ProfileSpec>,
) -> Result<(SplitOutput, ProfileSidecars), CliError> {
    if let Some(tag) = chunk_tag {
        validate_chunk_tag(tag)?;
    }
    let module_hash = profile.map(|_| compute_profile_module_hash(&bytes));
    let mut parsed = parse_wasm_module_owned(bytes)?;
    let mut hot_from_profile = match (profile, module_hash) {
        (Some(spec), Some(hash)) => Some(resolve_hot_funcs(&parsed, hash, spec)?),
        _ => None,
    };
    icf::fold_identical_funcs(&mut parsed)?;
    let (plan, profile_stubs, profile_loader_slot, sidecars) =
        match (profile, hot_from_profile.as_mut()) {
            (Some(spec), Some(hot)) => {
                remap_hot_after_icf(&parsed, hot);
                let p = build_profile_split_plan_with_options(
                    &parsed,
                    hot,
                    spec.max_chunk_bytes,
                    stable_names,
                    spec.previous_layout.as_ref(),
                )?;
                (
                    p.plan,
                    p.stubs,
                    p.loader_slot,
                    ProfileSidecars { cold_layout: p.cold_layout, slot_map: p.slot_map },
                )
            }
            _ => (
                build_split_plan_with_options(&parsed, stable_names)?,
                Vec::new(),
                None,
                ProfileSidecars::default(),
            ),
        };

    // 1. Emit, validate, and hash modules in parallel (most defined functions first), keeping
    // `[main, shared?, ..chunks]` slots so output order and lowest-index errors stay identical.
    let mut tasks: Vec<(&str, &ModulePlan)> =
        Vec::with_capacity(1 + usize::from(plan.shared.is_some()) + plan.chunks.len());
    tasks.push((MAIN_MODULE_NAME, &plan.main));
    if let Some(shared_plan) = &plan.shared {
        tasks.push((SHARED_CHUNK_NAME, shared_plan));
    }
    for chunk_plan in &plan.chunks {
        tasks.push((chunk_plan.name.as_str(), chunk_plan));
    }
    let weights: Vec<u64> = tasks.iter().map(|(_, p)| p.defined_funcs.len() as u64).collect();
    let parsed_ref = &parsed;
    let tasks_ref = tasks.as_slice();
    let stubs_ref = profile_stubs.as_slice();
    let emitted = try_run_parallel_lpt(&weights, |idx| {
        let (name, module_plan) = tasks_ref[idx];
        let mut bytes = emit_module_with_names(parsed_ref, module_plan, pre_opt)?;
        if idx == 0
            && let Some(loader_slot) = profile_loader_slot
            && !stubs_ref.is_empty()
        {
            bytes = inject_placeholder_stubs(&bytes, parsed_ref, stubs_ref, loader_slot)?;
        }
        let hash = chunk_hash_hex(name, &bytes);
        Ok((bytes, hash))
    })?;
    let mut emitted_iter = emitted.into_iter();
    let (mut main_canon, main_hash) =
        emitted_iter.next().ok_or_else(|| CliError::new("missing emitted main module"))?;
    let shared_emitted = match &plan.shared {
        Some(shared_plan) => {
            let (bytes, hash) =
                emitted_iter.next().ok_or_else(|| CliError::new("missing emitted shared module"))?;
            let file = format_chunk_filename(SHARED_CHUNK_NAME, &hash, chunk_tag);
            Some((shared_plan, bytes, hash, file))
        }
        None => None,
    };
    let mut chunks_emitted = Vec::with_capacity(plan.chunks.len());
    for (chunk_plan, (bytes, hash)) in plan.chunks.iter().zip(emitted_iter) {
        let file = format_chunk_filename(&chunk_plan.name, &hash, chunk_tag);
        chunks_emitted.push((chunk_plan, bytes, hash, file));
    }

    // 2. Compute unified 16-hex-char `rune_build_id` from all output module hashes (+ optional tag).
    let mut hash_inputs: Vec<(&str, &str)> = Vec::new();
    hash_inputs.push((MAIN_MODULE_NAME, main_hash.as_str()));
    if let Some((_, _, ref sh, _)) = shared_emitted {
        hash_inputs.push((SHARED_CHUNK_NAME, sh.as_str()));
    }
    for (chunk_plan, _, hash, _) in &chunks_emitted {
        hash_inputs.push((chunk_plan.name.as_str(), hash.as_str()));
    }
    let build_id = compute_build_id_with_tag(&hash_inputs, chunk_tag);

    // 3. Stamp `rune_build_id` into `main.wasm` ONLY; keep chunks strictly content-addressed.
    let mut files = BTreeMap::new();
    let main_file = "main.wasm".to_string();
    append_build_id_validated_in_place(&mut main_canon, &build_id);
    let main_stamped = main_canon;
    let brotli_sizes = {
        let mut payloads = Vec::with_capacity(
            1 + usize::from(shared_emitted.is_some()) + chunks_emitted.len(),
        );
        payloads.push(main_stamped.as_slice());
        if let Some((_, bytes, _, _)) = &shared_emitted {
            payloads.push(bytes.as_slice());
        }
        for (_, bytes, _, _) in &chunks_emitted {
            payloads.push(bytes.as_slice());
        }
        measure_brotli_bytes_batch(&payloads, pre_opt)
    };
    let mut brotli_iter = brotli_sizes.into_iter();
    let main_artifact = MainArtifact {
        file: main_file.clone(),
        hash: main_hash,
        raw_bytes: main_stamped.len() as u64,
        brotli_bytes: brotli_iter.next().flatten(),
    };
    files.insert(main_file, main_stamped);

    let shared_artifact = match shared_emitted {
        Some((shared_plan, bytes, hash, file)) => {
            let art = ChunkArtifact {
                name: SHARED_CHUNK_NAME.to_string(),
                file: file.clone(),
                hash,
                raw_bytes: bytes.len() as u64,
                brotli_bytes: brotli_iter.next().flatten(),
                imports: shared_plan.manifest_imports.clone(),
                split_points: shared_plan.split_point_symbols.clone(),
            };
            files.insert(file, bytes);
            Some(art)
        }
        None => None,
    };

    let mut chunk_artifacts = Vec::with_capacity(chunks_emitted.len());
    for (chunk_plan, bytes, hash, file) in chunks_emitted {
        let art = ChunkArtifact {
            name: chunk_plan.name.clone(),
            file: file.clone(),
            hash,
            raw_bytes: bytes.len() as u64,
            brotli_bytes: brotli_iter.next().flatten(),
            imports: chunk_plan.manifest_imports.clone(),
            split_points: chunk_plan.split_point_symbols.clone(),
        };
        files.insert(file, bytes);
        chunk_artifacts.push(art);
    }

    let manifest = SplitManifest {
        build_id,
        chunk_tag: chunk_tag.map(str::to_string),
        main: main_artifact,
        shared: shared_artifact,
        chunks: chunk_artifacts,
    };
    Ok((SplitOutput { manifest, files }, sidecars))
}

/// Reads `input`, splits it, and writes all `.wasm` files and the JSON manifest to `out_dir`.
pub fn split_wasm_file(
    input: &Path,
    out_dir: &Path,
    pre_opt: bool,
    manifest_override: Option<&Path>,
) -> Result<SplitManifest, CliError> {
    split_wasm_file_with_tag(input, out_dir, pre_opt, manifest_override, None)
}

/// Reads `input`, splits it with an optional variant `chunk_tag`, and writes all `.wasm` files
/// and the JSON manifest to `out_dir`.
pub fn split_wasm_file_with_tag(
    input: &Path,
    out_dir: &Path,
    pre_opt: bool,
    manifest_override: Option<&Path>,
    chunk_tag: Option<&str>,
) -> Result<SplitManifest, CliError> {
    let bytes = fs::read(input).map_err(|err| {
        error_fmt(format_args!(
            "failed to read input wasm {}: {err}",
            input.display()
        ))
    })?;
    let output = split_wasm_owned_with_tag(bytes, pre_opt, chunk_tag)?;
    write_split_output(output, out_dir, manifest_override)
}

/// Reads `input`, splits it using recorded startup profile(s), and writes all `.wasm` files and
/// the JSON manifest to `out_dir`.
pub fn split_wasm_file_with_profile(
    input: &Path,
    out_dir: &Path,
    pre_opt: bool,
    manifest_override: Option<&Path>,
    chunk_tag: Option<&str>,
    profile: &ProfileOptions,
) -> Result<SplitManifest, CliError> {
    split_wasm_file_inner(input, out_dir, pre_opt, manifest_override, chunk_tag, false, Some(profile))
}

fn split_wasm_file_inner(
    input: &Path,
    out_dir: &Path,
    pre_opt: bool,
    manifest_override: Option<&Path>,
    chunk_tag: Option<&str>,
    stable_names: bool,
    profile: Option<&ProfileOptions>,
) -> Result<SplitManifest, CliError> {
    let spec = profile.map(ProfileOptions::load).transpose()?;
    let bytes = fs::read(input).map_err(|err| {
        error_fmt(format_args!("failed to read input wasm {}: {err}", input.display()))
    })?;
    let (output, sidecars) =
        split_wasm_owned_inner(bytes, pre_opt, chunk_tag, stable_names, spec.as_ref())?;
    let manifest = write_split_output(output, out_dir, manifest_override)?;
    if let Some(layout_path) = profile.and_then(|p| p.layout_out.as_deref()) {
        if let Some(parent) = layout_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|err| {
                error_fmt(format_args!(
                    "failed to create layout directory {}: {err}",
                    parent.display()
                ))
            })?;
        }
        fs::write(layout_path, format_cold_layout(&sidecars.cold_layout)).map_err(|err| {
            error_fmt(format_args!(
                "failed to write split layout {}: {err}",
                layout_path.display()
            ))
        })?;
    }
    if let Some(slots_path) = profile.and_then(|p| p.slots_out.as_deref()) {
        if let Some(parent) = slots_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|err| {
                error_fmt(format_args!(
                    "failed to create slot map directory {}: {err}",
                    parent.display()
                ))
            })?;
        }
        fs::write(slots_path, format_slot_map(&sidecars.slot_map)).map_err(|err| {
            error_fmt(format_args!(
                "failed to write split slot map {}: {err}",
                slots_path.display()
            ))
        })?;
    }
    Ok(manifest)
}

fn write_split_output(
    output: SplitOutput,
    out_dir: &Path,
    manifest_override: Option<&Path>,
) -> Result<SplitManifest, CliError> {
    fs::create_dir_all(out_dir).map_err(|err| {
        error_fmt(format_args!(
            "failed to create output directory {}: {err}",
            out_dir.display()
        ))
    })?;
    for (filename, wasm_bytes) in &output.files {
        let dest = out_dir.join(filename);
        fs::write(&dest, wasm_bytes).map_err(|err| {
            error_fmt(format_args!(
                "failed to write emitted wasm {}: {err}",
                dest.display()
            ))
        })?;
    }

    let manifest_path = resolve_manifest_path(out_dir, manifest_override);
    if let Some(parent) = manifest_path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            error_fmt(format_args!(
                "failed to create manifest directory {}: {err}",
                parent.display()
            ))
        })?;
    }
    let json = output.manifest.to_json_string()?;
    fs::write(&manifest_path, json).map_err(|err| {
        error_fmt(format_args!(
            "failed to write split manifest {}: {err}",
            manifest_path.display()
        ))
    })?;
    Ok(output.manifest)
}