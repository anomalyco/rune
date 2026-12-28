#![forbid(unsafe_code)]
//! Lightweight API-identical fallback stubs for feature-disabled `avif`, `icc`, `jxl`, and `pdf`
//! modules so lean builds skip lexing, parsing, and lowering disabled codec implementations while
//! preserving exact public API and runtime contracts.

#[cfg(all(
    feature = "runtime",
    not(any(
        test,
        all(
            feature = "avif",
            not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
        )
    ))
))]
pub(crate) mod avif {
    use crate::{ImageError, ImageLimits};

    /// Returns `false` when native animated AVIF (`avis`) decoding is not compiled into this build.
    #[inline]
    pub fn avif_sequences_available() -> bool {
        false
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn rgba_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        #[cfg(all(feature = "avif", target_arch = "arm"))]
        {
            Err(ImageError(
                "AVIF decoding is not supported on 32-bit ARM targets".into(),
            ))
        }
        #[cfg(not(all(feature = "avif", target_arch = "arm")))]
        {
            Err(ImageError("AVIF images need rune's `avif` feature".into()))
        }
    }
}

#[cfg(all(feature = "runtime", not(feature = "icc")))]
pub(crate) mod icc {
    use crate::ColorGamut;

    #[allow(dead_code)]
    pub(crate) const MAX_PROFILE_BYTES: usize = 16 * 1024 * 1024;

    #[allow(dead_code)]
    pub(crate) fn cicp_gamut(
        primaries: u8,
        transfer: u8,
        matrix: u8,
        full_range: bool,
    ) -> Option<ColorGamut> {
        if matrix != 0 || !full_range || !matches!(transfer, 1 | 13) {
            return None;
        }
        match primaries {
            12 => Some(ColorGamut::DisplayP3),
            9 => Some(ColorGamut::Bt2020),
            1 => Some(ColorGamut::Srgb),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn png_cicp_gamut(bytes: &[u8]) -> Option<ColorGamut> {
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return None;
        }
        let mut pos = 8usize;
        while pos + 12 <= bytes.len() {
            let len =
                u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as usize;
            let kind = &bytes[pos + 4..pos + 8];
            let data_end = (pos + 8).checked_add(len)?;
            let next = data_end.checked_add(4)?;
            if next > bytes.len() {
                return None;
            }
            if kind == b"cICP" && len == 4 {
                let b = &bytes[pos + 8..data_end];
                return cicp_gamut(b[0], b[1], b[2], b[3] != 0);
            }
            if kind == b"IDAT" || kind == b"IEND" {
                return None;
            }
            pos = next;
        }
        None
    }

    #[derive(Clone)]
    #[allow(dead_code)]
    pub(crate) struct Transform;

    impl Transform {
        #[allow(dead_code)]
        pub(crate) fn to_srgb(_icc: &[u8]) -> Option<Self> {
            None
        }

        #[allow(dead_code)]
        pub(crate) fn apply_rgba(&self, _rgba: &mut [u8]) {}
    }

    #[allow(dead_code)]
    pub(crate) struct RgbTransform;

    impl RgbTransform {
        #[allow(dead_code)]
        pub(crate) fn apply_rgb(&self, _rgb: &mut [u8]) {}
    }

    #[allow(dead_code)]
    pub(crate) enum RgbaColorAction {
        Keep(ColorGamut),
        Convert(Transform),
    }

    #[allow(dead_code)]
    pub(crate) enum RgbColorAction {
        Keep(ColorGamut),
        Convert(RgbTransform),
    }

    #[allow(dead_code)]
    pub(crate) fn classify_rgba(_icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbaColorAction {
        RgbaColorAction::Keep(cicp.unwrap_or(ColorGamut::Srgb))
    }

    #[allow(dead_code)]
    pub(crate) fn classify_rgb(_icc: Option<&[u8]>, cicp: Option<ColorGamut>) -> RgbColorAction {
        RgbColorAction::Keep(cicp.unwrap_or(ColorGamut::Srgb))
    }

    #[allow(dead_code)]
    pub(crate) fn apply_rgba(
        icc: Option<&[u8]>,
        cicp: Option<ColorGamut>,
        rgba: &mut [u8],
    ) -> ColorGamut {
        match classify_rgba(icc, cicp) {
            RgbaColorAction::Keep(gamut) => gamut,
            RgbaColorAction::Convert(transform) => {
                transform.apply_rgba(rgba);
                ColorGamut::Srgb
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn apply_rgb(
        icc: Option<&[u8]>,
        cicp: Option<ColorGamut>,
        rgb: &mut [u8],
    ) -> ColorGamut {
        match classify_rgb(icc, cicp) {
            RgbColorAction::Keep(gamut) => gamut,
            RgbColorAction::Convert(transform) => {
                transform.apply_rgb(rgb);
                ColorGamut::Srgb
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn convert_rgba_to_srgb(_icc: Option<&[u8]>, _rgba: &mut [u8]) {}
}

#[cfg(all(
    feature = "runtime",
    not(any(
        test,
        all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown")))
    ))
))]
pub(crate) mod jxl {
    use crate::{ImageError, ImageLimits};

    #[cold]
    #[inline(never)]
    pub(crate) fn rgba_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        Err(ImageError("JPEG XL images need rune's `jxl` feature".into()))
    }
}

#[cfg(not(all(feature = "runtime", any(test, all(target_os = "macos", feature = "pdf-preview")))))]
pub(crate) mod pdf {
    use std::fmt;
    use std::sync::Arc;

    use crate::ImageError;

    const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
    const MAX_EDGE_PX: u32 = 4096;
    const MAX_OUTPUT_PIXELS: u64 = (MAX_EDGE_PX as u64) * (MAX_EDGE_PX as u64);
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
                Self::Unsupported => {
                    f.write_str("PDF preview rasterization is unsupported on this target")
                }
                Self::InvalidPdf => f.write_str("invalid, empty, or password-locked PDF document"),
                Self::PageOutOfRange => f.write_str("PDF page index out of range"),
                Self::InvalidDimensions => {
                    f.write_str("invalid PDF page or target preview dimensions")
                }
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
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct PageImage {
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
    }

    /// Thread-safe, blocking handle to an in-memory PDF document for on-demand page preview
    /// rasterization.
    pub struct PdfPreview {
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
            false
        }

        /// Opens an in-memory PDF document for bounded page preview rasterization.
        pub fn open(bytes: Arc<[u8]>) -> Result<Self, PdfPreviewError> {
            if bytes.is_empty() {
                return Err(PdfPreviewError::InvalidPdf);
            }
            if bytes.len() > MAX_INPUT_BYTES {
                return Err(PdfPreviewError::TooLarge);
            }
            let prefix = &bytes[..bytes.len().min(PDF_HEADER_SEARCH_BYTES)];
            if !prefix.windows(5).any(|w| w == b"%PDF-") {
                return Err(PdfPreviewError::InvalidPdf);
            }
            drop(bytes);
            Err(PdfPreviewError::Unsupported)
        }

        /// Number of pages in the opened PDF document.
        pub fn page_count(&self) -> usize {
            0
        }

        /// Rasterizes zero-based page `index` so its longer upright edge equals `max_edge_px`.
        pub fn rasterize(
            &self,
            _index: usize,
            max_edge_px: u32,
        ) -> Result<PageImage, PdfPreviewError> {
            if max_edge_px == 0 {
                return Err(PdfPreviewError::InvalidDimensions);
            }
            if max_edge_px > MAX_EDGE_PX {
                return Err(PdfPreviewError::TooLarge);
            }
            Err(PdfPreviewError::Unsupported)
        }
    }

    const _: fn() = || {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PdfPreview>();
        assert_send_sync::<PageImage>();
        assert_send_sync::<PdfPreviewError>();
    };
}
