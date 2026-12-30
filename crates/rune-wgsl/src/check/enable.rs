//! Validation for WGSL `enable` directives.

#![forbid(unsafe_code)]

use crate::{WgslCapabilities, WgslError};

/// Module-level WGSL extensions enabled by `enable` directives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EnabledExtensions {
    pub(super) dual_source_blending: bool,
    pub(super) f16: bool,
    pub(super) subgroups: bool,
}

/// Validates module-level `enable` extensions against `caps`.
pub(super) fn validate_enables(
    enables: &[String],
    caps: WgslCapabilities,
) -> Result<EnabledExtensions, WgslError> {
    let mut out = EnabledExtensions::default();
    for ext in enables {
        match ext.as_str() {
            "dual_source_blending" => {
                if !caps.contains(WgslCapabilities::DUAL_SOURCE_BLENDING) {
                    return Err(WgslError::msg(
                        "shader requires `enable dual_source_blending;` capability",
                    ));
                }
                out.dual_source_blending = true;
            }
            "f16" => out.f16 = true,
            "clip_distances" => {}
            "subgroups" => {
                if !caps.contains(WgslCapabilities::SUBGROUPS) {
                    return Err(WgslError::msg(
                        "shader requires `enable subgroups;` capability (`WgslCapabilities::SUBGROUPS` / `Features::SUBGROUP`)",
                    ));
                }
                out.subgroups = true;
            }
            "subgroups_f16" => {
                return Err(WgslError::msg(
                    "unsupported WGSL enable extension 'subgroups_f16': WebGPU removed \
                     `subgroups_f16`; combine `enable f16;` and `enable subgroups;` instead",
                ));
            }
            other => {
                return Err(WgslError::msg(format!(
                    "unsupported WGSL enable extension '{other}'"
                )));
            }
        }
    }
    Ok(out)
}
