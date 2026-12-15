//! Unified compile & render budgets, error type, SVGZ gzip decompression, and raster options.

use std::fmt;
use std::sync::Arc;

#[cfg(feature = "svg")]
use rune_core::deflate::{DeflateError, crc32, inflate_raw_stream};

/// Error returned by SVG compilation, validation, or rasterization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgError(pub Box<str>);

impl SvgError {
    #[cold]
    #[inline(never)]
    pub fn new(msg: impl Into<Box<str>>) -> Self {
        Self(msg.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SvgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SvgError {}

/// Maximum raw or decompressed SVG byte length: 32 MiB.
pub const MAX_SVG_BYTES: usize = 32 << 20;
/// Maximum raw or decompressed byte length for an embedded `data:image/svg+xml` `<image>`: 256 KiB.
pub const MAX_SUB_SVG_BYTES: usize = 256 << 10;
/// Maximum nesting depth for embedded `data:image/svg+xml` `<image>` elements (root is 0).
pub const MAX_SUB_SVG_DEPTH: usize = 2;
/// Maximum embedded `data:image/svg+xml` `<image>` trees resolved within one root SVG.
pub const MAX_SUB_SVG_COUNT: usize = 32;
/// Maximum nested XML container elements inside a root SVG.
pub const MAX_SVG_DEPTH: usize = 512;
/// Tighter XML container depth bound for embedded `data:image/svg+xml` trees.
pub const MAX_SUB_SVG_XML_DEPTH: usize = 128;
/// Maximum renderable or expanded SVG nodes accepted.
pub const MAX_SVG_NODES: usize = 100_000;
/// Maximum output raster side for SVG rendering.
pub const MAX_SVG_SIDE: u32 = 4096;
/// Maximum instantiated resource subtrees (`<mask>`, `<marker>`, `<clipPath>`, `<pattern>`, `<filter>`, `<feImage>`).
pub const MAX_SVG_RESOURCE_REFS: usize = 4_096;
/// Maximum nesting depth of resource references.
pub const MAX_SVG_RESOURCE_DEPTH: usize = 32;
/// Maximum `href` / `xlink:href` template chain length.
pub const MAX_SVG_HREF_CHAIN: usize = 64;
/// Maximum expanded `<tref>` element resolutions.
pub const MAX_SVG_TREF_COUNT: usize = 256;
/// Maximum expanded text bytes (root 1 MiB, sub-SVG 256 KiB).
pub const MAX_SVG_TEXT_BYTES: usize = 1 << 20;
/// Maximum expanded `<tref>` text bytes (256 KiB).
pub const MAX_SVG_TREF_BYTES: usize = 256 << 10;
/// Maximum CSS `<style>` bytes combined (64 KiB).
pub const MAX_CSS_STYLE_BYTES: usize = 64 << 10;
/// Maximum CSS rules across `<style>` blocks.
pub const MAX_CSS_RULES: usize = 1_024;
/// Maximum CSS declarations across `<style>` blocks.
pub const MAX_CSS_DECLARATIONS: usize = 2_048;
/// Maximum CSS expanded declarations (`selectors * declarations`).
pub const MAX_CSS_EXPANDED_DECLARATIONS: usize = 8_192;
/// Maximum CSS value terms across `<style>` blocks.
pub const MAX_CSS_DECL_TERMS: usize = 4_096;
/// Maximum bytes in one inline `style="..."` attribute (4 KiB).
pub const MAX_INLINE_STYLE_BYTES: usize = 4 << 10;
/// Maximum declarations in one inline `style="..."` attribute.
pub const MAX_INLINE_STYLE_DECLARATIONS: usize = 128;
/// Maximum value terms in one inline `style="..."` attribute.
pub const MAX_INLINE_STYLE_TERMS: usize = 256;
/// Maximum combined source inline `style="..."` bytes (512 KiB).
pub const MAX_TOTAL_INLINE_STYLE_BYTES: usize = 512 << 10;
/// Maximum combined source inline `style="..."` declarations.
pub const MAX_TOTAL_INLINE_STYLE_DECLARATIONS: usize = 16_384;
/// Maximum cumulative CSS selector matching + declaration work.
pub const MAX_CSS_MATCH_BUDGET: usize = 4_000_000;
/// Maximum compound selector components in a single CSS selector.
pub const MAX_CSS_SELECTOR_COMPONENTS: usize = 32;
/// Maximum descendant combinators in a single CSS selector.
pub const MAX_CSS_DESCENDANT_COMBINATORS: usize = 6;
/// Default global decoded raster side cap (8192 px).
pub const DEFAULT_MAX_LAYER_SIDE: u32 = 8192;
/// Default global decoded pixel allocation cap (256 MiB).
pub const DEFAULT_MAX_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
/// Default global decoded pixel count cap (`8192 * 8192`).
pub const DEFAULT_MAX_PIXELS: u64 = 8192 * 8192;

/// Unified live compile & render budget enforced natively throughout parsing, compilation,
/// and raster allocation (zero shadow pre-parsers).
#[derive(Clone, Debug)]
pub struct CompileBudget {
    pub max_bytes: usize,
    pub max_xml_depth: usize,
    pub max_nodes: usize,
    pub max_resource_refs: usize,
    pub max_resource_depth: usize,
    pub max_href_chain: usize,
    pub max_tref_count: usize,
    pub max_tref_bytes: usize,
    pub max_text_bytes: usize,
    pub max_css_match_work: usize,
    pub max_sub_svg_depth: usize,
    pub max_sub_svg_count: usize,
    pub max_side: u32,
    pub max_pixels: u64,
    pub max_alloc_bytes: u64,

    // Live counters updated during compilation & rendering.
    pub nodes_used: usize,
    pub resource_refs_used: usize,
    pub tref_count_used: usize,
    pub tref_bytes_used: usize,
    pub text_bytes_used: usize,
    pub sub_text_bytes_used: usize,
    pub css_match_work_used: usize,
    pub inline_style_bytes_used: usize,
    pub inline_style_decls_used: usize,
    pub sub_svg_count_used: usize,
    /// Currently live allocated pixel/scratch bytes (decremented when temporary buffers drop).
    pub live_alloc_bytes: u64,
    /// Peak live allocated bytes observed during compilation & rendering.
    pub peak_alloc_bytes: u64,
    /// Cumulative allocated bytes across the render (bounded against alloc/free thrashing).
    pub alloc_bytes_used: u64,
}

impl Default for CompileBudget {
    fn default() -> Self {
        Self::root()
    }
}

impl CompileBudget {
    /// Default root SVG budget matching `rune-image`'s security caps.
    pub fn root() -> Self {
        Self {
            max_bytes: MAX_SVG_BYTES,
            max_xml_depth: MAX_SVG_DEPTH,
            max_nodes: MAX_SVG_NODES,
            max_resource_refs: MAX_SVG_RESOURCE_REFS,
            max_resource_depth: MAX_SVG_RESOURCE_DEPTH,
            max_href_chain: MAX_SVG_HREF_CHAIN,
            max_tref_count: MAX_SVG_TREF_COUNT,
            max_tref_bytes: MAX_SVG_TREF_BYTES,
            max_text_bytes: MAX_SVG_TEXT_BYTES,
            max_css_match_work: MAX_CSS_MATCH_BUDGET,
            max_sub_svg_depth: MAX_SUB_SVG_DEPTH,
            max_sub_svg_count: MAX_SUB_SVG_COUNT,
            max_side: DEFAULT_MAX_LAYER_SIDE,
            max_pixels: DEFAULT_MAX_PIXELS,
            max_alloc_bytes: DEFAULT_MAX_ALLOC_BYTES,
            nodes_used: 0,
            resource_refs_used: 0,
            tref_count_used: 0,
            tref_bytes_used: 0,
            text_bytes_used: 0,
            sub_text_bytes_used: 0,
            css_match_work_used: 0,
            inline_style_bytes_used: 0,
            inline_style_decls_used: 0,
            sub_svg_count_used: 0,
            live_alloc_bytes: 0,
            peak_alloc_bytes: 0,
            alloc_bytes_used: 0,
        }
    }

    /// Tighter budget derived for an embedded `data:image/svg+xml` sub-SVG.
    pub fn for_sub_svg(&self) -> Self {
        Self {
            max_bytes: MAX_SUB_SVG_BYTES.min(self.max_bytes),
            max_xml_depth: MAX_SUB_SVG_XML_DEPTH.min(self.max_xml_depth),
            max_nodes: self.max_nodes.saturating_sub(self.nodes_used),
            max_resource_refs: self.max_resource_refs.saturating_sub(self.resource_refs_used),
            max_resource_depth: self.max_resource_depth,
            max_href_chain: self.max_href_chain,
            max_tref_count: self.max_tref_count.saturating_sub(self.tref_count_used),
            max_tref_bytes: MAX_SVG_TREF_BYTES
                .min(MAX_SUB_SVG_BYTES)
                .saturating_sub(self.tref_bytes_used),
            max_text_bytes: MAX_SUB_SVG_BYTES.saturating_sub(self.text_bytes_used),
            max_css_match_work: self.max_css_match_work.saturating_sub(self.css_match_work_used),
            max_sub_svg_depth: self.max_sub_svg_depth,
            max_sub_svg_count: self.max_sub_svg_count,
            max_side: self.max_side,
            max_pixels: self.max_pixels,
            max_alloc_bytes: self.max_alloc_bytes,
            nodes_used: 0,
            resource_refs_used: 0,
            tref_count_used: 0,
            tref_bytes_used: 0,
            text_bytes_used: 0,
            sub_text_bytes_used: 0,
            css_match_work_used: 0,
            inline_style_bytes_used: 0,
            inline_style_decls_used: 0,
            sub_svg_count_used: self.sub_svg_count_used,
            live_alloc_bytes: self.live_alloc_bytes,
            peak_alloc_bytes: self.peak_alloc_bytes,
            alloc_bytes_used: self.alloc_bytes_used,
        }
    }

    /// Charges `n` expanded/rendered nodes against `max_nodes`.
    #[inline]
    pub fn charge_nodes(&mut self, n: usize) -> Result<(), SvgError> {
        self.nodes_used = self.nodes_used.saturating_add(n);
        if self.nodes_used > self.max_nodes {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum node count of {}",
                self.max_nodes
            )));
        }
        Ok(())
    }

    /// Charges `n` resource instantiations against `max_resource_refs`.
    #[inline]
    pub fn charge_resource_ref(&mut self, n: usize) -> Result<(), SvgError> {
        self.resource_refs_used = self.resource_refs_used.saturating_add(n);
        if self.resource_refs_used > self.max_resource_refs {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum resource reference count of {}",
                self.max_resource_refs
            )));
        }
        Ok(())
    }

    /// Charges CSS matching/rule work against `max_css_match_work`.
    #[inline]
    pub fn charge_css_work(&mut self, work: usize) -> Result<(), SvgError> {
        self.css_match_work_used = self.css_match_work_used.saturating_add(work);
        if self.css_match_work_used > self.max_css_match_work {
            return Err(SvgError::new(format!(
                "SVG CSS selector matching exceeds maximum work budget of {}",
                self.max_css_match_work
            )));
        }
        Ok(())
    }

    /// Charges expanded inline `style="..."` bytes and declarations (including `<use>` copies).
    #[inline]
    pub fn charge_inline_style(&mut self, bytes: usize, decls: usize) -> Result<(), SvgError> {
        self.inline_style_bytes_used = self.inline_style_bytes_used.saturating_add(bytes);
        if self.inline_style_bytes_used > MAX_TOTAL_INLINE_STYLE_BYTES {
            return Err(SvgError::new(format!(
                "SVG inline styles exceed maximum combined size of {MAX_TOTAL_INLINE_STYLE_BYTES} bytes"
            )));
        }
        self.inline_style_decls_used = self.inline_style_decls_used.saturating_add(decls);
        if self.inline_style_decls_used > MAX_TOTAL_INLINE_STYLE_DECLARATIONS {
            return Err(SvgError::new(format!(
                "SVG inline styles exceed maximum combined count of {MAX_TOTAL_INLINE_STYLE_DECLARATIONS} declarations"
            )));
        }
        Ok(())
    }

    /// Charges `<tref>` expansion count & bytes.
    #[inline]
    pub fn charge_tref(&mut self, bytes: usize) -> Result<(), SvgError> {
        self.tref_count_used = self.tref_count_used.saturating_add(1);
        if self.tref_count_used > self.max_tref_count {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum <tref> count of {}",
                self.max_tref_count
            )));
        }
        self.tref_bytes_used = self.tref_bytes_used.saturating_add(bytes);
        if self.tref_bytes_used > self.max_tref_bytes {
            return Err(SvgError::new(format!(
                "SVG <tref> text exceeds maximum budget of {} bytes",
                self.max_tref_bytes
            )));
        }
        self.charge_text_bytes(bytes)
    }

    /// Charges text character bytes against `max_text_bytes`.
    #[inline]
    pub fn charge_text_bytes(&mut self, bytes: usize) -> Result<(), SvgError> {
        self.text_bytes_used = self.text_bytes_used.saturating_add(bytes);
        if self.text_bytes_used > self.max_text_bytes {
            return Err(SvgError::new(format!(
                "SVG text content exceeds maximum budget of {} bytes",
                self.max_text_bytes
            )));
        }
        Ok(())
    }

    /// Charges text character bytes inside an embedded `data:image/svg+xml` sub-SVG against
    /// `MAX_SUB_SVG_BYTES` as well as the root `max_text_bytes` budget.
    #[inline]
    pub fn charge_text_bytes_at_depth(&mut self, bytes: usize, sub_depth: usize) -> Result<(), SvgError> {
        if sub_depth > 0 {
            self.sub_text_bytes_used = self.sub_text_bytes_used.saturating_add(bytes);
            if self.sub_text_bytes_used > MAX_SUB_SVG_BYTES {
                return Err(SvgError::new(format!(
                    "SVG sub-document text content exceeds maximum budget of {MAX_SUB_SVG_BYTES} bytes"
                )));
            }
        }
        self.charge_text_bytes(bytes)
    }

    /// Combines compile-time charges recorded in `self` with `caller`'s ceilings (taking the
    /// tighter bound on every limit) and rejects immediately if compile-time work or allocations
    /// already exceed `caller`'s stricter budget.
    pub fn tighten_for_render(&self, caller: &Self) -> Result<Self, SvgError> {
        let out = Self {
            max_bytes: self.max_bytes.min(caller.max_bytes),
            max_xml_depth: self.max_xml_depth.min(caller.max_xml_depth),
            max_nodes: self.max_nodes.min(caller.max_nodes),
            max_resource_refs: self.max_resource_refs.min(caller.max_resource_refs),
            max_resource_depth: self.max_resource_depth.min(caller.max_resource_depth),
            max_href_chain: self.max_href_chain.min(caller.max_href_chain),
            max_tref_count: self.max_tref_count.min(caller.max_tref_count),
            max_tref_bytes: self.max_tref_bytes.min(caller.max_tref_bytes),
            max_text_bytes: self.max_text_bytes.min(caller.max_text_bytes),
            max_css_match_work: self.max_css_match_work.min(caller.max_css_match_work),
            max_sub_svg_depth: self.max_sub_svg_depth.min(caller.max_sub_svg_depth),
            max_sub_svg_count: self.max_sub_svg_count.min(caller.max_sub_svg_count),
            max_side: self.max_side.min(caller.max_side),
            max_pixels: self.max_pixels.min(caller.max_pixels),
            max_alloc_bytes: self.max_alloc_bytes.min(caller.max_alloc_bytes),
            ..self.clone()
        };
        if out.nodes_used > out.max_nodes {
            return Err(SvgError::new(format!("SVG exceeds maximum node count of {}", out.max_nodes)));
        }
        if out.resource_refs_used > out.max_resource_refs {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum resource reference count of {}",
                out.max_resource_refs
            )));
        }
        if out.tref_count_used > out.max_tref_count {
            return Err(SvgError::new(format!("SVG exceeds maximum <tref> count of {}", out.max_tref_count)));
        }
        if out.tref_bytes_used > out.max_tref_bytes {
            return Err(SvgError::new(format!(
                "SVG <tref> text exceeds maximum budget of {} bytes",
                out.max_tref_bytes
            )));
        }
        if out.text_bytes_used > out.max_text_bytes {
            return Err(SvgError::new(format!(
                "SVG text content exceeds maximum budget of {} bytes",
                out.max_text_bytes
            )));
        }
        if out.css_match_work_used > out.max_css_match_work {
            return Err(SvgError::new(format!(
                "SVG CSS selector matching exceeds maximum work budget of {}",
                out.max_css_match_work
            )));
        }
        if out.sub_svg_count_used > out.max_sub_svg_count {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum embedded sub-SVG count of {}",
                out.max_sub_svg_count
            )));
        }
        if out.live_alloc_bytes > out.max_alloc_bytes
            || out.peak_alloc_bytes > out.max_alloc_bytes
            || out.alloc_bytes_used > out.max_alloc_bytes.saturating_mul(4)
        {
            return Err(SvgError::new("SVG exceeds decoded pixel budget"));
        }
        Ok(out)
    }

    /// Validates that a single output raster `w x h` fits `max_side`, `max_pixels`, and `max_alloc_bytes`.
    #[inline]
    pub fn fits_surface(&self, w: u32, h: u32) -> bool {
        if w == 0 || h == 0 || w > self.max_side || h > self.max_side {
            return false;
        }
        let pixels = u64::from(w) * u64::from(h);
        if pixels > self.max_pixels {
            return false;
        }
        pixels
            .checked_mul(4)
            .is_some_and(|bytes| bytes <= self.max_alloc_bytes)
    }

    /// Charges a live raster buffer allocation of `w x h x 4` bytes against `max_side`,
    /// `max_pixels`, live peak `max_alloc_bytes`, and cumulative churn cap. Returns the charged
    /// byte count so the caller can release it with [`Self::release_bytes`] when disposed.
    pub fn charge_pixmap(&mut self, w: u32, h: u32) -> Result<u64, SvgError> {
        if w == 0 || h == 0 || w > self.max_side || h > self.max_side {
            return Err(SvgError::new("SVG exceeds decoded pixel budget"));
        }
        let pixels = u64::from(w) * u64::from(h);
        if pixels > self.max_pixels {
            return Err(SvgError::new("SVG exceeds decoded pixel budget"));
        }
        let bytes = pixels
            .checked_mul(4)
            .ok_or_else(|| SvgError::new("SVG exceeds decoded pixel budget"))?;
        self.charge_bytes(bytes)?;
        Ok(bytes)
    }

    /// Charges `bytes` of live working buffer memory (e.g. filter scratch/intermediate pixmaps)
    /// against `max_alloc_bytes` (live peak) and `4 * max_alloc_bytes` (cumulative anti-thrash cap).
    pub fn charge_bytes(&mut self, bytes: u64) -> Result<(), SvgError> {
        let next_live = self
            .live_alloc_bytes
            .checked_add(bytes)
            .filter(|&tot| tot <= self.max_alloc_bytes)
            .ok_or_else(|| SvgError::new("SVG exceeds decoded pixel budget"))?;
        let churn_cap = self.max_alloc_bytes.saturating_mul(4);
        let next_cum = self
            .alloc_bytes_used
            .checked_add(bytes)
            .filter(|&tot| tot <= churn_cap)
            .ok_or_else(|| SvgError::new("SVG exceeds decoded pixel budget"))?;
        self.live_alloc_bytes = next_live;
        if next_live > self.peak_alloc_bytes {
            self.peak_alloc_bytes = next_live;
        }
        self.alloc_bytes_used = next_cum;
        Ok(())
    }

    /// Releases `bytes` previously charged via [`Self::charge_pixmap`] or [`Self::charge_bytes`]
    /// once a temporary layer, mask, pattern tile, or filter intermediate is disposed.
    #[inline]
    pub fn release_bytes(&mut self, bytes: u64) {
        self.live_alloc_bytes = self.live_alloc_bytes.saturating_sub(bytes);
    }

    /// Checked integer layer bounds grown by `pad` pixels on each side (rejecting extreme `f32`
    /// coordinates that would overflow `i32`).
    pub fn checked_layer_rect(
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        pad: i32,
    ) -> Result<[i32; 4], SvgError> {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            return Err(SvgError::new("SVG layer size is invalid"));
        }
        // Reject f32 coordinates outside safe i32 range before casting (`as i32` saturates in Rust).
        let x0_f = x.floor();
        let y0_f = y.floor();
        let x1_f = (x + w).ceil();
        let y1_f = (y + h).ceil();
        const MIN_I32: f32 = i32::MIN as f32;
        const MAX_I32: f32 = 2_147_483_520.0; // largest f32 < i32::MAX
        if x0_f < MIN_I32
            || x0_f > MAX_I32
            || y0_f < MIN_I32
            || y0_f > MAX_I32
            || x1_f < MIN_I32
            || x1_f > MAX_I32
            || y1_f < MIN_I32
            || y1_f > MAX_I32
        {
            return Err(SvgError::new("SVG layer bounds are out of range"));
        }
        let l = (x0_f as i32)
            .checked_sub(pad)
            .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
        let t = (y0_f as i32)
            .checked_sub(pad)
            .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
        let r = (x1_f as i32)
            .checked_add(pad)
            .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
        let b = (y1_f as i32)
            .checked_add(pad)
            .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
        let rw = r
            .checked_sub(l)
            .filter(|&v| v > 0)
            .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
        let rh = b
            .checked_sub(t)
            .filter(|&v| v > 0)
            .ok_or_else(|| SvgError::new("SVG layer bounds are out of range"))?;
        let _ = (rw, rh);
        Ok([l, t, r, b])
    }
}

/// Decoded embedded raster image (straight-alpha sRGB RGBA8) returned by a caller callback.
#[derive(Clone, Debug)]
pub struct DecodedRaster {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Callback checking an embedded raster image's header (dimensions & format) BEFORE decoding.
/// Always invoked even when raster decoding itself is disabled.
pub type RasterHeaderCheck = Arc<dyn Fn(&str, &[u8]) -> Result<(u32, u32), SvgError> + Send + Sync>;

/// Optional callback decoding an embedded raster image (`image/png`, `image/jpeg`, `image/gif`, `image/webp`)
/// into straight-alpha RGBA8 pixels.
pub type RasterDecodeFn = Arc<dyn Fn(&str, &[u8]) -> Result<Option<DecodedRaster>, SvgError> + Send + Sync>;

/// Options controlling SVG compilation and rasterization.
#[derive(Clone)]
pub struct SvgOptions {
    pub budget: CompileBudget,
    pub current_color: [u8; 4],
    pub stroke_scale: f32,
    pub raster_header_check: Option<RasterHeaderCheck>,
    pub raster_decode: Option<RasterDecodeFn>,
    #[cfg(feature = "text")]
    pub fonts: Option<Arc<crate::text::FontSet>>,
}

impl Default for SvgOptions {
    fn default() -> Self {
        Self {
            budget: CompileBudget::root(),
            current_color: [0, 0, 0, 255],
            stroke_scale: 1.0,
            raster_header_check: None,
            raster_decode: None,
            #[cfg(feature = "text")]
            fonts: None,
        }
    }
}

impl fmt::Debug for SvgOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SvgOptions")
            .field("budget", &self.budget)
            .field("current_color", &self.current_color)
            .field("stroke_scale", &self.stroke_scale)
            .finish()
    }
}

#[cfg(feature = "svg")]
const MAX_GZIP_EMPTY_MEMBERS: usize = 64;
#[cfg(feature = "svg")]
const MAX_GZIP_MEMBERS: usize = 4_096;

/// Bounded streaming RFC 1952 gzip decompression for SVGZ inputs, backed by `rune_core::deflate`.
#[cfg(feature = "svg")]
pub fn decompress_svgz(bytes: &[u8], max_bytes: usize) -> Result<Vec<u8>, SvgError> {
    let malformed = || SvgError::new("SVG: provided data has a malformed GZip content");
    let too_large = || SvgError::new("SVG is too large");
    let init_cap = bytes.len().saturating_mul(2).min(max_bytes).min(64 * 1024);
    let mut out = Vec::with_capacity(init_cap);
    let mut pos = 0usize;
    let mut members = 0usize;
    let mut empty_members = 0usize;
    loop {
        let before = out.len();
        pos = decompress_member(bytes, pos, &mut out, max_bytes, &malformed, &too_large)?;
        members += 1;
        if members > MAX_GZIP_MEMBERS {
            return Err(malformed());
        }
        if out.len() == before {
            empty_members += 1;
            if empty_members > MAX_GZIP_EMPTY_MEMBERS {
                return Err(malformed());
            }
        }
        if pos >= bytes.len() || !bytes[pos..].starts_with(&[0x1f, 0x8b]) {
            break;
        }
    }
    Ok(out)
}

#[cfg(feature = "svg")]
fn decompress_member(
    bytes: &[u8],
    start: usize,
    out: &mut Vec<u8>,
    max_bytes: usize,
    malformed: &dyn Fn() -> SvgError,
    too_large: &dyn Fn() -> SvgError,
) -> Result<usize, SvgError> {
    let head = bytes
        .get(start..start.checked_add(10).ok_or_else(malformed)?)
        .ok_or_else(malformed)?;
    if head[0] != 0x1f || head[1] != 0x8b || head[2] != 8 || head[3] & 0xe0 != 0 {
        return Err(malformed());
    }
    let flg = head[3];
    let mut pos = start + 10;
    if flg & 0x04 != 0 {
        let len_bytes = bytes
            .get(pos..pos.checked_add(2).ok_or_else(malformed)?)
            .ok_or_else(malformed)?;
        let xlen = usize::from(u16::from_le_bytes([len_bytes[0], len_bytes[1]]));
        pos = pos
            .checked_add(2 + xlen)
            .filter(|&p| p <= bytes.len())
            .ok_or_else(malformed)?;
    }
    if flg & 0x08 != 0 {
        pos = skip_nul(bytes, pos, malformed)?;
    }
    if flg & 0x10 != 0 {
        pos = skip_nul(bytes, pos, malformed)?;
    }
    if flg & 0x02 != 0 {
        pos = pos
            .checked_add(2)
            .filter(|&p| p <= bytes.len())
            .ok_or_else(malformed)?;
    }
    let member_out_start = out.len();
    let end_pos = inflate_raw_stream(bytes, pos, out, max_bytes).map_err(|err| match err {
        DeflateError::Malformed => malformed(),
        DeflateError::LimitExceeded { .. } => too_large(),
    })?;
    let trailer = bytes
        .get(end_pos..end_pos.checked_add(8).ok_or_else(malformed)?)
        .ok_or_else(malformed)?;
    let want_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let want_size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    let member_bytes = &out[member_out_start..];
    if crc32(member_bytes) != want_crc || (member_bytes.len() as u32) != want_size {
        return Err(malformed());
    }
    Ok(end_pos + 8)
}

#[cfg(feature = "svg")]
fn skip_nul(bytes: &[u8], pos: usize, malformed: &dyn Fn() -> SvgError) -> Result<usize, SvgError> {
    let rel = bytes
        .get(pos..)
        .ok_or_else(malformed)?
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(malformed)?;
    Ok(pos + rel + 1)
}