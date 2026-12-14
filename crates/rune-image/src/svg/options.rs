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

/// Options for rasterizing an SVG or SVGZ document with [`crate::svg_rgba_with_options`].
///
/// Always stays isolated from host system fonts: no system font directories or fontconfig files
/// are scanned. Supplying app-owned TrueType/OpenType font bytes via [`Self::font_bytes`] and
/// optional fallback selection via [`Self::fallback_family`] requires enabling the opt-in
/// `svg-text` feature.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "svg"), allow(dead_code))]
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

    #[cfg(feature = "svg")]
    pub(super) fn max_side(&self) -> u32 {
        self.max_side
    }

    #[cfg(feature = "svg")]
    pub(super) fn limits_value(&self) -> ImageLimits {
        self.limits
    }

    #[cfg(feature = "svg")]
    pub(super) fn has_text_options(&self) -> bool {
        !self.fonts.is_empty() || self.fallback_family.is_some()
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
            let shared: Arc<dyn AsRef<[u8]> + Sync + Send> =
                Arc::new(SharedFontBytes(Arc::clone(blob)));
            let ids = db.load_font_source(fontdb::Source::Binary(shared));
            if ids.is_empty() {
                return Err(ImageError(
                    "SVG font data contains no valid font faces".into(),
                ));
            }
            for &id in &ids {
                let valid = db.with_face_data(id, validate_sfnt_face).unwrap_or(false);
                if !valid {
                    return Err(ImageError(
                        "SVG font data contains incomplete or malformed font tables".into(),
                    ));
                }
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

/// Validates that a loaded `fontdb` face has an in-bounds SFNT/TTC table directory plus valid
/// `head`, `maxp` (`numGlyphs > 0`), `hhea`, `hmtx`, `cmap`, and glyph outline or bitmap/SVG
/// tables (`glyf`+`loca`, `CFF `, `CFF2`, `SVG `, `CBDT`, `sbix`, `EBDT`).
///
/// `fontdb` itself only parses `name`, `OS/2`, and `post`, so header-only or truncated blobs
/// with a `name` table would otherwise pass `load_font_source` and silently drop glyphs later.
#[cfg(feature = "svg-text")]
fn validate_sfnt_face(data: &[u8], face_index: u32) -> bool {
    let sfnt_offset = if data.get(0..4) == Some(b"ttcf") {
        let Some(version) = read_be_u32(data, 4) else {
            return false;
        };
        if version != 0x0001_0000 && version != 0x0002_0000 {
            return false;
        }
        let Some(num_fonts) = read_be_u32(data, 8) else {
            return false;
        };
        if face_index >= num_fonts {
            return false;
        }
        let Some(entry_off) = (face_index as usize)
            .checked_mul(4)
            .and_then(|n| 12usize.checked_add(n))
        else {
            return false;
        };
        let Some(off) = read_be_u32(data, entry_off) else {
            return false;
        };
        off as usize
    } else {
        if face_index != 0 {
            return false;
        }
        0usize
    };

    let Some(sfnt_ver) = sfnt_offset
        .checked_add(4)
        .and_then(|end| data.get(sfnt_offset..end))
    else {
        return false;
    };
    if !matches!(sfnt_ver, b"\x00\x01\x00\x00" | b"OTTO" | b"true" | b"typ1") {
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
    let Some(dir_end) = dir_start.checked_add(usize::from(num_tables) * 16) else {
        return false;
    };
    if dir_end > data.len() {
        return false;
    }

    let mut has_head = false;
    let mut has_maxp = false;
    let mut has_hhea = false;
    let mut has_hmtx = false;
    let mut has_cmap = false;
    let mut has_glyf = false;
    let mut has_loca = false;
    let mut has_other_glyphs = false;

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
            b"head" => {
                if table.len() < 54 {
                    return false;
                }
                let magic = read_be_u32(table, 12);
                let upem = read_be_u16(table, 18);
                if magic != Some(0x5F0F_3CF5) || !upem.is_some_and(|u| (16..=16384).contains(&u)) {
                    return false;
                }
                has_head = true;
            }
            b"maxp" => {
                if table.len() < 6 || read_be_u16(table, 4).unwrap_or(0) == 0 {
                    return false;
                }
                has_maxp = true;
            }
            b"hhea" => {
                if table.len() < 36 {
                    return false;
                }
                has_hhea = true;
            }
            b"hmtx" => {
                if table.len() < 4 {
                    return false;
                }
                has_hmtx = true;
            }
            b"cmap" => {
                if table.len() < 4 {
                    return false;
                }
                has_cmap = true;
            }
            b"glyf" => has_glyf = !table.is_empty(),
            b"loca" => has_loca = !table.is_empty(),
            b"CFF " | b"CFF2" | b"SVG " | b"CBDT" | b"sbix" | b"EBDT" => {
                if !table.is_empty() {
                    has_other_glyphs = true;
                }
            }
            _ => {}
        }
    }

    has_head
        && has_maxp
        && has_hhea
        && has_hmtx
        && has_cmap
        && ((has_glyf && has_loca) || has_other_glyphs)
}
