//! Exposes a [`NativeSurface`]'s current frame as a `wgpu::ExternalTexture` (`texture_external`)
//! whose YCbCr range/matrix, transfer function, gamut matrix, and orientation/mirror transforms
//! match Rune's own `SurfaceRenderer` draw.

#![forbid(unsafe_code)]

use super::super::*;

const IDENTITY_YUV: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

const IDENTITY_GAMUT: [f32; 9] = [
    1.0, 0.0, 0.0,
    0.0, 1.0, 0.0,
    0.0, 0.0, 1.0,
];

const IDENTITY_AFFINE: [f32; 6] = [
    1.0, 0.0,
    0.0, 1.0,
    0.0, 0.0,
];

const LINEAR_TF: wgpu::ExternalTextureTransferFunction = wgpu::ExternalTextureTransferFunction {
    a: 1.0,
    b: 1.0,
    g: 1.0,
    k: 1.0,
};

const SRGB_TF: wgpu::ExternalTextureTransferFunction = wgpu::ExternalTextureTransferFunction {
    a: 1.055,
    b: 0.003_130_8,
    g: 2.4,
    k: 12.92,
};

const BT709_TF: wgpu::ExternalTextureTransferFunction = wgpu::ExternalTextureTransferFunction {
    a: 1.099,
    b: 0.018,
    g: 1.0 / 0.45,
    k: 4.5,
};

const DEFAULT_LABEL: wgpu::Label<'static> = Some("native surface external texture");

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
    /// 4-parameter [`wgpu::ExternalTextureTransferFunction`].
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
/// `wgpu::ExternalTexture`.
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

/// A [`NativeSurface`]'s current frame wrapped as a `wgpu::ExternalTexture` ready to bind to a
/// WGSL `texture_external` slot (`wgpu::BindingType::ExternalTexture`).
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
/// frame is unchanged. Each accessor call creates a fresh `wgpu::ExternalTexture` handle so
/// calling [`Self::destroy`] on one handle never invalidates another caller's handle; compositors
/// running faster than video cadence can keep an `ExternalSurface` across frames while
/// [`Self::revision`] and device identity remain unchanged.
#[derive(Clone)]
pub struct ExternalSurface {
    texture: wgpu::ExternalTexture,
    surface: ImportedSurface,
    dimensions: [u32; 2],
    external_format: wgpu::ExternalTextureFormat,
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
    /// The underlying `wgpu::ExternalTexture` handle.
    pub fn external_texture(&self) -> &wgpu::ExternalTexture {
        &self.texture
    }

    /// Unwraps the bare `wgpu::ExternalTexture`, dropping the retained [`ImportedSurface`] guard.
    ///
    /// For macOS `PixelBuffer` and portable `ByteFrame` surfaces, `wgpu::ExternalTexture` retains
    /// the plane views and CoreVideo owners directly. For pooled copy targets (Linux dmabuf and
    /// Windows shared textures), either keep `ExternalSurface` / [`ImportedSurface`] alive or
    /// submit through [`SurfaceImporter::submit`] / [`SurfaceRenderer::submit`] so the slot is
    /// not recycled before GPU reads finish.
    pub fn into_external_texture(self) -> wgpu::ExternalTexture {
        self.texture
    }

    /// Borrowed bind-group entry resource (`wgpu::BindingResource::ExternalTexture`).
    pub fn binding_resource(&self) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::ExternalTexture(&self.texture)
    }

    /// The underlying imported plane textures and frame metadata.
    pub fn imported(&self) -> &ImportedSurface {
        &self.surface
    }

    /// Dimensions `[width, height]` configured on the `wgpu::ExternalTextureDescriptor` and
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

    /// `wgpu::ExternalTextureFormat` selected for this frame (`Rgba` for single-plane formats,
    /// `Nv12` for biplanar NV12 and P010 formats).
    pub fn external_format(&self) -> wgpu::ExternalTextureFormat {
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
        self.external_format != wgpu::ExternalTextureFormat::Rgba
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

    /// Explicitly destroys the underlying `wgpu::ExternalTexture`, releasing retained plane views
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

fn validate_transfer_for_color_space(
    transfer: Transfer,
    target: ExternalTextureColorSpace,
) -> Result<(), String> {
    if target == ExternalTextureColorSpace::SourceEncoded {
        return Ok(());
    }
    match transfer {
        Transfer::Srgb | Transfer::Bt709 | Transfer::Linear => Ok(()),
        Transfer::Pq | Transfer::Hlg => Err(format!(
            "Transfer::{transfer:?} cannot be represented by wgpu::ExternalTextureTransferFunction \
             for {target:?}; use ExternalTextureColorSpace::SourceEncoded to decode HDR in WGSL \
             or import raw planes via ImportedSurface"
        )),
    }
}

fn source_transfer_function(
    transfer: Transfer,
    target: ExternalTextureColorSpace,
) -> Result<wgpu::ExternalTextureTransferFunction, String> {
    validate_transfer_for_color_space(transfer, target)?;
    if target == ExternalTextureColorSpace::SourceEncoded {
        return Ok(LINEAR_TF);
    }
    Ok(match transfer {
        Transfer::Srgb => SRGB_TF,
        Transfer::Bt709 => BT709_TF,
        Transfer::Linear => LINEAR_TF,
        Transfer::Pq | Transfer::Hlg => unreachable!("rejected above"),
    })
}

const fn destination_transfer_function(
    target: ExternalTextureColorSpace,
) -> wgpu::ExternalTextureTransferFunction {
    match target {
        ExternalTextureColorSpace::LinearSrgb
        | ExternalTextureColorSpace::LinearDisplayP3
        | ExternalTextureColorSpace::SourceEncoded => LINEAR_TF,
        ExternalTextureColorSpace::Srgb | ExternalTextureColorSpace::DisplayP3 => SRGB_TF,
    }
}

const fn external_format_for(format: Format) -> wgpu::ExternalTextureFormat {
    match format {
        Format::Bgra | Format::Rgba16Float => wgpu::ExternalTextureFormat::Rgba,
        Format::Nv12Video | Format::Nv12Full | Format::P010Video | Format::P010Full => {
            wgpu::ExternalTextureFormat::Nv12
        }
    }
}

fn matrix_kr_kb_f64(matrix: Matrix) -> (f64, f64) {
    match matrix {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
    }
}

/// Column-major 4×4 matrix converting normalized `[Y, Cb, Cr, 1]` plane texels to non-linear source
/// RGB, matching `video.wgsl`, [`nv12_reference`], and [`p010_reference`].
fn yuv_conversion_matrix(format: Format, matrix: Matrix) -> [f32; 16] {
    let (y_off, y_scale, c_off, c_scale) = match format {
        Format::Bgra | Format::Rgba16Float => return IDENTITY_YUV,
        Format::Nv12Video => (16.0 / 255.0, 255.0 / 219.0, 128.0 / 255.0, 255.0 / 224.0),
        Format::Nv12Full => (0.0, 1.0, 128.0 / 255.0, 1.0),
        Format::P010Video => {
            (4096.0 / 65_535.0, 65_535.0 / 56_064.0, 32_768.0 / 65_535.0, 65_535.0 / 57_344.0)
        }
        Format::P010Full => (0.0, 65_535.0 / 65_472.0, 32_768.0 / 65_535.0, 65_535.0 / 65_472.0),
    };
    let (kr, kb) = matrix_kr_kb_f64(matrix);
    let kg = 1.0 - kr - kb;
    let r_v = 2.0 * (1.0 - kr);
    let b_u = 2.0 * (1.0 - kb);
    let g_u = -2.0 * kb * (1.0 - kb) / kg;
    let g_v = -2.0 * kr * (1.0 - kr) / kg;
    let y_bias = -y_off * y_scale;
    [
        // Column 0 (Y)
        y_scale as f32,
        y_scale as f32,
        y_scale as f32,
        0.0,
        // Column 1 (Cb / U)
        0.0,
        (g_u * c_scale) as f32,
        (b_u * c_scale) as f32,
        0.0,
        // Column 2 (Cr / V)
        (r_v * c_scale) as f32,
        (g_v * c_scale) as f32,
        0.0,
        0.0,
        // Column 3 (bias)
        (y_bias - r_v * c_off * c_scale) as f32,
        (y_bias - (g_u + g_v) * c_off * c_scale) as f32,
        (y_bias - b_u * c_off * c_scale) as f32,
        1.0,
    ]
}

fn basis_mat3(f: fn([f32; 3]) -> [f32; 3]) -> [f32; 9] {
    let c0 = f([1.0, 0.0, 0.0]);
    let c1 = f([0.0, 1.0, 0.0]);
    let c2 = f([0.0, 0.0, 1.0]);
    [c0[0], c0[1], c0[2], c1[0], c1[1], c1[2], c2[0], c2[1], c2[2]]
}

fn mul_mat3(lhs: [f32; 9], rhs: [f32; 9]) -> [f32; 9] {
    let mut out = [0.0f32; 9];
    for col in 0..3 {
        for row in 0..3 {
            let mut sum = 0.0f64;
            for k in 0..3 {
                sum += f64::from(lhs[k * 3 + row]) * f64::from(rhs[col * 3 + k]);
            }
            out[col * 3 + row] = sum as f32;
        }
    }
    out
}

fn gamut_conversion_matrix(src: ColorGamut, dst: ExternalTextureColorSpace) -> [f32; 9] {
    match dst {
        ExternalTextureColorSpace::SourceEncoded => IDENTITY_GAMUT,
        ExternalTextureColorSpace::LinearSrgb | ExternalTextureColorSpace::Srgb => match src {
            ColorGamut::DisplayP3 => basis_mat3(rune_core::color::linear_p3_to_srgb),
            ColorGamut::Bt2020 => basis_mat3(rune_core::color::linear_bt2020_to_srgb),
            _ => IDENTITY_GAMUT,
        },
        ExternalTextureColorSpace::LinearDisplayP3 | ExternalTextureColorSpace::DisplayP3 => {
            match src {
                ColorGamut::DisplayP3 => IDENTITY_GAMUT,
                ColorGamut::Bt2020 => mul_mat3(
                    basis_mat3(rune_core::color::linear_srgb_to_p3),
                    basis_mat3(rune_core::color::linear_bt2020_to_srgb),
                ),
                _ => basis_mat3(rune_core::color::linear_srgb_to_p3),
            }
        }
    }
}

/// Builds `([width, height], sample_transform, load_transform)` for `orient` + upright horizontal
/// `mirrored` flip, matching `video.wgsl`'s centred quarter-turn / mirror math.
fn coordinate_transforms(
    size: [u32; 2],
    orient: Orient,
    mirrored: bool,
    apply_orient: bool,
) -> ([u32; 2], [f32; 6], [f32; 6]) {
    if !apply_orient {
        return (size, IDENTITY_AFFINE, IDENTITY_AFFINE);
    }
    let dims = orient.upright(size);
    let flip = if mirrored { -1i8 } else { 1i8 };
    // Mirror flips upright X about centre before applying `orient`: `buffer = M * diag(flip, 1) * upright`.
    let [a, b, c, d] = [flip * orient.0[0], orient.0[1], flip * orient.0[2], orient.0[3]];
    let sample_tx = if a + b < 0 { 1.0 } else { 0.0 };
    let sample_ty = if c + d < 0 { 1.0 } else { 0.0 };
    let load_tx = if a + b < 0 { size[0].saturating_sub(1) as f32 } else { 0.0 };
    let load_ty = if c + d < 0 { size[1].saturating_sub(1) as f32 } else { 0.0 };
    let (af, bf, cf, df) = (f32::from(a), f32::from(b), f32::from(c), f32::from(d));
    // Column-major 3×2: [col0.x, col0.y, col1.x, col1.y, col2.x, col2.y].
    (
        dims,
        [af, cf, bf, df, sample_tx, sample_ty],
        [af, cf, bf, df, load_tx, load_ty],
    )
}

#[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
fn require_external_texture_support(device: &wgpu::Device) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        Err("wgpu::Device::create_external_texture is not implemented on wasm32".into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !device.features().contains(wgpu::Features::EXTERNAL_TEXTURE) {
            return Err(
                "creating an external texture requires wgpu::Features::EXTERNAL_TEXTURE to be enabled on the device"
                    .into(),
            );
        }
        Ok(())
    }
}

/// Builds a `wgpu::ExternalTextureDescriptor` matching Rune's [`SurfaceRenderer`] color and
/// coordinate math for a frame with the given `size` (raw buffer dimensions before `orient`),
/// `format`, `color`, `orient`, `mirrored` flag, and `options`.
///
/// This is a pure CPU helper that requires no GPU device.
pub fn external_texture_descriptor<'a>(
    size: [u32; 2],
    format: Format,
    color: ColorInfo,
    orient: Orient,
    mirrored: bool,
    options: ExternalTextureOptions,
    label: wgpu::Label<'a>,
) -> Result<wgpu::ExternalTextureDescriptor<'a>, String> {
    if size[0] == 0 || size[1] == 0 {
        return Err("external texture dimensions must be non-zero".into());
    }
    if !orient.is_valid() {
        return Err("video orientation must be a quarter-turn rotation or flip".into());
    }
    if format.biplanar_bpc().is_some()
        && (!size[0].is_multiple_of(2) || !size[1].is_multiple_of(2))
    {
        return Err("NV12/P010 external textures require even dimensions".into());
    }
    let src_transfer_function = source_transfer_function(color.transfer, options.color_space)?;
    let dst_transfer_function = destination_transfer_function(options.color_space);
    let ([width, height], sample_transform, load_transform) =
        coordinate_transforms(size, orient, mirrored, options.apply_orient);
    Ok(wgpu::ExternalTextureDescriptor {
        label,
        width,
        height,
        format: external_format_for(format),
        yuv_conversion_matrix: yuv_conversion_matrix(format, color.matrix),
        gamut_conversion_matrix: gamut_conversion_matrix(color.gamut, options.color_space),
        src_transfer_function,
        dst_transfer_function,
        sample_transform,
        load_transform,
    })
}

impl ImportedSurface {
    /// Builds the `wgpu::ExternalTextureDescriptor` corresponding to this imported frame and
    /// `options`, without allocating any GPU resource.
    pub fn external_texture_descriptor<'a>(
        &self,
        options: ExternalTextureOptions,
        label: wgpu::Label<'a>,
    ) -> Result<wgpu::ExternalTextureDescriptor<'a>, String> {
        external_texture_descriptor(
            self.size(),
            self.format(),
            self.color(),
            self.orient(),
            self.mirrored(),
            options,
            label,
        )
    }

    /// Wraps this imported frame's plane texture(s) as a `wgpu::ExternalTexture` using default
    /// options ([`ExternalTextureColorSpace::LinearSrgb`] with `orient` and `mirrored` applied,
    /// matching [`SurfaceRenderer`]'s own draw).
    ///
    /// `device` must be the same `wgpu::Device` this frame was imported onto, and must have
    /// `wgpu::Features::EXTERNAL_TEXTURE` enabled.
    pub fn external_texture(&self, device: &wgpu::Device) -> Result<ExternalSurface, String> {
        self.external_texture_with(device, ExternalTextureOptions::default())
    }

    /// Like [`Self::external_texture`], with explicit [`ExternalTextureOptions`].
    ///
    /// `device` must be the same `wgpu::Device` this frame was imported onto, and must have
    /// `wgpu::Features::EXTERNAL_TEXTURE` enabled.
    pub fn external_texture_with(
        &self,
        device: &wgpu::Device,
        options: ExternalTextureOptions,
    ) -> Result<ExternalSurface, String> {
        require_external_texture_support(device)?;
        let desc = self.external_texture_descriptor(options, DEFAULT_LABEL)?;
        let texture = match self.planes() {
            [plane0] => {
                let view0 = plane0.create_view(&wgpu::TextureViewDescriptor::default());
                device.create_external_texture(&desc, &[&view0])
            }
            [plane0, plane1] => {
                let view0 = plane0.create_view(&wgpu::TextureViewDescriptor::default());
                let view1 = plane1.create_view(&wgpu::TextureViewDescriptor::default());
                device.create_external_texture(&desc, &[&view0, &view1])
            }
            other => {
                return Err(format!(
                    "unexpected imported plane count {} for {:?}",
                    other.len(),
                    self.format()
                ));
            }
        };
        Ok(ExternalSurface {
            texture,
            surface: self.clone(),
            dimensions: [desc.width, desc.height],
            external_format: desc.format,
            options,
        })
    }
}

impl SurfaceImporter {
    /// Imports `surface`'s current frame onto this importer's device and wraps it as an
    /// [`ExternalSurface`] (`wgpu::ExternalTexture`) with default options
    /// ([`ExternalTextureColorSpace::LinearSrgb`], orientation and mirroring applied).
    ///
    /// Returns `Ok(None)` when `surface` has no frame, `Ok(Some(_))` when a frame is present, or
    /// `Err` if the device lacks `wgpu::Features::EXTERNAL_TEXTURE`, the frame's transfer curve
    /// is incompatible with the target color space, or frame import fails.
    ///
    /// Feature and option errors do not overwrite [`NativeSurface::last_error`].
    pub fn import_external(
        &mut self,
        queue: &wgpu::Queue,
        surface: &NativeSurface,
    ) -> Result<Option<ExternalSurface>, String> {
        self.import_external_with(queue, surface, ExternalTextureOptions::default())
    }

    /// Like [`Self::import_external`], with explicit [`ExternalTextureOptions`].
    pub fn import_external_with(
        &mut self,
        queue: &wgpu::Queue,
        surface: &NativeSurface,
        options: ExternalTextureOptions,
    ) -> Result<Option<ExternalSurface>, String> {
        if let Some((frame, _, _)) = surface.latest_snapshot() {
            require_external_texture_support(self.device())?;
            validate_transfer_for_color_space(frame.color.transfer, options.color_space)?;
        }
        let Some(imported) = self.import(queue, surface)? else {
            return Ok(None);
        };
        imported.external_texture_with(self.device(), options).map(Some)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
impl SurfaceRenderer {
    /// Uninhabited on `wasm32` without the `web-video` feature.
    pub fn surface_external_texture(
        &mut self,
        _: &wgpu::Queue,
        _: &NativeSurface,
    ) -> Result<Option<ExternalSurface>, String> {
        match self.0 {}
    }

    /// Uninhabited on `wasm32` without the `web-video` feature.
    pub fn surface_external_texture_with(
        &mut self,
        _: &wgpu::Queue,
        _: &NativeSurface,
        _: ExternalTextureOptions,
    ) -> Result<Option<ExternalSurface>, String> {
        match self.0 {}
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
impl SurfaceRenderer {
    /// Imports `surface`'s current frame through this renderer's shared per-device cache and
    /// wraps it as an [`ExternalSurface`] (`wgpu::ExternalTexture`) using default options
    /// ([`ExternalTextureColorSpace::LinearSrgb`], orientation and mirroring applied).
    ///
    /// Shares the plane texture cache with [`Self::prepare`] and [`Self::surface_texture`].
    pub fn surface_external_texture(
        &mut self,
        queue: &wgpu::Queue,
        surface: &NativeSurface,
    ) -> Result<Option<ExternalSurface>, String> {
        self.surface_external_texture_with(queue, surface, ExternalTextureOptions::default())
    }

    /// Like [`Self::surface_external_texture`], with explicit [`ExternalTextureOptions`].
    pub fn surface_external_texture_with(
        &mut self,
        queue: &wgpu::Queue,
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
    /// [`ExternalSurface`] (`wgpu::ExternalTexture`) configured to match [`SurfaceRenderer`]'s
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
        queue: &wgpu::Queue,
    ) -> Result<Option<ExternalSurface>, String> {
        importer.import_external(queue, self)
    }

    /// Like [`Self::external_texture`], with explicit [`ExternalTextureOptions`].
    pub fn external_texture_with(
        &self,
        importer: &mut SurfaceImporter,
        queue: &wgpu::Queue,
        options: ExternalTextureOptions,
    ) -> Result<Option<ExternalSurface>, String> {
        importer.import_external_with(queue, self, options)
    }
}
