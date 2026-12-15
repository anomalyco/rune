//! Direct CPU-side buffer/texture write and shared texture row-copy hooks for [`Staging`].

use std::sync::atomic::Ordering;

pub use rune_gpu::direct::{
    Direct, DirectCopyTextureRows, DirectTexture, DirectTextureRect, set_direct,
    set_direct_copy_texture_rows, set_direct_texture, set_direct_texture_rect,
};

use crate::{Pending, Staging};

impl Staging {
    /// Copies rows `0..rows` from `src` into `dst`, preferring the registered in-place shared
    /// texture copier when available and falling back to a staged GPU-to-GPU copy when `src`
    /// supports `COPY_SRC`. Returns `false` when neither path is supported so callers can fall
    /// back safely without triggering validation errors.
    pub fn try_copy_texture_rows(&self, src: &rune_gpu::Texture, dst: &rune_gpu::Texture, rows: u32) -> bool {
        let width = src.width().min(dst.width());
        let height = rows.min(src.height()).min(dst.height());
        if width == 0 || height == 0 { return true; }
        let has_copy_src = src.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
        if let Some(direct) = rune_gpu::direct::try_direct_copy_texture_rows() {
            let has_pending = self.busy() && {
                let s = self.lock();
                s.has_pending_texture(src) || s.has_pending_texture(dst)
            };
            if has_pending && !has_copy_src {
                self.submit();
            }
            let still_pending = self.busy() && {
                let s = self.lock();
                s.has_pending_texture(src) || s.has_pending_texture(dst)
            };
            if !still_pending && direct(src, dst, height) {
                return true;
            }
        }
        if !has_copy_src {
            return false;
        }
        let mut s = self.lock();
        if cfg!(target_arch = "wasm32") {
            let mut encoder = s.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                label: Some("rune staging copy_texture_rows"),
            });
            encoder.copy_texture_to_texture(
                src.as_image_copy(),
                dst.as_image_copy(),
                rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            );
            s.queue.submit([encoder.finish()]);
            return true;
        }
        s.pending.push(Pending::CopyTexture { src: src.clone(), dst: dst.clone(), width, height });
        self.shared.atomics.busy.store(true, Ordering::Release);
        true
    }

    /// Stages a GPU-to-GPU copy of rows `0..rows` from `src` into `dst`, ordered strictly after
    /// earlier staged writes to `src` and strictly before later writes to `dst`.
    pub fn copy_texture_rows(&self, src: &rune_gpu::Texture, dst: &rune_gpu::Texture, rows: u32) {
        let _copied = self.try_copy_texture_rows(src, dst, rows);
    }
}