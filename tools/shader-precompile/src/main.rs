//! Offline WGSL -> SPIR-V 1.3 and DXBC SM 5.1 precompiler for Rune's built-in shader libraries.
//!
//! Uses published crates.io `naga = "30.0.1"` (completely independent of `vendor/naga`) with
//! token/comment-aware source-level `override` specialization (immune to `gfx-rs/wgpu#7793`),
//! sanitizes Vulkan 1.1+ standalone SPIR-V layout decorations (`VUID-StandaloneSpirv-None-10684`),
//! validates every emitted SPIR-V binary through `spirv-val --target-env vulkan1.1` (when
//! available / required) and a full `naga::front::spv::Frontend` + `naga::valid::Validator`
//! round-trip, packs deduplicated `.spv` / `.dxbc` archives, and writes sorted Rust lookup tables
//! with archive BLAKE3 digests.

mod blake3;
mod dxbc_fxc;
mod dxbc_gen;
mod inventory;
mod prune;
mod spirv_fix;
#[cfg(test)]
mod spv_tests;
#[cfg(test)]
mod webgl_tests;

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

pub(crate) fn canonical_variant_key(short_hash: &str, constants: &[(&str, f64)]) -> String {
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
        write!(&mut key, "{name}={val}").ok();
    }
    key
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Strips `//` line comments and nested `/* ... */` block comments from a WGSL snippet while
/// preserving token separation.
fn strip_wgsl_comments(s: &str) -> String {
    let b = s.as_bytes();
    let mut i = 0usize;
    let mut out = String::with_capacity(s.len());
    while i < b.len() {
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
        } else if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            let mut depth = 1u32;
            while i < b.len() && depth > 0 {
                if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && i + 1 < b.len() && b[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Token/comment-aware source-level `[@id(N)] override NAME[: TYPE][ = DEFAULT];` ->
/// `const NAME[: TYPE] = VALUE;` specializer.
///
/// Properly skips `//` line comments, nested `/* ... */` block comments, and braces, and handles
/// multiline, attributed (`@id(...)`), or trailing-comment `override` declarations cleanly.
pub(crate) fn specialize_overrides(wgsl: &str, constants: &[(&str, f64)]) -> String {
    if !wgsl.contains("override") {
        return wgsl.to_owned();
    }
    let b = wgsl.as_bytes();
    let len = b.len();
    let mut out = String::with_capacity(len + 32);
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut pending_id_attr: Option<usize> = None;

    while i < len {
        // Preserve line comments verbatim.
        if b[i] == b'/' && i + 1 < len && b[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && b[i] != b'\n' {
                i += 1;
            }
            out.push_str(&wgsl[start..i]);
            continue;
        }
        // Preserve nested block comments verbatim.
        if b[i] == b'/' && i + 1 < len && b[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut depth = 1u32;
            while i < len && depth > 0 {
                if b[i] == b'/' && i + 1 < len && b[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && i + 1 < len && b[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            out.push_str(&wgsl[start..i]);
            continue;
        }
        if b[i] == b'{' {
            brace_depth += 1;
            pending_id_attr = None;
            out.push('{');
            i += 1;
            continue;
        }
        if b[i] == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            pending_id_attr = None;
            out.push('}');
            i += 1;
            continue;
        }
        // Track top-level `@id(...)` attribute so it is stripped when converting `override` -> `const`.
        if brace_depth == 0 && b[i] == b'@' && wgsl[i..].starts_with("@id") {
            let attr_out_start = out.len();
            let mut j = i + 3;
            while j < len && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && b[j] == b'(' {
                let mut pd = 1u32;
                j += 1;
                while j < len && pd > 0 {
                    if b[j] == b'(' {
                        pd += 1;
                    } else if b[j] == b')' {
                        pd -= 1;
                    }
                    j += 1;
                }
                pending_id_attr = Some(attr_out_start);
                out.push_str(&wgsl[i..j]);
                i = j;
                continue;
            }
        }
        // Match top-level `override` keyword token.
        if brace_depth == 0
            && wgsl[i..].starts_with("override")
            && (i == 0 || !is_ident_byte(b[i - 1]))
            && i + 8 < len
            && !is_ident_byte(b[i + 8])
        {
            // Scan forward to terminating `;`, skipping nested comments.
            let mut j = i + 8;
            while j < len && b[j] != b';' {
                if b[j] == b'/' && j + 1 < len && b[j + 1] == b'/' {
                    j += 2;
                    while j < len && b[j] != b'\n' {
                        j += 1;
                    }
                } else if b[j] == b'/' && j + 1 < len && b[j + 1] == b'*' {
                    j += 2;
                    let mut d = 1u32;
                    while j < len && d > 0 {
                        if b[j] == b'/' && j + 1 < len && b[j + 1] == b'*' {
                            d += 1;
                            j += 2;
                        } else if b[j] == b'*' && j + 1 < len && b[j + 1] == b'/' {
                            d -= 1;
                            j += 2;
                        } else {
                            j += 1;
                        }
                    }
                } else {
                    j += 1;
                }
            }
            if j < len && b[j] == b';' {
                let decl = strip_wgsl_comments(&wgsl[i + 8..j]);
                let (lhs, default_opt) = match decl.split_once('=') {
                    Some((l, r)) => (l.trim(), Some(r.trim())),
                    None => (decl.trim(), None),
                };
                let (name, ty_opt) = match lhs.split_once(':') {
                    Some((n, t)) => (n.trim(), Some(t.trim())),
                    None => (lhs.trim(), None),
                };
                if let Some(attr_pos) = pending_id_attr.take() {
                    out.truncate(attr_pos);
                }
                let ty_str = ty_opt.unwrap_or("");
                let is_bool_inferred = ty_str == "bool"
                    || (ty_str.is_empty() && matches!(default_opt, Some("true" | "false")));
                let value = if let Some(&(_, val)) = constants.iter().find(|&&(k, _)| k == name) {
                    if is_bool_inferred {
                        if val != 0.0 { "true".to_owned() } else { "false".to_owned() }
                    } else {
                        match ty_str {
                            "u32" => format!("{}u", val as u32),
                            "i32" => format!("{}i", val as i32),
                            "f32" => {
                                let s = format!("{val}");
                                if s.contains('.') || s.contains('e') || s.contains('E') {
                                    s
                                } else {
                                    format!("{s}.0")
                                }
                            }
                            _ => format!("{val}"),
                        }
                    }
                } else if let Some(d) = default_opt {
                    match ty_str {
                        "u32" if !d.ends_with('u') && d.bytes().all(|c| c.is_ascii_digit()) => {
                            format!("{d}u")
                        }
                        "i32"
                            if !d.ends_with('i')
                                && d.bytes().all(|c| c.is_ascii_digit() || c == b'-') =>
                        {
                            format!("{d}i")
                        }
                        _ => d.to_owned(),
                    }
                } else {
                    match ty_str {
                        "bool" => "false".to_owned(),
                        "u32" => "0u".to_owned(),
                        "i32" => "0i".to_owned(),
                        _ => "0.0".to_owned(),
                    }
                };
                if let Some(ty) = ty_opt {
                    write!(out, "const {name}: {ty} = {value};").ok();
                } else {
                    write!(out, "const {name} = {value};").ok();
                }
                i = j + 1;
                continue;
            }
        }

        if !b[i].is_ascii_whitespace() {
            pending_id_attr = None;
        }
        let ch = wgsl[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Lowers `texture_external` + `textureSampleBaseClampToEdge` into the EXACT Vulkan descriptor
/// ABI defined by `crates/rune-gpu/src/vulkan/descriptors.rs:53-77`:
/// - `@group(0) @binding(1)` -> `binding_array<texture_2d<f32>, 3>` (`SAMPLED_IMAGE`, count 3)
/// - `@group(0) @binding(3)` -> `var<uniform> t_ext_params: RuneExternalTextureParams` (208-byte
///   `UNIFORM_BUFFER` at `next_synthetic_binding = max_declared_binding + 1 = 3`)
///
/// Applies `sample_transform`, per-plane half-texel clamping, `yuv_conversion_matrix`,
/// `src_tf` piecewise decode, `gamut_conversion_matrix`, and `dst_tf` piecewise encode matching
/// `NagaExternalTextureParams` / WebGPU spec.
fn lower_external_texture_for_spv(wgsl: &str) -> String {
    if !wgsl.contains("texture_external") {
        return wgsl.to_owned();
    }
    format!(
        "enable wgpu_binding_array;\n{}",
        wgsl.replace(
        "@group(0) @binding(1) var t_ext: texture_external;",
        "struct RuneExternalTextureTransfer {\n\
            a: f32, b: f32, g: f32, k: f32,\n\
        };\n\
        struct RuneExternalTextureParams {\n\
            yuv_conversion_matrix: mat4x4<f32>,\n\
            gamut_conversion_matrix: mat3x3<f32>,\n\
            src_tf: RuneExternalTextureTransfer,\n\
            dst_tf: RuneExternalTextureTransfer,\n\
            sample_transform_0: vec2<f32>,\n\
            sample_transform_1: vec2<f32>,\n\
            sample_transform_2: vec2<f32>,\n\
            load_transform_0: vec2<f32>,\n\
            load_transform_1: vec2<f32>,\n\
            load_transform_2: vec2<f32>,\n\
            size: vec2<u32>,\n\
            num_planes: u32,\n\
            _pad: u32,\n\
        };\n\
        @group(0) @binding(1) var t_ext_planes: binding_array<texture_2d<f32>, 3>;\n\
        @group(0) @binding(3) var<uniform> t_ext_params: RuneExternalTextureParams;\n\
        fn rune_apply_sample_xform(uv: vec2<f32>) -> vec2<f32> {\n\
            return t_ext_params.sample_transform_0 * uv.x\n\
                + t_ext_params.sample_transform_1 * uv.y\n\
                + t_ext_params.sample_transform_2;\n\
        }\n\
        fn rune_sample_external(s: sampler, uv_in: vec2<f32>) -> vec4<f32> {\n\
            let coords = rune_apply_sample_xform(uv_in);\n\
            let b0 = rune_apply_sample_xform(vec2<f32>(0.0, 0.0));\n\
            let b1 = rune_apply_sample_xform(vec2<f32>(1.0, 1.0));\n\
            let bmin = min(b0, b1);\n\
            let bmax = max(b0, b1);\n\
            let p0_half = vec2<f32>(0.5) / max(vec2<f32>(textureDimensions(t_ext_planes[0u])), vec2<f32>(1.0));\n\
            let p0_uv = clamp(coords, bmin + p0_half, bmax - p0_half);\n\
            var src_gamma_rgb: vec3<f32>;\n\
            var alpha: f32 = 1.0;\n\
            if (t_ext_params.num_planes == 1u) {\n\
                let sample0 = textureSampleLevel(t_ext_planes[0u], s, p0_uv, 0.0);\n\
                src_gamma_rgb = sample0.xyz;\n\
                alpha = sample0.w;\n\
            } else {\n\
                let y = textureSampleLevel(t_ext_planes[0u], s, p0_uv, 0.0).x;\n\
                let p1_half = vec2<f32>(0.5) / max(vec2<f32>(textureDimensions(t_ext_planes[1u])), vec2<f32>(1.0));\n\
                let p1_uv = clamp(coords, bmin + p1_half, bmax - p1_half);\n\
                var cb: f32;\n\
                var cr: f32;\n\
                if (t_ext_params.num_planes == 2u) {\n\
                    let cbcr = textureSampleLevel(t_ext_planes[1u], s, p1_uv, 0.0).xy;\n\
                    cb = cbcr.x;\n\
                    cr = cbcr.y;\n\
                } else {\n\
                    let p2_half = vec2<f32>(0.5) / max(vec2<f32>(textureDimensions(t_ext_planes[2u])), vec2<f32>(1.0));\n\
                    let p2_uv = clamp(coords, bmin + p2_half, bmax - p2_half);\n\
                    cb = textureSampleLevel(t_ext_planes[1u], s, p1_uv, 0.0).x;\n\
                    cr = textureSampleLevel(t_ext_planes[2u], s, p2_uv, 0.0).x;\n\
                }\n\
                src_gamma_rgb = (t_ext_params.yuv_conversion_matrix * vec4<f32>(y, cb, cr, 1.0)).xyz;\n\
            }\n\
            let src_lin = select(\n\
                pow(max((src_gamma_rgb + vec3<f32>(t_ext_params.src_tf.a - 1.0)) / t_ext_params.src_tf.a, vec3<f32>(0.0)), vec3<f32>(t_ext_params.src_tf.g)),\n\
                src_gamma_rgb / t_ext_params.src_tf.k,\n\
                src_gamma_rgb < vec3<f32>(t_ext_params.src_tf.k * t_ext_params.src_tf.b),\n\
            );\n\
            let dst_lin = t_ext_params.gamut_conversion_matrix * src_lin;\n\
            let dst_gamma = select(\n\
                t_ext_params.dst_tf.a * pow(max(dst_lin, vec3<f32>(0.0)), vec3<f32>(1.0 / t_ext_params.dst_tf.g)) - vec3<f32>(t_ext_params.dst_tf.a - 1.0),\n\
                t_ext_params.dst_tf.k * dst_lin,\n\
                dst_lin < vec3<f32>(t_ext_params.dst_tf.b),\n\
            );\n\
            return vec4<f32>(dst_gamma, alpha);\n\
        }",
    )
    .replace(
        "textureSampleBaseClampToEdge(t_ext, s_lin, in.uv)",
        "rune_sample_external(s_lin, in.uv)",
    )
    )
}

fn spv_options() -> spv::Options<'static> {
    // Built-in shaders are trusted first-party WGSL and guard their own bounds and loops, matching
    // runtime `rune-wgsl` SPIR-V emission (no per-`textureLoad` `OpImageQueryLevels` /
    // `OpImageQuerySizeLod` clamping, no 64-bit `force_loop_bounding` counters, and no unused
    // `PointSize` output). Keep `emit_int_div_checks` to match `rune-wgsl` divisor sanitization.
    spv::Options {
        lang_version: (1, 3),
        flags: spv::WriterFlags::empty(),
        fake_missing_bindings: true,
        binding_map: BTreeMap::new(),
        capabilities: None,
        bounds_check_policies: BoundsCheckPolicies {
            index: BoundsCheckPolicy::Unchecked,
            buffer: BoundsCheckPolicy::Unchecked,
            image_load: BoundsCheckPolicy::Unchecked,
            binding_array: BoundsCheckPolicy::Unchecked,
        },
        zero_initialize_workgroup_memory: spv::ZeroInitializeWorkgroupMemoryMode::Polyfill,
        force_loop_bounding: false,
        ray_query_initialization_tracking: true,
        trace_ray_argument_validation: true,
        use_storage_input_output_16: false,
        debug_info: None,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: true,
        emit_int_div_checks: true,
    }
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
    let spv_source = lower_external_texture_for_spv(&spec.wgsl);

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

        let specialized = specialize_overrides(&spv_source, &constants);
        let mut module = naga::front::wgsl::parse_str(&specialized).map_err(|e| {
            format!(
                "{label}: WGSL parse failed:\n{}",
                e.emit_to_string(&specialized)
            )
        })?;
        let expected_entries = collect_entry_points(&module);
        let expected_bindings = collect_bindings(&module);
        prune::prune_pinned_kind(&mut module);
        let mut validator = Validator::new(ValidationFlags::all(), Capabilities::all());
        let info = validator
            .validate(&module)
            .map_err(|e| format!("{label}: WGSL validation failed: {e}"))?;

        let mut words = spv::write_vec(&module, &info, options, None)
            .map_err(|e| format!("{label}: spv::write_vec failed: {e:?}"))?;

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
    writeln!(out, "#[rustfmt::skip]").ok();
    writeln!(out, "pub(crate) const {const_name}: &[{entry_ty}] = &[").ok();
    for row in rows {
        writeln!(
            out,
            "    {entry_ty} {{ key: {:?}, word_offset: {}, word_len: {} }},",
            row.key, row.word_offset, row.word_len
        )
        .ok();
    }
    out.push_str("];\n");
    out
}

fn render_gpu_table(flat: &PackedBucket, uber: &PackedBucket, effects: &PackedBucket) -> String {
    let mut out = format!(
        "// Generated by `tools/shader-precompile` (`scripts/precompile-spv-shaders.sh`).\n\
         // Sorted SPIR-V 1.3 lookup tables for `builtin_flat_vulkan.spv`, `uber_vulkan.spv`, and `effects_vulkan.spv`.\n\n\
         use crate::builtin_spv::BuiltinSpvEntry;\n\n\
         #[rustfmt::skip]\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const FLAT_ARCHIVE_BLAKE3: &str = {:?};\n\
         #[rustfmt::skip]\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const UBER_ARCHIVE_BLAKE3: &str = {:?};\n\
         #[rustfmt::skip]\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         pub(crate) const EFFECTS_ARCHIVE_BLAKE3: &str = {:?};\n\n",
        flat.archive_blake3, uber.archive_blake3, effects.archive_blake3
    );
    out.push_str(&format_entries_array("FLAT_ENTRIES", &flat.rows, "BuiltinSpvEntry"));
    out.push('\n');
    out.push_str("#[cfg(any(feature = \"uber-shaders\", test))]\n");
    out.push_str(&format_entries_array("UBER_ENTRIES", &uber.rows, "BuiltinSpvEntry"));
    out.push('\n');
    out.push_str("#[cfg(any(feature = \"effects-shaders\", test))]\n");
    out.push_str(&format_entries_array("EFFECTS_ENTRIES", &effects.rows, "BuiltinSpvEntry"));
    out
}

fn render_crate_table(label: &str, bucket: &PackedBucket) -> String {
    let mut out = format!(
        "// Generated by `tools/shader-precompile` (`scripts/precompile-spv-shaders.sh`).\n\
         // Sorted SPIR-V 1.3 lookup table for `{label}`.\n\n\
         use rune_gpu::BuiltinSpvEntry;\n\n\
         #[cfg_attr(not(test), allow(dead_code))]\n\
         #[rustfmt::skip]\n\
         pub(crate) const ARCHIVE_BLAKE3: &str = {:?};\n\n",
        bucket.archive_blake3
    );
    out.push_str(&format_entries_array("ENTRIES", &bucket.rows, "BuiltinSpvEntry"));
    out
}

pub(crate) fn write_or_check(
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
                "stale generated artifact {rel} (actual {} bytes, expected {} bytes); rerun shader-precompile",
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
    let mut dxbc_mode = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--check" => check_only = true,
            "--require-spirv-val" => require_spirv_val = true,
            "--dxbc" => dxbc_mode = true,
            "--repo" => {
                let val = args.next().ok_or("--repo requires a path argument")?;
                repo_root = PathBuf::from(val);
            }
            "--help" | "-h" => {
                println!(
                    "usage: shader-precompile [--repo <path>] [--dxbc] [--check] [--require-spirv-val]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let specs = inventory::load_inventory(&repo_root);
    if dxbc_mode {
        return dxbc_gen::run_dxbc(&repo_root, &specs, check_only);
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

    let options = spv_options();

    let mut per_bucket_entries: BTreeMap<Bucket, Vec<CompiledEntry>> = BTreeMap::new();
    let mut per_bucket_shaders: BTreeMap<Bucket, usize> = BTreeMap::new();
    for bucket in Bucket::ALL {
        per_bucket_entries.insert(bucket, Vec::new());
        per_bucket_shaders.insert(bucket, 0);
    }

    for spec in specs.iter().filter(|s| !s.dxbc_only) {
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

    let gpu_table = render_gpu_table(&packed[&Bucket::Flat], &packed[&Bucket::Uber], &packed[&Bucket::Effects]);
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
        (
            Bucket::MediaSurface,
            "rune-media (surface)",
            "crates/rune-media-surface/src/native_surface/spv_table.rs",
        ),
        (
            Bucket::MediaGrade,
            "rune-media (grade)",
            "crates/rune-media-av/src/grade/spv_table.rs",
        ),
    ];
    for (bucket, label, rel) in crate_tables {
        let table = render_crate_table(label, &packed[&bucket]);
        write_or_check(&repo_root, rel, table.as_bytes(), true, check_only)?;
    }

    println!(
        "summary: {} shaders, {} lookup entries, {} unique SPIR-V 1.3 modules, {} bytes total (all round-trip validated{})",
        specs.iter().filter(|s| !s.dxbc_only).count(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn override_specializer_handles_comments_multiline_and_id_attr() {
        let src = r#"
// override COMMENTED_LINE: u32 = 99;
/* outer /* override NESTED: bool = true; */ still comment */
@id(1)
override MODE: u32 =
    0; // trailing comment
override ADDITIVE: bool = false;
override INFERRED_FLAG = false;
"#;
        let out = specialize_overrides(src, &[("MODE", 2.0), ("ADDITIVE", 1.0), ("INFERRED_FLAG", 1.0)]);
        assert!(out.contains("const INFERRED_FLAG = true;"), "inferred bool override failed:
{out}");
        assert!(out.contains("// override COMMENTED_LINE: u32 = 99;"));
        assert!(out.contains("/* outer /* override NESTED: bool = true; */ still comment */"));
        assert!(out.contains("const MODE: u32 = 2u;"));
        assert!(out.contains("const ADDITIVE: bool = true;"));
        assert!(!out.contains("@id(1)"));
    }

    #[test]
    fn image_fast_dxbc_binds_images_at_t1_and_images_plain_at_t3() {
        let root = repo_root();
        let src = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/image_fast.wgsl");
        let module = naga::front::wgsl::parse_str(&src).expect("parse image_fast.wgsl");
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .expect("validate image_fast.wgsl");
        let opts = dxbc_gen::build_hlsl_options(&module, inventory::DxbcLayoutKind::WindfoilGroup0);
        // Windfoil group 0: binding 1 (atlas) -> t0, binding 2 (images) -> t1,
        // binding 5 (outlines) -> t2, binding 6 (images_plain) -> t3, sampler idx buf -> t4.
        let images_bt = opts
            .binding_map
            .get(&naga::ResourceBinding { group: 0, binding: 2 })
            .expect("images binding");
        assert_eq!((images_bt.space, images_bt.register), (0, 1), "images must bind at t1");
        let plain_bt = opts
            .binding_map
            .get(&naga::ResourceBinding { group: 0, binding: 6 })
            .expect("images_plain binding");
        assert_eq!((plain_bt.space, plain_bt.register), (0, 3), "images_plain must bind at t3");

        let mut hlsl_src = String::new();
        let pipe = naga::back::hlsl::PipelineOptions {
            entry_point: Some((naga::ShaderStage::Fragment, "fs".to_owned())),
        };
        let mut writer = naga::back::hlsl::Writer::new(&mut hlsl_src, &opts, &pipe);
        writer.write(&module, &info, None).expect("write image_fast HLSL");
        assert!(
            hlsl_src.contains("images : register(t1)") || hlsl_src.contains("images : register(t1, space0)"),
            "image_fast:fs HLSL must bind images at t1:\n{hlsl_src}"
        );
        assert!(
            hlsl_src.contains("images_plain : register(t3)")
                || hlsl_src.contains("images_plain : register(t3, space0)"),
            "image_fast:fs HLSL must bind images_plain at t3:\n{hlsl_src}"
        );
    }

    #[test]
    fn pinned_classic_k7_dxbc_binds_images_plain_at_t3() {
        let root = repo_root();
        let clip = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/clip.wgsl");
        let shader = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/shader.wgsl");
        let src = inventory::pinned_wgsl(&format!("{clip}\n{shader}"), 7);
        let module = naga::front::wgsl::parse_str(&src).expect("parse pin_c7");
        let opts = dxbc_gen::build_hlsl_options(&module, inventory::DxbcLayoutKind::WindfoilGroup0);
        let plain = opts
            .binding_map
            .get(&naga::ResourceBinding { group: 0, binding: 6 })
            .expect("images_plain binding");
        assert_eq!((plain.space, plain.register), (0, 3), "pin_c7 images_plain must bind at t3");
    }

    #[test]
    fn vulkan_external_texture_matches_descriptors_abi() {
        let root = repo_root();
        let src = inventory::read_lf(&root, "crates/rune-media-av/src/grade/pass_external.wgsl");
        let lowered = lower_external_texture_for_spv(&src);
        assert!(lowered.contains("@group(0) @binding(1) var t_ext_planes: binding_array<texture_2d<f32>, 3>;"));
        assert!(lowered.contains("@group(0) @binding(3) var<uniform> t_ext_params: RuneExternalTextureParams;"));
        let module = naga::front::wgsl::parse_str(&lowered).expect("parse lowered external");
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .expect("validate lowered external");
        let mut words = spv::write_vec(&module, &info, &spv_options(), None).expect("spv write");
        spirv_fix::sanitize_vulkan_array_strides(&mut words).expect("sanitize");
        let spirv_val = Command::new("spirv-val")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            .then_some("spirv-val");
        validate_spirv_roundtrip(
            "pass_external",
            &collect_entry_points(&module),
            &collect_bindings(&module),
            &words,
            spirv_val,
        )
        .expect("pass_external SPIR-V valid under vulkan1.1");
    }
}