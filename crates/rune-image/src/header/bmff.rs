//! Zero-dependency, bounded ISO-BMFF header probes for AVIF and HEIF/HEIC containers.
//!
//! Compiles under `feature = "runtime"` independently of the `avif` and `heif` decode modules so
//! `probe_raster`, `probe_raster_with_format`, and web header preflight inspect `ftyp`, `ispe`,
//! `irot`/`imir`, `clap`, and AVIF still AV1 bitstream headers even when those decoders are
//! disabled.
#![forbid(unsafe_code)]

use std::borrow::Cow;

use super::{av1, be_u32, be_u64, bytes_at, read_bmff_box};
use crate::{HeifError, ImageError, ImageLimits};

/// MPEG-B URN identifying an AVIF auxiliary alpha item in an `auxC` property.
pub(crate) const ALPHA_AUX_URN: &[u8] = b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha";

/// Maximum compatible brands allowed in an ISO-BMFF `ftyp` box when sniffing HEIF.
pub(crate) const MAX_COMPATIBLE_BRANDS: usize = 256;

const HEIF_BRANDS: &[[u8; 4]] = &[
    *b"heic", *b"heix", *b"hevc", *b"hevx", *b"heim", *b"heis", *b"hevm", *b"hevs", *b"mif1",
    *b"msf1",
];
pub(crate) const MAX_BOX_DEPTH: usize = 8;
pub(crate) const MAX_BOXES: usize = 4_096;
pub(crate) const MAX_PROPERTIES: usize = 4_096;
pub(crate) const MAX_ASSOCIATIONS: usize = 4_096;
const TRUNC: &str = "truncated ISO-BMFF box";

type Res<T> = Result<T, BmffErr>;
type Extent = (u64, Option<u64>);
type RawBox<'a> = ([u8; 4], &'a [u8], u64);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    AvifStill,
    AvifOrient,
    Heif,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AvifBrand {
    Still,
    Sequence,
}

enum BmffErr {
    Msg(&'static str),
    Big,
    Over(u32, u32),
}

use BmffErr::{Big, Msg, Over};

impl BmffErr {
    #[cold]
    #[inline(never)]
    fn into_avif(self) -> ImageError {
        match self {
            Msg(m) => invalid(m),
            Big | Over(_, _) => avif_too_large(),
        }
    }

    #[cold]
    #[inline(never)]
    fn into_heif(self) -> HeifError {
        match self {
            Msg(m) => HeifError::InvalidInput(m.into()),
            Over(width, height) => HeifError::OverBudget { width, height },
            Big => HeifError::OverBudget { width: 0, height: 0 },
        }
    }
}

#[inline]
fn ensure(cond: bool, msg: &'static str) -> Res<()> {
    if cond { Ok(()) } else { Err(Msg(msg)) }
}

/// Returns the canonical AVIF over-budget error shared by preflight and decoder backends.
#[cold]
#[inline(never)]
pub(crate) fn avif_too_large() -> ImageError {
    ImageError("AVIF is too large".into())
}

#[cold]
#[inline(never)]
pub(super) fn invalid(msg: &str) -> ImageError {
    ImageError(format!("AVIF: {msg}"))
}

pub(super) fn check_dimensions(
    w: u32,
    h: u32,
    bpp: u64,
    limits: ImageLimits,
) -> Result<(), ImageError> {
    if limits.fits(w, h, bpp) {
        Ok(())
    } else {
        Err(avif_too_large())
    }
}

pub(super) fn read_u8(data: &mut &[u8]) -> Result<u8, ImageError> {
    r_u8(data).map_err(|_| invalid("unexpected EOF"))
}

fn read_ftyp(bytes: &[u8], strict: bool) -> Option<([u8; 4], &[u8])> {
    let (min_box, min_wide) = if strict { (16usize, 24u64) } else { (8, 0) };
    if bytes.len() < min_box.max(12) || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let (hdr, raw_end) = match be_u32(bytes, 0)? {
        0 => (8usize, bytes.len()),
        1 => {
            let s64 = be_u64(bytes.get(8..16)?, 0)?;
            (s64 >= min_wide).then_some((16, usize::try_from(s64).ok()?))?
        }
        s if (s as usize) < min_box => return None,
        s => (8, s as usize),
    };
    if strict && raw_end > bytes.len() {
        return None;
    }
    let body = bytes.get(hdr..raw_end.min(bytes.len()))?;
    let (major, compat) = (bytes_at::<4>(body, 0)?, body.get(8..)?);
    if strict && (compat.len() % 4 != 0 || compat.len() / 4 > MAX_COMPATIBLE_BRANDS) {
        return None;
    }
    Some((major, compat))
}

fn avif_ftyp_brand(bytes: &[u8]) -> Option<AvifBrand> {
    let (major, compat) = read_ftyp(bytes, false)?;
    let list = compat.as_chunks::<4>().0;
    let has = |b: &[u8; 4]| &major == b || list.iter().take(32).any(|c| c == b);
    // `avis` wins over `avif` so mixed-brand sequences are never treated as stills.
    if has(b"avis") {
        Some(AvifBrand::Sequence)
    } else if has(b"avif") {
        Some(AvifBrand::Still)
    } else {
        None
    }
}

/// Whether `bytes` begin with an ISO-BMFF `ftyp` box of an AVIF brand (major or first 32
/// compatible brands).
pub(crate) fn is_avif(bytes: &[u8]) -> bool {
    avif_ftyp_brand(bytes).is_some()
}

/// Whether `bytes` begin with a well-formed ISO-BMFF `ftyp` box advertising a HEIF/HEIC brand
/// without advertising `avif` or `avis`.
pub(crate) fn is_heif(bytes: &[u8]) -> bool {
    let Some((major, compat)) = read_ftyp(bytes, true) else {
        return false;
    };
    let is_av = |b: &[u8; 4]| b == b"avif" || b == b"avis";
    if is_av(&major) {
        return false;
    }
    let mut matched = HEIF_BRANDS.contains(&major);
    for brand in compat.as_chunks::<4>().0 {
        if is_av(brand) {
            return false;
        }
        matched |= HEIF_BRANDS.contains(brand);
    }
    matched
}

/// Validates an AVIF still container and its AV1 headers, returning the primary `(width, height)`.
pub(crate) fn avif_dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    avif_inspect_with_dims(bytes, limits).map(|(_, dims)| dims)
}

/// Validates an AVIF still container under `limits` and returns any embedded primary ICC profile.
#[allow(dead_code)] // Called by `crate::avif::limits::inspect_with` when `avif` decoding is built.
pub(crate) fn avif_inspect_with(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<Option<&[u8]>, ImageError> {
    avif_inspect_with_dims(bytes, limits).map(|(icc, _)| icc)
}

/// Validates an AVIF still container under `limits`, returning `(icc_profile, (width, height))`.
pub(crate) fn avif_inspect_with_dims(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(Option<&[u8]>, (u32, u32)), ImageError> {
    let p = parse_avif_still(bytes, limits).map_err(BmffErr::into_avif)?;
    av1::check_bitstream(&p.primary, false, p.alpha.is_some(), limits)?;
    if let Some(alpha) = &p.alpha {
        av1::check_bitstream(alpha, true, false, limits)?;
    }
    let dims = p.dims.unwrap_or_else(|| {
        let side = (limits.effective_max_pixels() as f64)
            .sqrt()
            .floor()
            .max(1.0) as u32;
        let s = side.min(limits.max_side()).max(1);
        (s, s)
    });
    Ok((p.icc, dims))
}

struct AvifPayload<'a> {
    icc: Option<&'a [u8]>,
    dims: Option<(u32, u32)>,
    primary: Cow<'a, [u8]>,
    alpha: Option<Cow<'a, [u8]>>,
}

fn parse_avif_still(bytes: &[u8], limits: ImageLimits) -> Res<AvifPayload<'_>> {
    let (mut scan, mut pos) = (Scan::new(Mode::AvifStill), 0usize);
    let first = scan.next(bytes, &mut pos)?.ok_or(Msg("empty file"))?;
    ensure(first.0 == *b"ftyp", "ftyp box must occur first")?;
    let brand = first.1.get(..4).ok_or(Msg("truncated ftyp"))?;
    let compat = first.1.get(8..).map_or(&[][..], |c| c.as_chunks::<4>().0);
    let has_avis = brand == b"avis" || compat.iter().any(|b| b == b"avis");
    ensure(!has_avis, "animated AVIF is not supported")?;
    ensure(brand == b"avif", "ftyp major brand must be avif")?;

    let (mut meta, mut mdats) = (None, Vec::new());
    while let Some((kind, data, offset)) = scan.next(bytes, &mut pos)? {
        match &kind {
            b"meta" => {
                ensure(meta.is_none(), "duplicate meta box")?;
                meta = Some(scan.parse_meta(data, 1)?);
            }
            b"mdat" if !data.is_empty() => mdats.push((offset, data)),
            _ => {}
        }
    }
    let meta = meta.ok_or(Msg("missing meta box"))?;
    let has_aux = |id: u32| {
        meta.assocs
            .iter()
            .any(|&(a, i)| a == id && matches!(meta.props.get(i), Some(Prop::AlphaAux)))
    };
    let alpha_id = meta
        .auxl
        .iter()
        .find(|&&(f, t)| t == meta.primary_id && has_aux(f))
        .map(|&(f, _)| f);
    let (mut icc, mut dims) = (None, None);
    for &(id, idx) in &meta.assocs {
        if id != meta.primary_id && Some(id) != alpha_id {
            continue;
        }
        match meta.props.get(idx) {
            Some(&Prop::Ispe(w, h)) => {
                if !limits.fits(w, h, 4) {
                    return Err(Big);
                }
                if id == meta.primary_id {
                    dims = Some((w, h));
                }
            }
            Some(&Prop::ColrIcc(p)) if id == meta.primary_id && icc.is_none() => icc = Some(p),
            _ => {}
        }
    }
    let iloc = meta.iloc.ok_or(Msg("missing iloc box"))?;
    let (p_ext, a_ext) = parse_iloc(iloc, meta.primary_id, alpha_id)?;
    let primary = resolve_extents(&p_ext, &mdats, bytes.len())?;
    let alpha = (!a_ext.is_empty())
        .then(|| resolve_extents(&a_ext, &mdats, bytes.len()))
        .transpose()?;
    Ok(AvifPayload {
        icc,
        dims,
        primary,
        alpha,
    })
}

/// Validates a HEIF/HEIC container header against `limits`, returning its primary `(width, height)`
/// or a structured [`HeifError`].
pub(crate) fn heif_parse_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), HeifError> {
    parse_heif_dims(bytes, limits).map_err(BmffErr::into_heif)
}

#[cfg(test)]
pub(crate) fn heif_parse_at_depth_for_test(bytes: &[u8], depth: usize) -> Result<(), HeifError> {
    scan_summary(bytes, Mode::Heif, depth).map(|_| ()).map_err(BmffErr::into_heif)
}

/// Validates a HEIF/HEIC container header against `limits` and returns its primary `(width, height)`.
pub(crate) fn heif_dimensions_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    heif_parse_with_limits(bytes, limits).map_err(Into::into)
}

fn parse_heif_dims(bytes: &[u8], limits: ImageLimits) -> Res<(u32, u32)> {
    let s = scan_summary(bytes, Mode::Heif, 0)?;
    let (pw, ph) = s
        .primary_ispe
        .ok_or(Msg("missing primary item ispe property"))?;
    check_heif_rgba(pw, ph, limits)?;
    let p_px = u64::from(pw) * u64::from(ph);
    for (is_p, w, h) in s.ispes {
        if is_p || w > pw || h > ph || u64::from(w) * u64::from(h) > p_px {
            check_heif_rgba(w, h, limits)?;
        }
    }
    Ok((pw, ph))
}

/// Returns upright display `[width, height]` for a validated HEIF/HEIC container from its primary
/// item's `irot`/`imir` properties, or `None` when `clap` is attached or metadata is malformed.
pub(crate) fn heif_upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    let s = scan_summary(bytes, Mode::Heif, 0).ok()?;
    s.primary_ispe?;
    (!s.has_clap).then_some(if s.swaps { [h, w] } else { [w, h] })
}

/// Returns upright display `[width, height]` for a validated AVIF still or HEIF/HEIC container from
/// its primary item's `irot`/`imir` properties, or `None` for `avis` sequences, HEIF primary items
/// with a `clap` crop, or malformed/unbounded containers.
pub(crate) fn upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    match avif_ftyp_brand(bytes) {
        Some(AvifBrand::Still) => {
            let s = scan_summary(bytes, Mode::AvifOrient, 0).ok()?;
            Some(if s.swaps { [h, w] } else { [w, h] })
        }
        Some(AvifBrand::Sequence) => None,
        None => heif_upright_size(bytes, w, h),
    }
}

fn check_heif_rgba(w: u32, h: u32, limits: ImageLimits) -> Res<()> {
    ensure(w != 0 && h != 0, "image has zero dimension")?;
    if w > limits.max_side() || h > limits.max_side() {
        return Err(Over(w, h));
    }
    let px = u64::from(w) * u64::from(h);
    let bytes = (px <= limits.max_pixels())
        .then(|| px.checked_mul(4))
        .flatten();
    if bytes
        .filter(|&n| n <= limits.max_alloc())
        .and_then(|n| usize::try_from(n).ok())
        .is_none()
    {
        return Err(Over(w, h));
    }
    Ok(())
}

struct Summary {
    primary_ispe: Option<(u32, u32)>,
    ispes: Vec<(bool, u32, u32)>,
    swaps: bool,
    has_clap: bool,
}

fn scan_summary(bytes: &[u8], mode: Mode, depth: usize) -> Res<Summary> {
    let is_heif_mode = mode == Mode::Heif;
    ensure(!is_heif_mode || is_heif(bytes), "not a HEIF/HEIC container")?;
    let (mut scan, mut pos, mut meta) = (Scan::new(mode), 0usize, None);
    scan.check_depth(depth)?;
    while let Some((kind, data, _)) = scan.next(bytes, &mut pos)? {
        if &kind == b"meta" {
            ensure(meta.is_none(), "duplicate meta box")?;
            meta = Some(scan.parse_meta(data, depth + 1)?);
        }
    }
    let meta = meta.ok_or(Msg("missing meta box"))?;
    let (mut primary_ispe, mut ispes) = (None::<(u32, u32)>, Vec::new());
    let (mut cw_turns, mut flip_h, mut has_clap) = (0u8, false, false);
    for &(id, idx) in &meta.assocs {
        let Some(&prop) = meta.props.get(idx) else {
            ensure(!is_heif_mode, "ipma property index out of range")?;
            continue;
        };
        let is_p = id == meta.primary_id;
        match prop {
            Prop::Ispe(w, h) => {
                ispes.push((is_p, w, h));
                let area = |d: (u32, u32)| u64::from(d.0) * u64::from(d.1);
                if is_p && primary_ispe.is_none_or(|p| area((w, h)) > area(p)) {
                    primary_ispe = Some((w, h));
                }
            }
            Prop::Irot(angle) if is_p => {
                let cw = (4 - (angle & 0x03)) & 0x03;
                cw_turns = (cw_turns + if flip_h { 4 - cw } else { cw }) & 0x03;
            }
            Prop::Imir(axis) if is_p => {
                cw_turns = (cw_turns + if axis & 1 == 0 { 2 } else { 0 }) & 0x03;
                flip_h = !flip_h;
            }
            Prop::Clap if is_p => has_clap = true,
            _ => {}
        }
    }
    Ok(Summary {
        primary_ispe,
        ispes,
        swaps: cw_turns & 1 == 1,
        has_clap,
    })
}

#[derive(Clone, Copy)]
enum Prop<'a> {
    Ispe(u32, u32),
    Irot(u8),
    Imir(u8),
    Clap,
    AlphaAux,
    ColrIcc(&'a [u8]),
    Other,
}

struct Meta<'a> {
    primary_id: u32,
    iloc: Option<&'a [u8]>,
    auxl: Vec<(u32, u32)>,
    props: Vec<Prop<'a>>,
    assocs: Vec<(u32, usize)>,
}

struct Scan {
    mode: Mode,
    boxes: usize,
    assocs: usize,
}

impl Scan {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            boxes: MAX_BOXES,
            assocs: MAX_ASSOCIATIONS,
        }
    }

    fn bounded(&self) -> bool {
        self.mode != Mode::AvifStill
    }

    fn check_depth(&self, d: usize) -> Res<()> {
        ensure(
            !self.bounded() || d < MAX_BOX_DEPTH,
            "box depth limit exceeded",
        )
    }

    fn next<'a>(&mut self, bytes: &'a [u8], pos: &mut usize) -> Res<Option<RawBox<'a>>> {
        if *pos == bytes.len() {
            return Ok(None);
        }
        ensure(*pos < bytes.len(), "box cursor out of bounds")?;
        if self.bounded() {
            ensure(self.boxes > 0, "box count limit exceeded")?;
            self.boxes -= 1;
        } else if bytes.len() - *pos >= 8 && be_u32(bytes, *pos) == Some(0) {
            return Err(Msg("unknown sized box"));
        }
        let raw =
            read_bmff_box(bytes, *pos, || ImageError(String::new())).map_err(|_| Msg(TRUNC))?;
        let Some((kind, mut data, end)) = raw else {
            return Ok(None);
        };
        if kind == *b"uuid" {
            match data.get(16..) {
                Some(rest) => data = rest,
                None => ensure(!self.bounded(), TRUNC)?,
            }
        }
        *pos = end;
        Ok(Some((kind, data, (end - data.len()) as u64)))
    }

    fn parse_meta<'a>(&mut self, data: &'a [u8], depth: usize) -> Res<Meta<'a>> {
        self.check_depth(depth)?;
        let (ver, flags, rest) = split_fullbox(data)?;
        ensure(ver == 0 && flags == 0, "unsupported meta header")?;
        let (mut primary_id, mut iloc, mut saw_iprp) = (None, None, false);
        let (mut auxl, mut props, mut assocs) = (Vec::new(), Vec::new(), Vec::new());
        let mut pos = 0usize;
        while let Some((kind, payload, _)) = self.next(rest, &mut pos)? {
            match &kind {
                b"pitm" => {
                    ensure(primary_id.is_none(), "duplicate pitm box")?;
                    let (v, f, mut d) = split_fullbox(payload)?;
                    ensure(f == 0 && v <= 1, "unsupported pitm header")?;
                    primary_id = Some(r_id(&mut d, v == 1)?);
                }
                b"iinf" if !self.bounded() => {
                    let (v, f, mut d) = split_fullbox(payload)?;
                    ensure(f == 0 && v <= 1, "unsupported iinf header")?;
                    let n =
                        usize::try_from(r_id(&mut d, v == 1)?).map_err(|_| Msg("iinf overflow"))?;
                    ensure(n <= d.len() / 12, "iinf entry count exceeds box size")?;
                }
                b"iloc" if !self.bounded() => {
                    ensure(iloc.is_none(), "duplicate iloc box")?;
                    iloc = Some(payload);
                }
                b"iref" if !self.bounded() => self.parse_iref(payload, &mut auxl)?,
                b"iprp" => {
                    ensure(!self.bounded() || !saw_iprp, "duplicate iprp box")?;
                    saw_iprp = true;
                    self.check_depth(depth + 1)?;
                    let (mut ip, mut saw_ipco) = (0usize, false);
                    while let Some((ck, cp, _)) = self.next(payload, &mut ip)? {
                        match &ck {
                            b"ipco" => {
                                if self.bounded() {
                                    ensure(!saw_ipco, "duplicate ipco box")?;
                                    saw_ipco = true;
                                } else {
                                    props.clear();
                                }
                                self.parse_ipco(cp, depth + 2, &mut props)?;
                            }
                            b"ipma" => self.parse_ipma(cp, &mut assocs)?,
                            b"free" | b"skip" if self.mode == Mode::Heif => {}
                            _ => return Err(Msg("unexpected iprp child")),
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(Meta {
            primary_id: primary_id.ok_or(Msg("missing pitm box"))?,
            iloc,
            auxl,
            props,
            assocs,
        })
    }

    fn parse_iref(&mut self, data: &[u8], auxl: &mut Vec<(u32, u32)>) -> Res<()> {
        let (ver, flags, rest) = split_fullbox(data)?;
        ensure(ver <= 1 && flags == 0, "unsupported iref header")?;
        let mut pos = 0usize;
        while let Some((kind, mut d, _)) = self.next(rest, &mut pos)? {
            let from = r_id(&mut d, ver == 1)?;
            for _ in 0..r_u16(&mut d)? {
                let to = r_id(&mut d, ver == 1)?;
                ensure(from != to, "self-referential iref")?;
                if &kind == b"auxl" {
                    auxl.push((from, to));
                }
            }
        }
        Ok(())
    }

    fn parse_ipco<'a>(&mut self, data: &'a [u8], d: usize, props: &mut Vec<Prop<'a>>) -> Res<()> {
        self.check_depth(d)?;
        let mut pos = 0usize;
        while let Some((kind, payload, _)) = self.next(data, &mut pos)? {
            let ok = !self.bounded() || props.len() < MAX_PROPERTIES;
            ensure(ok, "ipco limit exceeded")?;
            let prop = match &kind {
                b"ispe" if self.mode != Mode::AvifOrient => {
                    let (v, f, mut d) = split_fullbox(payload)?;
                    ensure(v == 0 && f == 0, "unsupported ispe header")?;
                    Prop::Ispe(r_u32(&mut d)?, r_u32(&mut d)?)
                }
                b"auxC" if !self.bounded() => {
                    let (v, f, d) = split_fullbox(payload)?;
                    ensure(v == 0 && f == 0, "unsupported auxC header")?;
                    let urn = d.split(|&b| b == 0).next().unwrap_or(d);
                    if urn == ALPHA_AUX_URN {
                        Prop::AlphaAux
                    } else {
                        Prop::Other
                    }
                }
                b"colr" if !self.bounded() => payload
                    .split_at_checked(4)
                    .filter(|(t, d)| matches!(*t, b"prof" | b"rICC") && !d.is_empty())
                    .map_or(Prop::Other, |(_, d)| Prop::ColrIcc(d)),
                b"irot" if self.bounded() => match payload {
                    &[b] => Prop::Irot(b & 0x03),
                    _ => return Err(Msg("invalid irot length")),
                },
                b"imir" if self.bounded() => match payload {
                    &[b] => Prop::Imir(b & 0x01),
                    _ => return Err(Msg("invalid imir length")),
                },
                b"clap" if self.mode == Mode::Heif => {
                    ensure(payload.len() == 32, "invalid clap length")?;
                    let mut d = payload;
                    for _ in 0..4 {
                        let _ = r_u32(&mut d)?;
                        ensure(r_u32(&mut d)? != 0, "clap zero denominator")?;
                    }
                    Prop::Clap
                }
                _ => Prop::Other,
            };
            props.push(prop);
        }
        Ok(())
    }

    fn parse_ipma(&mut self, data: &[u8], assocs: &mut Vec<(u32, usize)>) -> Res<()> {
        let (v, f, mut d) = split_fullbox(data)?;
        ensure(!self.bounded() || v <= 1, "unsupported ipma version")?;
        let bounded = self.bounded();
        ensure(
            self.mode != Mode::Heif || f & !1 == 0,
            "unsupported ipma flags",
        )?;
        let entries = usize::try_from(r_u32(&mut d)?).map_err(|_| Msg("ipma overflow"))?;
        ensure(
            entries <= d.len() / if v == 0 { 3 } else { 5 },
            "ipma count exceeds box",
        )?;
        ensure(
            !bounded || entries <= self.assocs,
            "ipma entry budget exceeded",
        )?;
        let wide_idx = (f & 1) != 0;
        for _ in 0..entries {
            if self.bounded() {
                ensure(self.assocs > 0, "ipma association budget exceeded")?;
                self.assocs -= 1;
            }
            let item_id = r_id(&mut d, v != 0)?;
            let count = usize::from(r_u8(&mut d)?);
            if bounded {
                let need = if wide_idx { 2 } else { 1 };
                let ok = count <= d.len() / need && count <= self.assocs;
                ensure(ok, "ipma budget exceeded")?;
                self.assocs -= count;
            }
            for _ in 0..count {
                let idx = if wide_idx {
                    r_u16(&mut d)? & 0x7fff
                } else {
                    u16::from(r_u8(&mut d)? & 0x7f)
                };
                if idx == 0 {
                    ensure(self.mode != Mode::Heif, "ipma property index 0 is invalid")?;
                    continue;
                }
                assocs.push((item_id, usize::from(idx - 1)));
            }
        }
        Ok(())
    }
}

fn parse_iloc(
    data: &[u8],
    primary_id: u32,
    alpha_id: Option<u32>,
) -> Res<(Vec<Extent>, Vec<Extent>)> {
    let (v, f, mut d) = split_fullbox(data)?;
    ensure(v <= 2 && f == 0, "unsupported iloc header")?;
    let (b0, b1) = (r_u8(&mut d)?, r_u8(&mut d)?);
    let fsz = |n: u8| ensure(matches!(n, 0 | 4 | 8), "invalid iloc field size").map(|()| n);
    let (off_sz, len_sz, base_sz) = (fsz(b0 >> 4)?, fsz(b0 & 0x0f)?, fsz(b1 >> 4)?);
    let idx_sz = if v == 0 { 0 } else { fsz(b1 & 0x0f)? };
    let items = usize::try_from(r_id(&mut d, v >= 2)?).map_err(|_| Msg("iloc count overflow"))?;
    let min_item = [6usize, 8, 10][usize::from(v)];
    ensure(items <= d.len() / min_item, "iloc item count exceeds box")?;
    let (mut primary, mut alpha) = (Vec::new(), Vec::new());
    let ext_bytes = usize::from(idx_sz) + usize::from(off_sz) + usize::from(len_sz);
    for _ in 0..items {
        let item_id = r_id(&mut d, v >= 2)?;
        let method = if v == 0 { 0 } else { r_u16(&mut d)? & 0x0f };
        ensure(r_u16(&mut d)? == 0, "external iloc references unsupported")?;
        let base = r_var_u64(&mut d, base_sz)?;
        let ext_count = r_u16(&mut d)?;
        ensure(ext_count != 0, "iloc item has zero extents")?;
        let mut target = if item_id == primary_id {
            Some(&mut primary)
        } else if Some(item_id) == alpha_id {
            Some(&mut alpha)
        } else {
            None
        };
        ensure(target.is_none() || method == 0, "unsupported iloc method")?;
        if ext_bytes == 0 && ext_count > 1 {
            return Err(Big);
        }
        let ok = ext_bytes == 0 || usize::from(ext_count) <= d.len() / ext_bytes;
        ensure(ok, "iloc extent overflow")?;
        for _ in 0..ext_count {
            let _ = r_var_u64(&mut d, idx_sz)?;
            let (offset, length) = (r_var_u64(&mut d, off_sz)?, r_var_u64(&mut d, len_sz)?);
            let start = base
                .checked_add(offset)
                .ok_or(Msg("iloc offset overflow"))?;
            if length != 0 {
                start.checked_add(length).ok_or(Msg("iloc end overflow"))?;
            }
            if let Some(out) = &mut target {
                out.push((start, (length != 0).then_some(length)));
            }
        }
    }
    ensure(d.is_empty(), "trailing bytes in iloc")?;
    Ok((primary, alpha))
}

fn resolve_extents<'a>(
    extents: &[Extent],
    mdats: &[(u64, &'a [u8])],
    max: usize,
) -> Res<Cow<'a, [u8]>> {
    ensure(!extents.is_empty(), "item has no iloc extents")?;
    let slice_of = |&(start, len): &Extent| -> Res<&'a [u8]> {
        for &(m_off, m_data) in mdats {
            let Some(rel) = start
                .checked_sub(m_off)
                .and_then(|r| usize::try_from(r).ok())
            else {
                continue;
            };
            if rel >= m_data.len() {
                continue;
            }
            return match len {
                None => Ok(&m_data[rel..]),
                Some(n) => {
                    let n = usize::try_from(n).map_err(|_| Msg("extent exceeds mdat"))?;
                    let end = rel.checked_add(n).filter(|&e| e <= m_data.len());
                    Ok(&m_data[rel..end.ok_or(Msg("extent crosses mdat boundary"))?])
                }
            };
        }
        Err(Msg("iloc extent is not in mdat"))
    };
    if extents.len() == 1 {
        return Ok(Cow::Borrowed(slice_of(&extents[0])?));
    }
    let mut total = 0usize;
    for ext in extents {
        total = total.saturating_add(slice_of(ext)?.len());
        if total > max {
            return Err(Big);
        }
    }
    let mut out = Vec::with_capacity(total);
    for ext in extents {
        out.extend_from_slice(slice_of(ext)?);
    }
    Ok(Cow::Owned(out))
}

fn split_fullbox(data: &[u8]) -> Res<(u8, u32, &[u8])> {
    let (h, rest) = data.split_at_checked(4).ok_or(Msg("truncated full box"))?;
    Ok((
        h[0],
        (u32::from(h[1]) << 16) | (u32::from(h[2]) << 8) | u32::from(h[3]),
        rest,
    ))
}

fn r_id(d: &mut &[u8], wide: bool) -> Res<u32> {
    if wide {
        r_u32(d)
    } else {
        Ok(u32::from(r_u16(d)?))
    }
}

fn r_bytes<const N: usize>(data: &mut &[u8]) -> Res<[u8; N]> {
    let (head, rest) = data
        .split_at_checked(N)
        .ok_or(Msg("truncated ISO-BMFF field"))?;
    *data = rest;
    head.try_into().map_err(|_| Msg("truncated ISO-BMFF field"))
}

fn r_u8(d: &mut &[u8]) -> Res<u8> {
    Ok(r_bytes::<1>(d)?[0])
}
fn r_u16(d: &mut &[u8]) -> Res<u16> {
    Ok(u16::from_be_bytes(r_bytes(d)?))
}
fn r_u32(d: &mut &[u8]) -> Res<u32> {
    Ok(u32::from_be_bytes(r_bytes(d)?))
}

fn r_var_u64(d: &mut &[u8], bytes: u8) -> Res<u64> {
    match bytes {
        0 => Ok(0),
        4 => Ok(u64::from(r_u32(d)?)),
        8 => Ok(u64::from_be_bytes(r_bytes(d)?)),
        _ => Err(Msg("invalid iloc field size")),
    }
}
