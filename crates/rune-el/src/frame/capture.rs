use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use crate::Tx;

/// Pixels read back from a rendered frame ([`Tx::capture_frame`], [`Tx::capture_frame_rect`]).
#[derive(Clone, Debug, PartialEq)]
pub struct FramePixels {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Tightly packed straight (not premultiplied) sRGB RGBA8 bytes (`width * height * 4`).
    pub rgba: Arc<[u8]>,
}

impl FramePixels {
    /// Encodes these pixels as an 8-bit RGBA sRGB PNG, or `None` when dimensions are empty or
    /// `rgba.len() != width * height * 4`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune::FramePixels;
    ///
    /// let px = FramePixels {
    ///     width: 1,
    ///     height: 1,
    ///     scale: 1.0,
    ///     rgba: Arc::from([255u8, 0, 0, 255]),
    /// };
    /// let png = px.to_png().expect("1x1 RGBA encodes to PNG");
    /// assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    /// ```
    pub fn to_png(&self) -> Option<Vec<u8>> {
        rune_transfer::drag_out::encode_png(self.width, self.height, &self.rgba)
    }
}

/// Unclamped linear extended-sRGB pixels read back from a rendered frame
/// ([`Tx::capture_frame_linear`], [`Tx::capture_frame_rect_linear`]).
///
/// On wide-color `Rgba16Float` surfaces (`App::wide_color(true)`), out-of-sRGB-gamut values (such
/// as Display P3 red with `r > 1.0` and `g, b < 0.0`) and HDR values (`> 1.0`) are preserved
/// without `[0.0, 1.0]` clamping. On 8-bit sRGB, `Rgb10a2Unorm`, and CPU-painted surfaces,
/// straight sRGB channels are converted to linear `f32` in `[0.0, 1.0]` so callers always receive
/// one uniform linear extended-sRGB representation across native, headless, and web renderers.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearFramePixels {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Tightly packed straight (not premultiplied) linear extended-sRGB `[r, g, b, a]` pixels
    /// (`width * height` entries, row-major from top-left).
    pub rgba: Arc<[[f32; 4]]>,
}

impl LinearFramePixels {
    /// Returns the straight linear extended-sRGB `[r, g, b, a]` pixel at device coordinates
    /// `(x, y)`, or `None` when out of bounds or `rgba` is shorter than `width * height`.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[f32; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize).checked_mul(self.width as usize)?.checked_add(x as usize)?;
        self.rgba.get(idx).copied()
    }

    /// Returns the pixel at device coordinates `(x, y)` as an unclamped [`Color`](crate::Color),
    /// preserving out-of-sRGB-gamut (e.g. Display P3) and HDR values, or `None` when out of bounds
    /// or `rgba` is shorter than `width * height`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune::{Color, LinearFramePixels};
    ///
    /// let p3_red = Color::p3(1.0, 0.0, 0.0);
    /// let px = LinearFramePixels {
    ///     width: 1,
    ///     height: 1,
    ///     scale: 1.0,
    ///     rgba: Arc::from([[p3_red.r, p3_red.g, p3_red.b, p3_red.a]]),
    /// };
    /// let sampled = px.pixel_color(0, 0).expect("in-bounds pixel");
    /// assert!(sampled.r > 1.2 && sampled.g < 0.0 && sampled.b < 0.0);
    /// assert_eq!(px.pixel_color(1, 0), None);
    /// ```
    pub fn pixel_color(&self, x: u32, y: u32) -> Option<crate::Color> {
        let [r, g, b, a] = self.pixel(x, y)?;
        Some(crate::Color { r, g, b, a })
    }
}

/// Why a frame capture request did not return pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CaptureError {
    /// The requested crop rectangle was empty, non-finite, or outside the rendered frame.
    EmptyRect,
    /// The window or surface closed before the captured frame finished.
    WindowClosed,
    /// The surface cannot be copied on this device (lacks `COPY_SRC`).
    UnsupportedSurface,
    /// The rendered surface pixel format cannot be decoded for frame capture.
    UnsupportedFormat,
    /// The GPU device was lost before the readback completed.
    DeviceLost,
    /// Readback failed for another platform or driver reason.
    Failed(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRect => f.write_str("capture rectangle is empty or outside the frame"),
            Self::WindowClosed => f.write_str("window closed before frame capture completed"),
            Self::UnsupportedSurface => f.write_str("surface does not support pixel readback"),
            Self::UnsupportedFormat => f.write_str("surface pixel format is unsupported for capture"),
            Self::DeviceLost => f.write_str("GPU device was lost during frame capture"),
            Self::Failed(why) => write!(f, "frame capture failed: {why}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// Target pixel representation requested by a pending capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CaptureKind {
    Srgb8,
    LinearF32,
}

/// Decoded capture payload carried over the internal channel and runtime action queue so sRGB8 and
/// linear float requests share one staging readback batch and host lifecycle.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum CapturedData {
    Srgb8(FramePixels),
    LinearF32(LinearFramePixels),
}

/// What a `Tx::capture_frame*` callback runs with on the UI thread.
#[doc(hidden)] pub type CaptureFn =
    Box<dyn FnOnce(crate::states::States<'_>, Result<CapturedData, CaptureError>, &mut Tx)>;

/// A queued capture request on [`Tx`]. `Tx` is `Clone`; clones share the callback and the runtime
/// takes it once when latching.
#[derive(Clone)]
#[doc(hidden)] pub struct CaptureRequest {
    pub rect: Option<[f32; 4]>,
    #[doc(hidden)] pub kind: CaptureKind,
    callback: Rc<Cell<Option<CaptureFn>>>,
}

impl CaptureRequest {
    #[doc(hidden)] pub fn take(&self) -> Option<(Option<[f32; 4]>, CaptureKind, CaptureFn)> {
        self.callback.take().map(|f| (self.rect, self.kind, f))
    }
}

impl fmt::Debug for CaptureRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureRequest")
            .field("rect", &self.rect)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Tx {
    /// Captures the next rendered frame's pixels and delivers straight sRGB RGBA8
    /// [`FramePixels`] to `on_result` on a later frame.
    ///
    /// Any state changes made in the same transaction (for example hiding a feedback overlay) take
    /// effect before the captured frame is rendered. Readback runs off the UI thread so it does
    /// not stall animation or input. Works with and without a custom
    /// [`Compositor`](crate::Compositor), across wgpu, native Metal, CPU-first, headless, and
    /// web renderers.
    ///
    /// Each request is answered once. If the window closes, the device is lost, or the surface
    /// cannot be copied, `on_result` receives `Err(CaptureError)`.
    ///
    /// ```
    /// # use rune::{CaptureError, FramePixels, Tx};
    /// # struct App { shot: Option<Result<FramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame(|s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame<S: 'static>(
        &mut self,
        on_result: impl FnOnce(&mut S, Result<FramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture(None, on_result);
    }

    /// Like [`Tx::capture_frame`], cropped to `rect` (`[x, y, width, height]` in window points),
    /// rounded out to whole device pixels and clamped to the frame bounds.
    ///
    /// Delivers [`Err(CaptureError::EmptyRect)`](CaptureError::EmptyRect) when `rect` is empty,
    /// non-finite, or lies outside the rendered frame.
    ///
    /// ```
    /// # use rune::{CaptureError, FramePixels, Tx};
    /// # struct App { shot: Option<Result<FramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame_rect([16.0, 16.0, 200.0, 120.0], |s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame_rect<S: 'static>(
        &mut self,
        rect: [f32; 4],
        on_result: impl FnOnce(&mut S, Result<FramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture(Some(rect), on_result);
    }

    /// Captures the next rendered frame's pixels and delivers straight linear extended-sRGB
    /// [`LinearFramePixels`] to `on_result` on a later frame without clamping wide-gamut or HDR
    /// channels on `Rgba16Float` surfaces.
    ///
    /// Reuses the same non-blocking staged readback batch as [`Tx::capture_frame`] (zero extra
    /// render passes). On SDR 8-bit, `Rgb10a2Unorm`, and CPU-painted surfaces, pixels are decoded
    /// from straight sRGB into linear `f32` values in `[0.0, 1.0]`.
    ///
    /// ```
    /// # use rune::{CaptureError, LinearFramePixels, Tx};
    /// # struct App { shot: Option<Result<LinearFramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame_linear(|s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame_linear<S: 'static>(
        &mut self,
        on_result: impl FnOnce(&mut S, Result<LinearFramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture_linear(None, on_result);
    }

    /// Like [`Tx::capture_frame_linear`], cropped to `rect` (`[x, y, width, height]` in window
    /// points), rounded out to whole device pixels and clamped to the frame bounds.
    ///
    /// Delivers [`Err(CaptureError::EmptyRect)`](CaptureError::EmptyRect) when `rect` is empty,
    /// non-finite, or lies outside the rendered frame.
    ///
    /// ```
    /// # use rune::{CaptureError, LinearFramePixels, Tx};
    /// # struct App { shot: Option<Result<LinearFramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame_rect_linear([16.0, 16.0, 9.0, 9.0], |s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame_rect_linear<S: 'static>(
        &mut self,
        rect: [f32; 4],
        on_result: impl FnOnce(&mut S, Result<LinearFramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture_linear(Some(rect), on_result);
    }

    fn push_frame_capture<S: 'static>(
        &mut self,
        rect: Option<[f32; 4]>,
        on_result: impl FnOnce(&mut S, Result<FramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        crate::el::used::mark_frame_capture();
        let f: CaptureFn = Box::new(move |states, result, tx| {
            let typed = result.and_then(|data| match data {
                CapturedData::Srgb8(px) => Ok(px),
                CapturedData::LinearF32(_) => Err(CaptureError::Failed("capture format mismatch".into())),
            });
            if let Some(s) = states.cast::<S>() {
                on_result(s, typed, tx);
            }
        });
        self.cold_mut().frame_captures.push(CaptureRequest {
            rect,
            kind: CaptureKind::Srgb8,
            callback: Rc::new(Cell::new(Some(f))),
        });
    }

    fn push_frame_capture_linear<S: 'static>(
        &mut self,
        rect: Option<[f32; 4]>,
        on_result: impl FnOnce(&mut S, Result<LinearFramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        crate::el::used::mark_frame_capture();
        let f: CaptureFn = Box::new(move |states, result, tx| {
            let typed = result.and_then(|data| match data {
                CapturedData::LinearF32(px) => Ok(px),
                CapturedData::Srgb8(_) => Err(CaptureError::Failed("capture format mismatch".into())),
            });
            if let Some(s) = states.cast::<S>() {
                on_result(s, typed, tx);
            }
        });
        self.cold_mut().frame_captures.push(CaptureRequest {
            rect,
            kind: CaptureKind::LinearF32,
            callback: Rc::new(Cell::new(Some(f))),
        });
    }
}
