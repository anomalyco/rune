//! Android Qualcomm Adreno workaround for short SPIR-V `OpEntryPoint` names.
//!
//! Certain Android proprietary Adreno Vulkan drivers (`libllvm-glnext.so`, e.g. Adreno
//! 610/618/702) overflow the stack during `vkCreateGraphicsPipelines` when a single SPIR-V module
//! contains two or more `OpEntryPoint` instructions with short names (`1..=3` UTF-8 bytes, such as
//! `"vs"` and `"fs"`). Rewriting those names to `>= 4`-byte collision-free names right before
//! `vkCreateShaderModule` covers precompiled `.spv` archives, runtime `rune-wgsl` compilation, and
//! custom user shaders without regenerating archives or retaining SPIR-V bytes.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::ffi::{CStr, CString};

use super::device::VulkanDeviceShared;
use super::pipeline::{ShaderError, create_raw_shader_module};
use super::vk_ffi as vk;
use crate::builtin_spv::SPIRV_MAGIC;

/// Qualcomm PCI/Vulkan vendor ID (Adreno GPUs).
pub(crate) const QUALCOMM_VENDOR_ID: u32 = 0x5143;
/// Minimum SPIR-V header length in 32-bit words.
const SPIRV_HEADER_WORDS: usize = 5;
/// SPIR-V `OpEntryPoint` opcode (`[wc<<16 | 15, exec_model, id, name..., interface...]`).
const OP_ENTRY_POINT: u16 = 15;
/// Minimum byte length of an `OpEntryPoint` name that avoids the Adreno driver crash.
const MIN_SAFE_ENTRY_LEN: usize = 4;

/// Per-module mapping from original short `OpEntryPoint` names to NUL-terminated rewritten names.
/// Empty (`Box::new([])`) when no rewrite ran (zero heap allocation).
pub(crate) type EntryPointRenames = Box<[(String, CString)]>;

#[inline]
pub(crate) const fn needs_short_entry_point_workaround_for(vendor_id: u32, is_android: bool) -> bool {
    is_android && vendor_id == QUALCOMM_VENDOR_ID
}

/// Returns `true` when the Vulkan device should apply the Android Adreno short-entry-point rewrite.
///
/// Scoped to `target_os = "android"` so Linux Mesa Turnip (which shares vendor ID `0x5143`) stays
/// unaffected, while covering Android 12/13 proprietary Adreno drivers without requiring
/// `VK_KHR_driver_properties`.
#[inline]
pub(crate) const fn needs_short_entry_point_workaround(vendor_id: u32) -> bool {
    needs_short_entry_point_workaround_for(vendor_id, cfg!(target_os = "android"))
}

/// ARM Mali-G51 (Bifrost) Vulkan `deviceID`.
pub(crate) const MALI_G51_DEVICE_ID: u32 = 0x7090_1010;
/// ARM Mali `r18p0` (`VK_MAKE_VERSION(18, 0, 0)`) Vulkan `driverVersion`.
pub(crate) const MALI_R18P0_DRIVER_VERSION: u32 = 0x0480_0000;

/// Target-parameterized check for Android Vulkan drivers that crash in `libGLES_mali.so` when
/// creating pipelines from Rune's offline multi-entry-point `builtin_spv` archive (`#12032`).
///
/// ARM Mali-G51 `r18p0` and earlier (`vendor = 0x13B5`, `device = 0x7090_1010`,
/// `driver <= 0x0480_0000`) dereference a null pointer on the offline `uber_vulkan.spv` archive,
/// while single-entry-point runtime `rune-wgsl` compilation renders cleanly.
#[inline]
pub(crate) const fn needs_builtin_spv_bypass_for(
    vendor_id: u32,
    device_id: u32,
    driver_version: u32,
    is_android: bool,
) -> bool {
    is_android
        && vendor_id == crate::present_policy::ARM_VENDOR_ID
        && device_id == MALI_G51_DEVICE_ID
        && driver_version <= MALI_R18P0_DRIVER_VERSION
}

/// Returns `true` when the active Vulkan device must bypass `builtin_spv` and compile WGSL per
/// stage at runtime (or fail cleanly to CPU fallback if no runtime WGSL compiler is registered).
#[inline]
pub(crate) const fn needs_builtin_spv_bypass(
    vendor_id: u32,
    device_id: u32,
    driver_version: u32,
) -> bool {
    needs_builtin_spv_bypass_for(vendor_id, device_id, driver_version, cfg!(target_os = "android"))
}

struct EntrySite {
    inst_idx: usize,
    wc: usize,
    old_name_words: usize,
    name: String,
}

fn decode_spirv_string(words: &[u32]) -> Option<(String, usize)> {
    let mut bytes = Vec::new();
    for (word_idx, &word) in words.iter().enumerate() {
        let le = word.to_le_bytes();
        if let Some(nul_pos) = le.iter().position(|&b| b == 0) {
            // SPIR-V requires all bytes after the terminating NUL in the same word to be 0.
            if le[nul_pos + 1..].iter().any(|&b| b != 0) {
                return None;
            }
            bytes.extend_from_slice(&le[..nul_pos]);
            let s = String::from_utf8(bytes).ok()?;
            return Some((s, word_idx + 1));
        }
        bytes.extend_from_slice(&le);
    }
    None
}

fn pick_unique_name(base: &str, sites: &[EntrySite], chosen: &[(String, CString)]) -> Option<CString> {
    let in_use = |cand: &str| {
        sites.iter().any(|s| s.name == cand)
            || chosen.iter().any(|(_, dst)| dst.to_str().is_ok_and(|s| s == cand))
    };
    let preferred = format!("{base}_rune");
    if preferred.len() >= MIN_SAFE_ENTRY_LEN && !in_use(&preferred) {
        return CString::new(preferred).ok();
    }
    for idx in 0..=sites.len().saturating_add(chosen.len()) {
        let cand = format!("{base}_ep{idx}");
        if cand.len() >= MIN_SAFE_ENTRY_LEN && !in_use(&cand) {
            return CString::new(cand).ok();
        }
    }
    None
}

/// Rewrites `1..=3`-byte `OpEntryPoint` names in `words` to collision-free `>= 4`-byte names when
/// at least two such entry points exist in the module.
///
/// Returns `None` without modifying or allocating rewritten SPIR-V when the trigger condition is
/// not met or when `words` is malformed (letting `create_raw_shader_module` report the original
/// error). Other instructions (`OpExecutionMode`, `OpName`, `OpDecorate`, etc.) reference entry
/// points by `<id>`, which is preserved verbatim.
pub(crate) fn rewrite_short_entry_points(words: &[u32]) -> Option<(Vec<u32>, EntryPointRenames)> {
    if words.len() < SPIRV_HEADER_WORDS
        || words[0] != SPIRV_MAGIC
        || (words[1] & 0xFF00_00FF) != 0
        || words[3] == 0
        || words[4] != 0
    {
        return None;
    }
    let mut sites = Vec::new();
    let mut short_count = 0usize;
    let mut i = SPIRV_HEADER_WORDS;
    while i < words.len() {
        let w = words[i];
        let wc = (w >> 16) as usize;
        let op = (w & 0xFFFF) as u16;
        if wc == 0 || wc > words.len() - i {
            return None;
        }
        if op == OP_ENTRY_POINT {
            if wc < 4 {
                return None;
            }
            let (name, old_name_words) = decode_spirv_string(&words[i + 3..i + wc])?;
            if (1..MIN_SAFE_ENTRY_LEN).contains(&name.len()) {
                short_count += 1;
            }
            sites.push(EntrySite { inst_idx: i, wc, old_name_words, name });
        }
        i += wc;
    }
    if short_count < 2 {
        return None;
    }

    let mut renames: Vec<(String, CString)> = Vec::new();
    let mut total_words = words.len();
    for site in &sites {
        if !(1..MIN_SAFE_ENTRY_LEN).contains(&site.name.len()) {
            continue;
        }
        let rename_idx = if let Some(pos) = renames.iter().position(|(old, _)| old == &site.name) {
            pos
        } else {
            let cstr = pick_unique_name(&site.name, &sites, &renames)?;
            renames.push((site.name.clone(), cstr));
            renames.len() - 1
        };
        let new_name_words = renames[rename_idx].1.as_bytes_with_nul().len().div_ceil(4);
        let new_wc = site.wc.checked_sub(site.old_name_words)?.checked_add(new_name_words)?;
        if new_wc > u16::MAX as usize {
            return None;
        }
        total_words = total_words.checked_sub(site.old_name_words)?.checked_add(new_name_words)?;
    }

    let mut out = Vec::with_capacity(total_words);
    let mut cursor = 0usize;
    for site in &sites {
        let Some((_, new_cstr)) = renames.iter().find(|(old, _)| old == &site.name) else {
            continue;
        };
        let new_bytes = new_cstr.as_bytes_with_nul();
        let new_name_words = new_bytes.len().div_ceil(4);
        let new_wc = site.wc - site.old_name_words + new_name_words;
        out.extend_from_slice(&words[cursor..site.inst_idx]);
        out.push(((new_wc as u32) << 16) | u32::from(OP_ENTRY_POINT));
        out.push(words[site.inst_idx + 1]);
        out.push(words[site.inst_idx + 2]);
        for chunk in new_bytes.chunks(4) {
            let mut buf = [0u8; 4];
            buf[..chunk.len()].copy_from_slice(chunk);
            out.push(u32::from_le_bytes(buf));
        }
        out.extend_from_slice(&words[site.inst_idx + 3 + site.old_name_words..site.inst_idx + site.wc]);
        cursor = site.inst_idx + site.wc;
    }
    out.extend_from_slice(&words[cursor..]);
    Some((out, renames.into_boxed_slice()))
}

/// Creates a `vk::ShaderModule` for `shared`, rewriting short `OpEntryPoint` names on Android
/// Adreno without retaining the temporary SPIR-V buffer.
pub(crate) fn create_shader_module_for_device(
    shared: &VulkanDeviceShared,
    spirv: &[u32],
) -> Result<(vk::ShaderModule, EntryPointRenames), ShaderError> {
    super::shader_f16::check_spv_capabilities(
        spirv,
        super::shader_f16::ShaderF16Mode::from_features(shared.features),
        shared.has_storage_push_constant_16,
    )
    .and_then(|()| {
        super::multiview::check_spv_multiview(
            spirv,
            shared.features.contains(crate::types::Features::MULTIVIEW),
        )
    })
    .and_then(|()| {
        super::subgroup::check_spv_subgroup(
            spirv,
            shared.features.contains(crate::types::Features::SUBGROUP),
        )
    })
    .map_err(|msg| ShaderError::WgslCompile(msg.to_owned()))?;
    if needs_short_entry_point_workaround(shared.physical_properties.vendor_id)
        && let Some((rewritten, renames)) = rewrite_short_entry_points(spirv)
    {
        return Ok((create_raw_shader_module(&shared.raw, &rewritten)?, renames));
    }
    Ok((create_raw_shader_module(&shared.raw, spirv)?, Box::new([])))
}

/// Resolves a pipeline stage entry-point name against a module's rename table.
pub(crate) fn resolve_entry_cstr<'a>(
    renames: &'a [(String, CString)],
    entry: &str,
) -> Result<Cow<'a, CStr>, ShaderError> {
    if let Some((_, renamed)) = renames.iter().find(|(old, _)| old == entry) {
        return Ok(Cow::Borrowed(renamed.as_c_str()));
    }
    CString::new(entry).map(Cow::Owned).map_err(|_| ShaderError::InvalidEntryPoint)
}

/// SPIR-V execution model constants used by [`extract_single_entry_point`].
pub(crate) const EXEC_MODEL_VERTEX: u32 = 0;
pub(crate) const EXEC_MODEL_FRAGMENT: u32 = 4;
pub(crate) const EXEC_MODEL_GL_COMPUTE: u32 = 5;

const OP_UNDEF: u16 = 1;
const OP_NAME: u16 = 5;
const OP_MEMBER_NAME: u16 = 6;
const OP_STRING: u16 = 7;
const OP_EXT_INST_IMPORT: u16 = 11;
const OP_EXECUTION_MODE: u16 = 16;
const OP_TYPE_FORWARD_POINTER: u16 = 39;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_END: u16 = 56;
const OP_FUNCTION_CALL: u16 = 57;
const OP_VARIABLE: u16 = 59;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_DECORATION_GROUP: u16 = 73;
const OP_GROUP_DECORATE: u16 = 74;
const OP_GROUP_MEMBER_DECORATE: u16 = 75;
const OP_EXECUTION_MODE_ID: u16 = 331;
const OP_DECORATE_ID: u16 = 332;
const OP_DECORATE_STRING: u16 = 5632;
const OP_MEMBER_DECORATE_STRING: u16 = 5633;

const STORAGE_CLASS_INPUT: u32 = 1;
const STORAGE_CLASS_OUTPUT: u32 = 3;
const STORAGE_CLASS_FUNCTION: u32 = 7;

#[inline]
pub(crate) const fn needs_separate_entry_points_for(vendor_id: u32, is_android: bool) -> bool {
    is_android && vendor_id == QUALCOMM_VENDOR_ID
}

/// Returns `true` when multi-entry-point precompiled SPIR-V modules should be split into
/// single-entry-point `VkShaderModule`s before pipeline creation.
///
/// Proprietary Android Adreno Vulkan drivers (e.g. Adreno 660/710) can silently drop draws when a
/// single SPIR-V module contains both vertex and fragment `OpEntryPoint`s with overlapping
/// `Location` `OpVariable`s. Scoped to `target_os = "android"` so Linux Mesa Turnip (which shares
/// vendor ID `0x5143`) and all other drivers keep the zero-copy shared-module path.
#[inline]
pub(crate) const fn needs_separate_entry_points(vendor_id: u32) -> bool {
    needs_separate_entry_points_for(vendor_id, cfg!(target_os = "android"))
}

#[inline]
fn has_valid_spirv_header(words: &[u32]) -> bool {
    words.len() >= SPIRV_HEADER_WORDS
        && words[0] == SPIRV_MAGIC
        && (words[1] & 0xFF00_00FF) == 0
        && words[3] != 0
        && words[4] == 0
}

/// Returns `true` when `words` is a well-framed SPIR-V module containing at least two
/// `OpEntryPoint` instructions.
pub(crate) fn has_multiple_entry_points(words: &[u32]) -> bool {
    if !has_valid_spirv_header(words) {
        return false;
    }
    let mut count = 0usize;
    let mut i = SPIRV_HEADER_WORDS;
    while i < words.len() {
        let w = words[i];
        let wc = (w >> 16) as usize;
        let op = (w & 0xFFFF) as u16;
        if wc == 0 || wc > words.len() - i {
            return false;
        }
        if op == OP_ENTRY_POINT {
            count += 1;
            if count >= 2 {
                return true;
            }
        } else if op == OP_FUNCTION {
            // In valid SPIR-V, all `OpEntryPoint` instructions precede function definitions.
            return false;
        }
        i += wc;
    }
    false
}

struct ParsedEntry {
    inst_idx: usize,
    exec_model: u32,
    func_id: u32,
    name: String,
    iface_start: usize,
    iface_end: usize,
}

struct FuncSpan {
    id: u32,
    start: usize,
    end: usize,
    calls: Vec<u32>,
}

/// Extracts a standalone single-entry-point SPIR-V module for `(exec_model, entry_name)` from a
/// multi-entry-point SPIR-V module, stripping other `OpEntryPoint` / `OpExecutionMode`
/// instructions, unreachable functions, unreachable module-scope `OpVariable`s (including
/// `Input`/`Output` variables not listed in the selected entry point's interface), and their
/// `OpName` / `OpDecorate*` annotations.
///
/// Returns `None` when `words` has fewer than two entry points, does not uniquely match the
/// requested entry point, uses decoration groups, or is malformed (letting the caller fall back to
/// the original module).
pub(crate) fn extract_single_entry_point(
    words: &[u32],
    exec_model: u32,
    entry_name: Option<&str>,
) -> Option<(Vec<u32>, String)> {
    use rune_core::{HashMap, HashSet};

    if !has_valid_spirv_header(words) {
        return None;
    }

    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut funcs: Vec<FuncSpan> = Vec::new();
    let mut func_index: HashMap<u32, usize> = HashMap::default();
    let mut cur_func: Option<FuncSpan> = None;
    let mut global_vars: Vec<(u32, u32)> = Vec::new();
    let mut global_var_inits: Vec<u32> = Vec::new();
    let mut kept_decl_ids: HashSet<u32> = HashSet::default();

    let mut i = SPIRV_HEADER_WORDS;
    while i < words.len() {
        let w = words[i];
        let wc = (w >> 16) as usize;
        let op = (w & 0xFFFF) as u16;
        if wc == 0 || wc > words.len() - i {
            return None;
        }
        if cur_func.is_some() {
            match op {
                OP_FUNCTION => return None,
                OP_FUNCTION_END => {
                    if wc != 1 {
                        return None;
                    }
                    let mut done = cur_func.take()?;
                    done.end = i + wc;
                    let idx = funcs.len();
                    if func_index.insert(done.id, idx).is_some() {
                        return None;
                    }
                    funcs.push(done);
                }
                OP_FUNCTION_CALL => {
                    if wc < 4 {
                        return None;
                    }
                    if let Some(f) = cur_func.as_mut() {
                        f.calls.push(words[i + 3]);
                    }
                }
                _ => {}
            }
        } else {
            match op {
                OP_DECORATION_GROUP | OP_GROUP_DECORATE | OP_GROUP_MEMBER_DECORATE => {
                    return None;
                }
                OP_ENTRY_POINT => {
                    if wc < 4 {
                        return None;
                    }
                    let (name, name_words) = decode_spirv_string(&words[i + 3..i + wc])?;
                    entries.push(ParsedEntry {
                        inst_idx: i,
                        exec_model: words[i + 1],
                        func_id: words[i + 2],
                        name,
                        iface_start: i + 3 + name_words,
                        iface_end: i + wc,
                    });
                }
                OP_FUNCTION => {
                    if wc < 5 {
                        return None;
                    }
                    cur_func = Some(FuncSpan {
                        id: words[i + 2],
                        start: i,
                        end: 0,
                        calls: Vec::new(),
                    });
                }
                OP_FUNCTION_END => return None,
                OP_VARIABLE => {
                    if wc < 4 {
                        return None;
                    }
                    let sc = words[i + 3];
                    if sc != STORAGE_CLASS_FUNCTION {
                        global_vars.push((words[i + 2], sc));
                        if wc >= 5 {
                            global_var_inits.push(words[i + 4]);
                        }
                    }
                }
                OP_STRING | OP_EXT_INST_IMPORT | 19..=38 if wc >= 2 => {
                    kept_decl_ids.insert(words[i + 1]);
                }
                OP_TYPE_FORWARD_POINTER => {}
                OP_UNDEF | 41..=52 if wc >= 3 => {
                    kept_decl_ids.insert(words[i + 2]);
                }
                _ => {}
            }
        }
        i += wc;
    }

    if cur_func.is_some() || entries.len() < 2 {
        return None;
    }

    let target = match entry_name {
        Some(want) => entries
            .iter()
            .find(|e| e.exec_model == exec_model && e.name == want)?,
        None => {
            let mut matches = entries.iter().filter(|e| e.exec_model == exec_model);
            let first = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            first
        }
    };

    // Bail out if a module-scope variable initializer references another module-scope variable.
    if !global_var_inits.is_empty() {
        let all_var_ids: HashSet<u32> = global_vars.iter().map(|&(id, _)| id).collect();
        if global_var_inits.iter().any(|init| all_var_ids.contains(init)) {
            return None;
        }
    }

    // Reachable functions from the selected entry point.
    let mut live_funcs: HashSet<u32> = HashSet::default();
    let mut stack = vec![target.func_id];
    live_funcs.insert(target.func_id);
    while let Some(fid) = stack.pop() {
        let &idx = func_index.get(&fid)?;
        for &callee in &funcs[idx].calls {
            if live_funcs.insert(callee) {
                stack.push(callee);
            }
        }
    }

    let mut live_func_words: HashSet<u32> = HashSet::default();
    for f in &funcs {
        if !live_funcs.contains(&f.id) {
            continue;
        }
        let mut p = f.start;
        while p < f.end {
            let wc = (words[p] >> 16) as usize;
            for &operand in &words[p + 1..p + wc] {
                live_func_words.insert(operand);
            }
            p += wc;
        }
    }

    // SPIR-V requires every statically used Input/Output variable to appear in `OpEntryPoint`'s
    // interface list; other storage classes are retained conservatively whenever referenced in a
    // reachable function body.
    let mut live_vars: HashSet<u32> = HashSet::default();
    for &id in &words[target.iface_start..target.iface_end] {
        live_vars.insert(id);
    }
    let mut dropped_vars: HashSet<u32> = HashSet::default();
    for &(id, sc) in &global_vars {
        if live_vars.contains(&id) {
            continue;
        }
        let keep = sc != STORAGE_CLASS_INPUT
            && sc != STORAGE_CLASS_OUTPUT
            && live_func_words.contains(&id);
        if keep {
            live_vars.insert(id);
        } else {
            dropped_vars.insert(id);
        }
    }

    let dropped_funcs: HashSet<u32> = funcs
        .iter()
        .map(|f| f.id)
        .filter(|id| !live_funcs.contains(id))
        .collect();

    // Preserve the original header (including `bound`, which remains a valid strict upper bound).
    let mut out = Vec::with_capacity(words.len());
    out.extend_from_slice(&words[..SPIRV_HEADER_WORDS]);

    let mut p = SPIRV_HEADER_WORDS;
    let mut skipping_func = false;
    let mut in_live_func = false;
    while p < words.len() {
        let w = words[p];
        let wc = (w >> 16) as usize;
        let op = (w & 0xFFFF) as u16;
        if skipping_func {
            if op == OP_FUNCTION_END {
                skipping_func = false;
            }
            p += wc;
            continue;
        }
        if in_live_func {
            out.extend_from_slice(&words[p..p + wc]);
            if op == OP_FUNCTION_END {
                in_live_func = false;
            }
            p += wc;
            continue;
        }
        let keep = match op {
            OP_ENTRY_POINT => p == target.inst_idx,
            OP_EXECUTION_MODE | OP_EXECUTION_MODE_ID => wc >= 2 && words[p + 1] == target.func_id,
            OP_NAME => {
                wc >= 2 && {
                    let id = words[p + 1];
                    kept_decl_ids.contains(&id) || live_vars.contains(&id) || live_funcs.contains(&id)
                }
            }
            OP_MEMBER_NAME => wc >= 2 && kept_decl_ids.contains(&words[p + 1]),
            OP_DECORATE | OP_MEMBER_DECORATE | OP_DECORATE_ID | OP_DECORATE_STRING
            | OP_MEMBER_DECORATE_STRING => {
                if wc < 2 {
                    return None;
                }
                if op == OP_DECORATE_ID
                    && words[p + 3usize.min(wc)..p + wc]
                        .iter()
                        .any(|id| dropped_vars.contains(id) || dropped_funcs.contains(id))
                {
                    return None;
                }
                let id = words[p + 1];
                if dropped_vars.contains(&id) || dropped_funcs.contains(&id) {
                    false
                } else if kept_decl_ids.contains(&id)
                    || live_vars.contains(&id)
                    || live_funcs.contains(&id)
                    || live_func_words.contains(&id)
                {
                    true
                } else {
                    // Drop decorations targeting SSA/parameter/local IDs inside stripped functions.
                    !funcs.iter().any(|f| {
                        dropped_funcs.contains(&f.id) && words[f.start..f.end].contains(&id)
                    })
                }
            }
            OP_VARIABLE => {
                let sc = words[p + 3];
                sc == STORAGE_CLASS_FUNCTION || live_vars.contains(&words[p + 2])
            }
            OP_FUNCTION => {
                if live_funcs.contains(&words[p + 2]) {
                    in_live_func = true;
                    true
                } else {
                    skipping_func = true;
                    false
                }
            }
            _ => true,
        };
        if keep {
            out.extend_from_slice(&words[p..p + wc]);
        }
        p += wc;
    }

    Some((out, target.name.clone()))
}
