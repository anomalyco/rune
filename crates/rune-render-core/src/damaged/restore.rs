//! Policy for restoring the retained damage texture (`last frame`) into a presentation drawable.

/// Uses `copy_texture_to_texture` when the target has `COPY_DST`, except on Metal where opening
/// an `MTLBlitCommandEncoder` per frame makes Apple Silicon's AGX driver reserve ~135 MB of extra
/// physical graphics memory outside Metal's own resource accounting (#4136, #3806).
///
/// On Metal, returning `false` routes retained-damage restore through the existing fullscreen
/// exact-texel `Blit` render pipeline (`textureLoad`, no filtering, no blending), keeping every
/// frame inside the render pass encoder while matching direct copies byte-for-byte.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub const fn restore_via_copy(usage: rune_gpu::TextureUsages, backend: rune_gpu::Backend) -> bool {
    usage.contains(rune_gpu::TextureUsages::COPY_DST) && !matches!(backend, rune_gpu::Backend::Metal)
}

/// Whether GPU `ScrollBlit` is supported for a target with `usage` and `view_format` on
/// `backend`: either via direct `copy_texture_to_texture` ([`restore_via_copy`]) or via the
/// single-pass `textureLoad` render-pass shift (`BACKDROP_BLIT_WGSL`), which requires non-zero
/// `first_instance` drawing (`supports_first_instance`, i.e. `DownlevelFlags::BASE_VERTEX`)
/// and a float-sampleable `view_format`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub fn supports_scroll_blit(
    usage: rune_gpu::TextureUsages,
    backend: rune_gpu::Backend,
    supports_first_instance: bool,
    view_format: rune_gpu::TextureFormat,
) -> bool {
    restore_via_copy(usage, backend)
        || (supports_first_instance && crate::pass::blit::supports_render_pass_blit(view_format))
}

#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestorePath {
    Copy,
    Blit,
}

/// Zero-sized in non-test builds; records which restore path `Renderer::draw_armed_with` executed.
#[derive(Default)]
pub struct RestoreRecord(#[cfg(any(test, feature = "test-hooks"))] Option<RestorePath>);

impl RestoreRecord {
    #[inline]
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(unused_variables))]
    pub fn record(&mut self, copied: bool) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.0 = Some(if copied { RestorePath::Copy } else { RestorePath::Blit });
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn get(&self) -> Option<RestorePath> {
        self.0
    }
}
