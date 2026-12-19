//! Validation for WGSL `enable` directives.

#![forbid(unsafe_code)]

use crate::{WgslCapabilities, WgslError};

/// Validates module-level `enable` extensions against `caps`.
///
/// Returns `true` when `dual_source_blending` is enabled.
pub(super) fn validate_enables(
    enables: &[String],
    caps: WgslCapabilities,
) -> Result<bool, WgslError> {
    let mut dual_enabled = false;
    for ext in enables {
        match ext.as_str() {
            "dual_source_blending" => {
                if !caps.contains(WgslCapabilities::DUAL_SOURCE_BLENDING) {
                    return Err(WgslError::msg(
                        "shader requires `enable dual_source_blending;` capability",
                    ));
                }
                dual_enabled = true;
            }
            "f16" | "clip_distances" => {}
            "subgroups" | "subgroups_f16" => {
                return Err(WgslError::msg(format!(
                    "unsupported WGSL enable extension '{ext}': subgroup extensions and built-ins \
                     are not yet implemented in `rune-wgsl`; use portable `var<workgroup>` \
                     reductions, precompiled backend shaders (`create_shader_metallib`, \
                     `create_shader_spv`, or `create_shader_dxbc`), or `rune_gpu::wgsl_hooks` if \
                     custom subgroup operations are needed",
                )));
            }
            other => {
                return Err(WgslError::msg(format!(
                    "unsupported WGSL enable extension '{other}'"
                )));
            }
        }
    }
    Ok(dual_enabled)
}
