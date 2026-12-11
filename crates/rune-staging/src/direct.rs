//! Direct CPU-side buffer/texture write and shared texture row-copy hooks for [`Staging`].

use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use crate::{Pending, Staging};

/// Writes `data` to `buffer` at `offset` in place, for the commands recorded after it, or
/// returns false to have it staged. Commands recorded before it keep reading what they would
/// have, so the write lands no later than a flush would land it.
pub type Direct = fn(&wgpu::Buffer, u64, &[u8]) -> bool;

pub(crate) static DIRECT: OnceLock<Direct> = OnceLock::new();

/// Registers the process's `Direct` writer. The first one stays.
pub fn set_direct(direct: Direct) {
    DIRECT.set(direct).ok();
}

/// Writes tightly packed full-width rows of `texture` starting at row `y` in place, for the
/// commands recorded after it, or returns false to have them staged. Commands recorded before it
/// keep reading what they would have, so the write lands no later than a flush would land it.
pub type DirectTexture = fn(&wgpu::Texture, u32, &[u8]) -> bool;

pub(crate) static DIRECT_TEXTURE: OnceLock<DirectTexture> = OnceLock::new();

/// Registers the process's `DirectTexture` writer. The first one stays.
pub fn set_direct_texture(direct: DirectTexture) {
    DIRECT_TEXTURE.set(direct).ok();
}

/// Writes a tightly packed `width × height` rectangle of texels into `texture` at `(x, y)` in
/// place, for the commands recorded after it, or returns false to have it staged. Commands
/// recorded before it keep reading what they would have, so the write lands no later than a
/// flush would land it.
pub type DirectTextureRect = fn(&wgpu::Texture, u32, u32, u32, u32, &[u8]) -> bool;

pub(crate) static DIRECT_TEXTURE_RECT: OnceLock<DirectTextureRect> = OnceLock::new();

/// Registers the process's `DirectTextureRect` writer. The first one stays.
pub fn set_direct_texture_rect(direct: DirectTextureRect) {
    DIRECT_TEXTURE_RECT.set(direct).ok();
}

/// Copies rows `0..rows` from `src` into `dst` in place (for example between two Apple Silicon
/// `MTLStorageMode::Shared` textures without `COPY_SRC` or an `MTLBlitCommandEncoder`), or
/// returns `false` to fall back to a GPU-to-GPU copy.
pub type DirectCopyTextureRows = fn(&wgpu::Texture, &wgpu::Texture, u32) -> bool;

static DIRECT_COPY_TEXTURE_ROWS: OnceLock<DirectCopyTextureRows> = OnceLock::new();

/// Registers the process's `DirectCopyTextureRows` copier. The first one stays.
pub fn set_direct_copy_texture_rows(direct: DirectCopyTextureRows) {
    DIRECT_COPY_TEXTURE_ROWS.set(direct).ok();
}

impl Staging {
    /// Copies rows `0..rows` from `src` into `dst`, preferring the registered in-place shared
    /// texture copier when available and falling back to a staged GPU-to-GPU copy when `src`
    /// supports `COPY_SRC`. Returns `false` when neither path is supported so callers can fall
    /// back safely without triggering validation errors.
    pub fn try_copy_texture_rows(&self, src: &wgpu::Texture, dst: &wgpu::Texture, rows: u32) -> bool {
        let width = src.width().min(dst.width());
        let height = rows.min(src.height()).min(dst.height());
        if width == 0 || height == 0 { return true; }
        let has_copy_src = src.usage().contains(wgpu::TextureUsages::COPY_SRC);
        if let Some(direct) = DIRECT_COPY_TEXTURE_ROWS.get() {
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
            let mut encoder = s.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rune staging copy_texture_rows"),
            });
            encoder.copy_texture_to_texture(
                src.as_image_copy(),
                dst.as_image_copy(),
                wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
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
    pub fn copy_texture_rows(&self, src: &wgpu::Texture, dst: &wgpu::Texture, rows: u32) {
        let _copied = self.try_copy_texture_rows(src, dst, rows);
    }
}
