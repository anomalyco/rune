//! Whether a device can run rune-fx. Every effect reads its instances from a storage buffer in the
//! vertex and fragment stages and its per-layer tables from a second one in the fragment stage
//! (`shaders/common.wgsl`). Check before `FxRenderer::new`.

use std::fmt;

/// Storage buffers the fragment stage binds (instances and per-layer tables).
pub(crate) const FRAGMENT_STORAGE_BUFFERS: u32 = 2;

/// Why a device can't run rune-fx.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FxUnsupported {
    /// The device allows fewer storage buffers per shader stage than rune-fx binds.
    StorageBuffers { needed: u32, allowed: u32 },
}

impl fmt::Display for FxUnsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FxUnsupported::StorageBuffers { needed, allowed } => write!(
                f,
                "rune-fx binds {needed} storage buffers per shader stage, but the device allows {allowed} (max_storage_buffers_per_shader_stage)"
            ),
        }
    }
}

impl std::error::Error for FxUnsupported {}

/// Checks a device's limits against what rune-fx binds.
/// `FxRenderer::supported` calls this with a live device.
pub fn fx_support(limits: &rune_gpu::Limits) -> Result<(), FxUnsupported> {
    let allowed = limits.max_storage_buffers_per_shader_stage;
    if allowed < FRAGMENT_STORAGE_BUFFERS {
        return Err(FxUnsupported::StorageBuffers { needed: FRAGMENT_STORAGE_BUFFERS, allowed });
    }
    Ok(())
}