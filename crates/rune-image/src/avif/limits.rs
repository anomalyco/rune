//! Pre-decode ISO-BMFF and AV1 header validation so oversized or malformed AVIF inputs fail
//! before the native decoder or the browser allocates raster buffers.

mod av1;

use std::borrow::Cow;

use crate::header::{be_u32, be_u64, bytes_at};
use crate::{ImageError, ImageLimits};

pub(super) const ALPHA_AUX_URN: &[u8] = b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha";

#[cold]
#[inline(never)]
pub(super) fn too_large() -> ImageError { ImageError("AVIF is too large".into()) }

#[cold]
#[inline(never)]
fn invalid(msg: &str) -> ImageError { ImageError(format!("AVIF: {msg}")) }

fn check_dimensions(w: u32, h: u32, bytes_per_pixel: u64, limits: ImageLimits) -> Result<(), ImageError> {
    if !limits.fits(w, h, bytes_per_pixel) { return Err(too_large()); }
    Ok(())
}

#[cfg(test)]
pub(super) fn check(bytes: &[u8]) -> Result<(), ImageError> { check_with(bytes, ImageLimits::new()) }

#[cfg(test)]
pub(super) fn check_with(bytes: &[u8], limits: ImageLimits) -> Result<(), ImageError> { inspect_with_dims(bytes, limits).map(|_| ()) }

pub(super) fn dimensions_with(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    inspect_with_dims(bytes, limits).map(|(_, dims)| dims)
}

#[cfg(test)]
pub(super) fn inspect(bytes: &[u8]) -> Result<Option<&[u8]>, ImageError> { inspect_with(bytes, ImageLimits::new()) }

#[cfg_attr(not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))), allow(dead_code))]
pub(super) fn inspect_with(bytes: &[u8], limits: ImageLimits) -> Result<Option<&[u8]>, ImageError> {
    inspect_with_dims(bytes, limits).map(|(icc, _)| icc)
}

fn inspect_with_dims(bytes: &[u8], limits: ImageLimits) -> Result<(Option<&[u8]>, (u32, u32)), ImageError> {
    let mut top = BoxIter::new(bytes, 0);
    let first = top.next_box()?.ok_or_else(|| invalid("empty file"))?;
    if first.kind != *b"ftyp" { return Err(invalid("ftyp box must occur first")); }
    let brand = first.data.get(..4).ok_or_else(|| invalid("truncated ftyp"))?;
    let has_compat_avis = first
        .data
        .get(8..)
        .is_some_and(|c| c.as_chunks::<4>().0.iter().any(|b| b == b"avis"));
    if brand == b"avis" || has_compat_avis { return Err(invalid("animated AVIF is not supported")); }
    if brand != b"avif" { return Err(invalid("ftyp major brand must be avif")); }

    let mut meta = None;
    let mut mdats = Vec::new();
    while let Some(b) = top.next_box()? {
        match &b.kind {
            b"meta" => {
                if meta.is_some() { return Err(invalid("duplicate meta box")); }
                meta = Some(parse_meta(b.data)?);
            }
            b"mdat" if !b.data.is_empty() => mdats.push(Mdat { offset: b.file_offset, data: b.data }),
            _ => {}
        }
    }
    let meta = meta.ok_or_else(|| invalid("missing meta box"))?;
    let primary_id = meta.primary_item_id.ok_or_else(|| invalid("missing pitm box"))?;
    let alpha_id = meta.auxl_refs.iter()
        .filter(|&&(_, to)| to == primary_id)
        .map(|&(from, _)| from)
        .find(|&id| meta.has_alpha_aux(id));

    let mut icc = None;
    let mut primary_dims: Option<(u32, u32)> = None;
    for &(item_id, prop_idx) in &meta.associations {
        if item_id != primary_id && Some(item_id) != alpha_id { continue; }
        match meta.properties.get(prop_idx) {
            Some(&Property::Ispe(w, h)) => {
                check_dimensions(w, h, 4, limits)?;
                if item_id == primary_id {
                    primary_dims = Some((w, h));
                }
            }
            Some(&Property::ColrIcc(p)) if item_id == primary_id && icc.is_none() => icc = Some(p),
            _ => {}
        }
    }

    let iloc = meta.iloc.ok_or_else(|| invalid("missing iloc box"))?;
    let (primary_extents, alpha_extents) = parse_iloc(iloc, primary_id, alpha_id)?;
    let primary = resolve_extents(&primary_extents, &mdats, bytes.len())?;
    let alpha = (!alpha_extents.is_empty())
        .then(|| resolve_extents(&alpha_extents, &mdats, bytes.len())).transpose()?;

    av1::check_bitstream(&primary, false, alpha.is_some(), limits)?;
    if let Some(alpha) = &alpha {
        av1::check_bitstream(alpha, true, false, limits)?;
    }
    let dims = primary_dims.unwrap_or_else(|| {
        let side = (limits.effective_max_pixels() as f64).sqrt().floor().max(1.0) as u32;
        let s = side.min(limits.max_side()).max(1);
        (s, s)
    });
    Ok((icc, dims))
}

struct BmffBox<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    file_offset: u64,
}

struct BoxIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    base: u64,
}

impl<'a> BoxIter<'a> {
    fn new(bytes: &'a [u8], base: u64) -> Self { Self { bytes, pos: 0, base } }

    fn next_box(&mut self) -> Result<Option<BmffBox<'a>>, ImageError> {
        if self.pos == self.bytes.len() { return Ok(None); }
        let truncated = || invalid("truncated box header");
        let header = self.bytes.get(self.pos..self.pos + 8).ok_or_else(truncated)?;
        let size32 = be_u32(header, 0).ok_or_else(truncated)?;
        let kind: [u8; 4] = bytes_at(header, 4).ok_or_else(truncated)?;
        let (size64, mut hdr) = match size32 {
            0 => return Err(invalid("unknown sized box")),
            1 => {
                let wide = self.bytes.get(self.pos + 8..self.pos + 16).ok_or_else(|| invalid("truncated wide box"))?;
                let s = be_u64(wide, 0).ok_or_else(|| invalid("truncated wide box"))?;
                if s < 16 { return Err(invalid("malformed wide box size")); }
                (s, 16usize)
            }
            s if s < 8 => return Err(invalid("malformed box size")),
            s => (u64::from(s), 8usize),
        };
        let size = usize::try_from(size64).map_err(|_| invalid("box size exceeds input"))?;
        let end = self.pos.checked_add(size).filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| invalid("box extends past input"))?;
        if kind == *b"uuid" && size >= hdr + 16 { hdr += 16; }
        let file_offset = self.base + (self.pos + hdr) as u64;
        let data = &self.bytes[self.pos + hdr..end];
        self.pos = end;
        Ok(Some(BmffBox { kind, data, file_offset }))
    }
}

fn split_fullbox(data: &[u8]) -> Result<(u8, u32, &[u8]), ImageError> {
    if data.len() < 4 { return Err(invalid("truncated full box")); }
    let flags = (u32::from(data[1]) << 16) | (u32::from(data[2]) << 8) | u32::from(data[3]);
    Ok((data[0], flags, &data[4..]))
}

enum Property<'a> {
    Ispe(u32, u32),
    AlphaAux,
    ColrIcc(&'a [u8]),
    Other,
}

struct Meta<'a> {
    primary_item_id: Option<u32>,
    iloc: Option<&'a [u8]>,
    auxl_refs: Vec<(u32, u32)>,
    properties: Vec<Property<'a>>,
    associations: Vec<(u32, usize)>,
}

impl Meta<'_> {
    fn has_alpha_aux(&self, item_id: u32) -> bool {
        self.associations.iter().any(|&(id, prop_idx)| {
            id == item_id && matches!(self.properties.get(prop_idx), Some(Property::AlphaAux))
        })
    }
}

fn parse_meta(data: &[u8]) -> Result<Meta<'_>, ImageError> {
    let (version, flags, rest) = split_fullbox(data)?;
    if version != 0 || flags != 0 { return Err(invalid("unsupported meta header")); }
    let mut meta = Meta {
        primary_item_id: None,
        iloc: None,
        auxl_refs: Vec::new(),
        properties: Vec::new(),
        associations: Vec::new(),
    };
    let mut iter = BoxIter::new(rest, 0);
    while let Some(b) = iter.next_box()? {
        match &b.kind {
            b"pitm" => {
                if meta.primary_item_id.is_some() { return Err(invalid("duplicate pitm box")); }
                let (v, f, d) = split_fullbox(b.data)?;
                if f != 0 { return Err(invalid("unexpected pitm flags")); }
                let id = match v {
                    0 => u32::from(read_u16(&mut &*d)?),
                    1 => read_u32(&mut &*d)?,
                    _ => return Err(invalid("unsupported pitm version")),
                };
                meta.primary_item_id = Some(id);
            }
            b"iinf" => {
                let (v, f, mut d) = split_fullbox(b.data)?;
                if f != 0 { return Err(invalid("unexpected iinf flags")); }
                let count = match v {
                    0 => usize::from(read_u16(&mut d)?),
                    1 => usize::try_from(read_u32(&mut d)?).map_err(|_| invalid("iinf count overflow"))?,
                    _ => return Err(invalid("unsupported iinf version")),
                };
                // Each infe v2/v3 entry is at least 20 bytes; reject inflated counts before parsing child entries.
                if count > d.len() / 12 { return Err(invalid("iinf entry count exceeds box size")); }
            }
            b"iloc" => {
                if meta.iloc.is_some() { return Err(invalid("duplicate iloc box")); }
                meta.iloc = Some(b.data);
            }
            b"iref" => parse_iref(b.data, &mut meta.auxl_refs)?,
            b"iprp" => parse_iprp(b.data, &mut meta.properties, &mut meta.associations)?,
            _ => {}
        }
    }
    Ok(meta)
}

fn parse_iref(data: &[u8], auxl_refs: &mut Vec<(u32, u32)>) -> Result<(), ImageError> {
    let (version, flags, rest) = split_fullbox(data)?;
    if version > 1 || flags != 0 { return Err(invalid("unsupported iref header")); }
    let mut iter = BoxIter::new(rest, 0);
    while let Some(b) = iter.next_box()? {
        let mut d = b.data;
        let from = if version == 0 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
        let count = read_u16(&mut d)?;
        for _ in 0..count {
            let to = if version == 0 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
            if from == to { return Err(invalid("self-referential iref")); }
            if &b.kind == b"auxl" { auxl_refs.push((from, to)); }
        }
    }
    Ok(())
}

fn parse_iprp<'a>(data: &'a [u8], properties: &mut Vec<Property<'a>>, associations: &mut Vec<(u32, usize)>) -> Result<(), ImageError> {
    let mut iter = BoxIter::new(data, 0);
    while let Some(b) = iter.next_box()? {
        match &b.kind {
            b"ipco" => {
                properties.clear();
                let mut props = BoxIter::new(b.data, 0);
                while let Some(p) = props.next_box()? {
                    let prop = match &p.kind {
                        b"ispe" => {
                            let (v, f, mut d) = split_fullbox(p.data)?;
                            if v != 0 || f != 0 { return Err(invalid("unsupported ispe header")); }
                            let w = read_u32(&mut d)?;
                            let h = read_u32(&mut d)?;
                            Property::Ispe(w, h)
                        }
                        b"auxC" => {
                            let (v, f, d) = split_fullbox(p.data)?;
                            if v != 0 || f != 0 { return Err(invalid("unsupported auxC header")); }
                            let urn = d.split(|&b| b == 0).next().unwrap_or(d);
                            if urn == ALPHA_AUX_URN { Property::AlphaAux } else { Property::Other }
                        }
                        b"colr" => p.data.split_at_checked(4)
                            .filter(|(t, d)| matches!(*t, b"prof" | b"rICC") && !d.is_empty())
                            .map_or(Property::Other, |(_, d)| Property::ColrIcc(d)),
                        _ => Property::Other,
                    };
                    properties.push(prop);
                }
            }
            b"ipma" => {
                let (v, f, mut d) = split_fullbox(b.data)?;
                let entry_count = read_u32(&mut d)?;
                let min_entry = if v == 0 { 3usize } else { 5 };
                if usize::try_from(entry_count).ok().is_none_or(|n| n > d.len() / min_entry) {
                    return Err(invalid("ipma entry count exceeds box size"));
                }
                for _ in 0..entry_count {
                    let item_id = if v == 0 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
                    let assoc_count = read_u8(&mut d)?;
                    for _ in 0..assoc_count {
                        let prop_index = if f & 1 != 0 {
                            read_u16(&mut d)? & 0x7fff
                        } else {
                            u16::from(read_u8(&mut d)? & 0x7f)
                        };
                        if prop_index != 0 {
                            associations.push((item_id, usize::from(prop_index - 1)));
                        }
                    }
                }
            }
            _ => return Err(invalid("unexpected iprp child")),
        }
    }
    Ok(())
}

struct Extent {
    start: u64,
    len: Option<u64>,
}

fn parse_iloc(data: &[u8], primary_id: u32, alpha_id: Option<u32>) -> Result<(Vec<Extent>, Vec<Extent>), ImageError> {
    let (v, f, mut d) = split_fullbox(data)?;
    if v > 2 || f != 0 { return Err(invalid("unsupported iloc header")); }
    let b0 = read_u8(&mut d)?;
    let b1 = read_u8(&mut d)?;
    let offset_size = field_size(b0 >> 4)?;
    let length_size = field_size(b0 & 0x0f)?;
    let base_offset_size = field_size(b1 >> 4)?;
    let index_size = if v == 0 { 0 } else { field_size(b1 & 0x0f)? };
    let item_count = if v < 2 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
    let min_item = match v { 0 => 6usize, 1 => 8, _ => 10 };
    if usize::try_from(item_count).ok().is_none_or(|n| n > d.len() / min_item) {
        return Err(invalid("iloc item count exceeds box size"));
    }

    let mut primary = Vec::new();
    let mut alpha = Vec::new();
    for _ in 0..item_count {
        let item_id = if v < 2 { u32::from(read_u16(&mut d)?) } else { read_u32(&mut d)? };
        let method = if v == 0 { 0 } else { read_u16(&mut d)? & 0x0f };
        let data_ref = read_u16(&mut d)?;
        if data_ref != 0 { return Err(invalid("external iloc references are not supported")); }
        let base_offset = read_var_u64(&mut d, base_offset_size)?;
        let extent_count = read_u16(&mut d)?;
        if extent_count == 0 { return Err(invalid("iloc item has zero extents")); }
        let mut target = if item_id == primary_id {
            Some(&mut primary)
        } else if Some(item_id) == alpha_id {
            Some(&mut alpha)
        } else {
            None
        };
        if target.is_some() && method != 0 {
            return Err(invalid("unsupported iloc construction method"));
        }
        let extent_bytes = usize::from(index_size) + usize::from(offset_size) + usize::from(length_size);
        if extent_bytes == 0 && extent_count > 1 {
            return Err(too_large());
        }
        if extent_bytes > 0 && usize::from(extent_count) > d.len() / extent_bytes {
            return Err(invalid("iloc extent count exceeds box size"));
        }
        for _ in 0..extent_count {
            let _ = read_var_u64(&mut d, index_size)?;
            let offset = read_var_u64(&mut d, offset_size)?;
            let length = read_var_u64(&mut d, length_size)?;
            let start = base_offset.checked_add(offset).ok_or_else(|| invalid("iloc offset overflow"))?;
            if length != 0 {
                start.checked_add(length).ok_or_else(|| invalid("iloc end overflow"))?;
            }
            if let Some(out) = &mut target {
                out.push(Extent { start, len: (length != 0).then_some(length) });
            }
        }
    }
    if !d.is_empty() { return Err(invalid("trailing bytes in iloc")); }
    Ok((primary, alpha))
}

fn field_size(n: u8) -> Result<u8, ImageError> {
    match n {
        0 | 4 | 8 => Ok(n),
        _ => Err(invalid("invalid iloc field size")),
    }
}

struct Mdat<'a> {
    offset: u64,
    data: &'a [u8],
}

fn resolve_extents<'a>(extents: &[Extent], mdats: &[Mdat<'a>], max_len: usize) -> Result<Cow<'a, [u8]>, ImageError> {
    if extents.is_empty() { return Err(invalid("item has no iloc extents")); }
    let slice_of = |ext: &Extent| -> Result<&'a [u8], ImageError> {
        for m in mdats {
            let Some(rel) = ext.start.checked_sub(m.offset) else { continue };
            let Ok(rel) = usize::try_from(rel) else { continue };
            if rel >= m.data.len() { continue; }
            return match ext.len {
                None => Ok(&m.data[rel..]),
                Some(len) => {
                    let len = usize::try_from(len).map_err(|_| invalid("extent exceeds mdat"))?;
                    let end = rel.checked_add(len).filter(|&end| end <= m.data.len())
                        .ok_or_else(|| invalid("extent crosses mdat boundary"))?;
                    Ok(&m.data[rel..end])
                }
            };
        }
        Err(invalid("iloc extent is not in mdat"))
    };
    if extents.len() == 1 {
        return Ok(Cow::Borrowed(slice_of(&extents[0])?));
    }
    // Validate every extent and the joined length first, in the same order as the copy, so the
    // output is allocated once at its exact size instead of doubling per extent.
    let mut total = 0usize;
    for ext in extents {
        total = total.saturating_add(slice_of(ext)?.len());
        if total > max_len {
            return Err(too_large());
        }
    }
    let mut out = Vec::with_capacity(total);
    for ext in extents {
        out.extend_from_slice(slice_of(ext)?);
    }
    Ok(Cow::Owned(out))
}

fn read_u8(data: &mut &[u8]) -> Result<u8, ImageError> {
    let (&b, rest) = data.split_first().ok_or_else(|| invalid("unexpected EOF"))?;
    *data = rest;
    Ok(b)
}

fn read_u16(data: &mut &[u8]) -> Result<u16, ImageError> {
    let (head, rest) = data.split_at_checked(2).ok_or_else(|| invalid("unexpected EOF"))?;
    *data = rest;
    let [a, b] = head else { return Err(invalid("unexpected EOF")) };
    Ok(u16::from_be_bytes([*a, *b]))
}

fn read_u32(data: &mut &[u8]) -> Result<u32, ImageError> {
    let (head, rest) = data.split_at_checked(4).ok_or_else(|| invalid("unexpected EOF"))?;
    *data = rest;
    let [a, b, c, d] = head else { return Err(invalid("unexpected EOF")) };
    Ok(u32::from_be_bytes([*a, *b, *c, *d]))
}

fn read_var_u64(data: &mut &[u8], bytes: u8) -> Result<u64, ImageError> {
    match bytes {
        0 => Ok(0),
        4 => Ok(u64::from(read_u32(data)?)),
        8 => {
            let (head, rest) = data.split_at_checked(8).ok_or_else(|| invalid("unexpected EOF"))?;
            *data = rest;
            let raw: [u8; 8] = bytes_at(head, 0).ok_or_else(|| invalid("unexpected EOF"))?;
            Ok(u64::from_be_bytes(raw))
        }
        _ => Err(invalid("invalid iloc field size")),
    }
}
