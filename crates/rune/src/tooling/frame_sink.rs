//! In-process frame sink API for headless capture ([`FrameSink`], [`CapturedFrame`]).

/// One read-back frame delivered to a headless [`FrameSink`].
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedFrame {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Zero-based index of this frame within the capture range (from `--start`, matching
    /// `frame_NNNN.png` numbering).
    pub index: usize,
    /// Virtual time in seconds when this frame was rendered.
    pub time_s: f64,
    /// Tightly packed straight (not premultiplied) sRGB RGBA8 bytes (`width * height * 4`,
    /// row-major from top-left).
    pub rgba: Vec<u8>,
}

impl CapturedFrame {
    /// Returns the tightly packed straight sRGB RGBA8 pixel bytes (`width * height * 4`).
    #[inline]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Physical pixel dimensions `(width, height)`.
    #[inline]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Stateful, fallible in-process receiver for headless captured frames.
///
/// Register a sink with [`App::frame_sink`](crate::App::frame_sink), or wrap a closure with
/// [`App::on_captured_frame`](crate::App::on_captured_frame) / [`frame_sink_fn`]. When a headless
/// run asks for a frame range (`--frames`, `--duration`, `--until-idle`, `--max-duration`,
/// `--video`, `--out`, or `--strip`), Rune delivers every frame in that range in order on a
/// dedicated writer thread off the render thread, instead of or beside `--video` ffmpeg and
/// `--out` PNG files.
///
/// Pure single-frame inspection runs (`--snap`, `--tree`, `--html`, `--list-*`, or `--frames 0`)
/// without a frame range leave the sink untouched without spawning a writer thread.
///
/// Returning `Err` from [`frame`](Self::frame) stops the writer thread without calling
/// [`finish`](Self::finish) and aborts the headless run with that message. When every captured
/// frame succeeds, Rune calls [`finish`](Self::finish) once after the final frame so encoders and
/// muxers can flush buffered output (such as B-frames or an MP4 `moov` atom).
pub trait FrameSink: Send + 'static {
    /// Consumes the next captured RGBA8 frame in order on the writer thread.
    fn frame(&mut self, frame: CapturedFrame) -> Result<(), String>;

    /// Flushes and finalizes the sink after all captured frames succeeded. Called at most once.
    fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// Closure adapter returned by [`frame_sink_fn`] implementing [`FrameSink`].
pub struct FnFrameSink<F>(F);

impl<F: FnMut(CapturedFrame) -> Result<(), String> + Send + 'static> FrameSink for FnFrameSink<F> {
    fn frame(&mut self, frame: CapturedFrame) -> Result<(), String> {
        (self.0)(frame)
    }
}

/// Wraps a fallible per-frame closure as a [`FrameSink`] whose [`FrameSink::finish`] returns
/// `Ok(())`.
pub fn frame_sink_fn<F>(f: F) -> FnFrameSink<F>
where
    F: FnMut(CapturedFrame) -> Result<(), String> + Send + 'static,
{
    FnFrameSink(f)
}

/// Returns the [`ColorInfo`](crate::native_surface::ColorInfo) describing pixel values rendered by
/// Rune into `format` under the given `srgb_blend` mode.
///
/// - `*Srgb` targets (`Rgba8UnormSrgb`, `Bgra8UnormSrgb`) always hold sRGB-encoded values because
///   the GPU applies hardware sRGB encoding on write (`Transfer::Srgb`).
/// - Non-sRGB integer targets (`Rgba8Unorm`, `Bgra8Unorm`, `Rgb10a2Unorm`) hold sRGB-encoded
///   values when `srgb_blend` is `true` and linear sRGB values when `srgb_blend` is `false`.
/// - Floating-point targets (`Rgba16Float`) hold extended-range linear sRGB (`1.0` = SDR white;
///   wide-gamut Display P3 and HDR colors survive unclamped outside `[0.0, 1.0]`) with
///   `Transfer::Linear`.
#[inline]
pub const fn capture_color_info(
    format: wgpu::TextureFormat,
    srgb_blend: bool,
) -> crate::native_surface::ColorInfo {
    let transfer = if matches!(
        format,
        wgpu::TextureFormat::Rgba8UnormSrgb | wgpu::TextureFormat::Bgra8UnormSrgb
    ) || (srgb_blend
        && matches!(
            format,
            wgpu::TextureFormat::Rgba8Unorm
                | wgpu::TextureFormat::Bgra8Unorm
                | wgpu::TextureFormat::Rgb10a2Unorm
        ))
    {
        crate::native_surface::Transfer::Srgb
    } else {
        crate::native_surface::Transfer::Linear
    };
    crate::native_surface::ColorInfo {
        matrix: crate::native_surface::Matrix::Bt709,
        transfer,
        gamut: crate::native_surface::ColorGamut::Srgb,
    }
}

/// Output color-space and transfer encoding applied by Rune before delivering frames to a
/// [`GpuFrameSink`].
///
/// The default [`CaptureEncode::Native`] writes directly into the sink's lent texture with no
/// extra pass, preserving SDR and linear-sRGB output bit-for-bit.
///
/// [`CaptureEncode::Pq`] and [`CaptureEncode::Hlg`] render the scene in extended linear sRGB
/// (`Rgba16Float`, where `1.0` equals SDR diffuse white, default `203 cd/m²` per ITU-R BT.2408)
/// and run a final GPU encode pass converting primaries to ITU-R BT.2020 and applying the
/// requested HDR transfer curve into the sink's `Rgb10a2Unorm` or `Rgba16Float` texture, tagging
/// [`GpuFrameRequest::color`] and [`CapturedGpuFrame::color`] with matching BT.2020
/// [`ColorInfo`](crate::native_surface::ColorInfo).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CaptureEncode {
    /// No extra encode pass; render directly into the sink texture in Rune's native sRGB /
    /// linear-sRGB pipeline.
    #[default]
    Native,
    /// ITU-R BT.2020 primaries with SMPTE ST 2084 (PQ / HDR10) inverse EOTF encoding.
    ///
    /// - `sdr_white_nits`: luminance in `cd/m²` corresponding to linear `1.0` (ITU-R BT.2408
    ///   reference white is `203.0`, used by [`CaptureEncode::pq`]).
    /// - `peak_nits`: maximum encoded display luminance in `cd/m²` (`<= 10_000.0`); channels
    ///   above `peak_nits` clip cleanly to `peak_nits` before PQ encoding.
    Pq {
        /// Diffuse SDR white luminance (`cd/m²`) mapped from linear `1.0` (`203.0` per BT.2408).
        sdr_white_nits: f32,
        /// Peak encoded luminance (`cd/m²`) clipped to before ST 2084 PQ encoding (`<= 10_000.0`).
        peak_nits: f32,
    },
    /// ITU-R BT.2020 primaries with ARIB STD-B67 / ITU-R BT.2100 Hybrid Log-Gamma (HLG) encoding
    /// (inverse 1000 `cd/m²` nominal display OOTF `γ = 1.2` + HLG OETF, normalized so linear
    /// `1.0` = `203 cd/m²` encodes to 75% HLG and `~999.25 cd/m²` encodes to 100%).
    Hlg,
}

impl CaptureEncode {
    /// BT.2020 PQ (SMPTE ST 2084) using ITU-R BT.2408 diffuse white (`203 cd/m²`) and
    /// `peak_nits` peak clip luminance.
    #[inline]
    pub const fn pq(peak_nits: f32) -> Self {
        Self::Pq {
            sdr_white_nits: crate::native_surface::SDR_REFERENCE_WHITE_NITS,
            peak_nits,
        }
    }

    /// BT.2020 PQ (SMPTE ST 2084) with an explicit SDR diffuse white luminance (`cd/m²`) and
    /// peak clip luminance (`cd/m²`).
    #[inline]
    pub const fn pq_with_sdr_white(sdr_white_nits: f32, peak_nits: f32) -> Self {
        Self::Pq { sdr_white_nits, peak_nits }
    }

    /// BT.2020 HLG (ARIB STD-B67 / ITU-R BT.2100).
    #[inline]
    pub const fn hlg() -> Self {
        Self::Hlg
    }

    /// Returns `true` when this encoding runs the BT.2020 PQ/HLG GPU encode pass.
    #[inline]
    pub const fn is_hdr(self) -> bool {
        !matches!(self, Self::Native)
    }

    /// Returns the [`ColorInfo`](crate::native_surface::ColorInfo) describing pixels written to
    /// `format` under this encoding and `srgb_blend` mode.
    #[inline]
    pub const fn color_info(
        self,
        format: wgpu::TextureFormat,
        srgb_blend: bool,
    ) -> crate::native_surface::ColorInfo {
        match self {
            Self::Native => capture_color_info(format, srgb_blend),
            Self::Pq { .. } => crate::native_surface::ColorInfo {
                matrix: crate::native_surface::Matrix::Bt2020,
                transfer: crate::native_surface::Transfer::Pq,
                gamut: crate::native_surface::ColorGamut::Bt2020,
            },
            Self::Hlg => crate::native_surface::ColorInfo {
                matrix: crate::native_surface::Matrix::Bt2020,
                transfer: crate::native_surface::Transfer::Hlg,
                gamut: crate::native_surface::ColorGamut::Bt2020,
            },
        }
    }
}

/// Metadata for a single frame requested from a [`GpuFrameSink`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuFrameRequest {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Zero-based index of this frame within the capture range (from `--start`, matching
    /// `frame_NNNN.png` numbering).
    pub index: usize,
    /// Virtual time in seconds when this frame was rendered.
    pub time_s: f64,
    /// Texture format Rune will render into for this frame.
    pub format: wgpu::TextureFormat,
    /// Color representation (`matrix`, `transfer`, `gamut`) of pixels written into the texture.
    ///
    /// For `Rgba16Float`, values are linear extended sRGB (`Transfer::Linear`, `ColorGamut::Srgb`)
    /// with `1.0` equal to SDR white so wide-gamut Display P3 and HDR colors survive unclamped.
    /// For `Rgb10a2Unorm`, Rune blends in linear light (`Transfer::Linear`).
    pub color: crate::native_surface::ColorInfo,
    /// Minimum [`wgpu::TextureUsages`] required on the [`wgpu::Texture`] returned by
    /// [`GpuFrameSink::acquire`].
    ///
    /// Always includes [`wgpu::TextureUsages::RENDER_ATTACHMENT`]. Also includes
    /// [`wgpu::TextureUsages::COPY_SRC`] when a companion readback output (`--out`, `--strip`,
    /// `--snap`, `--video`, `--first-pixels`, or a CPU [`FrameSink`]) needs pixels from this frame.
    pub required_usage: wgpu::TextureUsages,
}

impl GpuFrameRequest {
    /// Physical pixel dimensions `(width, height)`.
    #[inline]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns `true` when the lent texture must include [`wgpu::TextureUsages::COPY_SRC`] for a
    /// companion readback output on this frame.
    #[inline]
    pub const fn needs_copy_src(&self) -> bool {
        self.required_usage.contains(wgpu::TextureUsages::COPY_SRC)
    }
}

/// One GPU-resident frame delivered back to a [`GpuFrameSink`] after its GPU submission finishes.
#[derive(Debug)]
pub struct CapturedGpuFrame {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Zero-based index of this frame within the capture range (from `--start`, matching
    /// `frame_NNNN.png` numbering).
    pub index: usize,
    /// Virtual time in seconds when this frame was rendered.
    pub time_s: f64,
    /// Texture format that was rendered into.
    pub format: wgpu::TextureFormat,
    /// Color representation (`matrix`, `transfer`, `gamut`) of the rendered pixels.
    pub color: crate::native_surface::ColorInfo,
    /// The caller-supplied texture lent from [`GpuFrameSink::acquire`], whose GPU rendering has
    /// now completed.
    pub texture: wgpu::Texture,
}

impl CapturedGpuFrame {
    /// Returns a reference to the rendered [`wgpu::Texture`].
    #[inline]
    pub fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Consumes this frame and returns ownership of the rendered [`wgpu::Texture`].
    #[inline]
    pub fn into_texture(self) -> wgpu::Texture {
        self.texture
    }

    /// Physical pixel dimensions `(width, height)`.
    #[inline]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Stateful, fallible pull sink for zero-readback GPU-resident headless capture.
///
/// Register with [`App::gpu_frame_sink`](crate::App::gpu_frame_sink). Follows the same frame-range
/// triggers as [`FrameSink`] (`--frames`, `--duration`, `--until-idle`, `--max-duration`,
/// `--video`, `--out`, or `--strip`). Pure single-frame inspection runs (`--snap`, `--tree`,
/// `--html`, `--list-*`, or `--frames 0`) leave the sink untouched.
///
/// When no companion CPU output (`--out`, `--strip`, `--snap`, `--video`, `--first-pixels`, or a
/// CPU [`FrameSink`]) is active, Rune skips staging buffer allocation and CPU readback entirely:
///
/// 1. [`acquire`](Self::acquire) lends a 2D [`wgpu::Texture`] (for example an `IOSurface` /
///    `CVPixelBuffer`-backed texture from `rune::render::metal::texture_from_raw`).
/// 2. Rune renders directly into that texture (zero GPU copy for opaque windows).
/// 3. [`before_submit`](Self::before_submit) runs right before `queue.submit` with
///    `&mut wgpu::CommandEncoder` so callers can encode GPU-side synchronization such as
///    `rune::render::metal::signal_event_on_finish`.
/// 4. [`on_complete`](Self::on_complete) returns ownership of the texture in strict frame order
///    once its GPU submission completes (up to `3` frames remain pipelined in flight).
/// 5. [`finish`](Self::finish) flushes the sink once after all captured frames succeed.
///
/// Returning `Err` from [`acquire`](Self::acquire), [`before_submit`](Self::before_submit), or
/// [`on_complete`](Self::on_complete) aborts the headless run without calling
/// [`finish`](Self::finish).
pub trait GpuFrameSink: Send + 'static {
    /// Declares the desired capture [`wgpu::TextureFormat`], or `None` to follow the window's
    /// default 8-bit headless format ([`OFFSCREEN_FORMAT`](crate::render::OFFSCREEN_FORMAT) or
    /// [`OFFSCREEN_FORMAT_LINEAR`](crate::render::OFFSCREEN_FORMAT_LINEAR)).
    ///
    /// Supported explicit formats are `Rgba8Unorm`, `Rgba8UnormSrgb`, `Bgra8Unorm`,
    /// `Bgra8UnormSrgb`, `Rgb10a2Unorm`, and `Rgba16Float`. Both `Rgb10a2Unorm` and `Rgba16Float`
    /// blend in linear light (`Transfer::Linear`).
    fn format(&self) -> Option<wgpu::TextureFormat> {
        None
    }

    /// Declares an optional BT.2020 PQ or HLG GPU encode pass applied before delivering frames
    /// to this sink (default: [`CaptureEncode::Native`]).
    ///
    /// When [`CaptureEncode::Pq`] or [`CaptureEncode::Hlg`] is returned:
    /// - Rune renders into an internal `Rgba16Float` extended linear sRGB target and encodes
    ///   BT.2020 PQ or HLG pixels into the lent texture in the same GPU submission.
    /// - [`format`](Self::format) may be `None` (defaults to `Rgb10a2Unorm`),
    ///   `Some(wgpu::TextureFormat::Rgb10a2Unorm)`, or `Some(wgpu::TextureFormat::Rgba16Float)`.
    /// - [`GpuFrameRequest::color`] and [`CapturedGpuFrame::color`] carry matching BT.2020
    ///   [`ColorInfo`](crate::native_surface::ColorInfo).
    fn encode(&self) -> CaptureEncode {
        CaptureEncode::Native
    }

    /// Lends a 2D [`wgpu::Texture`] matching `request` (`width`, `height`, `format`, and
    /// `required_usage`) for Rune to render the next captured frame into.
    fn acquire(
        &mut self,
        device: &wgpu::Device,
        request: &GpuFrameRequest,
    ) -> Result<wgpu::Texture, String>;

    /// Invoked after rendering (and any companion readback copy) has been encoded into `encoder`,
    /// right before `queue.submit`.
    fn before_submit(
        &mut self,
        _encoder: &mut wgpu::CommandEncoder,
        _request: &GpuFrameRequest,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Invoked in strict frame order once the GPU work writing `frame.texture` has completed.
    fn on_complete(&mut self, frame: CapturedGpuFrame) -> Result<(), String>;

    /// Flushes and finalizes the sink after all captured frames succeeded. Called at most once.
    fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }
}
