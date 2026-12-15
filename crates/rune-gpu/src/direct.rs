//! Direct CPU-side buffer/texture write and shared texture row-copy hooks.
//!
//! Backends whose buffers or textures can be written in place from the CPU (such as Rune's
//! native Apple Metal backend on Apple Silicon unified memory) register callbacks here so
//! `rune-staging` can bypass staging chunks without `rune-gpu` depending on `rune-staging`.

use std::sync::OnceLock;

/// Writes `data` to `buffer` at `offset` in place, for the commands recorded after it, or
/// returns false to have it staged. Commands recorded before it keep reading what they would
/// have, so the write lands no later than a flush would land it.
pub type Direct = fn(&crate::Buffer, u64, &[u8]) -> bool;

static DIRECT: OnceLock<Direct> = OnceLock::new();

/// Registers the process's `Direct` writer. The first one stays.
pub fn set_direct(direct: Direct) {
    DIRECT.set(direct).ok();
}

/// Returns the registered `Direct` writer, if any.
#[inline]
pub fn try_direct() -> Option<Direct> {
    DIRECT.get().copied()
}

/// Writes tightly packed full-width rows of `texture` starting at row `y` in place, for the
/// commands recorded after it, or returns false to have them staged. Commands recorded before it
/// keep reading what they would have, so the write lands no later than a flush would land it.
pub type DirectTexture = fn(&crate::Texture, u32, &[u8]) -> bool;

static DIRECT_TEXTURE: OnceLock<DirectTexture> = OnceLock::new();

/// Registers the process's `DirectTexture` writer. The first one stays.
pub fn set_direct_texture(direct: DirectTexture) {
    DIRECT_TEXTURE.set(direct).ok();
}

/// Returns the registered `DirectTexture` writer, if any.
#[inline]
pub fn try_direct_texture() -> Option<DirectTexture> {
    DIRECT_TEXTURE.get().copied()
}

/// Writes a tightly packed `width × height` rectangle of texels into `texture` at `(x, y)` in
/// place, for the commands recorded after it, or returns false to have it staged. Commands
/// recorded before it keep reading what they would have, so the write lands no later than a
/// flush would land it.
pub type DirectTextureRect = fn(&crate::Texture, u32, u32, u32, u32, &[u8]) -> bool;

static DIRECT_TEXTURE_RECT: OnceLock<DirectTextureRect> = OnceLock::new();

/// Registers the process's `DirectTextureRect` writer. The first one stays.
pub fn set_direct_texture_rect(direct: DirectTextureRect) {
    DIRECT_TEXTURE_RECT.set(direct).ok();
}

/// Returns the registered `DirectTextureRect` writer, if any.
#[inline]
pub fn try_direct_texture_rect() -> Option<DirectTextureRect> {
    DIRECT_TEXTURE_RECT.get().copied()
}

/// Copies rows `0..rows` from `src` into `dst` in place (for example between two Apple Silicon
/// `MTLStorageMode::Shared` textures without `COPY_SRC` or an `MTLBlitCommandEncoder`), or
/// returns `false` to fall back to a GPU-to-GPU copy.
pub type DirectCopyTextureRows = fn(&crate::Texture, &crate::Texture, u32) -> bool;

static DIRECT_COPY_TEXTURE_ROWS: OnceLock<DirectCopyTextureRows> = OnceLock::new();

/// Registers the process's `DirectCopyTextureRows` copier. The first one stays.
pub fn set_direct_copy_texture_rows(direct: DirectCopyTextureRows) {
    DIRECT_COPY_TEXTURE_ROWS.set(direct).ok();
}

/// Returns the registered `DirectCopyTextureRows` copier, if any.
#[inline]
pub fn try_direct_copy_texture_rows() -> Option<DirectCopyTextureRows> {
    DIRECT_COPY_TEXTURE_ROWS.get().copied()
}
