//! Offline WGSL -> SPIR-V 1.3 precompiler for Rune's built-in shader libraries.
//!
//! Compiles every built-in WGSL shader in `rune-render`, `rune-gpu`, `rune-fx`, `rune-light`, and
//! `rune-media` to SPIR-V 1.3 via vendored `naga`, sanitizes Vulkan 1.1+ standalone SPIR-V layout
//! decorations (`VUID-StandaloneSpirv-None-10684`), validates every emitted SPIR-V binary through
//! `spirv-val --target-env vulkan1.1` (when available / required) and a full
//! `naga::front::spv::Frontend` + `naga::valid::Validator` round-trip, packs deduplicated
//! word-aligned `.spv` archives, and writes sorted Rust lookup tables with archive BLAKE3 digests.

mod blake3;
mod inventory;
mod spirv_fix;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use inventory::{Bucket, ShaderSpec};
use naga::back::spv;
use naga::front::spv as spv_in;
use naga::proc::{BoundsCheckPolicies, BoundsCheckPolicy};
use naga::valid::{Capabilities, ValidationFlags, Validator};

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_VERSION_1_3: u32 = 0x0001_0300;

struct CompiledEntry {
    key: String,
    label: String,
    words: Vec<u32>,
}

struct PackedRow {
    key: String,
    word_offset: u32,
    word_len: u32,
}

struct PackedBucket {
    bytes: Vec<u8>,
    archive_blake3: String,
    rows: Vec<PackedRow>,
    unique_modules: usize,
    shader_count: usize,
}

fn canonical_variant_key(short_hash: &str, constants: &[(&str, f64)]) -> String {
    if constants.is_empty() {
        return short_hash.to_owned();
    }
    let mut sorted: Vec<(&str, f64)> = constants
        .iter()
        .map(|&(k, v)| (k, if v == 0.0 { 0.0 } else { v }))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut key = String::with_capacity(short_hash.len() + 1 + sorted.len() * 12);
    key.push_str(short_hash);
    key.push('|');
    for (idx, (name, val)) in sorted.iter().enumerate() {
        if idx > 0 {
            key.push(',');
        }
        let _ = write!(&mut key, "{name}={val}");
    }
    key
}

fn spv_options() -> spv::Options<'static> {
    let mut opts = spv::Options {
        lang_version: (1, 3),
        flags: spv::WriterFlags::FORCE_POINT_SIZE,
        fake_missing_bindings: true,
        binding_map: BTreeMap::new(),
        capabilities: None,
        bounds_check_policies: BoundsCheckPolicies {
            index: BoundsCheckPolicy::Restrict,
            buffer: BoundsCheckPolicy::Restrict,
            image_load: BoundsCheckPolicy::Restrict,
            binding_array: BoundsCheckPolicy::Unchecked,
        },
        zero_initialize_workgroup_memory: spv::ZeroInitializeWorkgroupMemoryMode::Polyfill,
        force_loop_bounding: true,
        ray_query_initialization_tracking: true,
        trace_ray_argument_validation: true,
        use_storage_input_output_16: false,
        debug_info: None,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: true,
        emit_int_div_checks: true,
    };
    opts.flags.remove(spv::WriterFlags::DEBUG);
    opts.flags.remove(spv::WriterFlags::ADJUST_COORDINATE_SPACE);
    opts.flags.remove(spv::WriterFlags::LABEL_VARYINGS);
    opts
}

fn collect_entry_points(module: &naga::Module) -> BTreeSet<(naga::ShaderStage, String)> {
    module
        .entry_points
        .iter()
        .map(|ep| (ep.stage, ep.name.clone()))
        .collect()
}

fn collect_bindings(module: &naga::Module) -> BTreeSet<(u32, u32)> {
    module
        .global_variables
        .iter()
        .filter_map(|(_, gv)| gv.binding.map(|rb| (rb.group, rb.binding)))
        .collect()
}

fn is_vector_expr(
    module: &naga::Module,
    func: &naga::Function,
    handle: naga::Handle<naga::Expression>,
) -> bool {
    match func.expressions[handle] {
        naga::Expression::Splat { .. }
        | naga::Expression::Swizzle { .. }
        | naga::Expression::Compose { .. } => true,
        naga::Expression::Constant(c) => matches!(
            module.types[module.constants[c].ty].inner,
            naga::TypeInner::Vector { .. }
        ),
        naga::Expression::FunctionArgument(i) => func
            .arguments
            .get(i as usize)
            .is_some_and(|a| matches!(module.types[a.ty].inner, naga::TypeInner::Vector { .. })),
        naga::Expression::Load { pointer } => match func.expressions[pointer] {
            naga::Expression::LocalVariable(lv) => matches!(
                module.types[func.local_variables[lv].ty].inner,
                naga::TypeInner::Vector { .. }
            ),
            _ => false,
        },
        naga::Expression::Binary { left, .. } | naga::Expression::Select { accept: left, .. } => {
            is_vector_expr(module, func, left)
        }
        naga::Expression::As { expr, .. } | naga::Expression::Unary { expr, .. } => {
            is_vector_expr(module, func, expr)
        }
        _ => false,
    }
}

/// Works around two known Naga `spv-in` frontend lowering mismatches against valid SPIR-V 1.3
/// emitted by Naga `spv-out`:
/// 1. Vector `OpLogicalAnd`/`OpLogicalOr` (valid per SPIR-V 1.3 §3.32.16) lowered to scalar-only
///    `BinaryOperator::LogicalAnd`/`LogicalOr`.
/// 2. `GLSL.std.450 UMin(i32, u32) -> u32` lowered to `MathFunction::Min(i32, u32)`.
fn fixup_spv_in_quirks(module: &mut naga::Module) {
    let mut bool_fixups: Vec<(usize, naga::Handle<naga::Expression>, naga::BinaryOperator)> =
        Vec::new();
    for (func_idx, (_, func)) in module.functions.iter().enumerate() {
        for (expr_handle, expr) in func.expressions.iter() {
            if let naga::Expression::Binary { op, left, .. } = *expr {
                let replacement = match op {
                    naga::BinaryOperator::LogicalAnd => naga::BinaryOperator::And,
                    naga::BinaryOperator::LogicalOr => naga::BinaryOperator::InclusiveOr,
                    _ => continue,
                };
                let is_vec_bool = match func.expressions[left] {
                    naga::Expression::Binary {
                        op:
                            naga::BinaryOperator::Equal
                            | naga::BinaryOperator::NotEqual
                            | naga::BinaryOperator::Less
                            | naga::BinaryOperator::LessEqual
                            | naga::BinaryOperator::Greater
                            | naga::BinaryOperator::GreaterEqual
                            | naga::BinaryOperator::LogicalAnd
                            | naga::BinaryOperator::LogicalOr
                            | naga::BinaryOperator::And
                            | naga::BinaryOperator::InclusiveOr,
                        left: inner_l,
                        ..
                    } => is_vector_expr(module, func, inner_l),
                    _ => is_vector_expr(module, func, left),
                };
                if is_vec_bool {
                    bool_fixups.push((func_idx, expr_handle, replacement));
                }
            }
        }
    }
    for (func_idx, expr_handle, replacement) in bool_fixups {
        if let Some((_, func)) = module.functions.iter_mut().nth(func_idx)
            && let naga::Expression::Binary { op, .. } = &mut func.expressions[expr_handle]
        {
            *op = replacement;
        }
    }
}

fn is_known_spv_in_umin_signedness_bug(
    module: &naga::Module,
    err: &naga::WithSpan<naga::valid::ValidationError>,
) -> bool {
    if let naga::valid::ValidationError::Function {
        handle,
        source:
            naga::valid::FunctionError::Expression {
                handle: expr_handle,
                source:
                    naga::valid::ExpressionError::Type(
                        naga::proc::ResolveError::BuiltinArgumentsInvalid(name),
                    ),
            },
        ..
    } = err.as_inner()
        && name == "Min"
    {
        let func = &module.functions[*handle];
        if let naga::Expression::Math {
            fun: naga::MathFunction::Min,
            arg1: Some(_),
            arg2: None,
            arg3: None,
            ..
        } = func.expressions[*expr_handle]
        {
            return true;
        }
    }
    false
}

fn run_spirv_val(label: &str, words: &[u32], spirv_val_bin: &str) -> Result<(), String> {
    let mut child = Command::new(spirv_val_bin)
        .args(["--target-env", "vulkan1.1", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{label}: failed to spawn {spirv_val_bin}: {e}"))?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("{label}: failed to open stdin for {spirv_val_bin}"))?;
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for w in words {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        stdin
            .write_all(&bytes)
            .map_err(|e| format!("{label}: failed to write SPIR-V to {spirv_val_bin}: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("{label}: failed waiting on {spirv_val_bin}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "{label}: spirv-val --target-env vulkan1.1 failed:\n{stderr}{stdout}"
        ));
    }
    Ok(())
}

fn validate_spirv_roundtrip(
    label: &str,
    expected_entries: &BTreeSet<(naga::ShaderStage, String)>,
    expected_bindings: &BTreeSet<(u32, u32)>,
    words: &[u32],
    spirv_val_bin: Option<&str>,
) -> Result<(), String> {
    if words.len() < 5 {
        return Err(format!("{label}: SPIR-V stream too short ({} words)", words.len()));
    }
    if words[0] != SPIRV_MAGIC {
        return Err(format!(
            "{label}: bad SPIR-V magic 0x{:08x} (expected 0x{SPIRV_MAGIC:08x})",
            words[0]
        ));
    }
    if words[1] != SPIRV_VERSION_1_3 {
        return Err(format!(
            "{label}: unexpected SPIR-V version 0x{:08x} (expected 0x{SPIRV_VERSION_1_3:08x})",
            words[1]
        ));
    }
    spirv_fix::verify_vulkan_layout_rules(label, words)?;
    if let Some(bin) = spirv_val_bin {
        run_spirv_val(label, words, bin)?;
    }

    let opts = spv_in::Options {
        adjust_coordinate_space: false,
        strict_capabilities: true,
        block_ctx_dump_prefix: None,
    };
    let mut rt_module = spv_in::Frontend::new(words.iter().copied(), &opts)
        .parse()
        .map_err(|e| format!("{label}: SPIR-V round-trip parse failed: {e:?}"))?;
    fixup_spv_in_quirks(&mut rt_module);
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::all());
    if let Err(err) = validator.validate(&rt_module)
        && !is_known_spv_in_umin_signedness_bug(&rt_module, &err)
    {
        return Err(format!("{label}: SPIR-V round-trip validation failed: {err:#?}"));
    }

    let rt_entries = collect_entry_points(&rt_module);
    if &rt_entries != expected_entries {
        return Err(format!(
            "{label}: entry point mismatch after SPIR-V round-trip: expected {expected_entries:?}, got {rt_entries:?}"
        ));
    }
    let rt_bindings = collect_bindings(&rt_module);
    for binding in &rt_bindings {
        if !expected_bindings.contains(binding) {
            return Err(format!(
                "{label}: unexpected binding {binding:?} in SPIR-V (WGSL bindings: {expected_bindings:?})"
            ));
        }
    }
    if expected_bindings.is_empty() != rt_bindings.is_empty() {
        return Err(format!(
            "{label}: binding presence mismatch: expected {expected_bindings:?}, got {rt_bindings:?}"
        ));
    }
    Ok(())
}

fn compile_shader_spec(
    spec: &ShaderSpec,
    options: &spv::Options<'static>,
    spirv_val_bin: Option<&str>,
) -> Result<Vec<CompiledEntry>, String> {
    let full_hash = blake3::blake3_hex(spec.wgsl.as_bytes());
    let short_hash = &full_hash[..32];

    let module = naga::front::wgsl::parse_str(&spec.wgsl)
        .map_err(|e| format!("{}: WGSL parse failed:\n{}", spec.label, e.emit_to_string(&spec.wgsl)))?;
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::all());
    let info = validator
        .validate(&module)
        .map_err(|e| format!("{}: WGSL validation failed: {e}", spec.label))?;

    let expected_entries = collect_entry_points(&module);
    let expected_bindings = collect_bindings(&module);

    let mut variant_sets: Vec<Vec<(&'static str, f64)>> =
        Vec::with_capacity(1 + spec.override_variants.len());
    variant_sets.push(Vec::new());
    variant_sets.extend(spec.override_variants.iter().cloned());

    let mut compiled = Vec::with_capacity(variant_sets.len());
    for constants in variant_sets {
        let key = canonical_variant_key(short_hash, &constants);
        let label = if constants.is_empty() {
            spec.label.to_owned()
        } else {
            format!("{} ({constants:?})", spec.label)
        };

        let mut words = if !module.overrides.is_empty() || !constants.is_empty() {
            let pc: naga::back::PipelineConstants = constants
                .iter()
                .map(|&(k, v)| (k.to_owned(), v))
                .collect();
            let (resolved_mod, resolved_info) =
                naga::back::pipeline_constants::process_overrides(&module, &info, None, &pc)
                    .map_err(|e| format!("{label}: process_overrides failed: {e:?}"))?;
            spv::write_vec(&resolved_mod, &resolved_info, options, None)
                .map_err(|e| format!("{label}: spv::write_vec failed: {e:?}"))?
        } else {
            spv::write_vec(&module, &info, options, None)
                .map_err(|e| format!("{label}: spv::write_vec failed: {e:?}"))?
        };

        spirv_fix::sanitize_vulkan_array_strides(&mut words)?;
        validate_spirv_roundtrip(
            &label,
            &expected_entries,
            &expected_bindings,
            &words,
            spirv_val_bin,
        )?;
        compiled.push(CompiledEntry { key, label, words });
    }
    Ok(compiled)
}

fn pack_bucket(shader_count: usize, mut entries: Vec<CompiledEntry>) -> Result<PackedBucket, String> {
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    for pair in entries.windows(2) {
        if pair[0].key == pair[1].key {
            return Err(format!(
                "duplicate SPIR-V key {} ({} vs {})",
                pair[0].key, pair[0].label, pair[1].label
            ));
        }
    }

    let mut bytes = Vec::new();
    let mut rows = Vec::with_capacity(entries.len());
    let mut dedup: BTreeMap<String, (u32, u32)> = BTreeMap::new();

    for entry in entries {
        let mut word_bytes = Vec::with_capacity(entry.words.len() * 4);
        for w in &entry.words {
            word_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let spv_hash = blake3::blake3_hex(&word_bytes);
        let (word_offset, word_len) = if let Some(&span) = dedup.get(&spv_hash) {
            span
        } else {
            let offset = u32::try_from(bytes.len() / 4)
                .map_err(|_| "SPIR-V archive exceeded u32 word offset".to_owned())?;
            let len = u32::try_from(entry.words.len())
                .map_err(|_| "SPIR-V module exceeded u32 word length".to_owned())?;
            bytes.extend_from_slice(&word_bytes);
            dedup.insert(spv_hash, (offset, len));
            (offset, len)
        };
        rows.push(PackedRow {
            key: entry.key,
            word_offset,
            word_len,
        });
    }

    let archive_blake3 = blake3::blake3_hex(&bytes);
    Ok(PackedBucket {
        bytes,
        archive_blake3,
        rows,
        unique_modules: dedup.len(),
        shader_count,
    })
}

fn format_entries_array(const_name: &str, rows: &[PackedRow], entry_ty: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "#[rustfmt::skip]");
    let _ = writeln!(out, "pub(crate) const {const_name}: &[{entry_ty}] = &[");
    for row in rows {
        let _ = writeln!(
            out,
            "    {entry_ty} {{ key: {:?}, word_offset: {}, word_len: {} }},",
            row.key, row.word_offset, row.word_len
        );
    }
    out.push_str("];\n");
    out
}

fn render_gpu_table(core: &PackedBucket, effects: &PackedBucket) -> String {
    let mut out = format!(
        "// Generated by `tools/shader-precompile` (`scripts/precompile-spv-shaders.sh`).\n\
         // Sorted SPIR-V 1.3 lookup tables for `builtin_vulkan.spv` and `effects_vulkan.spv`.\n\n\
         use crate::builtin_spv::BuiltinSpvEntry;\n\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const CORE_ARCHIVE_BLAKE3: &str = {:?};\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const EFFECTS_ARCHIVE_BLAKE3: &str = {:?};\n\n",
        core.archive_blake3, effects.archive_blake3
    );
    out.push_str(&format_entries_array("CORE_ENTRIES", &core.rows, "BuiltinSpvEntry"));
    out.push('\n');
    out.push_str(&format_entries_array("EFFECTS_ENTRIES", &effects.rows, "BuiltinSpvEntry"));
    out
}

fn render_crate_table(label: &str, bucket: &PackedBucket) -> String {
    let mut out = format!(
        "// Generated by `tools/shader-precompile` (`scripts/precompile-spv-shaders.sh`).\n\
         // Sorted SPIR-V 1.3 lookup table for `{label}`.\n\n\
         use rune_gpu::BuiltinSpvEntry;\n\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const ARCHIVE_BLAKE3: &str = {:?};\n\n",
        bucket.archive_blake3
    );
    out.push_str(&format_entries_array("ENTRIES", &bucket.rows, "BuiltinSpvEntry"));
    out
}

fn write_or_check(
    root: &Path,
    rel: &str,
    content: &[u8],
    is_text: bool,
    check_only: bool,
) -> Result<(), String> {
    let path = root.join(rel);
    if check_only {
        let existing = std::fs::read(&path)
            .map_err(|e| format!("missing generated artifact {rel}: {e}"))?;
        let matches = if is_text {
            let existing_lf = String::from_utf8_lossy(&existing).replace("\r\n", "\n");
            let expected_lf = String::from_utf8_lossy(content).replace("\r\n", "\n");
            existing_lf == expected_lf
        } else {
            existing == content
        };
        if !matches {
            return Err(format!(
                "stale generated artifact {rel} (actual {} bytes, expected {} bytes); run scripts/precompile-spv-shaders.sh",
                existing.len(),
                content.len()
            ));
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, content).map_err(|e| format!("failed to write {rel}: {e}"))
}

fn run() -> Result<(), String> {
    let mut repo_root = PathBuf::from(".");
    let mut check_only = false;
    let mut require_spirv_val = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--check" => check_only = true,
            "--require-spirv-val" => require_spirv_val = true,
            "--repo" => {
                let val = args.next().ok_or("--repo requires a path argument")?;
                repo_root = PathBuf::from(val);
            }
            "--help" | "-h" => {
                println!("usage: shader-precompile [--repo <path>] [--check] [--require-spirv-val]");
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let spirv_val_bin = Command::new("spirv-val")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
        .then_some("spirv-val");
    if require_spirv_val && spirv_val_bin.is_none() {
        return Err("--require-spirv-val set, but spirv-val was not found on PATH".to_owned());
    }

    let specs = inventory::load_inventory(&repo_root);
    let options = spv_options();

    let mut per_bucket_entries: BTreeMap<Bucket, Vec<CompiledEntry>> = BTreeMap::new();
    let mut per_bucket_shaders: BTreeMap<Bucket, usize> = BTreeMap::new();
    for bucket in Bucket::ALL {
        per_bucket_entries.insert(bucket, Vec::new());
        per_bucket_shaders.insert(bucket, 0);
    }

    for spec in &specs {
        let compiled = compile_shader_spec(spec, &options, spirv_val_bin)?;
        *per_bucket_shaders.get_mut(&spec.bucket).unwrap() += 1;
        per_bucket_entries.get_mut(&spec.bucket).unwrap().extend(compiled);
    }

    let mut seen_keys: BTreeMap<String, Bucket> = BTreeMap::new();
    for (bucket, entries) in &per_bucket_entries {
        for entry in entries {
            if let Some(prev) = seen_keys.insert(entry.key.clone(), *bucket) {
                return Err(format!(
                    "SPIR-V key {} appears in both {:?} and {:?}",
                    entry.key, prev, bucket
                ));
            }
        }
    }

    let mut packed: BTreeMap<Bucket, PackedBucket> = BTreeMap::new();
    for bucket in Bucket::ALL {
        let entries = per_bucket_entries.remove(&bucket).unwrap();
        let shader_count = per_bucket_shaders[&bucket];
        packed.insert(bucket, pack_bucket(shader_count, entries)?);
    }

    let mut total_bytes = 0usize;
    let mut total_entries = 0usize;
    let mut total_unique = 0usize;
    for bucket in Bucket::ALL {
        let data = &packed[&bucket];
        let rel = bucket.archive_rel_path();
        write_or_check(&repo_root, rel, &data.bytes, false, check_only)?;
        total_bytes += data.bytes.len();
        total_entries += data.rows.len();
        total_unique += data.unique_modules;
        println!(
            "{} {:<52} {:>7} B  ({:>2} shaders, {:>2} entries, {:>2} unique SPIR-V)",
            if check_only { "ok   " } else { "wrote" },
            rel,
            data.bytes.len(),
            data.shader_count,
            data.rows.len(),
            data.unique_modules,
        );
    }

    let gpu_table = render_gpu_table(&packed[&Bucket::Core], &packed[&Bucket::Effects]);
    write_or_check(
        &repo_root,
        "crates/rune-gpu/src/spv_table.rs",
        gpu_table.as_bytes(),
        true,
        check_only,
    )?;

    let crate_tables = [
        (Bucket::Fx, "rune-fx", "crates/rune-fx/src/spv_table.rs"),
        (Bucket::Light, "rune-light", "crates/rune-light/src/spv_table.rs"),
        (Bucket::Media, "rune-media", "crates/rune-media/src/native_surface/spv_table.rs"),
    ];
    for (bucket, label, rel) in crate_tables {
        let table = render_crate_table(label, &packed[&bucket]);
        write_or_check(&repo_root, rel, table.as_bytes(), true, check_only)?;
    }

    println!(
        "summary: {} shaders, {} lookup entries, {} unique SPIR-V 1.3 modules, {} bytes total (all round-trip validated{})",
        specs.len(),
        total_entries,
        total_unique,
        total_bytes,
        if spirv_val_bin.is_some() { " + spirv-val vulkan1.1" } else { "" },
    );
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}