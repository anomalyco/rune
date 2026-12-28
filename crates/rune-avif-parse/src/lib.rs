//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` ISOBMFF
//! parser for AVIF image containers.
//!
//! # Capabilities
//!
//! - **Container framing:** 32-bit, 64-bit (`largesize`), and size-0-to-EOF
//!   ISOBMFF boxes, `uuid` extended headers, `FullBox` version/flags, and
//!   explicit box-depth ([`DEFAULT_MAX_BOX_DEPTH`] = `32`) and box-count
//!   ([`DEFAULT_MAX_BOX_COUNT`] = `4096`) limits.
//! - **Metadata boxes:** `ftyp`, `meta`, `hdlr` (`pict`), `pitm` (v0/v1),
//!   `iloc` (v0/v1/v2 with file-offset and `idat`-offset construction methods),
//!   `iinf`/`infe` (v2/v3), `iref` (`auxl`/`dimg`/`cdsc`/`prem`),
//!   `iprp`/`ipco`/`ipma`, `idat`, and `mdat`.
//! - **Item properties:** `ispe`, `pixi`, `av1C`, `colr` (`nclx`, `rICC`, and
//!   `prof`), `auxC` (alpha plane URN [`ALPHA_AUX_URN`]), `irot`, `imir`
//!   (plus ordered [`Transform`] list), `clap`, and `pasp`.
//! - **Payload extraction:** primary AV1 bitstream, optional auxiliary alpha
//!   bitstream, premultiplied-alpha flag, derived `grid` images (8- and
//!   12-byte descriptors with ordered `dimg` tiles), and primary `Exif`
//!   metadata (with the ISO/IEC 23008-12 4-byte TIFF header offset stripped).
//! - **Hardening:** checked arithmetic throughout, pre-allocation count checks,
//!   extent-amplification guards, and fallible `try_reserve_exact` /
//!   `try_reserve` heap growth.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod boxes;
mod error;
mod props;
mod sequence;

pub use boxes::FileType;
pub use boxes::FourCc;
pub use error::AvifError;
pub use error::DEFAULT_MAX_ASSOCIATIONS;
pub use error::DEFAULT_MAX_BOX_COUNT;
pub use error::DEFAULT_MAX_BOX_DEPTH;
pub use error::DEFAULT_MAX_EXTENTS;
pub use error::DEFAULT_MAX_GRID_TILES;
pub use error::DEFAULT_MAX_ITEMS;
pub use error::DEFAULT_MAX_ITEM_BYTES;
pub use error::DEFAULT_MAX_METADATA_BYTES;
pub use error::DEFAULT_MAX_PROPERTIES;
pub use error::DEFAULT_MAX_REFERENCES;
pub use error::ParseLimits;
pub use error::Result;
pub use props::ALPHA_AUX_URN;
pub use props::Av1Config;
pub use props::CleanAperture;
pub use props::ColorInformation;
pub use props::ImageMirror;
pub use props::ImageRotation;
pub use props::ImageSpatialExtents;
pub use props::NclxColor;
pub use props::PixelAspectRatio;
pub use props::PixelInformation;
pub use props::Transform;
pub use sequence::AvifSample;
pub use sequence::AvifSequence;
pub use sequence::AvifTrack;
pub use sequence::DEFAULT_MAX_SEQUENCE_DURATION_SECS;
pub use sequence::DEFAULT_MAX_SEQUENCE_SAMPLES;
pub use sequence::DEFAULT_MAX_SEQUENCE_TRACKS;
pub use sequence::IDENTITY_MATRIX;
pub use sequence::SequenceLimits;
pub use sequence::read_avif_sequence;
pub use sequence::read_avif_sequence_with_limits;

use alloc::vec::Vec;

use crate::boxes::ConstructionMethod;
use crate::boxes::ItemExtent;
use crate::boxes::Mdat;
use crate::boxes::Meta;
use crate::boxes::parse_file;
use crate::boxes::read_u8;
use crate::boxes::read_u16;
use crate::boxes::read_u32;
use crate::error::checked_add_usize;
use crate::error::to_usize_u32;
use crate::error::try_copy_slice;
use crate::error::try_push;
use crate::error::try_vec_with_capacity;
use crate::props::Property;

/// Derived `grid` image item (`ImageGrid`, ISO/IEC 23008-12 §6.6.2.3.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GridImage {
    /// Number of tile rows (`1..=256`).
    pub rows: u16,
    /// Number of tile columns (`1..=256`).
    pub columns: u16,
    /// Reconstructed output image width in pixels.
    pub output_width: u32,
    /// Reconstructed output image height in pixels.
    pub output_height: u32,
    /// Encoded `av01` tile payloads in row-major `dimg` order (`rows * columns` entries).
    pub tiles: Vec<Vec<u8>>,
}

/// Parsed AVIF container payload and primary-item metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AvifData {
    /// File type (`ftyp`) major brand, minor version, and compatible brands.
    pub file_type: FileType,
    /// Primary item type declared in `iinf`/`infe` (such as `av01` or `grid`), if present.
    pub primary_item_type: Option<FourCc>,
    /// Primary coded AV1 item payload (`av01`). Empty when [`Self::grid`] is `Some`.
    pub primary_item: Vec<u8>,
    /// Associated coded AV1 alpha plane (`auxl` + alpha `auxC`), if present.
    pub alpha_item: Option<Vec<u8>>,
    /// `true` when the primary item carries a `prem` reference to its alpha item.
    pub premultiplied_alpha: bool,
    /// Colour information (`colr`: `nclx` and/or `rICC`/`prof`) associated with the primary item.
    pub color_information: Vec<ColorInformation>,
    /// Primary item spatial extents (`ispe`), if present.
    pub ispe: Option<ImageSpatialExtents>,
    /// Alpha item spatial extents (`ispe`), if present.
    pub alpha_ispe: Option<ImageSpatialExtents>,
    /// First rotation property (`irot`) associated with the primary item, if present.
    pub irot: Option<ImageRotation>,
    /// First mirror property (`imir`) associated with the primary item, if present.
    pub imir: Option<ImageMirror>,
    /// All `irot` and `imir` properties associated with the primary item, in `ipma` order.
    pub transforms: Vec<Transform>,
    /// Primary item pixel bit-depth metadata (`pixi`), if present.
    pub pixi: Option<PixelInformation>,
    /// Primary item AV1 codec configuration (`av1C`), if present.
    pub av1c: Option<Av1Config>,
    /// Primary item clean aperture (`clap`), if present.
    pub clap: Option<CleanAperture>,
    /// Primary item pixel aspect ratio (`pasp`), if present.
    pub pasp: Option<PixelAspectRatio>,
    /// Primary `Exif` TIFF payload (`cdsc` reference), with the leading ISO/IEC 23008-12
    /// 4-byte `exif_tiff_header_offset` prefix stripped.
    pub exif: Option<Vec<u8>>,
    /// Derived `grid` primary image, if the primary item has type `grid`.
    pub grid: Option<GridImage>,
    /// Derived `grid` alpha image, if the associated alpha item has type `grid`.
    pub alpha_grid: Option<GridImage>,
    /// Auxiliary alpha item type declared in `iinf`/`infe`, if an alpha item is present.
    pub alpha_item_type: Option<FourCc>,
    /// `true` when `iinf`/`infe` contains any derived image item (`iden`, `grid`, `iovl`, `tmap`)
    /// or `iref` contains any `dimg` reference.
    pub has_derived_items: bool,
}

impl AvifData {
    /// Returns the first `nclx` CICP colour descriptor on the primary item, if any.
    #[inline]
    #[must_use]
    pub fn nclx(&self) -> Option<NclxColor> {
        self.color_information.iter().find_map(ColorInformation::as_nclx)
    }

    /// Returns the raw ICC profile bytes (`rICC` or `prof`) on the primary item, if any.
    #[inline]
    #[must_use]
    pub fn icc_profile(&self) -> Option<&[u8]> {
        self.color_information.iter().find_map(ColorInformation::icc_bytes)
    }
}

/// Parses an AVIF container from `bytes` using [`ParseLimits::default`].
pub fn read_avif(bytes: &[u8]) -> Result<AvifData> {
    read_avif_with_limits(bytes, ParseLimits::new())
}

/// Parses an AVIF container from `bytes` under explicit resource `limits`.
pub fn read_avif_with_limits(bytes: &[u8], limits: ParseLimits) -> Result<AvifData> {
    let parsed = parse_file(bytes, &limits)?;
    let primary_id = parsed.meta.primary_item_id;
    let primary_item_type = parsed.meta.item_info(primary_id).map(|info| info.item_type);
    let alpha_id = parsed.meta.find_alpha_item(primary_id);
    let alpha_item_type =
        alpha_id.and_then(|aid| parsed.meta.item_info(aid).map(|info| info.item_type));
    let has_derived_items = parsed.meta.has_derived_items();
    let premultiplied_alpha =
        alpha_id.is_some_and(|aid| parsed.meta.has_prem_ref(primary_id, aid));

    let mut resolver = ItemResolver {
        file_len: bytes.len(),
        meta: &parsed.meta,
        mdats: &parsed.mdats,
        limits: &limits,
        allocated_item_bytes: 0,
    };

    let (primary_item, grid) = match resolver.resolve_coded_or_grid(primary_id)? {
        ImagePayload::Coded(data) => (data, None),
        ImagePayload::Grid(grid) => (Vec::new(), Some(grid)),
    };
    let (alpha_item, alpha_grid) = match alpha_id {
        Some(id) => match resolver.resolve_coded_or_grid(id)? {
            ImagePayload::Coded(data) => (Some(data), None),
            ImagePayload::Grid(grid) => (None, Some(grid)),
        },
        None => (None, None),
    };
    let exif = resolver.resolve_exif(primary_id)?;

    let props = collect_properties(&parsed.meta, primary_id, alpha_id)?;

    Ok(AvifData {
        file_type: parsed.file_type,
        primary_item_type,
        primary_item,
        alpha_item,
        premultiplied_alpha,
        color_information: props.color_information,
        ispe: props.ispe,
        alpha_ispe: props.alpha_ispe,
        irot: props.irot,
        imir: props.imir,
        transforms: props.transforms,
        pixi: props.pixi,
        av1c: props.av1c,
        clap: props.clap,
        pasp: props.pasp,
        exif,
        grid,
        alpha_grid,
        alpha_item_type,
        has_derived_items,
    })
}

#[derive(Default)]
struct CollectedProps {
    color_information: Vec<ColorInformation>,
    ispe: Option<ImageSpatialExtents>,
    alpha_ispe: Option<ImageSpatialExtents>,
    irot: Option<ImageRotation>,
    imir: Option<ImageMirror>,
    transforms: Vec<Transform>,
    pixi: Option<PixelInformation>,
    av1c: Option<Av1Config>,
    clap: Option<CleanAperture>,
    pasp: Option<PixelAspectRatio>,
}

fn collect_properties(
    meta: &Meta<'_>,
    primary_id: u32,
    alpha_id: Option<u32>,
) -> Result<CollectedProps> {
    let mut out = CollectedProps::default();
    let mut has_nclx = false;
    let mut has_icc = false;

    for assoc in meta.associations() {
        let Some(prop) = meta.property(assoc.property_index) else {
            continue;
        };
        if assoc.item_id == primary_id {
            match prop {
                Property::Ispe(v) => {
                    if out.ispe.is_none() {
                        out.ispe = Some(v);
                    }
                }
                Property::Pixi(bits) => {
                    if out.pixi.is_none() {
                        out.pixi = Some(PixelInformation {
                            bits_per_channel: try_copy_slice(bits)?,
                        });
                    }
                }
                Property::Av1C(cfg) => {
                    if out.av1c.is_none() {
                        out.av1c = Some(cfg.into_owned()?);
                    }
                }
                Property::ColrNclx(nclx) => {
                    // ISO/IEC 23008-12 §6.5.5: at most one `nclx` and one ICC profile per item.
                    if !has_nclx {
                        has_nclx = true;
                        try_push(&mut out.color_information, ColorInformation::Nclx(nclx))?;
                    }
                }
                Property::ColrRestrictedIcc(icc) => {
                    if !has_icc {
                        has_icc = true;
                        try_push(
                            &mut out.color_information,
                            ColorInformation::RestrictedIcc(try_copy_slice(icc)?),
                        )?;
                    }
                }
                Property::ColrUnrestrictedIcc(icc) => {
                    if !has_icc {
                        has_icc = true;
                        try_push(
                            &mut out.color_information,
                            ColorInformation::UnrestrictedIcc(try_copy_slice(icc)?),
                        )?;
                    }
                }
                Property::Irot(rot) => {
                    if out.irot.is_none() {
                        out.irot = Some(rot);
                    }
                    try_push(&mut out.transforms, Transform::Rotation(rot))?;
                }
                Property::Imir(mir) => {
                    if out.imir.is_none() {
                        out.imir = Some(mir);
                    }
                    try_push(&mut out.transforms, Transform::Mirror(mir))?;
                }
                Property::Clap(v) => {
                    if out.clap.is_none() {
                        out.clap = Some(v);
                    }
                }
                Property::Pasp(v) => {
                    if out.pasp.is_none() {
                        out.pasp = Some(v);
                    }
                }
                Property::AuxAlpha | Property::Ignored => {}
                Property::OversizedIcc => {
                    if assoc.essential {
                        return Err(AvifError::LimitExceeded(
                            "essential ICC profile exceeds metadata limit",
                        ));
                    }
                }
                Property::Unknown => {
                    if assoc.essential {
                        return Err(AvifError::Unsupported("unsupported essential item property"));
                    }
                }
            }
        } else if Some(assoc.item_id) == alpha_id {
            match prop {
                Property::Ispe(v) => {
                    if out.alpha_ispe.is_none() {
                        out.alpha_ispe = Some(v);
                    }
                }
                Property::OversizedIcc if assoc.essential => {
                    return Err(AvifError::LimitExceeded(
                        "essential ICC profile exceeds metadata limit",
                    ));
                }
                Property::Unknown if assoc.essential => {
                    return Err(AvifError::Unsupported("unsupported essential item property"));
                }
                _ => {}
            }
        }
    }

    Ok(out)
}

fn check_essential_properties(meta: &Meta<'_>, item_id: u32) -> Result<()> {
    for assoc in meta.associations() {
        if assoc.item_id == item_id && assoc.essential {
            match meta.property(assoc.property_index) {
                Some(Property::Unknown) => {
                    return Err(AvifError::Unsupported("unsupported essential item property"));
                }
                Some(Property::OversizedIcc) => {
                    return Err(AvifError::LimitExceeded(
                        "essential ICC profile exceeds metadata limit",
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

enum ImagePayload {
    Coded(Vec<u8>),
    Grid(GridImage),
}

struct ItemResolver<'a> {
    file_len: usize,
    meta: &'a Meta<'a>,
    mdats: &'a [Mdat<'a>],
    limits: &'a ParseLimits,
    allocated_item_bytes: usize,
}

impl<'a> ItemResolver<'a> {
    fn resolve_coded_or_grid(&mut self, item_id: u32) -> Result<ImagePayload> {
        match self.meta.item_info(item_id).map(|info| info.item_type) {
            None | Some(FourCc::AV01) => Ok(ImagePayload::Coded(self.resolve_image_item(item_id)?)),
            Some(FourCc::GRID) => Ok(ImagePayload::Grid(self.resolve_grid(item_id)?)),
            Some(_) => Err(AvifError::Unsupported("unsupported image item type")),
        }
    }

    fn resolve_image_item(&mut self, item_id: u32) -> Result<Vec<u8>> {
        let remaining = self.limits.max_item_bytes.saturating_sub(self.allocated_item_bytes);
        let data = self.resolve_payload(item_id, remaining)?;
        self.allocated_item_bytes = checked_add_usize(self.allocated_item_bytes, data.len())?;
        Ok(data)
    }

    fn resolve_grid(&mut self, item_id: u32) -> Result<GridImage> {
        let desc = self.resolve_payload(item_id, self.limits.max_metadata_bytes)?;
        let mut d = desc.as_slice();
        let version = read_u8(&mut d)?;
        if version != 0 {
            return Err(AvifError::Unsupported("unsupported grid descriptor version"));
        }
        let flags = read_u8(&mut d)?;
        if (flags & !1) != 0 {
            return Err(AvifError::InvalidBox("grid descriptor reserved flags must be zero"));
        }
        let rows = u16::from(read_u8(&mut d)?) + 1;
        let columns = u16::from(read_u8(&mut d)?) + 1;
        let (output_width, output_height) = if (flags & 1) == 0 {
            (u32::from(read_u16(&mut d)?), u32::from(read_u16(&mut d)?))
        } else {
            (read_u32(&mut d)?, read_u32(&mut d)?)
        };
        if !d.is_empty() {
            return Err(AvifError::InvalidBox("trailing bytes in grid descriptor"));
        }
        if output_width == 0 || output_height == 0 {
            return Err(AvifError::InvalidBox("grid output dimensions must be non-zero"));
        }

        let tile_count = usize::from(rows) * usize::from(columns);
        if tile_count > self.limits.max_grid_tiles {
            return Err(AvifError::LimitExceeded("grid tile count exceeds limit"));
        }

        let mut tile_ids: Vec<u32> = try_vec_with_capacity(tile_count)?;
        for r in self.meta.references() {
            if r.kind == FourCc::DIMG && r.from == item_id {
                if tile_ids.len() == tile_count {
                    return Err(AvifError::InvalidReference(
                        "grid has more dimg references than rows * columns",
                    ));
                }
                tile_ids.push(r.to);
            }
        }
        if tile_ids.len() != tile_count {
            return Err(AvifError::InvalidReference(
                "grid dimg reference count does not match rows * columns",
            ));
        }

        let mut tiles: Vec<Vec<u8>> = try_vec_with_capacity(tile_count)?;
        for tile_id in tile_ids {
            if let Some(info) = self.meta.item_info(tile_id) {
                if info.item_type != FourCc::AV01 {
                    return Err(AvifError::Unsupported("grid tile item must be 'av01'"));
                }
            }
            check_essential_properties(self.meta, tile_id)?;
            tiles.push(self.resolve_image_item(tile_id)?);
        }
        Ok(GridImage { rows, columns, output_width, output_height, tiles })
    }

    fn resolve_exif(&self, primary_id: u32) -> Result<Option<Vec<u8>>> {
        let exif_id = self.meta.references().iter().find_map(|r| {
            if r.kind == FourCc::CDSC && r.to == primary_id {
                if self.meta.item_info(r.from).is_some_and(|i| i.item_type == FourCc::EXIF) {
                    return Some(r.from);
                }
            }
            None
        });
        let Some(exif_id) = exif_id else {
            return Ok(None);
        };
        check_essential_properties(self.meta, exif_id)?;
        let raw = self.resolve_payload(exif_id, self.limits.max_metadata_bytes)?;
        let mut d = raw.as_slice();
        let tiff_offset = to_usize_u32(read_u32(&mut d)?)?;
        let tiff = d
            .get(tiff_offset..)
            .ok_or(AvifError::InvalidBox("Exif TIFF header offset exceeds item size"))?;
        Ok(Some(try_copy_slice(tiff)?))
    }

    fn resolve_payload(&self, item_id: u32, max_bytes: usize) -> Result<Vec<u8>> {
        if let Some(info) = self.meta.item_info(item_id) {
            if info.protection_index != 0 {
                return Err(AvifError::Unsupported("protected items are not supported"));
            }
        }
        let loc = self
            .meta
            .item_location(item_id)
            .ok_or(AvifError::InvalidLocation("missing iloc entry for item"))?;
        let extents = self.meta.item_extents(loc);
        if extents.is_empty() {
            return Err(AvifError::InvalidLocation("item has no iloc extents"));
        }

        let idat = match loc.method {
            ConstructionMethod::File => None,
            ConstructionMethod::Idat => Some(self.meta.idat.ok_or(AvifError::MissingBox("idat"))?),
            ConstructionMethod::Item => {
                return Err(AvifError::Unsupported(
                    "item-offset iloc construction method is not supported",
                ));
            }
        };

        let mut total = 0usize;
        for ext in extents {
            let slice = self.resolve_extent(idat, ext)?;
            total = checked_add_usize(total, slice.len())?;
            if total > max_bytes || total > self.file_len {
                return Err(AvifError::LimitExceeded("item payload exceeds configured limit"));
            }
        }

        let mut out = try_vec_with_capacity(total)?;
        for ext in extents {
            let slice = self.resolve_extent(idat, ext)?;
            out.extend_from_slice(slice);
        }
        Ok(out)
    }

    fn resolve_extent(&self, idat: Option<&'a [u8]>, ext: &ItemExtent) -> Result<&'a [u8]> {
        if let Some(buf) = idat {
            return slice_at_offset(buf, 0, ext)
                .unwrap_or(Err(AvifError::InvalidLocation("iloc extent outside idat")));
        }
        for mdat in self.mdats {
            if let Some(res) = slice_at_offset(mdat.data, mdat.offset, ext) {
                return res;
            }
        }
        Err(AvifError::InvalidLocation("iloc extent is not inside an mdat box"))
    }
}

fn slice_at_offset<'a>(buf: &'a [u8], base: u64, ext: &ItemExtent) -> Option<Result<&'a [u8]>> {
    let rel_u64 = ext.offset.checked_sub(base)?;
    let Ok(rel) = usize::try_from(rel_u64) else {
        return None;
    };
    if rel >= buf.len() {
        return None;
    }
    match ext.length {
        None => Some(Ok(&buf[rel..])),
        Some(len_u64) => {
            let Ok(len) = usize::try_from(len_u64) else {
                return Some(Err(AvifError::InvalidLocation("extent length exceeds container")));
            };
            let Some(end) = rel.checked_add(len).filter(|&end| end <= buf.len()) else {
                return Some(Err(AvifError::InvalidLocation("extent crosses container boundary")));
            };
            Some(Ok(&buf[rel..end]))
        }
    }
}
