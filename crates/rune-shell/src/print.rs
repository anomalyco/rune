//! Cross-platform document and image printing through the native OS print dialog.
//!
//! Apps can print pre-built PDF bytes ([`PrintJob::pdf`] / [`print_pdf`]), Rune-rendered raster
//! pages ([`PrintJob::pixels`], [`PrintJob::pages`], [`PrintJob::raster_pages`], [`print_pixels`],
//! [`print_pages`]), or HTML documents ([`PrintJob::html`]):
//!
//! - **macOS**: AppKit `NSPrintInfo` + `NSPrintOperation`, using `PDFKit` (`PDFDocument`,
//!   loaded lazily via `dlopen`) for single- and multi-page PDF documents with native preview,
//!   `NSImageView` fallback for single raster pages, and `NSAttributedString` + `NSTextView` for
//!   HTML. Must run on the main thread; returns `Ok(PrintOutcome::Unsupported)` off the main
//!   thread.
//! - **Windows**: Win32 `PrintDlgW` (loaded dynamically from `comdlg32.dll` via
//!   `LOAD_LIBRARY_SEARCH_SYSTEM32`) + GDI `StartDocW` / `StartPage` / `StretchDIBits` /
//!   `EndPage` / `EndDoc` printing rasterized pages at the printer's native DPI with margin-aware
//!   aspect-preserving scaling; `ShellExecuteW` with the `"print"` verb for raw PDF and HTML.
//! - **Linux**: XDG Desktop Portal `org.freedesktop.portal.Print` (`PreparePrint` + `Print`
//!   passing a PDF file descriptor over `rune-dbus` when the `dbus` feature is enabled) with clean
//!   `lp` / `lpr` CLI fallback.
//! - **Web (`wasm32`)**: Renders PDF blobs, HTML documents, or RGBA pages with ` @page ` size and
//!   margin CSS in a hidden `<iframe>` and invokes `window.print()` cleanly.
//! - **Headless / tests / Android / iOS**: Validates inputs and returns
//!   `Ok(PrintOutcome::Unsupported)` without launching OS print UI or spawning spooler jobs.
//!
//! Raster pages can also be encoded directly into a multi-page PDF 1.4 document with zero
//! external dependencies via [`encode_pages_to_pdf`] or [`PrintJob::to_pdf`].
//!
//! Verification status: multi-page PDF 1.4 encoding, `PrintOptions` / `PaperSize` /
//! `PrintMargins` clamping, input validation, headless behavior, Windows GDI scaling/DIB math,
//! macOS print-plan mapping, Linux portal/`lp`/`lpr` builders, and Web HTML/` @page ` generation
//! are covered by unit tests. Live physical printer dialogs on macOS, Windows, Linux, and
//! browsers were not clicked interactively.

use std::fmt;

use crate::Pixels;

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub mod linux;
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub mod macos;
#[doc(hidden)] pub mod pdf;
#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32"))]
#[doc(hidden)] pub mod web;
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub mod windows;

/// Generates a 128-bit lowercase hex token from OS cryptographic entropy (`rune-rand`) for
/// unpredictable temporary print filenames and fallback directories.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "linux", target_os = "windows", test, feature = "test-hooks")
))]
pub(crate) fn random_hex_128() -> std::io::Result<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    rune_rand::fill_os_random(&mut bytes)
        .map_err(|e| std::io::Error::other(format!("OS entropy unavailable: {e}")))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

/// Default print job name when none is supplied or the provided name is blank.
pub const DEFAULT_JOB_NAME: &str = "Document";

/// Default page margin in PostScript points (36 pt = 0.5 in).
pub const DEFAULT_MARGIN_PT: f32 = 36.0;

/// Maximum copy count accepted by [`PrintOptions::copies`].
pub const MAX_COPIES: u32 = 999;

/// Minimum custom paper dimension in PostScript points (72 pt = 1 in).
#[doc(hidden)] pub const MIN_PAPER_PT: f32 = 72.0;

/// Maximum custom paper dimension in PostScript points (14,400 pt = 200 in, PDF 1.4 limit).
#[doc(hidden)] pub const MAX_PAPER_PT: f32 = 14_400.0;

/// Page orientation for a [`PrintJob`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageOrientation {
    /// Taller than wide (default).
    #[default]
    Portrait,
    /// Wider than tall.
    Landscape,
}

/// Physical paper size for a [`PrintJob`].
///
/// Dimensions are in PostScript points (`1 pt = 1/72 in`). [`PageOrientation::Landscape`] rotates
/// the page so width >= height.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PaperSize {
    /// US Letter: 8.5 × 11 in (612 × 792 pt). Default.
    #[default]
    Letter,
    /// ISO A4: 210 × 297 mm (595.28 × 841.89 pt).
    A4,
    /// US Legal: 8.5 × 14 in (612 × 1008 pt).
    Legal,
    /// Custom paper size in PostScript points (`1 pt = 1/72 in`).
    Custom { width_pt: f32, height_pt: f32 },
}

impl PaperSize {
    /// Unrotated portrait dimensions `(short_pt, long_pt)` in PostScript points, with custom
    /// values sanitized into `[72.0, 14400.0]`.
    pub fn portrait_points(self) -> (f32, f32) {
        let (w, h) = match self {
            Self::Letter => (612.0, 792.0),
            Self::A4 => (595.28, 841.89),
            Self::Legal => (612.0, 1008.0),
            Self::Custom { width_pt, height_pt } => {
                let w = sanitize_paper_pt(width_pt, 612.0);
                let h = sanitize_paper_pt(height_pt, 792.0);
                (w, h)
            }
        };
        if w <= h { (w, h) } else { (h, w) }
    }

    /// Effective `(width_pt, height_pt)` in PostScript points after applying `orientation`.
    pub fn points(self, orientation: PageOrientation) -> (f32, f32) {
        let (short, long) = self.portrait_points();
        match orientation {
            PageOrientation::Portrait => (short, long),
            PageOrientation::Landscape => (long, short),
        }
    }
}

#[doc(hidden)] pub fn sanitize_paper_pt(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(MIN_PAPER_PT, MAX_PAPER_PT)
    } else {
        fallback
    }
}

#[doc(hidden)] pub fn sanitize_margin_pt(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.min(MAX_PAPER_PT)
    } else {
        0.0
    }
}

/// Page margins in PostScript points (`1 pt = 1/72 in`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintMargins {
    #[doc(hidden)] pub top_pt: f32,
    #[doc(hidden)] pub right_pt: f32,
    #[doc(hidden)] pub bottom_pt: f32,
    #[doc(hidden)] pub left_pt: f32,
}

impl Default for PrintMargins {
    fn default() -> Self {
        Self::uniform(DEFAULT_MARGIN_PT)
    }
}

impl PrintMargins {
    /// Creates margins from individual top, right, bottom, and left distances in PostScript points.
    /// Negative or non-finite values are clamped to `0.0`.
    pub fn new(top_pt: f32, right_pt: f32, bottom_pt: f32, left_pt: f32) -> Self {
        Self {
            top_pt: sanitize_margin_pt(top_pt),
            right_pt: sanitize_margin_pt(right_pt),
            bottom_pt: sanitize_margin_pt(bottom_pt),
            left_pt: sanitize_margin_pt(left_pt),
        }
    }

    /// Creates identical margins on all four sides in PostScript points.
    pub fn uniform(pt: f32) -> Self {
        let v = sanitize_margin_pt(pt);
        Self { top_pt: v, right_pt: v, bottom_pt: v, left_pt: v }
    }

    /// Zero margins (full-bleed up to the printer's hardware printable area).
    pub const fn none() -> Self {
        Self { top_pt: 0.0, right_pt: 0.0, bottom_pt: 0.0, left_pt: 0.0 }
    }

    /// Top margin in PostScript points.
    pub const fn top_pt(self) -> f32 {
        self.top_pt
    }

    /// Right margin in PostScript points.
    pub const fn right_pt(self) -> f32 {
        self.right_pt
    }

    /// Bottom margin in PostScript points.
    pub const fn bottom_pt(self) -> f32 {
        self.bottom_pt
    }

    /// Left margin in PostScript points.
    pub const fn left_pt(self) -> f32 {
        self.left_pt
    }

    /// Clamps opposing margins so at least `1.0 pt` of printable width and height remains inside
    /// `(page_w, page_h)`.
    pub fn clamped(self, page_w: f32, page_h: f32) -> Self {
        let max_x = (page_w - 1.0).max(0.0);
        let max_y = (page_h - 1.0).max(0.0);

        let horiz = self.left_pt + self.right_pt;
        let (left_pt, right_pt) = if horiz > max_x && horiz > 0.0 {
            let scale = max_x / horiz;
            (self.left_pt * scale, self.right_pt * scale)
        } else {
            (self.left_pt, self.right_pt)
        };

        let vert = self.top_pt + self.bottom_pt;
        let (top_pt, bottom_pt) = if vert > max_y && vert > 0.0 {
            let scale = max_y / vert;
            (self.top_pt * scale, self.bottom_pt * scale)
        } else {
            (self.top_pt, self.bottom_pt)
        };

        Self { top_pt, right_pt, bottom_pt, left_pt }
    }
}

/// Configuration for a [`PrintJob`].
#[derive(Clone, Debug, PartialEq)]
pub struct PrintOptions {
    #[doc(hidden)] pub job_name: String,
    #[doc(hidden)] pub orientation: PageOrientation,
    #[doc(hidden)] pub paper_size: PaperSize,
    #[doc(hidden)] pub margins: PrintMargins,
    #[doc(hidden)] pub copies: u32,
    #[doc(hidden)] pub show_dialog: bool,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl PrintOptions {
    /// Creates default print options: US Letter, portrait, 0.5 in (36 pt) margins, 1 copy,
    /// job name `"Document"`, showing the native print dialog.
    pub fn new() -> Self {
        Self {
            job_name: DEFAULT_JOB_NAME.to_owned(),
            orientation: PageOrientation::Portrait,
            paper_size: PaperSize::Letter,
            margins: PrintMargins::default(),
            copies: 1,
            show_dialog: true,
        }
    }

    /// Sets the spooler job name / document title. Control characters are stripped and blank names
    /// fall back to [`DEFAULT_JOB_NAME`].
    pub fn job_name(mut self, name: impl Into<String>) -> Self {
        let cleaned: String = name.into().chars().filter(|c| !c.is_control()).collect();
        let trimmed = cleaned.trim();
        self.job_name = if trimmed.is_empty() {
            DEFAULT_JOB_NAME.to_owned()
        } else {
            trimmed.to_owned()
        };
        self
    }

    /// Sets the page orientation ([`PageOrientation::Portrait`] or [`PageOrientation::Landscape`]).
    pub fn orientation(mut self, orientation: PageOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Sets the physical paper size ([`PaperSize`]).
    pub fn paper_size(mut self, paper_size: PaperSize) -> Self {
        self.paper_size = paper_size;
        self
    }

    /// Sets page margins ([`PrintMargins`]).
    pub fn margins(mut self, margins: PrintMargins) -> Self {
        self.margins = margins;
        self
    }

    /// Sets the requested copy count, clamped to `1..=MAX_COPIES`.
    pub fn copies(mut self, copies: u32) -> Self {
        self.copies = copies.clamp(1, MAX_COPIES);
        self
    }

    /// Controls whether the platform print dialog is shown (`true`, default) or the job is sent
    /// directly to the default printer where supported (`false`).
    pub fn show_dialog(mut self, show_dialog: bool) -> Self {
        self.show_dialog = show_dialog;
        self
    }

    /// Configured job name.
    pub fn job_name_str(&self) -> &str {
        &self.job_name
    }

    /// Configured page orientation.
    pub const fn page_orientation(&self) -> PageOrientation {
        self.orientation
    }

    /// Configured paper size.
    pub const fn page_paper_size(&self) -> PaperSize {
        self.paper_size
    }

    /// Configured page margins (unclamped).
    pub const fn page_margins(&self) -> PrintMargins {
        self.margins
    }

    /// Configured copy count (always in `1..=MAX_COPIES`).
    pub const fn copy_count(&self) -> u32 {
        self.copies
    }

    /// Whether the native print dialog should be presented.
    pub const fn shows_dialog(&self) -> bool {
        self.show_dialog
    }

    /// Effective `(width_pt, height_pt)` in PostScript points after applying orientation.
    pub fn effective_page_points(&self) -> (f32, f32) {
        self.paper_size.points(self.orientation)
    }

    /// Clamped printable rectangle `(x_pt, y_pt, width_pt, height_pt)` in PDF bottom-left
    /// coordinates.
    pub fn printable_rect_points(&self) -> (f32, f32, f32, f32) {
        let (page_w, page_h) = self.effective_page_points();
        let m = self.margins.clamped(page_w, page_h);
        let avail_w = (page_w - m.left_pt() - m.right_pt()).max(1.0);
        let avail_h = (page_h - m.top_pt() - m.bottom_pt()).max(1.0);
        (m.left_pt(), m.bottom_pt(), avail_w, avail_h)
    }
}

/// One validated RGBA8 raster page (top-down rows, straight-alpha sRGB, `width * height * 4`
/// bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintPage {
    #[doc(hidden)] pub width: u32,
    #[doc(hidden)] pub height: u32,
    #[doc(hidden)] pub rgba: Vec<u8>,
}

impl PrintPage {
    /// Creates a page from raw straight-alpha sRGB RGBA8 pixels (top row first).
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, PrintError> {
        if width == 0 || height == 0 {
            return Err(PrintError::Invalid("print page dimensions must be non-zero".into()));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| PrintError::Invalid("print page dimensions overflow".into()))?;
        if rgba.len() != expected {
            return Err(PrintError::Invalid(format!(
                "print page RGBA length {} does not match {}x{}x4 ({expected})",
                rgba.len(),
                width,
                height
            )));
        }
        Ok(Self { width, height, rgba })
    }

    /// Snapshots a [`Pixels`] handle as a printable RGBA8 page.
    pub fn from_pixels(pixels: &Pixels) -> Result<Self, PrintError> {
        let Some((width, height, rgba)) = pixels.to_rgba() else {
            return Err(PrintError::Invalid("print page Pixels handle is empty".into()));
        };
        Self::from_rgba(width, height, rgba)
    }

    /// Page width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Page height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Tightly packed top-down straight-alpha sRGB RGBA8 bytes.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

impl TryFrom<&Pixels> for PrintPage {
    type Error = PrintError;

    fn try_from(pixels: &Pixels) -> Result<Self, Self::Error> {
        Self::from_pixels(pixels)
    }
}

impl TryFrom<Pixels> for PrintPage {
    type Error = PrintError;

    fn try_from(pixels: Pixels) -> Result<Self, Self::Error> {
        Self::from_pixels(&pixels)
    }
}

/// Content to print in a [`PrintJob`].
#[derive(Clone, Debug)]
pub enum PrintSource {
    /// A single Rune [`Pixels`] image handle.
    Pixels(Pixels),
    /// One or more Rune [`Pixels`] image handles, printed one per page.
    Pages(Vec<Pixels>),
    /// One or more validated RGBA8 raster pages, printed one per page.
    RasterPages(Vec<PrintPage>),
    /// A pre-built PDF document (must begin with `%PDF-`).
    Pdf(Vec<u8>),
    /// An HTML document or fragment string.
    Html(String),
}

/// Non-error outcome of executing a [`PrintJob`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrintOutcome {
    /// The job was submitted to the platform print dialog / spooler (or the browser's print dialog
    /// was triggered).
    Submitted,
    /// The user dismissed or cancelled the native print dialog without printing.
    Cancelled,
    /// Printing is unavailable in this environment (for example headless runs, tests, Android,
    /// iOS, off-main-thread macOS, or Linux without a portal / `lp` / `lpr`), or this source kind
    /// is unsupported on this platform.
    Unsupported,
}

impl PrintOutcome {
    /// Returns `true` if the print job was submitted.
    pub const fn is_submitted(self) -> bool {
        matches!(self, Self::Submitted)
    }

    /// Returns `true` if the user cancelled the print dialog.
    pub const fn is_cancelled(self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Returns `true` if printing was unsupported in the current environment.
    pub const fn is_unsupported(self) -> bool {
        matches!(self, Self::Unsupported)
    }
}

/// Why a print request failed validation or OS execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrintError {
    /// The input document, page list, or pixel buffer was invalid.
    Invalid(String),
    /// The requested operation (for example [`PrintJob::to_pdf`] on an HTML source) is not
    /// supported.
    Unsupported,
    /// The operating system print subsystem reported an error.
    Failed(String),
}

impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid print input: {why}"),
            Self::Unsupported => f.write_str("printing is unsupported for this source or platform"),
            Self::Failed(why) => write!(f, "print failed: {why}"),
        }
    }
}

impl std::error::Error for PrintError {}

/// Result type returned by [`PrintJob::print`] and the convenience print functions.
pub type PrintResult = Result<PrintOutcome, PrintError>;

/// Validated, normalized content ready for a platform print backend.
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux",
        target_arch = "wasm32"
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub enum PreparedSource<'a> {
    Pdf(&'a [u8]),
    Pages(Vec<PrintPage>),
    Html(
        #[cfg_attr(
            not(any(target_os = "macos", target_os = "windows", target_arch = "wasm32")),
            allow(dead_code)
        )]
        &'a str,
    ),
}

/// Builder for a cross-platform print job.
///
/// ```no_run
/// use rune::{PageOrientation, PaperSize, PrintJob, PrintMargins};
///
/// let pdf_bytes = b"%PDF-1.4\n...\n%%EOF\n".to_vec();
/// let outcome = PrintJob::pdf(pdf_bytes)
///     .job_name("Recovery Codes")
///     .paper_size(PaperSize::Letter)
///     .orientation(PageOrientation::Portrait)
///     .margins(PrintMargins::uniform(36.0))
///     .print()?;
/// # Ok::<(), rune::PrintError>(())
/// ```
#[derive(Clone, Debug)]
pub struct PrintJob {
    #[doc(hidden)] pub source: PrintSource,
    #[doc(hidden)] pub options: PrintOptions,
}

impl PrintJob {
    /// Creates a print job from any [`PrintSource`].
    pub fn new(source: PrintSource) -> Self {
        Self { source, options: PrintOptions::new() }
    }

    /// Creates a print job from pre-built PDF bytes.
    pub fn pdf(pdf_bytes: Vec<u8>) -> Self {
        Self::new(PrintSource::Pdf(pdf_bytes))
    }

    /// Creates a single-page print job from a [`Pixels`] handle.
    pub fn pixels(pixels: Pixels) -> Self {
        Self::new(PrintSource::Pixels(pixels))
    }

    /// Creates a multi-page print job from [`Pixels`] handles (one per page).
    pub fn pages(pages: Vec<Pixels>) -> Self {
        Self::new(PrintSource::Pages(pages))
    }

    /// Creates a multi-page print job from validated [`PrintPage`] buffers.
    pub fn raster_pages(pages: Vec<PrintPage>) -> Self {
        Self::new(PrintSource::RasterPages(pages))
    }

    /// Creates a print job from an HTML document or fragment.
    pub fn html(html: impl Into<String>) -> Self {
        Self::new(PrintSource::Html(html.into()))
    }

    /// Replaces the job's [`PrintOptions`].
    pub fn options(mut self, options: PrintOptions) -> Self {
        self.options = options;
        self
    }

    /// Sets the job name / document title.
    pub fn job_name(mut self, name: impl Into<String>) -> Self {
        self.options = self.options.job_name(name);
        self
    }

    /// Sets the page orientation.
    pub fn orientation(mut self, orientation: PageOrientation) -> Self {
        self.options = self.options.orientation(orientation);
        self
    }

    /// Sets the physical paper size.
    pub fn paper_size(mut self, paper_size: PaperSize) -> Self {
        self.options = self.options.paper_size(paper_size);
        self
    }

    /// Sets the page margins.
    pub fn margins(mut self, margins: PrintMargins) -> Self {
        self.options = self.options.margins(margins);
        self
    }

    /// Sets the copy count (clamped to `1..=MAX_COPIES`).
    pub fn copies(mut self, copies: u32) -> Self {
        self.options = self.options.copies(copies);
        self
    }

    /// Controls whether the platform print dialog is displayed.
    pub fn show_dialog(mut self, show_dialog: bool) -> Self {
        self.options = self.options.show_dialog(show_dialog);
        self
    }

    /// Configured [`PrintSource`].
    pub fn source(&self) -> &PrintSource {
        &self.source
    }

    /// Configured [`PrintOptions`].
    pub fn print_options(&self) -> &PrintOptions {
        &self.options
    }

    /// Validates the job's source and produces a PDF 1.4 byte vector.
    ///
    /// - [`PrintSource::Pdf`]: validates the `%PDF-` header and returns a copy of the bytes.
    /// - [`PrintSource::Pixels`], [`PrintSource::Pages`], [`PrintSource::RasterPages`]: encodes
    ///   all pages into a multi-page PDF 1.4 document honoring [`Self::print_options`].
    /// - [`PrintSource::Html`]: returns `Err(PrintError::Unsupported)`.
    pub fn to_pdf(&self) -> Result<Vec<u8>, PrintError> {
        match self.prepare()? {
            PreparedSource::Pdf(bytes) => Ok(bytes.to_vec()),
            PreparedSource::Pages(pages) => encode_pages_to_pdf(&pages, &self.options),
            PreparedSource::Html(_) => Err(PrintError::Unsupported),
        }
    }

    /// Validates the job and submits it to the platform print dialog / spooler.
    ///
    /// Input validation always runs first so malformed inputs return `Err(PrintError::Invalid(_))`
    /// even in headless/test runs. In headless mode and tests, valid jobs return
    /// `Ok(PrintOutcome::Unsupported)` without touching OS printing APIs.
    pub fn print(&self) -> PrintResult {
        let prepared = self.prepare()?;
        if headless() || crate::compose::offscreen_dialogs_suppressed() {
            return Ok(PrintOutcome::Unsupported);
        }
        system::print(prepared, &self.options)
    }

    #[doc(hidden)] pub fn prepare(&self) -> Result<PreparedSource<'_>, PrintError> {
        match &self.source {
            PrintSource::Pdf(bytes) => {
                pdf::validate_pdf(bytes)?;
                Ok(PreparedSource::Pdf(bytes.as_slice()))
            }
            PrintSource::Pixels(pixels) => {
                Ok(PreparedSource::Pages(vec![PrintPage::from_pixels(pixels)?]))
            }
            PrintSource::Pages(pages) => {
                if pages.is_empty() {
                    return Err(PrintError::Invalid("print job has no pages".into()));
                }
                let mut out = Vec::with_capacity(pages.len());
                for (i, pixels) in pages.iter().enumerate() {
                    out.push(PrintPage::from_pixels(pixels).map_err(|e| match e {
                        PrintError::Invalid(msg) => {
                            PrintError::Invalid(format!("page {}: {msg}", i + 1))
                        }
                        other => other,
                    })?);
                }
                Ok(PreparedSource::Pages(out))
            }
            PrintSource::RasterPages(pages) => {
                if pages.is_empty() {
                    return Err(PrintError::Invalid("print job has no pages".into()));
                }
                Ok(PreparedSource::Pages(pages.clone()))
            }
            PrintSource::Html(html) => {
                if html.trim().is_empty() {
                    return Err(PrintError::Invalid("HTML print document is empty".into()));
                }
                Ok(PreparedSource::Html(html.as_str()))
            }
        }
    }
}

/// Reports whether native printing is available in the current environment.
///
/// Always returns `false` in headless/test runs and on Android and iOS.
pub fn print_supported() -> bool {
    if headless() {
        return false;
    }
    system::is_supported()
}

/// Convenience helper: prints pre-built PDF bytes with `options`.
pub fn print_pdf(pdf_bytes: Vec<u8>, options: PrintOptions) -> PrintResult {
    PrintJob::pdf(pdf_bytes).options(options).print()
}

/// Convenience helper: prints a single [`Pixels`] image handle with `options`.
pub fn print_pixels(pixels: Pixels, options: PrintOptions) -> PrintResult {
    PrintJob::pixels(pixels).options(options).print()
}

/// Convenience helper: prints one or more [`Pixels`] pages with `options`.
pub fn print_pages(pages: Vec<Pixels>, options: PrintOptions) -> PrintResult {
    PrintJob::pages(pages).options(options).print()
}

/// Encodes one or more [`PrintPage`] raster images into a self-contained multi-page PDF 1.4
/// document using exact PostScript point page sizes and margins from `options`.
pub fn encode_pages_to_pdf(
    pages: &[PrintPage],
    options: &PrintOptions,
) -> Result<Vec<u8>, PrintError> {
    pdf::encode_pages(pages, options)
}

#[doc(hidden)] pub fn headless() -> bool {
    cfg!(any(test, feature = "test-hooks"))
        || crate::credentials::headless_runtime_noted()
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
}

#[cfg(target_os = "macos")]
use macos::live as system;
#[cfg(target_os = "windows")]
use windows::live as system;
#[cfg(target_os = "linux")]
use linux::live as system;
#[cfg(target_arch = "wasm32")]
use web::live as system;

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_arch = "wasm32",
)))]
#[doc(hidden)] pub mod system {
    use super::{PreparedSource, PrintOptions, PrintOutcome, PrintResult};

    #[doc(hidden)] pub fn is_supported() -> bool {
        false
    }

    #[doc(hidden)] pub fn print(_source: PreparedSource<'_>, _options: &PrintOptions) -> PrintResult {
        Ok(PrintOutcome::Unsupported)
    }
}
