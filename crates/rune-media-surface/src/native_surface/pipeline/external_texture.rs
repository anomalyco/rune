//! Exposes a [`NativeSurface`]'s current frame as a `rune_gpu::ExternalTexture` (`texture_external`)
//! whose YCbCr range/matrix, transfer function, gamut matrix, and orientation/mirror transforms
//! match Rune's own `SurfaceRenderer` draw.

#![forbid(unsafe_code)]

mod descriptor;
mod import;

use super::super::*;

pub use descriptor::external_texture_descriptor;
use descriptor::validate_transfer_for_color_space;

/// Destination RGB color space produced when sampling an [`ExternalSurface`] through WGSL
/// `texture_external` (`textureSampleBaseClampToEdge` / `textureLoad`).
///
/// For biplanar YCbCr frames (`Nv12Video`, `Nv12Full`, `P010Video`, `P010Full`), `wgpu`/Naga
/// executes the full `yuv_conversion_matrix` → inverse `src_transfer_function` →
/// `gamut_conversion_matrix` → `dst_transfer_function` pipeline in the shader.
///
/// For single-plane RGB frames (`Format::Bgra`, `Format::Rgba16Float`), `wgpu`/Naga 30.0.x
/// returns raw plane-0 texels without executing transfer or gamut conversion (while still
/// applying `sample_transform`, `load_transform`, and `size`). Check
/// [`ExternalSurface::color_converted_in_shader`] or
/// [`ExternalSurface::matches_target_color_space`] when handling mixed pixel formats.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ExternalTextureColorSpace {
    /// Extended-range linear sRGB (D65 white point).
    ///
    /// Matches [`SurfaceRenderer`]'s default linear-light output onto `*Srgb` and floating-point
    /// render targets, as well as [`nv12_reference`] and [`p010_reference`]. Rejects
    /// [`Transfer::Pq`] and [`Transfer::Hlg`], which cannot be represented by WebGPU's
    /// 4-parameter [`rune_gpu::ExternalTextureTransferFunction`].
    #[default]
    LinearSrgb,
    /// Gamma-encoded sRGB (D65 white point, IEC 61966-2-1 transfer curve).
    ///
    /// Matches [`SurfaceRenderer`] with `srgb_blend = true` and WebGPU's `"srgb"` external
    /// texture color space. Rejects [`Transfer::Pq`] and [`Transfer::Hlg`].
    Srgb,
    /// Extended-range linear Display P3 (D65 white point).
    ///
    /// Rejects [`Transfer::Pq`] and [`Transfer::Hlg`].
    LinearDisplayP3,
    /// Gamma-encoded Display P3 (D65 white point, sRGB transfer curve).
    ///
    /// Matches WebGPU's `"display-p3"` external texture color space. Rejects [`Transfer::Pq`]
    /// and [`Transfer::Hlg`].
    DisplayP3,
    /// Source-encoded RGB in the frame's own primaries and transfer curve.
    ///
    /// Applies only range normalization and the YCbCr → RGB `yuv_conversion_matrix` (with
    /// identity `src_transfer_function`, `gamut_conversion_matrix`, and `dst_transfer_function`).
    /// Accepts **all** transfers, including [`Transfer::Pq`] and [`Transfer::Hlg`], so custom
    /// color-grading shaders can apply their own EOTF, LUT, or tone mapper in WGSL.
    SourceEncoded,
}

/// Configuration controlling how a [`NativeSurface`] frame is described as a
/// `rune_gpu::ExternalTexture`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExternalTextureOptions {
    /// Target RGB color space encoded in the descriptor's transfer and gamut fields.
    /// Defaults to [`ExternalTextureColorSpace::LinearSrgb`].
    pub color_space: ExternalTextureColorSpace,
    /// When `true` (the default), encodes the frame's [`Orient`] and
    /// [`NativeSurface::is_mirrored`] flag into `sample_transform`, `load_transform`, and upright
    /// `[width, height]`, matching [`SurfaceRenderer`]'s own draw.
    ///
    /// When `false`, exposes raw buffer `[width, height]` with identity coordinate transforms.
    pub apply_orient: bool,
}

impl Default for ExternalTextureOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalTextureOptions {
    /// Default options: [`ExternalTextureColorSpace::LinearSrgb`] with orientation and mirroring
    /// applied (`apply_orient: true`), matching [`SurfaceRenderer`]'s default draw.
    pub const fn new() -> Self {
        Self {
            color_space: ExternalTextureColorSpace::LinearSrgb,
            apply_orient: true,
        }
    }

    /// Sets the target RGB color space for shader conversion.
    #[must_use]
    pub const fn with_color_space(mut self, color_space: ExternalTextureColorSpace) -> Self {
        self.color_space = color_space;
        self
    }

    /// Sets whether [`Orient`] and [`NativeSurface::is_mirrored`] are baked into
    /// `sample_transform`, `load_transform`, and reported external-texture dimensions.
    #[must_use]
    pub const fn with_apply_orient(mut self, apply_orient: bool) -> Self {
        self.apply_orient = apply_orient;
        self
    }
}

/// A [`NativeSurface`]'s current frame wrapped as a `rune_gpu::ExternalTexture` ready to bind to a
/// WGSL `texture_external` slot (`rune_gpu::BindingType::ExternalTexture`).
///
/// Cloning is cheap (reference-counted). Holding an `ExternalSurface` keeps the underlying
/// [`ImportedSurface`] — and therefore any CoreVideo texture mapping, `PixelBuffer::on_release`
/// guard, or pooled copy-target lease — alive. When obtained through
/// [`NativeSurface::external_texture`], [`SurfaceImporter::import_external`], or
/// [`SurfaceRenderer::surface_external_texture`], submitting the sampling encoder via
/// [`SurfaceImporter::submit`] / [`SurfaceRenderer::submit`] also retains pooled slots,
/// signals Windows decoder release fences, and wakes macOS completion callbacks until GPU work
/// retires.
///
/// Underlying GPU plane textures are reused from [`SurfaceImporter`]'s per-device cache when the
/// frame is unchanged. Each accessor call creates a fresh `rune_gpu::ExternalTexture` handle so
/// calling [`Self::destroy`] on one handle never invalidates another caller's handle; compositors
/// running faster than video cadence can keep an `ExternalSurface` across frames while
/// [`Self::revision`] and device identity remain unchanged.
#[derive(Clone)]
pub struct ExternalSurface {
    texture: rune_gpu::ExternalTexture,
    surface: ImportedSurface,
    dimensions: [u32; 2],
    external_format: rune_gpu::ExternalTextureFormat,
    options: ExternalTextureOptions,
}

impl std::fmt::Debug for ExternalSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalSurface")
            .field("frame_id", &self.frame_id())
            .field("revision", &self.revision())
            .field("dimensions", &self.dimensions)
            .field("size", &self.size())
            .field("format", &self.format())
            .field("external_format", &self.external_format)
            .field("color", &self.color())
            .field("options", &self.options)
            .field("orient", &self.orient())
            .field("mirrored", &self.mirrored())
            .finish()
    }
}

impl ExternalSurface {
    /// The underlying `rune_gpu::ExternalTexture` handle.
    pub fn external_texture(&self) -> &rune_gpu::ExternalTexture {
        &self.texture
    }

    /// Unwraps the bare `rune_gpu::ExternalTexture`, dropping the retained [`ImportedSurface`] guard.
    ///
    /// For macOS `PixelBuffer` and portable `ByteFrame` surfaces, `rune_gpu::ExternalTexture` retains
    /// the plane views and CoreVideo owners directly. For pooled copy targets (Linux dmabuf and
    /// Windows shared textures), either keep `ExternalSurface` / [`ImportedSurface`] alive or
    /// submit through [`SurfaceImporter::submit`] / [`SurfaceRenderer::submit`] so the slot is
    /// not recycled before GPU reads finish.
    pub fn into_external_texture(self) -> rune_gpu::ExternalTexture {
        self.texture
    }

    /// Borrowed bind-group entry resource (`rune_gpu::BindingResource::ExternalTexture`).
    pub fn binding_resource(&self) -> rune_gpu::BindingResource<'_> {
        rune_gpu::BindingResource::ExternalTexture(&self.texture)
    }

    /// The underlying imported plane textures and frame metadata.
    pub fn imported(&self) -> &ImportedSurface {
        &self.surface
    }

    /// Dimensions `[width, height]` configured on the `rune_gpu::ExternalTextureDescriptor` and
    /// returned by WGSL `textureDimensions`. Equal to [`Self::upright_size`] when
    /// [`Self::orient_applied`] is `true`, or [`Self::size`] when `false`.
    pub fn dimensions(&self) -> [u32; 2] {
        self.dimensions
    }

    /// Raw buffer dimensions `[width, height]` in pixels, before applying [`Self::orient`].
    pub fn size(&self) -> [u32; 2] {
        self.surface.size()
    }

    /// Upright dimensions `[width, height]` in pixels after applying [`Self::orient`].
    pub fn upright_size(&self) -> [u32; 2] {
        self.surface.upright_size()
    }

    /// Pixel format and quantization range of the source frame.
    pub fn format(&self) -> Format {
        self.surface.format()
    }

    /// `rune_gpu::ExternalTextureFormat` selected for this frame (`Rgba` for single-plane formats,
    /// `Nv12` for biplanar NV12 and P010 formats).
    pub fn external_format(&self) -> rune_gpu::ExternalTextureFormat {
        self.external_format
    }

    /// Source YCbCr matrix, transfer function, and color primaries of the frame.
    pub fn color(&self) -> ColorInfo {
        self.surface.color()
    }

    /// Target color space requested when creating this external texture.
    pub fn color_space(&self) -> ExternalTextureColorSpace {
        self.options.color_space
    }

    /// Full [`ExternalTextureOptions`] used to build this external texture.
    pub fn options(&self) -> ExternalTextureOptions {
        self.options
    }

    /// Source frame orientation matrix (`centred upright -> centred buffer`).
    pub fn orient(&self) -> Orient {
        self.surface.orient()
    }

    /// Whether [`NativeSurface::set_mirrored`] requested a horizontal flip in upright space.
    pub fn mirrored(&self) -> bool {
        self.surface.mirrored()
    }

    /// Whether [`Self::orient`] and [`Self::mirrored`] were encoded into `sample_transform` and
    /// `load_transform`.
    pub fn orient_applied(&self) -> bool {
        self.options.apply_orient
    }

    /// Whether `wgpu`/Naga executes the descriptor's YUV, transfer, and gamut pipeline when
    /// sampling this external texture.
    ///
    /// Returns `true` for biplanar formats (`Nv12Video`, `Nv12Full`, `P010Video`, `P010Full`) and
    /// `false` for single-plane formats (`Format::Bgra`, `Format::Rgba16Float`), where
    /// `wgpu`/Naga 30.0.x returns raw plane-0 texels directly (while still applying
    /// `sample_transform`, `load_transform`, and `size`).
    pub fn color_converted_in_shader(&self) -> bool {
        self.external_format != rune_gpu::ExternalTextureFormat::Rgba
    }

    /// Whether shader samples from this external texture already lie in [`Self::color_space`].
    ///
    /// Always `true` for biplanar formats (NV12/P010). For single-plane formats (`Bgra`,
    /// `Rgba16Float`), returns `true` when [`ExternalTextureColorSpace::SourceEncoded`] was
    /// requested or the plane's native `(transfer, gamut)` already matches `color_space`.
    pub fn matches_target_color_space(&self) -> bool {
        format_matches_target_color_space(self.format(), self.color(), self.options.color_space)
    }

    /// Producer-supplied `frame_id` from the push call that published this frame.
    pub fn frame_id(&self) -> u64 {
        self.surface.frame_id()
    }

    /// Monotonic revision of the surface's visible state (frame identity and mirror flag).
    pub fn revision(&self) -> u64 {
        self.surface.revision()
    }

    /// Explicitly destroys the underlying `rune_gpu::ExternalTexture`, releasing retained plane views
    /// as soon as submitted GPU work finishes.
    pub fn destroy(&self) {
        self.texture.destroy();
    }
}

pub(crate) fn format_matches_target_color_space(
    format: Format,
    color: ColorInfo,
    target: ExternalTextureColorSpace,
) -> bool {
    if format.biplanar_bpc().is_some() {
        return true;
    }
    match target {
        ExternalTextureColorSpace::SourceEncoded => true,
        ExternalTextureColorSpace::LinearSrgb => {
            color.transfer == Transfer::Linear && color.gamut == ColorGamut::Srgb
        }
        ExternalTextureColorSpace::Srgb => {
            color.transfer == Transfer::Srgb && color.gamut == ColorGamut::Srgb
        }
        ExternalTextureColorSpace::LinearDisplayP3 => {
            color.transfer == Transfer::Linear && color.gamut == ColorGamut::DisplayP3
        }
        ExternalTextureColorSpace::DisplayP3 => {
            color.transfer == Transfer::Srgb && color.gamut == ColorGamut::DisplayP3
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
fn require_external_texture_support(device: &rune_gpu::Device) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        Err("rune_gpu::Device::create_external_texture is not implemented on wasm32".into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !device.features().contains(rune_gpu::Features::EXTERNAL_TEXTURE) {
            return Err(
                "creating an external texture requires rune_gpu::Features::EXTERNAL_TEXTURE to be enabled on the device"
                    .into(),
            );
        }
        Ok(())
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-surface")))]
impl SurfaceRenderer {
    /// Uninhabited on `wasm32` without the `web-surface` feature.
    pub fn surface_external_texture(
        &mut self,
        _: &rune_gpu::Queue,
        _: &NativeSurface,
    ) -> Result<Option<ExternalSurface>, String> {
        match self.0 {}
    }

    /// Uninhabited on `wasm32` without the `web-surface` feature.
    pub fn surface_external_texture_with(
        &mut self,
        _: &rune_gpu::Queue,
        _: &NativeSurface,
        _: ExternalTextureOptions,
    ) -> Result<Option<ExternalSurface>, String> {
        match self.0 {}
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
impl SurfaceRenderer {
    /// Imports `surface`'s current frame through this renderer's shared per-device cache and
    /// wraps it as an [`ExternalSurface`] (`rune_gpu::ExternalTexture`) using default options
    /// ([`ExternalTextureColorSpace::LinearSrgb`], orientation and mirroring applied).
    ///
    /// Shares the plane texture cache with [`Self::prepare`] and [`Self::surface_texture`].
    pub fn surface_external_texture(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &NativeSurface,
    ) -> Result<Option<ExternalSurface>, String> {
        self.surface_external_texture_with(queue, surface, ExternalTextureOptions::default())
    }

    /// Like [`Self::surface_external_texture`], with explicit [`ExternalTextureOptions`].
    pub fn surface_external_texture_with(
        &mut self,
        queue: &rune_gpu::Queue,
        surface: &NativeSurface,
        options: ExternalTextureOptions,
    ) -> Result<Option<ExternalSurface>, String> {
        if let Some((frame, _, _)) = surface.latest_snapshot() {
            require_external_texture_support(self.importer.device())?;
            validate_transfer_for_color_space(frame.color.transfer, options.color_space)?;
        }
        let Some(imported) = self.surface_texture(queue, surface)? else {
            return Ok(None);
        };
        imported.external_texture_with(self.importer.device(), options).map(Some)
    }
}

impl NativeSurface {
    /// Imports this surface's current frame via `importer` and returns it wrapped as an
    /// [`ExternalSurface`] (`rune_gpu::ExternalTexture`) configured to match [`SurfaceRenderer`]'s
    /// default draw ([`ExternalTextureColorSpace::LinearSrgb`], with [`Orient`] and
    /// [`Self::is_mirrored`] applied).
    ///
    /// Reuses `importer`'s per-device cache (including macOS `CVMetalTextureCache`) and tracks
    /// submission leases for [`SurfaceImporter::submit`]. Returns `Ok(None)` when the surface
    /// holds no frame.
    ///
    /// Inside a Rune `Compositor::render`, callers using `Frame::surface_texture(&surface)` can
    /// also call [`ImportedSurface::external_texture`] directly on the returned handle to share
    /// the renderer's built-in importer.
    pub fn external_texture(
        &self,
        importer: &mut SurfaceImporter,
        queue: &rune_gpu::Queue,
    ) -> Result<Option<ExternalSurface>, String> {
        importer.import_external(queue, self)
    }

    /// Like [`Self::external_texture`], with explicit [`ExternalTextureOptions`].
    pub fn external_texture_with(
        &self,
        importer: &mut SurfaceImporter,
        queue: &rune_gpu::Queue,
        options: ExternalTextureOptions,
    ) -> Result<Option<ExternalSurface>, String> {
        importer.import_external_with(queue, self, options)
    }
}
