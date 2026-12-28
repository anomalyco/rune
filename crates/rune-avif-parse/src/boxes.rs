//! ISOBMFF box framing, `FourCc`, `FileType`, top-level dispatch, and binary readers.

mod meta;

use alloc::vec::Vec;
use core::fmt;

use crate::error::AvifError;
use crate::error::BoxBudget;
use crate::error::ParseLimits;
use crate::error::Result;
use crate::error::checked_add_u64;
use crate::error::checked_add_usize;
use crate::error::to_u64;
use crate::error::to_usize;
use crate::error::to_usize_u32;
use crate::error::try_push;
use crate::error::try_vec_with_capacity;

pub(crate) use meta::ConstructionMethod;
pub(crate) use meta::ItemExtent;
pub(crate) use meta::Meta;
pub(crate) use meta::parse_meta;

/// Four-character code identifying an ISOBMFF box type, brand, handler, or reference kind.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FourCc(pub [u8; 4]);

impl FourCc {
    /// File type box (`ftyp`).
    pub const FTYP: Self = Self(*b"ftyp");
    /// Meta box (`meta`).
    pub const META: Self = Self(*b"meta");
    /// Handler reference box (`hdlr`).
    pub const HDLR: Self = Self(*b"hdlr");
    /// Picture handler type (`pict`).
    pub const PICT: Self = Self(*b"pict");
    /// Primary item box (`pitm`).
    pub const PITM: Self = Self(*b"pitm");
    /// Item location box (`iloc`).
    pub const ILOC: Self = Self(*b"iloc");
    /// Item information box (`iinf`).
    pub const IINF: Self = Self(*b"iinf");
    /// Item information entry box (`infe`).
    pub const INFE: Self = Self(*b"infe");
    /// Item reference box (`iref`).
    pub const IREF: Self = Self(*b"iref");
    /// Item properties box (`iprp`).
    pub const IPRP: Self = Self(*b"iprp");
    /// Item property container box (`ipco`).
    pub const IPCO: Self = Self(*b"ipco");
    /// Item property association box (`ipma`).
    pub const IPMA: Self = Self(*b"ipma");
    /// Item data box (`idat`).
    pub const IDAT: Self = Self(*b"idat");
    /// Media data box (`mdat`).
    pub const MDAT: Self = Self(*b"mdat");
    /// Extended-type box (`uuid`).
    pub const UUID: Self = Self(*b"uuid");
    /// Still AVIF brand (`avif`).
    pub const AVIF: Self = Self(*b"avif");
    /// Animated AVIF sequence brand (`avis`).
    pub const AVIS: Self = Self(*b"avis");
    /// AV1 coded image item type (`av01`).
    pub const AV01: Self = Self(*b"av01");
    /// Derived image identity item type (`iden`).
    pub const IDEN: Self = Self(*b"iden");
    /// Derived image grid item type (`grid`).
    pub const GRID: Self = Self(*b"grid");
    /// Derived image overlay item type (`iovl`).
    pub const IOVL: Self = Self(*b"iovl");
    /// Derived tone-mapped image item type (`tmap`).
    pub const TMAP: Self = Self(*b"tmap");
    /// Exif metadata item type (`Exif`).
    pub const EXIF: Self = Self(*b"Exif");
    /// Auxiliary image item reference (`auxl`).
    pub const AUXL: Self = Self(*b"auxl");
    /// Derived image input reference (`dimg`).
    pub const DIMG: Self = Self(*b"dimg");
    /// Content-describes metadata reference (`cdsc`).
    pub const CDSC: Self = Self(*b"cdsc");
    /// Premultiplied-alpha item reference (`prem`).
    pub const PREM: Self = Self(*b"prem");
    /// Image spatial extents property (`ispe`).
    pub const ISPE: Self = Self(*b"ispe");
    /// Pixel information property (`pixi`).
    pub const PIXI: Self = Self(*b"pixi");
    /// AV1 codec configuration property (`av1C`).
    pub const AV1C: Self = Self(*b"av1C");
    /// Colour information property (`colr`).
    pub const COLR: Self = Self(*b"colr");
    /// CICP colour type (`nclx`).
    pub const NCLX: Self = Self(*b"nclx");
    /// Restricted ICC colour type (`rICC`).
    pub const RICC: Self = Self(*b"rICC");
    /// Unrestricted ICC colour type (`prof`).
    pub const PROF: Self = Self(*b"prof");
    /// Auxiliary type property (`auxC`).
    pub const AUXC: Self = Self(*b"auxC");
    /// Image rotation property (`irot`).
    pub const IROT: Self = Self(*b"irot");
    /// Image mirror property (`imir`).
    pub const IMIR: Self = Self(*b"imir");
    /// Clean aperture property (`clap`).
    pub const CLAP: Self = Self(*b"clap");
    /// Pixel aspect ratio property (`pasp`).
    pub const PASP: Self = Self(*b"pasp");

    pub(crate) const DINF: Self = Self(*b"dinf");
    pub(crate) const EDTS: Self = Self(*b"edts");
    const GRPL: Self = Self(*b"grpl");
    pub(crate) const MDIA: Self = Self(*b"mdia");
    const MECO: Self = Self(*b"meco");
    pub(crate) const MINF: Self = Self(*b"minf");
    pub(crate) const MOOV: Self = Self(*b"moov");
    const SCHI: Self = Self(*b"schi");
    const SINF: Self = Self(*b"sinf");
    pub(crate) const STBL: Self = Self(*b"stbl");
    const STRK: Self = Self(*b"strk");
    pub(crate) const TRAK: Self = Self(*b"trak");
    pub(crate) const TREF: Self = Self(*b"tref");

    /// Creates a `FourCc` from 4 raw bytes.
    #[inline]
    #[must_use]
    pub const fn new(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }

    /// Returns the underlying 4 raw bytes.
    #[inline]
    #[must_use]
    pub const fn as_bytes(self) -> [u8; 4] {
        self.0
    }

    /// Returns `true` for ISO/IEC 23008-12 / 21496-1 derived image item types
    /// (`iden`, `grid`, `iovl`, `tmap`).
    #[inline]
    #[must_use]
    pub const fn is_derived_image(self) -> bool {
        matches!(self, Self::IDEN | Self::GRID | Self::IOVL | Self::TMAP)
    }
}

impl From<[u8; 4]> for FourCc {
    #[inline]
    fn from(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }
}

impl PartialEq<[u8; 4]> for FourCc {
    #[inline]
    fn eq(&self, other: &[u8; 4]) -> bool {
        &self.0 == other
    }
}

impl PartialEq<&[u8; 4]> for FourCc {
    #[inline]
    fn eq(&self, other: &&[u8; 4]) -> bool {
        &self.0 == *other
    }
}

impl fmt::Display for FourCc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("'")?;
        for b in self.0 {
            if b.is_ascii_graphic() || b == b' ' {
                fmt::Write::write_char(f, char::from(b))?;
            } else {
                write!(f, "\\x{b:02x}")?;
            }
        }
        f.write_str("'")
    }
}

impl fmt::Debug for FourCc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Parsed file type box (`ftyp`, ISO/IEC 14496-12 §4.3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileType {
    /// Primary brand identifier.
    pub major_brand: FourCc,
    /// Minor version number of the major brand.
    pub minor_version: u32,
    /// Compatible brand identifiers listed after `minor_version`.
    pub compatible_brands: Vec<FourCc>,
}

impl FileType {
    /// Returns `true` if `brand` appears as either `major_brand` or in `compatible_brands`.
    #[inline]
    #[must_use]
    pub fn has_brand(&self, brand: FourCc) -> bool {
        self.major_brand == brand || self.compatible_brands.contains(&brand)
    }

    /// Returns `true` if this file declares the still-image `avif` brand.
    #[inline]
    #[must_use]
    pub fn is_still(&self) -> bool {
        self.has_brand(FourCc::AVIF)
    }

    /// Returns `true` if this file declares the animated sequence `avis` brand.
    #[inline]
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.has_brand(FourCc::AVIS)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RawBox<'a> {
    pub(crate) kind: FourCc,
    pub(crate) payload: &'a [u8],
    pub(crate) file_offset: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct FullBox<'a> {
    pub(crate) version: u8,
    pub(crate) flags: u32,
    pub(crate) body: &'a [u8],
}

pub(crate) struct BoxIter<'a> {
    bytes: &'a [u8],
    pos: usize,
    base_offset: u64,
    depth: usize,
}

impl<'a> BoxIter<'a> {
    pub(crate) const fn new(bytes: &'a [u8], base_offset: u64, depth: usize) -> Self {
        Self { bytes, pos: 0, base_offset, depth }
    }

    pub(crate) fn next_box(&mut self, budget: &mut BoxBudget) -> Result<Option<RawBox<'a>>> {
        if self.pos == self.bytes.len() {
            return Ok(None);
        }
        budget.enter(self.depth)?;

        let hdr_end = checked_add_usize(self.pos, 8)?;
        let header = self.bytes.get(self.pos..hdr_end).ok_or(AvifError::UnexpectedEof)?;
        let [s0, s1, s2, s3, t0, t1, t2, t3] = *header else {
            return Err(AvifError::UnexpectedEof);
        };
        let size32 = u32::from_be_bytes([s0, s1, s2, s3]);
        let kind = FourCc([t0, t1, t2, t3]);

        let (mut payload_start, end) = match size32 {
            0 => {
                if self.depth > 0 {
                    return Err(AvifError::InvalidBox("size=0 box is only valid at top level"));
                }
                (hdr_end, self.bytes.len())
            }
            1 => {
                let wide_end = checked_add_usize(self.pos, 16)?;
                let wide = self.bytes.get(hdr_end..wide_end).ok_or(AvifError::UnexpectedEof)?;
                let [w0, w1, w2, w3, w4, w5, w6, w7] = *wide else {
                    return Err(AvifError::UnexpectedEof);
                };
                let size64 = u64::from_be_bytes([w0, w1, w2, w3, w4, w5, w6, w7]);
                if size64 < 16 {
                    return Err(AvifError::InvalidBox("box largesize smaller than 16-byte header"));
                }
                let size = to_usize(size64)?;
                let end = checked_add_usize(self.pos, size)?;
                if end > self.bytes.len() {
                    return Err(AvifError::UnexpectedEof);
                }
                (wide_end, end)
            }
            2..=7 => return Err(AvifError::InvalidBox("box size smaller than 8-byte header")),
            s => {
                let size = to_usize_u32(s)?;
                let end = checked_add_usize(self.pos, size)?;
                if end > self.bytes.len() {
                    return Err(AvifError::UnexpectedEof);
                }
                (hdr_end, end)
            }
        };

        if kind == FourCc::UUID {
            payload_start = checked_add_usize(payload_start, 16)?;
            if payload_start > end {
                return Err(AvifError::InvalidBox("uuid box smaller than extended header"));
            }
        }

        let file_offset = checked_add_u64(self.base_offset, to_u64(payload_start)?)?;
        let payload = &self.bytes[payload_start..end];
        self.pos = end;
        Ok(Some(RawBox { kind, payload, file_offset }))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Mdat<'a> {
    pub(crate) offset: u64,
    pub(crate) data: &'a [u8],
}

pub(crate) struct ParsedFile<'a> {
    pub(crate) file_type: FileType,
    pub(crate) meta: Meta<'a>,
    pub(crate) mdats: Vec<Mdat<'a>>,
}

pub(crate) fn parse_file<'a>(bytes: &'a [u8], limits: &ParseLimits) -> Result<ParsedFile<'a>> {
    let mut budget = BoxBudget::new(limits);
    let mut top = BoxIter::new(bytes, 0, 0);

    let first = top.next_box(&mut budget)?.ok_or(AvifError::UnexpectedEof)?;
    if first.kind != FourCc::FTYP {
        return Err(AvifError::InvalidSignature("AVIF file must start with an 'ftyp' box"));
    }
    let file_type = parse_ftyp(first.payload, limits)?;

    let mut meta: Option<Meta<'a>> = None;
    let mut mdats: Vec<Mdat<'a>> = Vec::new();
    while let Some(b) = top.next_box(&mut budget)? {
        match b.kind {
            FourCc::FTYP => return Err(AvifError::DuplicateBox("ftyp")),
            FourCc::META => {
                if meta.is_some() {
                    return Err(AvifError::DuplicateBox("meta"));
                }
                meta = Some(meta::parse_meta(b.payload, b.file_offset, 1, &mut budget, limits)?);
            }
            FourCc::MDAT => {
                if !b.payload.is_empty() {
                    try_push(&mut mdats, Mdat { offset: b.file_offset, data: b.payload })?;
                }
            }
            kind if is_plain_container(kind) => {
                validate_nested_container(b.payload, b.file_offset, 1, &mut budget)?;
            }
            _ => {}
        }
    }

    let meta = meta.ok_or(AvifError::MissingBox("meta"))?;
    Ok(ParsedFile { file_type, meta, mdats })
}

pub(crate) fn is_plain_container(kind: FourCc) -> bool {
    matches!(
        kind,
        FourCc::DINF
            | FourCc::EDTS
            | FourCc::GRPL
            | FourCc::IPCO
            | FourCc::IPRP
            | FourCc::MDIA
            | FourCc::MECO
            | FourCc::MINF
            | FourCc::MOOV
            | FourCc::SCHI
            | FourCc::SINF
            | FourCc::STBL
            | FourCc::STRK
            | FourCc::TRAK
            | FourCc::TREF
    )
}

/// Iteratively walks known pure-box container subtrees so depth and box-count caps
/// cannot be bypassed or overflow the call stack.
pub(crate) fn validate_nested_container(
    payload: &[u8],
    base_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
) -> Result<()> {
    let mut stack: Vec<(&[u8], u64, usize)> = Vec::new();
    try_push(&mut stack, (payload, base_offset, depth))?;
    while let Some((cur, cur_base, cur_depth)) = stack.pop() {
        let mut iter = BoxIter::new(cur, cur_base, cur_depth);
        while let Some(b) = iter.next_box(budget)? {
            if b.kind == FourCc::META {
                let fb = split_fullbox(b.payload)?;
                try_push(&mut stack, (fb.body, checked_add_u64(b.file_offset, 4)?, cur_depth + 1))?;
            } else if is_plain_container(b.kind) {
                try_push(&mut stack, (b.payload, b.file_offset, cur_depth + 1))?;
            }
        }
    }
    Ok(())
}

pub(crate) fn parse_ftyp(payload: &[u8], limits: &ParseLimits) -> Result<FileType> {
    if payload.len() > limits.max_metadata_bytes {
        return Err(AvifError::LimitExceeded("ftyp box exceeds metadata limit"));
    }
    let mut d = payload;
    let major_brand = read_fourcc(&mut d)?;
    let minor_version = read_u32(&mut d)?;
    if d.len() % 4 != 0 {
        return Err(AvifError::InvalidBox("ftyp compatible brands length is not a multiple of 4"));
    }
    let mut compatible_brands = try_vec_with_capacity(d.len() / 4)?;
    while !d.is_empty() {
        compatible_brands.push(read_fourcc(&mut d)?);
    }
    let file_type = FileType { major_brand, minor_version, compatible_brands };
    if !file_type.has_brand(FourCc::AVIF) && !file_type.has_brand(FourCc::AVIS) {
        return Err(AvifError::InvalidSignature("ftyp box lacks an 'avif' or 'avis' brand"));
    }
    Ok(file_type)
}

pub(crate) fn split_fullbox(data: &[u8]) -> Result<FullBox<'_>> {
    let (head, body) = data.split_at_checked(4).ok_or(AvifError::UnexpectedEof)?;
    let [version, f0, f1, f2] = *head else {
        return Err(AvifError::UnexpectedEof);
    };
    let flags = (u32::from(f0) << 16) | (u32::from(f1) << 8) | u32::from(f2);
    Ok(FullBox { version, flags, body })
}

pub(crate) fn read_u8(data: &mut &[u8]) -> Result<u8> {
    let (&byte, rest) = data.split_first().ok_or(AvifError::UnexpectedEof)?;
    *data = rest;
    Ok(byte)
}

pub(crate) fn read_u16(data: &mut &[u8]) -> Result<u16> {
    let (head, rest) = data.split_at_checked(2).ok_or(AvifError::UnexpectedEof)?;
    let [a, b] = *head else {
        return Err(AvifError::UnexpectedEof);
    };
    *data = rest;
    Ok(u16::from_be_bytes([a, b]))
}

pub(crate) fn read_u32(data: &mut &[u8]) -> Result<u32> {
    let (head, rest) = data.split_at_checked(4).ok_or(AvifError::UnexpectedEof)?;
    let [a, b, c, d] = *head else {
        return Err(AvifError::UnexpectedEof);
    };
    *data = rest;
    Ok(u32::from_be_bytes([a, b, c, d]))
}

pub(crate) fn read_i32(data: &mut &[u8]) -> Result<i32> {
    let (head, rest) = data.split_at_checked(4).ok_or(AvifError::UnexpectedEof)?;
    let [a, b, c, d] = *head else {
        return Err(AvifError::UnexpectedEof);
    };
    *data = rest;
    Ok(i32::from_be_bytes([a, b, c, d]))
}

pub(crate) fn read_u64(data: &mut &[u8]) -> Result<u64> {
    let (head, rest) = data.split_at_checked(8).ok_or(AvifError::UnexpectedEof)?;
    let [a, b, c, d, e, f, g, h] = *head else {
        return Err(AvifError::UnexpectedEof);
    };
    *data = rest;
    Ok(u64::from_be_bytes([a, b, c, d, e, f, g, h]))
}

fn read_var_u64(data: &mut &[u8], width: u8) -> Result<u64> {
    match width {
        0 => Ok(0),
        4 => Ok(u64::from(read_u32(data)?)),
        8 => read_u64(data),
        _ => Err(AvifError::InvalidBox("invalid iloc field size")),
    }
}

pub(crate) fn read_fourcc(data: &mut &[u8]) -> Result<FourCc> {
    let (head, rest) = data.split_at_checked(4).ok_or(AvifError::UnexpectedEof)?;
    let [a, b, c, d] = *head else {
        return Err(AvifError::UnexpectedEof);
    };
    *data = rest;
    Ok(FourCc([a, b, c, d]))
}

pub(crate) fn read_cstr<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
    let nul = data.iter().position(|&b| b == 0).ok_or(AvifError::UnexpectedEof)?;
    let (head, rest) = data.split_at(nul);
    *data = &rest[1..];
    Ok(head)
}
