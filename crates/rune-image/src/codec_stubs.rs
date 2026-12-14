#![forbid(unsafe_code)]
//! Lightweight API-identical fallback stubs for feature-disabled codecs so lean builds skip
//! lexing, parsing, and lowering hundreds of kilobytes of disabled codec implementations.

#[cfg(not(any(
    test,
    feature = "avif",
    feature = "heif",
    all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    )
)))]
pub(crate) mod avif {
    use crate::{ImageError, ImageLimits};

    fn ftyp_brands(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
        if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
            return None;
        }
        let size = u32::from_be_bytes(bytes[0..4].try_into().ok()?);
        let (header, end) = match size {
            0 => (8, bytes.len()),
            1 => (
                16,
                usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?))
                    .ok()?
                    .min(bytes.len()),
            ),
            size if size < 8 => return None,
            size => (8, (size as usize).min(bytes.len())),
        };
        let body = bytes.get(header..end)?;
        Some((body.get(..4)?, body.get(8..)?))
    }

    pub(crate) fn is_avif(bytes: &[u8]) -> bool {
        let Some((major, compatible)) = ftyp_brands(bytes) else {
            return false;
        };
        let has = |brand: &[u8]| {
            major == brand
                || compatible
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .take(32)
                    .any(|b| b == brand)
        };
        has(b"avis") || has(b"avif")
    }

    #[cold]
    #[inline(never)]
    fn needs_avif_feature() -> ImageError {
        ImageError("AVIF images need rune's `avif` feature".into())
    }

    #[allow(dead_code)]
    pub(crate) fn rgba_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        Err(needs_avif_feature())
    }

    pub(crate) fn dimensions_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32), ImageError> {
        Err(needs_avif_feature())
    }

    pub(crate) fn upright_size(_: &[u8], _: u32, _: u32) -> Option<[u32; 2]> {
        None
    }
}

#[cfg(not(any(test, feature = "exr")))]
pub(crate) mod exr {
    use crate::{ImageError, ImageLimits};

    pub(crate) const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];

    pub(crate) fn is_exr(bytes: &[u8]) -> bool {
        bytes.starts_with(&EXR_MAGIC)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn dimensions_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32), ImageError> {
        Err(ImageError(
            "OpenEXR images need rune's `exr` feature".into(),
        ))
    }
}

#[cfg(not(any(test, feature = "heif")))]
pub(crate) mod heif {
    use std::fmt;

    use crate::{ColorGamut, ImageError, ImageLimits};

    const MAX_COMPATIBLE_BRANDS: usize = 256;

    const HEIF_BRANDS: &[[u8; 4]] = &[
        *b"heic", *b"heix", *b"hevc", *b"hevx", *b"heim", *b"heis", *b"hevm", *b"hevs", *b"mif1",
        *b"msf1",
    ];

    /// Structured error returned by the HEIF/HEIC still decoder.
    #[derive(Clone, Debug, PartialEq, Eq)]
    #[non_exhaustive]
    pub enum HeifError {
        /// `rune-image` was compiled without the opt-in `heif` Cargo feature.
        FeatureDisabled,
        /// System `libheif` could not be loaded at runtime or is unavailable on this target.
        CodecUnavailable(String),
        /// Image dimensions or decoded RGBA8 buffer bytes exceed the active [`ImageLimits`].
        OverBudget {
            /// Width in pixels that exceeded the budget (or `0` when rejected by a zero-pixel budget).
            width: u32,
            /// Height in pixels that exceeded the budget (or `0` when rejected by a zero-pixel budget).
            height: u32,
        },
        /// Truncated, malformed, or unsupported HEIF/HEIC container or image metadata.
        InvalidInput(String),
        /// System `libheif` reported a decoding failure (for example corrupt bitstream or missing codec plugin).
        DecodeFailed(String),
    }

    impl fmt::Display for HeifError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::FeatureDisabled => f.write_str("HEIF/HEIC images need rune's `heif` feature"),
                Self::CodecUnavailable(msg) => write!(f, "HEIF/HEIC codec unavailable: {msg}"),
                Self::OverBudget {
                    width: 0,
                    height: 0,
                } => f.write_str("HEIF/HEIC image exceeds pixel budget"),
                Self::OverBudget { width, height } => {
                    write!(f, "HEIF/HEIC image {width}×{height} exceeds pixel budget")
                }
                Self::InvalidInput(msg) => write!(f, "HEIF/HEIC: {msg}"),
                Self::DecodeFailed(msg) => write!(f, "HEIF/HEIC decode failed: {msg}"),
            }
        }
    }

    impl std::error::Error for HeifError {}

    impl From<HeifError> for ImageError {
        fn from(err: HeifError) -> Self {
            ImageError(err.to_string())
        }
    }

    fn parse_ftyp_brands(bytes: &[u8]) -> Option<([u8; 4], &[u8])> {
        if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
            return None;
        }
        let size32 = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let (header, end) = match size32 {
            0 => (8usize, bytes.len()),
            1 => {
                if bytes.len() < 24 {
                    return None;
                }
                let size64 = u64::from_be_bytes([
                    bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                    bytes[15],
                ]);
                if size64 < 24 {
                    return None;
                }
                let end = usize::try_from(size64).ok()?;
                if end > bytes.len() {
                    return None;
                }
                (16usize, end)
            }
            size if size < 16 => return None,
            size => {
                let end = size as usize;
                if end > bytes.len() {
                    return None;
                }
                (8usize, end)
            }
        };
        let body = bytes.get(header..end)?;
        let major: [u8; 4] = body.get(..4)?.try_into().ok()?;
        let compatible = body.get(8..)?;
        if compatible.len() % 4 != 0 || compatible.len() / 4 > MAX_COMPATIBLE_BRANDS {
            return None;
        }
        Some((major, compatible))
    }

    pub(crate) fn is_heif(bytes: &[u8]) -> bool {
        let Some((major, compatible)) = parse_ftyp_brands(bytes) else {
            return false;
        };
        let is_avif_brand = |b: &[u8; 4]| b == b"avif" || b == b"avis";
        if is_avif_brand(&major) {
            return false;
        }
        let mut matched = HEIF_BRANDS.contains(&major);
        for brand in compatible.as_chunks::<4>().0 {
            if is_avif_brand(brand) {
                return false;
            }
            if HEIF_BRANDS.contains(brand) {
                matched = true;
            }
        }
        matched
    }

    /// Reports whether native HEIF/HEIC decoding is available in this build and runtime environment.
    pub fn heif_available() -> bool {
        false
    }

    /// Attempts to unload runtime-loaded system `libheif` when no HEIF decode is currently in flight.
    pub fn heif_release() -> bool {
        false
    }

    pub(crate) fn dimensions_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32), ImageError> {
        Err(ImageError::from(HeifError::FeatureDisabled))
    }

    pub(crate) fn upright_size(_: &[u8], _: u32, _: u32) -> Option<[u32; 2]> {
        None
    }

    #[allow(dead_code)]
    pub(crate) fn rgba_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32, Vec<u8>, ColorGamut), HeifError> {
        Err(HeifError::FeatureDisabled)
    }
}

#[cfg(not(feature = "icc"))]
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

#[cfg(not(any(
    test,
    feature = "jxl",
    all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    )
)))]
pub(crate) mod jxl {
    use crate::{ImageError, ImageLimits};

    pub(crate) const JXL_CONTAINER_SIG: [u8; 12] = [
        0x00, 0x00, 0x00, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
    ];

    pub(crate) fn is_jxl(bytes: &[u8]) -> bool {
        bytes.starts_with(&[0xff, 0x0a]) || bytes.starts_with(&JXL_CONTAINER_SIG)
    }

    #[cold]
    #[inline(never)]
    fn needs_jxl_feature() -> ImageError {
        ImageError("JPEG XL images need rune's `jxl` feature".into())
    }

    #[allow(dead_code)]
    pub(crate) fn rgba_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        Err(needs_jxl_feature())
    }

    pub(crate) fn dimensions_with_limits(
        _: &[u8],
        _: ImageLimits,
    ) -> Result<(u32, u32), ImageError> {
        Err(needs_jxl_feature())
    }
}

#[cfg(not(feature = "json"))]
pub(crate) mod lottie;

#[cfg(not(any(test, all(target_os = "macos", feature = "pdf-preview"))))]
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
