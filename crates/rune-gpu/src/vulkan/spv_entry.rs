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
        shared.features.contains(crate::types::Features::SHADER_F16),
        shared.has_storage_push_constant_16,
    )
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
