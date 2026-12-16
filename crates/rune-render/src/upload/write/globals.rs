//! Dirty `Globals` uniform upload planning and trailing fallback-projection zeroing.

#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;

use rune_staging::Staging;

use crate::Globals;
use crate::layers::slab::PROJ_BYTES;

use super::Renderer;

/// Zeroed `[origin_x, origin_y, width, height]` bytes written to the trailing fallback projection
/// slot (`@binding(3)`) so shaders fall back to `Globals::viewport` instead of stale pooled VRAM.
pub(crate) const ZERO_PROJECTION: [u8; PROJ_BYTES as usize] = [0u8; PROJ_BYTES as usize];

/// Returns the byte offset of the trailing `PROJ_BYTES` (16 B) fallback projection slot inside a
/// `Renderer::globals`-sized uniform buffer.
#[inline]
pub(crate) fn globals_fallback_offset(buffer_size: u64) -> u64 {
    debug_assert!(buffer_size >= std::mem::size_of::<Globals>() as u64 + PROJ_BYTES);
    buffer_size - PROJ_BYTES
}

#[inline]
fn pack((w, h): (u32, u32)) -> u64 {
    u64::from(w) << 32 | u64::from(h)
}

/// How dirty `Globals` fields are uploaded to the GPU uniform buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlobalsWritePlan {
    None,
    ViewportOnly,
    ModeOnly,
    /// Single 32-byte write (`viewport` + `pad` + `flags`) cutting one JS/WebIDL
    /// `GPUQueue.writeBuffer` crossing on `wasm32` when both halves change together.
    Combined,
    /// Separate `viewport` (`8 B`) and `pad`/`flags` (`24 B`) writes into a mapped native chunk.
    Separate,
}

#[inline]
pub(crate) const fn plan_globals_write(
    viewport_changed: bool,
    mode_changed: bool,
    coalesce_combined: bool,
) -> GlobalsWritePlan {
    match (viewport_changed, mode_changed) {
        (false, false) => GlobalsWritePlan::None,
        (true, false) => GlobalsWritePlan::ViewportOnly,
        (false, true) => GlobalsWritePlan::ModeOnly,
        (true, true) if coalesce_combined => GlobalsWritePlan::Combined,
        (true, true) => GlobalsWritePlan::Separate,
    }
}

impl Renderer {
    /// Stages dirty `Globals` fields and zeroes the trailing 16-byte fallback projection slot on
    /// Frame 1 and after [`Self::resend_uploads`] (even when `viewport` and `mode` are unchanged).
    ///
    /// Keeping `mapped_at_creation: false` on `Renderer::globals` preserves `DEFAULT`/`DEVICE_LOCAL`
    /// VRAM residency while routing the zero write through `staging` so both native staged copies
    /// and `wasm32` `queue.write_buffer` writes land before the first render pass.
    pub(crate) fn write_globals_if_needed(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        viewport: (u32, u32),
        mode: (bool, bool, [u32; 2]),
        byte_source: bool,
    ) {
        let packed = pack(viewport);
        let viewport_changed = self.uploads.viewport.swap(packed, Ordering::Relaxed) != packed;
        let mode_changed = self.uploads.srgb.replace(mode) != Some(mode);
        let globals_plan =
            plan_globals_write(viewport_changed, mode_changed, cfg!(target_arch = "wasm32"));
        if globals_plan != GlobalsWritePlan::None {
            const _: () = {
                assert!(std::mem::size_of::<Globals>() == 32);
                assert!(std::mem::offset_of!(Globals, viewport) == 0);
                assert!(std::mem::offset_of!(Globals, pad) == 8);
                assert!(std::mem::offset_of!(Globals, flags) == 16);
            };
            let vp = [viewport.0 as f32, viewport.1 as f32];
            let build_tail = || -> [f32; 6] {
                #[cfg(any(test, feature = "test-hooks"))]
                let plain_enabled = !self.uploads.disable_plain_image_view
                    && crate::pipelines::descriptors::supports_plain_image_view(device);
                #[cfg(not(any(test, feature = "test-hooks")))]
                let plain_enabled =
                    crate::pipelines::descriptors::supports_plain_image_view(device);
                [
                    plain_enabled as u8 as f32,
                    0.0,
                    self.srgb_blend as u8 as f32,
                    byte_source as u8 as f32,
                    self.fade_stops[0],
                    self.fade_stops[1],
                ]
            };
            match globals_plan {
                GlobalsWritePlan::None => {}
                GlobalsWritePlan::ViewportOnly => {
                    staging.write_buffer(
                        &self.globals,
                        std::mem::offset_of!(Globals, viewport) as u64,
                        bytemuck::cast_slice(&vp),
                    );
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.uploads.globals_writes += 1;
                    }
                }
                GlobalsWritePlan::ModeOnly => {
                    let tail = build_tail();
                    staging.write_buffer(
                        &self.globals,
                        std::mem::offset_of!(Globals, pad) as u64,
                        bytemuck::cast_slice(&tail),
                    );
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.uploads.globals_writes += 1;
                    }
                }
                GlobalsWritePlan::Combined => {
                    let tail = build_tail();
                    let all: [f32; 8] =
                        [vp[0], vp[1], tail[0], tail[1], tail[2], tail[3], tail[4], tail[5]];
                    staging.write_buffer(&self.globals, 0, bytemuck::cast_slice(&all));
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.uploads.globals_writes += 1;
                    }
                }
                GlobalsWritePlan::Separate => {
                    let tail = build_tail();
                    staging.write_buffer(
                        &self.globals,
                        std::mem::offset_of!(Globals, viewport) as u64,
                        bytemuck::cast_slice(&vp),
                    );
                    staging.write_buffer(
                        &self.globals,
                        std::mem::offset_of!(Globals, pad) as u64,
                        bytemuck::cast_slice(&tail),
                    );
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.uploads.globals_writes += 2;
                    }
                }
            }
        }
        if !self.uploads.globals_fallback_zeroed {
            let fallback_offset = globals_fallback_offset(self.globals.size());
            staging.write_buffer(&self.globals, fallback_offset, &ZERO_PROJECTION);
            self.uploads.globals_fallback_zeroed = true;
            #[cfg(test)]
            {
                self.uploads.globals_fallback_writes += 1;
            }
        }
    }
}
