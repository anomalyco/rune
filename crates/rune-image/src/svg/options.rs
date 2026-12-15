//! Options and isolated font preparation for [`crate::svg_rgba_with_options`].

use std::sync::Arc;

#[cfg(feature = "svg-text")]
use resvg::usvg::{self, fontdb};

#[cfg(feature = "svg-text")]
use crate::ImageError;
use crate::ImageLimits;

/// Maximum number of font blobs accepted by a single [`SvgRasterOptions`] rasterization.
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BLOBS: usize = 64;

/// Maximum combined byte length across all font blobs in a single [`SvgRasterOptions`]
/// rasterization (64 MiB).
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BYTES: usize = 64 << 20;

/// Maximum number of faces accepted inside a single TrueType/OpenType Collection (`.ttc`/`.otc`)
/// header before handing the blob to `fontdb`.
#[cfg(feature = "svg-text")]
const MAX_SVG_TTC_FACES: u32 = 64;

/// Options for rasterizing an SVG or SVGZ document with [`crate::svg_rgba_with_options`].
///
/// Always stays isolated from host system fonts: no system font directories or fontconfig files
/// are scanned. Supplying app-owned TrueType/OpenType font bytes via [`Self::font_bytes`] and
/// optional fallback selection via [`Self::fallback_family`] requires enabling the opt-in
/// `svg-text` feature.
#[derive(Clone, Debug)]
#[cfg_attr(not(any(feature = "svg", feature = "native-svg")), allow(dead_code))]
pub struct SvgRasterOptions {
    max_side: u32,
    limits: ImageLimits,
    fonts: Vec<Arc<[u8]>>,
    fallback_family: Option<Box<str>>,
}

impl SvgRasterOptions {
    /// Creates SVG rasterization options fitting the rendered image inside `max_side` pixels
    /// while preserving aspect ratio.
    ///
    /// Passing `0` rasterizes at twice the SVG's intrinsic CSS-pixel size; every raster side is
    /// capped at 4096 pixels and checked against [`Self::limits`].
    pub fn new(max_side: u32) -> Self {
        Self {
            max_side,
            limits: ImageLimits::new(),
            fonts: Vec::new(),
            fallback_family: None,
        }
    }

    /// Appends an app-supplied TrueType/OpenType font blob (`.ttf`, `.otf`, `.ttc`, `.otc`) to
    /// the isolated font database used for `<text>` elements.
    ///
    /// May be called repeatedly to register multiple faces or weights (up to 64 blobs and 64 MiB
    /// combined). Requires the `svg-text` feature at rasterization time.
    pub fn font_bytes(mut self, bytes: impl Into<Arc<[u8]>>) -> Self {
        self.font_bytes_inner(bytes.into());
        self
    }

    fn font_bytes_inner(&mut self, bytes: Arc<[u8]>) {
        self.fonts.push(bytes);
    }

    /// Sets the fallback font family name used for generic families (`serif`, `sans-serif`,
    /// `monospace`, `cursive`, `fantasy`), `<text>` elements without `font-family`, and unknown
    /// family names.
    ///
    /// Leading and trailing whitespace is trimmed; empty or whitespace-only names are ignored.
    /// When unset, the primary family name of the first loaded font face is used automatically.
    /// Requires the `svg-text` feature at rasterization time.
    pub fn fallback_family(mut self, family: impl AsRef<str>) -> Self {
        self.fallback_family_inner(family.as_ref());
        self
    }

    fn fallback_family_inner(&mut self, family: &str) {
        let trimmed = family.trim();
        if !trimmed.is_empty() {
            self.fallback_family = Some(trimmed.into());
        }
    }

    /// Sets the per-raster output side, pixel count, and allocation limits enforced before and
    /// during SVG rasterization.
    pub fn limits(mut self, limits: ImageLimits) -> Self {
        self.limits = limits;
        self
    }

    #[cfg(any(feature = "svg", feature = "native-svg"))]
    pub(super) fn max_side(&self) -> u32 {
        self.max_side
    }

    #[cfg(any(feature = "svg", feature = "native-svg"))]
    pub(super) fn limits_value(&self) -> ImageLimits {
        self.limits
    }

    #[cfg(any(feature = "svg", feature = "native-svg"))]
    pub(super) fn has_text_options(&self) -> bool {
        !self.fonts.is_empty() || self.fallback_family.is_some()
    }

    #[cfg(feature = "native-svg-text")]
    pub(super) fn fonts(&self) -> &[Arc<[u8]>] {
        &self.fonts
    }

    #[cfg(feature = "native-svg-text")]
    pub(super) fn fallback_family_ref(&self) -> Option<&str> {
        self.fallback_family.as_deref()
    }
}

/// Thin `Sized` wrapper so `Arc<[u8]>` can be passed into `fontdb::Source::Binary` without
/// copying the underlying font bytes.
#[cfg(feature = "svg-text")]
struct SharedFontBytes(Arc<[u8]>);

#[cfg(feature = "svg-text")]
impl AsRef<[u8]> for SharedFontBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Validated, isolated `fontdb` database and resolved fallback family name ready to share across
/// a root SVG and any embedded `data:image/svg+xml` sub-SVGs.
#[cfg(feature = "svg-text")]
pub(super) struct PreparedSvgFonts {
    db: Arc<fontdb::Database>,
    fallback_family: Option<Box<str>>,
}

#[cfg(feature = "svg-text")]
impl PreparedSvgFonts {
    /// Builds an isolated `fontdb::Database` from `options` with zero host system fonts.
    ///
    /// Returns `Ok(None)` when neither font bytes nor a fallback family were configured.
    pub(super) fn from_options(options: &SvgRasterOptions) -> Result<Option<Self>, ImageError> {
        if !options.has_text_options() {
            return Ok(None);
        }
        if options.fonts.len() > MAX_SVG_FONT_BLOBS {
            return Err(ImageError(format!(
                "SVG exceeds maximum font count of {MAX_SVG_FONT_BLOBS}"
            )));
        }

        let mut total_bytes = 0usize;
        for blob in &options.fonts {
            if blob.is_empty() {
                return Err(ImageError("SVG font data is empty".into()));
            }
            total_bytes = total_bytes
                .checked_add(blob.len())
                .filter(|&n| n <= MAX_SVG_FONT_BYTES)
                .ok_or_else(|| {
                    ImageError(format!(
                        "SVG font data exceeds maximum budget of {MAX_SVG_FONT_BYTES} bytes"
                    ))
                })?;
        }

        let mut db = fontdb::Database::new();
        let mut first_family: Option<Box<str>> = None;

        for blob in &options.fonts {
            if !validate_font_blob(blob) {
                return Err(ImageError(
                    "SVG font data contains incomplete or malformed font tables".into(),
                ));
            }
            let shared: Arc<dyn AsRef<[u8]> + Sync + Send> =
                Arc::new(SharedFontBytes(Arc::clone(blob)));
            let ids = db.load_font_source(fontdb::Source::Binary(shared));
            if ids.is_empty() {
                return Err(ImageError(
                    "SVG font data contains no valid font faces".into(),
                ));
            }
            if first_family.is_none() {
                first_family = ids.iter().find_map(|&id| {
                    db.face(id)
                        .and_then(|face| face.families.first())
                        .map(|(name, _)| Box::<str>::from(name.as_str()))
                });
            }
        }

        let fallback_family = options.fallback_family.clone().or(first_family);
        if let Some(ref family) = fallback_family {
            let fam = family.as_ref();
            db.set_serif_family(fam);
            db.set_sans_serif_family(fam);
            db.set_monospace_family(fam);
            db.set_cursive_family(fam);
            db.set_fantasy_family(fam);
        }

        Ok(Some(Self {
            db: Arc::new(db),
            fallback_family,
        }))
    }

    /// Installs the isolated font database and default family name into `usvg::Options`.
    pub(super) fn apply(&self, mut usvg_opts: usvg::Options<'static>) -> usvg::Options<'static> {
        usvg_opts.fontdb = Arc::clone(&self.db);
        if let Some(ref family) = self.fallback_family {
            usvg_opts.font_family = family.to_string();
        }
        usvg_opts
    }
}

#[cfg(feature = "svg-text")]
fn read_be_u16(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes: [u8; 2] = data.get(offset..end)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

#[cfg(feature = "svg-text")]
fn read_be_u32(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes: [u8; 4] = data.get(offset..end)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// Validates a raw SFNT or TTC font blob BEFORE handing it to `fontdb::Database::load_font_source`.
///
/// Bounding TTC `numFonts` upfront prevents forged `u32::MAX` collection headers from triggering
/// huge allocations inside `fontdb`, and verifying every face's SFNT table directory and required
/// internal table sizes (`head`, `maxp`, `hhea`, `hmtx`, `cmap`, plus `glyf`+`loca` or
/// `CFF `/`CFF2`) rejects header-only and truncated blobs early.
#[cfg(feature = "svg-text")]
fn validate_font_blob(data: &[u8]) -> bool {
    if data.get(0..4) == Some(b"ttcf") {
        if data.len() < 12 {
            return false;
        }
        let Some(version) = read_be_u32(data, 4) else {
            return false;
        };
        if version != 0x0001_0000 && version != 0x0002_0000 {
            return false;
        }
        let Some(num_fonts) = read_be_u32(data, 8) else {
            return false;
        };
        if num_fonts == 0 || num_fonts > MAX_SVG_TTC_FACES {
            return false;
        }
        let Some(table_end) = (num_fonts as usize)
            .checked_mul(4)
            .and_then(|n| 12usize.checked_add(n))
        else {
            return false;
        };
        if table_end > data.len() {
            return false;
        }
        for i in 0..num_fonts as usize {
            let Some(face_offset) = read_be_u32(data, 12 + i * 4) else {
                return false;
            };
            if !validate_sfnt_face_at(data, face_offset as usize) {
                return false;
            }
        }
        return true;
    }

    validate_sfnt_face_at(data, 0)
}

#[cfg(feature = "svg-text")]
fn validate_sfnt_face_at(data: &[u8], sfnt_offset: usize) -> bool {
    let Some(sfnt_ver) = sfnt_offset
        .checked_add(4)
        .and_then(|end| data.get(sfnt_offset..end))
    else {
        return false;
    };
    if !matches!(sfnt_ver, b"\x00\x01\x00\x00" | b"OTTO" | b"true") {
        return false;
    }

    let Some(num_tables) = read_be_u16(data, sfnt_offset + 4) else {
        return false;
    };
    if num_tables == 0 {
        return false;
    }
    let Some(dir_start) = sfnt_offset.checked_add(12) else {
        return false;
    };
    let Some(dir_bytes) = usize::from(num_tables).checked_mul(16) else {
        return false;
    };
    let Some(dir_end) = dir_start.checked_add(dir_bytes) else {
        return false;
    };
    if dir_end > data.len() {
        return false;
    }

    let mut head: Option<&[u8]> = None;
    let mut maxp: Option<&[u8]> = None;
    let mut hhea: Option<&[u8]> = None;
    let mut hmtx: Option<&[u8]> = None;
    let mut cmap: Option<&[u8]> = None;
    let mut glyf: Option<&[u8]> = None;
    let mut loca: Option<&[u8]> = None;
    let mut cff: Option<&[u8]> = None;
    let mut cff2: Option<&[u8]> = None;

    for i in 0..usize::from(num_tables) {
        let rec = dir_start + i * 16;
        let tag = &data[rec..rec + 4];
        let Some(offset) = read_be_u32(data, rec + 8) else {
            return false;
        };
        let Some(length) = read_be_u32(data, rec + 12) else {
            return false;
        };
        let Some(end) = (offset as usize).checked_add(length as usize) else {
            return false;
        };
        if end > data.len() {
            return false;
        }
        let table = &data[offset as usize..end];
        match tag {
            b"head" => head = Some(table),
            b"maxp" => maxp = Some(table),
            b"hhea" => hhea = Some(table),
            b"hmtx" => hmtx = Some(table),
            b"cmap" => cmap = Some(table),
            b"glyf" => glyf = Some(table),
            b"loca" => loca = Some(table),
            b"CFF " => cff = Some(table),
            b"CFF2" => cff2 = Some(table),
            _ => {}
        }
    }

    let Some(head) = head else { return false };
    if head.len() < 54 {
        return false;
    }
    if read_be_u32(head, 12) != Some(0x5F0F_3CF5) {
        return false;
    }
    if !read_be_u16(head, 18).is_some_and(|u| (16..=16384).contains(&u)) {
        return false;
    }
    let Some(index_to_loc_format) = read_be_u16(head, 50) else {
        return false;
    };
    if index_to_loc_format != 0 && index_to_loc_format != 1 {
        return false;
    }

    let Some(maxp) = maxp else { return false };
    if maxp.len() < 6 {
        return false;
    }
    let Some(num_glyphs) = read_be_u16(maxp, 4) else {
        return false;
    };
    if num_glyphs == 0 {
        return false;
    }

    let Some(hhea) = hhea else { return false };
    if hhea.len() < 36 {
        return false;
    }
    let Some(num_h_metrics) = read_be_u16(hhea, 34) else {
        return false;
    };
    if num_h_metrics == 0 || num_h_metrics > num_glyphs {
        return false;
    }

    let Some(hmtx) = hmtx else { return false };
    let Some(min_hmtx) = usize::from(num_h_metrics)
        .checked_mul(4)
        .and_then(|full| {
            usize::from(num_glyphs - num_h_metrics)
                .checked_mul(2)
                .and_then(|lsbs| full.checked_add(lsbs))
        })
    else {
        return false;
    };
    if hmtx.len() < min_hmtx {
        return false;
    }

    let Some(cmap) = cmap else { return false };
    if cmap.len() < 4 {
        return false;
    }
    let Some(cmap_tables) = read_be_u16(cmap, 2) else {
        return false;
    };
    if cmap_tables == 0 {
        return false;
    }
    let Some(cmap_dir_end) = usize::from(cmap_tables)
        .checked_mul(8)
        .and_then(|n| 4usize.checked_add(n))
    else {
        return false;
    };
    if cmap_dir_end > cmap.len() {
        return false;
    }
    let mut has_valid_cmap_subtable = false;
    for j in 0..usize::from(cmap_tables) {
        let Some(sub_off) = read_be_u32(cmap, 8 + j * 8) else {
            return false;
        };
        let sub_off = sub_off as usize;
        if sub_off >= cmap_dir_end && validate_cmap_subtable(cmap, sub_off) {
            has_valid_cmap_subtable = true;
            break;
        }
    }
    if !has_valid_cmap_subtable {
        return false;
    }

    let has_valid_truetype = match (glyf, loca) {
        (Some(g), Some(l)) => validate_truetype_loca(g, l, num_glyphs, index_to_loc_format),
        _ => false,
    };
    let has_valid_cff = cff.is_some_and(|t| {
        t.len() >= 4 && t[0] == 1 && t[2] >= 4 && usize::from(t[2]) <= t.len()
    });
    let has_valid_cff2 = cff2.is_some_and(|t| {
        t.len() >= 5 && t[0] == 2 && t[2] >= 5 && usize::from(t[2]) <= t.len()
    });

    has_valid_truetype || has_valid_cff || has_valid_cff2
}

#[cfg(feature = "svg-text")]
fn validate_cmap_subtable(cmap: &[u8], sub_off: usize) -> bool {
    let Some(format) = read_be_u16(cmap, sub_off) else {
        return false;
    };
    let (min_len, declared_len): (usize, usize) = match format {
        0 | 2 | 4 | 6 => {
            let Some(len_off) = sub_off.checked_add(2) else {
                return false;
            };
            let Some(len) = read_be_u16(cmap, len_off) else {
                return false;
            };
            (6, usize::from(len))
        }
        8 | 10 | 12 | 13 => {
            let Some(len_off) = sub_off.checked_add(4) else {
                return false;
            };
            let Some(len) = read_be_u32(cmap, len_off) else {
                return false;
            };
            (12, len as usize)
        }
        14 => {
            let Some(len_off) = sub_off.checked_add(2) else {
                return false;
            };
            let Some(len) = read_be_u32(cmap, len_off) else {
                return false;
            };
            (10, len as usize)
        }
        _ => return false,
    };
    if declared_len < min_len {
        return false;
    }
    sub_off
        .checked_add(declared_len)
        .is_some_and(|end| end <= cmap.len())
}

#[cfg(feature = "svg-text")]
fn validate_truetype_loca(
    glyf: &[u8],
    loca: &[u8],
    num_glyphs: u16,
    index_to_loc_format: u16,
) -> bool {
    if glyf.is_empty() {
        return false;
    }
    let entry_count = usize::from(num_glyphs) + 1;
    let entry_bytes: usize = if index_to_loc_format == 0 { 2 } else { 4 };
    let Some(min_loca) = entry_count.checked_mul(entry_bytes) else {
        return false;
    };
    if loca.len() < min_loca {
        return false;
    }
    let mut prev = 0usize;
    for i in 0..entry_count {
        let offset = if index_to_loc_format == 0 {
            let Some(raw) = read_be_u16(loca, i * 2) else {
                return false;
            };
            usize::from(raw) * 2
        } else {
            let Some(raw) = read_be_u32(loca, i * 4) else {
                return false;
            };
            raw as usize
        };
        if offset < prev || offset > glyf.len() {
            return false;
        }
        prev = offset;
    }
    true
}
