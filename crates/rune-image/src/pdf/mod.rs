//! Bounded off-UI-thread PDF page rasterization for image previews.
//!
//! [`PdfPreview`] opens an in-memory PDF document (`Arc<[u8]>`) and rasterizes individual
//! zero-based pages on demand into opaque straight-alpha sRGB RGBA8 [`PageImage`] buffers ready
//! for [`ImageCache::rgba`](crate::ImageCache::rgba),
//! [`ImageCache::try_rgba_into`](crate::ImageCache::try_rgba_into), or
//! [`Pixels::from_rgba`](crate::Pixels::from_rgba).
//!
//! Rasterization is synchronous and blocking: call [`PdfPreview::open`] and
//! [`PdfPreview::rasterize`] off the UI thread (for example on a background worker thread). On
//! macOS with the `pdf-preview` feature enabled, pages are rasterized through CoreGraphics
//! (`CGPDFDocument` / `CGBitmapContext`), which requires no main thread and applies each page's
//! crop box and rotation. When `pdf-preview` is disabled or on non-macOS targets, the API stays
//! available and returns [`PdfPreviewError::Unsupported`].

use std::fmt;
use std::sync::Arc;

use crate::ImageError;

#[cfg(all(target_os = "macos", feature = "pdf-preview"))]
mod macos;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

/// Maximum input PDF byte length accepted by [`PdfPreview::open`]: 64 MiB.
pub(crate) const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum output edge length accepted by [`PdfPreview::rasterize`]: 4096 px, matching Rune's
/// bounded vector rasterizer ceiling (`svg_rgba`).
pub(crate) const MAX_EDGE_PX: u32 = 4096;
/// Maximum output pixel count (`width * height`) rasterized for a single page (`4096 × 4096`,
/// 64 MiB as RGBA8).
pub(crate) const MAX_OUTPUT_PIXELS: u64 = (MAX_EDGE_PX as u64) * (MAX_EDGE_PX as u64);
/// Maximum prefix inspected for the `%PDF-` header signature (PDF 1.7 §7.5.2 implementation note).
const PDF_HEADER_SEARCH_BYTES: usize = 1024;

/// Failure returned by [`PdfPreview::open`] or [`PdfPreview::rasterize`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfPreviewError {
    /// PDF rasterization is unavailable on this platform or the `pdf-preview` feature is disabled.
    Unsupported,
    /// Input bytes are empty, missing a `%PDF-` header, malformed, password-locked, or contain
    /// zero pages.
    InvalidPdf,
    /// Requested zero-based page index is `>=` [`PdfPreview::page_count`].
    PageOutOfRange,
    /// Requested `max_edge_px` is zero, or the page's crop box has zero, non-finite, or
    /// degenerate dimensions.
    InvalidDimensions,
    /// Input PDF bytes exceed [`PdfPreview::MAX_INPUT_BYTES`], `max_edge_px` exceeds
    /// [`PdfPreview::MAX_EDGE_PX`], or the rasterized pixel buffer exceeds
    /// [`PdfPreview::MAX_PIXELS`].
    TooLarge,
    /// The platform PDF backend failed while reading the page or creating its bitmap surface.
    RenderFailed,
}

impl fmt::Display for PdfPreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("PDF preview rasterization is unsupported on this target"),
            Self::InvalidPdf => f.write_str("invalid, empty, or password-locked PDF document"),
            Self::PageOutOfRange => f.write_str("PDF page index out of range"),
            Self::InvalidDimensions => f.write_str("invalid PDF page or target preview dimensions"),
            Self::TooLarge => f.write_str("PDF input or requested preview size exceeds limits"),
            Self::RenderFailed => f.write_str("PDF page rasterization failed"),
        }
    }
}

impl std::error::Error for PdfPreviewError {}

impl From<PdfPreviewError> for ImageError {
    fn from(err: PdfPreviewError) -> Self {
        ImageError(err.to_string())
    }
}

/// Rasterized PDF page pixels ready for [`ImageCache::rgba`](crate::ImageCache::rgba),
/// [`ImageCache::try_rgba_into`](crate::ImageCache::try_rgba_into), or
/// [`Pixels::from_rgba`](crate::Pixels::from_rgba).
///
/// Pixels are **straight-alpha sRGB RGBA8** (`width * height * 4` bytes, rows top first),
/// composited onto an opaque white (`#FFFFFF`, `alpha = 255`) page background so dark text and
/// line art stay legible on dark UI surfaces. Any pixel whose alpha drops below `255` through a
/// PDF blend operation is un-premultiplied before return so straight-alpha semantics always hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Thread-safe, blocking handle to an in-memory PDF document for on-demand page preview
/// rasterization.
///
/// Construct and rasterize off the UI thread. `PdfPreview` is `Send + Sync`, so a single opened
/// document can be moved to a worker thread or shared through `Arc<PdfPreview>`.
pub struct PdfPreview {
    #[cfg(all(target_os = "macos", feature = "pdf-preview"))]
    inner: macos::MacPdfDocument,
    #[cfg(not(all(target_os = "macos", feature = "pdf-preview")))]
    _unsupported: (),
}

impl fmt::Debug for PdfPreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PdfPreview")
            .field("page_count", &self.page_count())
            .finish()
    }
}

impl PdfPreview {
    /// Maximum PDF input size accepted by [`PdfPreview::open`]: 64 MiB.
    pub const MAX_INPUT_BYTES: usize = MAX_INPUT_BYTES;
    /// Maximum output edge length accepted by [`PdfPreview::rasterize`]: 4096 px.
    pub const MAX_EDGE_PX: u32 = MAX_EDGE_PX;
    /// Maximum output pixel count rasterized for one page (`4096 × 4096`, 64 MiB as RGBA8).
    pub const MAX_PIXELS: u64 = MAX_OUTPUT_PIXELS;

    /// Returns `true` when this build has a live platform PDF rasterizer backend enabled
    /// (macOS with the `pdf-preview` feature).
    pub const fn is_supported() -> bool {
        cfg!(all(target_os = "macos", feature = "pdf-preview"))
    }

    /// Opens an in-memory PDF document for bounded page preview rasterization.
    ///
    /// Rejects empty inputs, inputs larger than [`Self::MAX_INPUT_BYTES`] (64 MiB), inputs
    /// without a `%PDF-` header within the first 1024 bytes, malformed or password-locked
    /// documents, and documents with zero pages.
    ///
    /// Blocking: call off the UI thread.
    pub fn open(bytes: Arc<[u8]>) -> Result<Self, PdfPreviewError> {
        validate_pdf_input(&bytes)?;
        #[cfg(all(target_os = "macos", feature = "pdf-preview"))]
        {
            let inner = macos::MacPdfDocument::open(bytes)?;
            Ok(Self { inner })
        }
        #[cfg(not(all(target_os = "macos", feature = "pdf-preview")))]
        {
            drop(bytes);
            Err(PdfPreviewError::Unsupported)
        }
    }

    /// Number of pages in the opened PDF document.
    pub fn page_count(&self) -> usize {
        #[cfg(all(target_os = "macos", feature = "pdf-preview"))]
        {
            self.inner.page_count()
        }
        #[cfg(not(all(target_os = "macos", feature = "pdf-preview")))]
        {
            0
        }
    }

    /// Rasterizes zero-based page `index` so its longer upright edge equals `max_edge_px`,
    /// preserving the page's crop box, rotation, and aspect ratio.
    ///
    /// Returns straight-alpha sRGB RGBA8 pixels composited onto an opaque white background.
    /// Rejects `index >= self.page_count()` with [`PdfPreviewError::PageOutOfRange`],
    /// `max_edge_px == 0` with [`PdfPreviewError::InvalidDimensions`], and
    /// `max_edge_px > Self::MAX_EDGE_PX` with [`PdfPreviewError::TooLarge`].
    ///
    /// Blocking: call off the UI thread.
    pub fn rasterize(&self, index: usize, max_edge_px: u32) -> Result<PageImage, PdfPreviewError> {
        #[cfg(all(target_os = "macos", feature = "pdf-preview"))]
        {
            if index >= self.inner.page_count() {
                return Err(PdfPreviewError::PageOutOfRange);
            }
            validate_max_edge(max_edge_px)?;
            self.inner.rasterize(index, max_edge_px)
        }
        #[cfg(not(all(target_os = "macos", feature = "pdf-preview")))]
        {
            let _ = index;
            validate_max_edge(max_edge_px)?;
            Err(PdfPreviewError::Unsupported)
        }
    }
}

/// Compile-time guarantee that [`PdfPreview`] can be moved to or shared across worker threads.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PdfPreview>();
    assert_send_sync::<PageImage>();
    assert_send_sync::<PdfPreviewError>();
};

/// Validates raw PDF input size and `%PDF-` magic header before invoking a platform parser.
pub(crate) fn validate_pdf_input(bytes: &[u8]) -> Result<(), PdfPreviewError> {
    validate_pdf_input_with_limit(bytes, MAX_INPUT_BYTES)
}

pub(crate) fn validate_pdf_input_with_limit(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<(), PdfPreviewError> {
    if bytes.is_empty() {
        return Err(PdfPreviewError::InvalidPdf);
    }
    if bytes.len() > max_bytes {
        return Err(PdfPreviewError::TooLarge);
    }
    if !has_pdf_header(bytes) {
        return Err(PdfPreviewError::InvalidPdf);
    }
    Ok(())
}

/// Checks for the `%PDF-` signature within the first 1024 bytes (PDF 1.7 §7.5.2).
pub(crate) fn has_pdf_header(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(PDF_HEADER_SEARCH_BYTES)];
    prefix.windows(5).any(|w| w == b"%PDF-")
}

/// Validates a requested `max_edge_px` against `1..=MAX_EDGE_PX`.
pub(crate) fn validate_max_edge(max_edge_px: u32) -> Result<(), PdfPreviewError> {
    if max_edge_px == 0 {
        return Err(PdfPreviewError::InvalidDimensions);
    }
    if max_edge_px > MAX_EDGE_PX {
        return Err(PdfPreviewError::TooLarge);
    }
    Ok(())
}

/// Axis-aligned PDF page box in unrotated PDF user-space points (`+x` right, `+y` up).
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
impl PageRect {
    /// Rejects non-finite coordinates, non-positive extents, or boxes whose far corner overflows `f64`.
    pub(crate) fn validate(self) -> Result<Self, PdfPreviewError> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
            || self.width <= 0.0
            || self.height <= 0.0
            || !(self.x + self.width).is_finite()
            || !(self.y + self.height).is_finite()
        {
            return Err(PdfPreviewError::InvalidDimensions);
        }
        Ok(self)
    }
}

/// 2D affine transform (`x' = a*x + c*y + tx`, `y' = b*x + d*y + ty`) matching CoreGraphics'
/// `CGAffineTransform` layout.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageTransform {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
impl PageTransform {
    #[cfg(test)]
    pub(crate) fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (self.a * x + self.c * y + self.tx, self.b * x + self.d * y + self.ty)
    }

    fn is_finite(self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.tx.is_finite()
            && self.ty.is_finite()
    }
}

/// Normalizes a PDF `/Rotate` angle (degrees clockwise) to `0`, `90`, `180`, or `270`.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
pub(crate) fn normalize_rotation(rotation_deg: i32) -> u16 {
    match ((rotation_deg.rem_euclid(360) + 45) / 90) % 4 {
        1 => 90,
        2 => 180,
        3 => 270,
        _ => 0,
    }
}

/// Fits a PDF page's `crop` box and clockwise `rotation_deg` into integer output pixel dimensions
/// `(width, height)` whose longer edge equals `max_edge_px`, returning `(width, height, rgba_bytes)`.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
pub(crate) fn fit_page_dimensions(
    crop: PageRect,
    rotation_deg: i32,
    max_edge_px: u32,
) -> Result<(u32, u32, usize), PdfPreviewError> {
    validate_max_edge(max_edge_px)?;
    let crop = crop.validate()?;
    let rot = normalize_rotation(rotation_deg);
    let (eff_w, eff_h) = if rot == 90 || rot == 270 {
        (crop.height, crop.width)
    } else {
        (crop.width, crop.height)
    };
    let max_edge = f64::from(max_edge_px);
    let (out_w, out_h) = if eff_w >= eff_h {
        let ratio = eff_h / eff_w;
        if !ratio.is_finite() {
            return Err(PdfPreviewError::InvalidDimensions);
        }
        let h = (max_edge * ratio).round().clamp(1.0, max_edge) as u32;
        (max_edge_px, h)
    } else {
        let ratio = eff_w / eff_h;
        if !ratio.is_finite() {
            return Err(PdfPreviewError::InvalidDimensions);
        }
        let w = (max_edge * ratio).round().clamp(1.0, max_edge) as u32;
        (w, max_edge_px)
    };
    let pixels = u64::from(out_w)
        .checked_mul(u64::from(out_h))
        .ok_or(PdfPreviewError::TooLarge)?;
    if pixels == 0 || pixels > MAX_OUTPUT_PIXELS {
        return Err(PdfPreviewError::TooLarge);
    }
    let byte_len = usize::try_from(pixels)
        .ok()
        .and_then(|p| p.checked_mul(4))
        .ok_or(PdfPreviewError::TooLarge)?;
    Ok((out_w, out_h, byte_len))
}

/// Computes the exact affine transform mapping a PDF page's `crop` box (with clockwise
/// `rotation_deg`) into the bottom-up pixel rectangle `[0, out_w] × [0, out_h]`.
///
/// Unlike `CGPDFPageGetDrawingTransform`, this scales both down and up cleanly to fill the target
/// rectangle while preserving crop-box origin and page rotation.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
pub(crate) fn page_transform(
    crop: PageRect,
    rotation_deg: i32,
    out_w: u32,
    out_h: u32,
) -> Result<PageTransform, PdfPreviewError> {
    if out_w == 0 || out_h == 0 {
        return Err(PdfPreviewError::InvalidDimensions);
    }
    let crop = crop.validate()?;
    let rot = normalize_rotation(rotation_deg);
    let (eff_w, eff_h) = if rot == 90 || rot == 270 {
        (crop.height, crop.width)
    } else {
        (crop.width, crop.height)
    };
    let sx = f64::from(out_w) / eff_w;
    let sy = f64::from(out_h) / eff_h;
    let x0 = crop.x;
    let y0 = crop.y;
    let cw = crop.width;
    let ch = crop.height;
    let t = match rot {
        0 => PageTransform { a: sx, b: 0.0, c: 0.0, d: sy, tx: -sx * x0, ty: -sy * y0 },
        90 => PageTransform { a: 0.0, b: -sy, c: sx, d: 0.0, tx: -sx * y0, ty: sy * (x0 + cw) },
        180 => PageTransform {
            a: -sx,
            b: 0.0,
            c: 0.0,
            d: -sy,
            tx: sx * (x0 + cw),
            ty: sy * (y0 + ch),
        },
        270 => PageTransform { a: 0.0, b: sy, c: -sx, d: 0.0, tx: sx * (y0 + ch), ty: -sy * x0 },
        _ => unreachable!("normalize_rotation returns 0, 90, 180, or 270"),
    };
    if !t.is_finite() {
        return Err(PdfPreviewError::InvalidDimensions);
    }
    Ok(t)
}

/// Ensures premultiplied RGBA8 output from CoreGraphics is strictly straight-alpha RGBA8.
///
/// Pages are composited onto an opaque white background so nearly all pixels already have
/// `alpha == 255` (skipped on the fast path); any pixel whose alpha dropped below `255` via a
/// PDF blend operation is un-premultiplied in place.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "pdf-preview"))), allow(dead_code))]
pub(crate) fn ensure_straight_rgba(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            let alpha = u32::from(a);
            let half = alpha / 2;
            px[0] = ((u32::from(px[0]) * 255 + half) / alpha).min(255) as u8;
            px[1] = ((u32::from(px[1]) * 255 + half) / alpha).min(255) as u8;
            px[2] = ((u32::from(px[2]) * 255 + half) / alpha).min(255) as u8;
        }
    }
}