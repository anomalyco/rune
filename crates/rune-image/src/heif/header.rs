//! Pure-Rust bounded ISO-BMFF `meta` header parser for HEIF/HEIC still images.
//!
//! Compiles on every target and Cargo feature combination so both `probe_raster` /
//! `probe_raster_with_format` and pre-`dlopen` budget enforcement in `heif::codec` validate
//! primary-item `ispe` dimensions, `irot`/`imir` orientation transforms, and `clap` clean-aperture
//! presence under strict O(1) scan budgets without loading `libheif`.
#![forbid(unsafe_code)]

use crate::ImageLimits;
use crate::avif::orientation::AvifOrientation;

use super::{HeifError, checked_rgba_bytes_with, is_heif};

/// Maximum ISO-BMFF container nesting depth inspected while parsing HEIF headers.
pub(super) const MAX_BOX_DEPTH: usize = 8;
/// Maximum total ISO-BMFF boxes visited during a single HEIF header scan.
pub(super) const MAX_BOXES: usize = 4_096;
/// Maximum `ipco` item properties collected during a single HEIF header scan.
pub(super) const MAX_PROPERTIES: usize = 4_096;
/// Maximum `ipma` entries and property associations visited during a single HEIF header scan.
pub(super) const MAX_ASSOCIATIONS: usize = 4_096;

struct ScanBudget {
    boxes_left: usize,
    assocs_left: usize,
}

struct RawBox<'a> {
    kind: [u8; 4],
    payload: &'a [u8],
}

#[derive(Clone, Copy)]
enum Property {
    Ispe(u32, u32),
    Irot(u8),
    Imir(u8),
    Clap,
    Other,
}

struct MetaSummary {
    primary_ispe: Option<(u32, u32)>,
    associated_ispes: Vec<(bool, u32, u32)>,
    orientation: AvifOrientation,
    has_clap: bool,
}

/// Parses a HEIF/HEIC container's `meta` box (`pitm` + `iprp`/`ipco`/`ipma`) and validates the
/// primary item's `ispe` dimensions — plus any larger associated `ispe` in `ipma` — against
/// `limits`, returning the primary coded `(width, height)`.
///
/// Rejects non-HEIF inputs, malformed/truncated boxes, missing `meta`/`pitm`/`ispe`, zero
/// dimensions, and inputs exceeding the box/property/association scan budgets with
/// [`HeifError::InvalidInput`], and rejects dimensions exceeding `limits` with
/// [`HeifError::OverBudget`].
pub(super) fn parse_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), HeifError> {
    let summary = parse_meta_summary(bytes)?;
    let (pw, ph) = summary
        .primary_ispe
        .ok_or_else(|| HeifError::InvalidInput("missing primary item ispe property".into()))?;
    checked_rgba_bytes_with(pw, ph, limits)?;

    let primary_pixels = u64::from(pw) * u64::from(ph);
    for &(is_primary, w, h) in &summary.associated_ispes {
        if is_primary
            || w > pw
            || h > ph
            || u64::from(w) * u64::from(h) > primary_pixels
        {
            checked_rgba_bytes_with(w, h, limits)?;
        }
    }

    Ok((pw, ph))
}

/// Returns upright display `[width, height]` for a validated HEIF/HEIC container from its primary
/// item's `irot`/`imir` transforms, or `None` when a `clap` clean-aperture crop is associated with
/// the primary item or the container metadata is malformed.
pub(super) fn upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    let summary = parse_meta_summary(bytes).ok()?;
    summary.primary_ispe?;
    if summary.has_clap {
        None
    } else {
        Some(summary.orientation.upright_dimensions(w, h))
    }
}

#[cfg(test)]
pub(super) fn parse_at_depth_for_test(bytes: &[u8], depth: usize) -> Result<(), HeifError> {
    if !is_heif(bytes) {
        return Err(HeifError::InvalidInput("not a HEIF/HEIC container".into()));
    }
    let mut budget = ScanBudget {
        boxes_left: MAX_BOXES,
        assocs_left: MAX_ASSOCIATIONS,
    };
    parse_top_level(bytes, depth, &mut budget).map(|_| ())
}

fn parse_meta_summary(bytes: &[u8]) -> Result<MetaSummary, HeifError> {
    if !is_heif(bytes) {
        return Err(HeifError::InvalidInput("not a HEIF/HEIC container".into()));
    }
    let mut budget = ScanBudget {
        boxes_left: MAX_BOXES,
        assocs_left: MAX_ASSOCIATIONS,
    };
    parse_top_level(bytes, 0, &mut budget)
}

fn parse_top_level(
    bytes: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
) -> Result<MetaSummary, HeifError> {
    if depth >= MAX_BOX_DEPTH {
        return Err(HeifError::InvalidInput("HEIF box depth limit exceeded".into()));
    }
    let mut pos = 0usize;
    let mut parsed: Option<MetaSummary> = None;
    while let Some(b) = next_box(bytes, &mut pos, budget)? {
        if &b.kind == b"meta" {
            if parsed.is_some() {
                return Err(HeifError::InvalidInput("duplicate meta box".into()));
            }
            parsed = Some(parse_meta(b.payload, depth + 1, budget)?);
        }
    }
    parsed.ok_or_else(|| HeifError::InvalidInput("missing meta box".into()))
}

fn parse_meta(
    data: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
) -> Result<MetaSummary, HeifError> {
    if depth >= MAX_BOX_DEPTH {
        return Err(HeifError::InvalidInput("HEIF box depth limit exceeded".into()));
    }
    let (version, flags, rest) = split_fullbox(data)?;
    if version != 0 || flags != 0 {
        return Err(HeifError::InvalidInput("unsupported meta box header".into()));
    }

    let mut primary_item_id: Option<u32> = None;
    let mut saw_iprp = false;
    let mut properties: Vec<Property> = Vec::new();
    let mut associations: Vec<(u32, usize)> = Vec::new();
    let mut pos = 0usize;

    while let Some(b) = next_box(rest, &mut pos, budget)? {
        match &b.kind {
            b"pitm" => {
                if primary_item_id.is_some() {
                    return Err(HeifError::InvalidInput("duplicate pitm box".into()));
                }
                let (v, f, mut d) = split_fullbox(b.payload)?;
                if f != 0 {
                    return Err(HeifError::InvalidInput("unsupported pitm box flags".into()));
                }
                let id = match v {
                    0 => u32::from(read_u16(&mut d)?),
                    1 => read_u32(&mut d)?,
                    _ => {
                        return Err(HeifError::InvalidInput("unsupported pitm version".into()));
                    }
                };
                primary_item_id = Some(id);
            }
            b"iprp" => {
                if saw_iprp {
                    return Err(HeifError::InvalidInput("duplicate iprp box".into()));
                }
                saw_iprp = true;
                parse_iprp(b.payload, depth + 1, budget, &mut properties, &mut associations)?;
            }
            _ => {}
        }
    }

    let primary_id =
        primary_item_id.ok_or_else(|| HeifError::InvalidInput("missing pitm box".into()))?;
    let mut primary_ispe: Option<(u32, u32)> = None;
    let mut associated_ispes: Vec<(bool, u32, u32)> = Vec::new();
    let mut orientation = AvifOrientation::IDENTITY;
    let mut has_clap = false;

    for &(item_id, prop_idx) in &associations {
        let Some(&prop) = properties.get(prop_idx) else {
            return Err(HeifError::InvalidInput("ipma property index out of range".into()));
        };
        let is_primary = item_id == primary_id;
        match prop {
            Property::Ispe(w, h) => {
                associated_ispes.push((is_primary, w, h));
                if is_primary {
                    primary_ispe = Some(match primary_ispe {
                        Some((pw, ph))
                            if u64::from(pw) * u64::from(ph) >= u64::from(w) * u64::from(h) =>
                        {
                            (pw, ph)
                        }
                        _ => (w, h),
                    });
                }
            }
            Property::Irot(angle) if is_primary => orientation.apply_irot(angle),
            Property::Imir(axis) if is_primary => orientation.apply_imir(axis),
            Property::Clap if is_primary => has_clap = true,
            _ => {}
        }
    }

    Ok(MetaSummary {
        primary_ispe,
        associated_ispes,
        orientation,
        has_clap,
    })
}

fn parse_iprp(
    data: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
    properties: &mut Vec<Property>,
    associations: &mut Vec<(u32, usize)>,
) -> Result<(), HeifError> {
    if depth >= MAX_BOX_DEPTH {
        return Err(HeifError::InvalidInput("HEIF box depth limit exceeded".into()));
    }
    let mut saw_ipco = false;
    let mut pos = 0usize;
    while let Some(b) = next_box(data, &mut pos, budget)? {
        match &b.kind {
            b"ipco" => {
                if saw_ipco {
                    return Err(HeifError::InvalidInput("duplicate ipco box".into()));
                }
                saw_ipco = true;
                parse_ipco(b.payload, depth + 1, budget, properties)?;
            }
            b"ipma" => parse_ipma(b.payload, budget, associations)?,
            b"free" | b"skip" => {}
            _ => {
                return Err(HeifError::InvalidInput("unexpected box inside iprp".into()));
            }
        }
    }
    Ok(())
}

fn parse_ipco(
    data: &[u8],
    depth: usize,
    budget: &mut ScanBudget,
    properties: &mut Vec<Property>,
) -> Result<(), HeifError> {
    if depth >= MAX_BOX_DEPTH {
        return Err(HeifError::InvalidInput("HEIF box depth limit exceeded".into()));
    }
    let mut pos = 0usize;
    while let Some(p) = next_box(data, &mut pos, budget)? {
        if properties.len() >= MAX_PROPERTIES {
            return Err(HeifError::InvalidInput("ipco property count limit exceeded".into()));
        }
        let prop = match &p.kind {
            b"ispe" => {
                let (v, f, mut d) = split_fullbox(p.payload)?;
                if v != 0 || f != 0 {
                    return Err(HeifError::InvalidInput("unsupported ispe box header".into()));
                }
                let w = read_u32(&mut d)?;
                let h = read_u32(&mut d)?;
                Property::Ispe(w, h)
            }
            b"irot" => {
                let &[byte] = p.payload else {
                    return Err(HeifError::InvalidInput("invalid irot property length".into()));
                };
                Property::Irot(byte & 0x03)
            }
            b"imir" => {
                let &[byte] = p.payload else {
                    return Err(HeifError::InvalidInput("invalid imir property length".into()));
                };
                Property::Imir(byte & 0x01)
            }
            b"clap" => {
                validate_clap(p.payload)?;
                Property::Clap
            }
            _ => Property::Other,
        };
        properties.push(prop);
    }
    Ok(())
}

fn validate_clap(payload: &[u8]) -> Result<(), HeifError> {
    if payload.len() != 32 {
        return Err(HeifError::InvalidInput("invalid clap property length".into()));
    }
    let mut d = payload;
    for _ in 0..4 {
        let _num = read_u32(&mut d)?;
        let den = read_u32(&mut d)?;
        if den == 0 {
            return Err(HeifError::InvalidInput("clap property has zero denominator".into()));
        }
    }
    Ok(())
}

fn parse_ipma(
    data: &[u8],
    budget: &mut ScanBudget,
    associations: &mut Vec<(u32, usize)>,
) -> Result<(), HeifError> {
    let (version, flags, mut d) = split_fullbox(data)?;
    if version > 1 {
        return Err(HeifError::InvalidInput("unsupported ipma version".into()));
    }
    if flags & !1 != 0 {
        return Err(HeifError::InvalidInput("unsupported ipma flags".into()));
    }
    let entry_count = usize::try_from(read_u32(&mut d)?)
        .map_err(|_| HeifError::InvalidInput("ipma entry count overflow".into()))?;
    let min_entry = if version == 0 { 3usize } else { 5usize };
    if entry_count > d.len() / min_entry || entry_count > budget.assocs_left {
        return Err(HeifError::InvalidInput("ipma entry count exceeds scan budget".into()));
    }
    let assoc_bytes = if (flags & 1) != 0 { 2usize } else { 1usize };

    for _ in 0..entry_count {
        if budget.assocs_left == 0 {
            return Err(HeifError::InvalidInput("ipma association budget exceeded".into()));
        }
        budget.assocs_left -= 1;
        let item_id = if version == 0 {
            u32::from(read_u16(&mut d)?)
        } else {
            read_u32(&mut d)?
        };
        let assoc_count = usize::from(read_u8(&mut d)?);
        if assoc_count > d.len() / assoc_bytes || assoc_count > budget.assocs_left {
            return Err(HeifError::InvalidInput(
                "ipma association count exceeds scan budget".into(),
            ));
        }
        for _ in 0..assoc_count {
            budget.assocs_left -= 1;
            let prop_index = if (flags & 1) != 0 {
                read_u16(&mut d)? & 0x7fff
            } else {
                u16::from(read_u8(&mut d)? & 0x7f)
            };
            if prop_index == 0 {
                return Err(HeifError::InvalidInput("ipma property index 0 is invalid".into()));
            }
            associations.push((item_id, usize::from(prop_index - 1)));
        }
    }
    Ok(())
}

fn next_box<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    budget: &mut ScanBudget,
) -> Result<Option<RawBox<'a>>, HeifError> {
    if *pos == bytes.len() {
        return Ok(None);
    }
    if *pos > bytes.len() {
        return Err(HeifError::InvalidInput("box cursor out of bounds".into()));
    }
    if budget.boxes_left == 0 {
        return Err(HeifError::InvalidInput("HEIF box count limit exceeded".into()));
    }
    budget.boxes_left -= 1;

    let truncated = || HeifError::InvalidInput("truncated ISO-BMFF box".into());
    let hdr_end = pos.checked_add(8).ok_or_else(truncated)?;
    let header = bytes.get(*pos..hdr_end).ok_or_else(truncated)?;
    let size_bytes: [u8; 4] = header.get(..4).ok_or_else(truncated)?.try_into().map_err(|_| truncated())?;
    let kind: [u8; 4] = header.get(4..8).ok_or_else(truncated)?.try_into().map_err(|_| truncated())?;
    let size32 = u32::from_be_bytes(size_bytes);

    let (mut payload_start, end) = match size32 {
        0 => (hdr_end, bytes.len()),
        1 => {
            let wide_end = pos.checked_add(16).ok_or_else(truncated)?;
            let wide: [u8; 8] = bytes
                .get(hdr_end..wide_end)
                .ok_or_else(truncated)?
                .try_into()
                .map_err(|_| truncated())?;
            let size64 = u64::from_be_bytes(wide);
            if size64 < 16 {
                return Err(HeifError::InvalidInput("malformed wide ISO-BMFF box size".into()));
            }
            let size = usize::try_from(size64).map_err(|_| truncated())?;
            let end = pos.checked_add(size).filter(|&e| e <= bytes.len()).ok_or_else(truncated)?;
            (wide_end, end)
        }
        2..=7 => {
            return Err(HeifError::InvalidInput("malformed ISO-BMFF box size".into()));
        }
        s => {
            let size = usize::try_from(s).map_err(|_| truncated())?;
            let end = pos.checked_add(size).filter(|&e| e <= bytes.len()).ok_or_else(truncated)?;
            (hdr_end, end)
        }
    };

    if kind == *b"uuid" {
        payload_start = payload_start.checked_add(16).filter(|&p| p <= end).ok_or_else(truncated)?;
    }
    let payload = bytes.get(payload_start..end).ok_or_else(truncated)?;
    *pos = end;
    Ok(Some(RawBox { kind, payload }))
}

fn split_fullbox(data: &[u8]) -> Result<(u8, u32, &[u8]), HeifError> {
    let truncated = || HeifError::InvalidInput("truncated ISO-BMFF full box".into());
    let (head, rest) = data.split_at_checked(4).ok_or_else(truncated)?;
    let bytes: [u8; 4] = head.try_into().map_err(|_| truncated())?;
    let flags = (u32::from(bytes[1]) << 16) | (u32::from(bytes[2]) << 8) | u32::from(bytes[3]);
    Ok((bytes[0], flags, rest))
}

fn read_u8(data: &mut &[u8]) -> Result<u8, HeifError> {
    let (&b, rest) = data
        .split_first()
        .ok_or_else(|| HeifError::InvalidInput("truncated ISO-BMFF field".into()))?;
    *data = rest;
    Ok(b)
}

fn read_u16(data: &mut &[u8]) -> Result<u16, HeifError> {
    let truncated = || HeifError::InvalidInput("truncated ISO-BMFF field".into());
    let (head, rest) = data.split_at_checked(2).ok_or_else(truncated)?;
    let bytes: [u8; 2] = head.try_into().map_err(|_| truncated())?;
    *data = rest;
    Ok(u16::from_be_bytes(bytes))
}

fn read_u32(data: &mut &[u8]) -> Result<u32, HeifError> {
    let truncated = || HeifError::InvalidInput("truncated ISO-BMFF field".into());
    let (head, rest) = data.split_at_checked(4).ok_or_else(truncated)?;
    let bytes: [u8; 4] = head.try_into().map_err(|_| truncated())?;
    *data = rest;
    Ok(u32::from_be_bytes(bytes))
}
