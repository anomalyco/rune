//! Dirty `Globals` uniform upload planning and trailing fallback-projection zeroing.

#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;

use rune_staging::Staging;

use crate::Globals;
use crate::layers_core::slab_bind::PROJ_BYTES;

use super::{Renderer, Uploads};

/// Zeroed `[origin_x, origin_y, width, height]` bytes written to the trailing fallback projection
/// slot (`@binding(3)`) so shaders fall back to `Globals::viewport` instead of stale pooled VRAM.
pub(crate) const ZERO_PROJECTION: [u8; PROJ_BYTES as usize] = [0u8; PROJ_BYTES as usize];

/// Trailing fallback projection slot has not been staged or confirmed yet (or was invalidated or
/// drained into an encoder whose submission has not yet been confirmed via `EncodeTracker`).
pub(crate) const FALLBACK_UNINITIALIZED: u8 = 0;
/// Trailing fallback projection zero write is pending inside `Staging` (not yet flushed into an
/// encoder or submitted via `submit_uploads`).
const FALLBACK_STAGED: u8 = 1;
/// Trailing fallback projection zero write landed immediately (`wasm32` / direct write) or was
/// submitted directly via `submit_uploads`.
const FALLBACK_CONFIRMED: u8 = 2;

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

impl Uploads {
    /// Returns `true` when the trailing 16-byte fallback projection slot is confirmed submitted to
    /// the GPU (or written immediately on `wasm32` / direct-write backends) with no pending
    /// unsubmitted encoder holding the zero write.
    #[inline]
    pub fn globals_fallback_confirmed(&self) -> bool {
        self.globals_fallback_state.load(Ordering::Acquire) == FALLBACK_CONFIRMED
            || self.globals_fallback_sync.is_confirmed()
    }

    /// Returns `true` when the trailing 16-byte fallback projection slot is either still pending
    /// inside `Staging` (waiting for the next flush/submit) or confirmed submitted to the GPU.
    ///
    /// Returns `false` once `flush_uploads` drains the write into a `CommandEncoder` until that
    /// encoder passes `Renderer::before_submit`, so a later encoder submitted out of order
    /// re-stages its own 16-byte zero write.
    #[inline]
    pub fn globals_fallback_zeroed(&self) -> bool {
        self.globals_fallback_state.load(Ordering::Acquire) != FALLBACK_UNINITIALIZED
            || self.globals_fallback_sync.is_confirmed()
    }

    /// Resets fallback projection tracking back to uninitialized (called on `resend_uploads`).
    #[inline]
    pub(crate) fn reset_globals_fallback(&self) {
        self.globals_fallback_state
            .store(FALLBACK_UNINITIALIZED, Ordering::Release);
        self.globals_fallback_sync.invalidate();
    }

    #[inline]
    pub(crate) fn has_staged_globals_fallback(&self) -> bool {
        self.globals_fallback_state.load(Ordering::Acquire) == FALLBACK_STAGED
    }

    /// Moves a pending `Staging` fallback-zero write into `FALLBACK_UNINITIALIZED` so the caller
    /// can track it on the `CommandEncoder` receiving `Staging::flush`. Returns `true` iff a
    /// staged write was drained.
    #[inline]
    pub(crate) fn take_staged_globals_fallback(&self) -> bool {
        self.has_staged_globals_fallback()
            && self
                .globals_fallback_state
                .compare_exchange(
                    FALLBACK_STAGED,
                    FALLBACK_UNINITIALIZED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
    }

    /// Marks a pending `Staging` fallback-zero write confirmed after `Staging::submit` submits it.
    /// Flushed-but-unsubmitted encoders stay tracked in `globals_fallback_sync`.
    #[inline]
    pub(crate) fn confirm_staged_globals_fallback(&self) {
        if self.has_staged_globals_fallback() {
            let _confirmed = self.globals_fallback_state.compare_exchange(
                FALLBACK_STAGED,
                FALLBACK_CONFIRMED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    /// Marks a fallback-zero write confirmed after the caller claimed `FALLBACK_STAGED` via
    /// [`Self::take_staged_globals_fallback`] and `submit_fills` flushed and submitted it on its
    /// dedicated atlas-fill encoder without recording an unconfirmed `EncodeTracker` token.
    #[inline]
    pub(crate) fn confirm_flushed_fills_globals_fallback(&self) {
        let _confirmed = self.globals_fallback_state.compare_exchange(
            FALLBACK_UNINITIALIZED,
            FALLBACK_CONFIRMED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

impl Renderer {
    /// Stages dirty `Globals` fields and zeroes the trailing 16-byte fallback projection slot on
    /// Frame 1, while an earlier flushed encoder remains unsubmitted, and after
    /// [`Self::resend_uploads`] (even when `viewport` and `mode` are unchanged).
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
        let dither_mask = self.dither_mask();
        let dither_changed = self.uploads.dither_mask.replace(dither_mask) != Some(dither_mask);
        let mode_changed = (self.uploads.srgb.replace(mode) != Some(mode)) || dither_changed;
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
                    dither_mask as f32,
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
        if !self.uploads.globals_fallback_zeroed() {
            let fallback_offset = globals_fallback_offset(self.globals.size());
            let next_state = if cfg!(target_arch = "wasm32") {
                staging.write_buffer(&self.globals, fallback_offset, &ZERO_PROJECTION);
                FALLBACK_CONFIRMED
            } else {
                let direct_before = staging.stats().direct;
                staging.write_buffer(&self.globals, fallback_offset, &ZERO_PROJECTION);
                if staging.stats().direct > direct_before {
                    FALLBACK_CONFIRMED
                } else {
                    FALLBACK_STAGED
                }
            };
            self.uploads
                .globals_fallback_state
                .store(next_state, Ordering::Release);
            #[cfg(test)]
            {
                self.uploads.globals_fallback_writes += 1;
            }
        }
    }
}
