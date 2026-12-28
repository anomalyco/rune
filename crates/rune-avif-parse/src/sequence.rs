//! Bounded, zero-copy ISOBMFF parser for animated AVIF image sequences (`avis`,
//! AV1 Image File Format §4 / ISO/IEC 23008-12 §7).

mod stbl;

use alloc::vec::Vec;

use crate::boxes::BoxIter;
use crate::boxes::FileType;
use crate::boxes::FourCc;
use crate::boxes::Mdat;
use crate::boxes::Meta;
use crate::boxes::is_plain_container;
use crate::boxes::parse_ftyp;
use crate::boxes::parse_meta;
use crate::boxes::read_fourcc;
use crate::boxes::read_i32;
use crate::boxes::read_u32;
use crate::boxes::read_u64;
use crate::boxes::split_fullbox;
use crate::boxes::validate_nested_container;
use crate::error::AvifError;
use crate::error::BoxBudget;
use crate::error::ParseLimits;
use crate::error::Result;
use crate::error::to_usize_u32;
use crate::error::try_copy_slice;
use crate::error::try_push;
use crate::props::Av1Config;
use crate::props::ColorInformation;
use crate::props::NclxColor;
use crate::props::Property;
use crate::props::Transform;

/// Default maximum number of `trak` boxes inspected in an `avis` `moov` box.
pub const DEFAULT_MAX_SEQUENCE_TRACKS: usize = 64;
/// Default maximum number of samples (frames) accepted per `avis` track.
pub const DEFAULT_MAX_SEQUENCE_SAMPLES: usize = 3_600;
/// Default maximum single-play duration (in seconds) accepted for an `avis` sequence.
pub const DEFAULT_MAX_SEQUENCE_DURATION_SECS: u64 = 300;

/// Identity ISO-BMFF 3x3 `tkhd` transformation matrix (16.16 / 2.30 fixed point).
pub const IDENTITY_MATRIX: [i32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

const MVHD: FourCc = FourCc(*b"mvhd");
const TKHD: FourCc = FourCc(*b"tkhd");
const ELST: FourCc = FourCc(*b"elst");
const MDHD: FourCc = FourCc(*b"mdhd");
const AUXV: FourCc = FourCc(*b"auxv");
const VIDE: FourCc = FourCc(*b"vide");

/// Resource limits enforced while parsing an animated AVIF (`avis`) container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SequenceLimits {
    /// Base ISOBMFF box, metadata, and cumulative sample-byte limits.
    pub parse: ParseLimits,
    /// Maximum number of `trak` boxes inspected inside `moov`.
    pub max_tracks: usize,
    /// Maximum number of samples (and sample-table entries) accepted per track.
    pub max_samples: usize,
    /// Maximum single-play duration in seconds.
    pub max_duration_secs: u64,
}

impl SequenceLimits {
    /// Creates a new `SequenceLimits` populated with the crate's defaults.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            parse: ParseLimits::new(),
            max_tracks: DEFAULT_MAX_SEQUENCE_TRACKS,
            max_samples: DEFAULT_MAX_SEQUENCE_SAMPLES,
            max_duration_secs: DEFAULT_MAX_SEQUENCE_DURATION_SECS,
        }
    }

    /// Sets [`Self::parse`].
    #[inline]
    #[must_use]
    pub const fn with_parse_limits(mut self, value: ParseLimits) -> Self {
        self.parse = value;
        self
    }

    /// Sets [`Self::max_tracks`].
    #[inline]
    #[must_use]
    pub const fn with_max_tracks(mut self, value: usize) -> Self {
        self.max_tracks = value;
        self
    }

    /// Sets [`Self::max_samples`].
    #[inline]
    #[must_use]
    pub const fn with_max_samples(mut self, value: usize) -> Self {
        self.max_samples = value;
        self
    }

    /// Sets [`Self::max_duration_secs`].
    #[inline]
    #[must_use]
    pub const fn with_max_duration_secs(mut self, value: u64) -> Self {
        self.max_duration_secs = value;
        self
    }
}

impl Default for SequenceLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// One validated AV1 sample (temporal unit) located inside an `mdat` box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvifSample {
    /// Byte offset of the sample from the start of the input container.
    pub offset: usize,
    /// Non-zero byte length of the sample; `offset..offset + size` lies inside one `mdat` box.
    pub size: usize,
    /// Sample display duration in the owning [`AvifTrack::timescale`] ticks.
    pub duration_ticks: u32,
    /// Whether this sample is a sync sample (random-access point / keyframe).
    pub is_sync: bool,
}

impl AvifSample {
    /// Slices this sample's encoded AV1 bytes from the original container `bytes`.
    #[inline]
    #[must_use]
    pub fn slice<'a>(&self, bytes: &'a [u8]) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(self.size)?;
        bytes.get(self.offset..end)
    }
}

/// Parsed `av01` image-sequence track (primary colour or auxiliary alpha).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AvifTrack {
    /// ISO-BMFF track identifier from `tkhd`.
    pub track_id: u32,
    /// Coded frame width in pixels from the `av01` visual sample entry.
    pub width: u32,
    /// Coded frame height in pixels from the `av01` visual sample entry.
    pub height: u32,
    /// Media timescale in ticks per second (always non-zero).
    pub timescale: u32,
    /// Total sample duration in [`Self::timescale`] ticks (sum of `stts` deltas).
    pub duration_ticks: u64,
    /// 3x3 transformation matrix from `tkhd` (16.16 / 2.30 fixed point).
    pub matrix: [i32; 9],
    /// AV1 codec configuration record (`av1C`) from `stsd`, if present.
    pub av1c: Option<Av1Config>,
    /// Colour information (`colr`: `nclx` and/or `rICC`/`prof`) for this track.
    pub color_information: Vec<ColorInformation>,
    /// Ordered `irot`/`imir` transforms from `stsd` (or `meta` fallback when `matrix` is identity).
    pub transforms: Vec<Transform>,
    /// Validated, non-empty list of samples in decode order.
    pub samples: Vec<AvifSample>,
}

impl AvifTrack {
    /// Returns the track's `nclx` CICP colour descriptor, if present.
    #[inline]
    #[must_use]
    pub fn nclx(&self) -> Option<NclxColor> {
        self.color_information.iter().find_map(ColorInformation::as_nclx)
    }

    /// Returns the track's embedded ICC profile bytes (`rICC` or `prof`), if present.
    #[inline]
    #[must_use]
    pub fn icc_profile(&self) -> Option<&[u8]> {
        self.color_information.iter().find_map(ColorInformation::icc_bytes)
    }
}

/// Parsed animated AVIF (`avis`) image sequence container.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AvifSequence {
    /// File type (`ftyp`) major brand, minor version, and compatible brands.
    pub file_type: FileType,
    /// Movie header (`mvhd`) timescale in ticks per second (always non-zero).
    pub movie_timescale: u32,
    /// Primary `av01` colour image-sequence track.
    pub color_track: AvifTrack,
    /// Associated `av01` auxiliary alpha track (`tref/auxl` + alpha `auxi`), if present.
    pub alpha_track: Option<AvifTrack>,
    /// `true` when `tref/prem` links the colour track to its alpha track.
    pub premultiplied_alpha: bool,
    /// Number of plays derived from `edts/elst` and `tkhd.duration`; `None` loops forever.
    pub plays: Option<u32>,
    /// `true` when the container also includes a top-level `meta` box.
    pub has_meta: bool,
}

/// Parses an animated AVIF (`avis`) container using [`SequenceLimits::default`].
pub fn read_avif_sequence(bytes: &[u8]) -> Result<AvifSequence> {
    read_avif_sequence_with_limits(bytes, SequenceLimits::new())
}

/// Parses an animated AVIF (`avis`) container under explicit resource `limits`.
pub fn read_avif_sequence_with_limits(
    bytes: &[u8],
    limits: SequenceLimits,
) -> Result<AvifSequence> {
    let mut budget = BoxBudget::new(&limits.parse);
    let mut top = BoxIter::new(bytes, 0, 0);

    let first = top.next_box(&mut budget)?.ok_or(AvifError::UnexpectedEof)?;
    if first.kind != FourCc::FTYP {
        return Err(AvifError::InvalidSignature("AVIF file must start with an 'ftyp' box"));
    }
    let file_type = parse_ftyp(first.payload, &limits.parse)?;
    if !file_type.is_animated() {
        return Err(AvifError::InvalidSignature("ftyp box lacks an 'avis' brand"));
    }

    let mut meta: Option<Meta<'_>> = None;
    let mut moov: Option<(&[u8], u64)> = None;
    let mut mdats: Vec<Mdat<'_>> = Vec::new();
    while let Some(b) = top.next_box(&mut budget)? {
        match b.kind {
            FourCc::FTYP => return Err(AvifError::DuplicateBox("ftyp")),
            FourCc::META => {
                if meta.is_some() {
                    return Err(AvifError::DuplicateBox("meta"));
                }
                meta = Some(parse_meta(b.payload, b.file_offset, 1, &mut budget, &limits.parse)?);
            }
            FourCc::MOOV => {
                if moov.is_some() {
                    return Err(AvifError::DuplicateBox("moov"));
                }
                moov = Some((b.payload, b.file_offset));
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

    let (moov_payload, moov_offset) = moov.ok_or(AvifError::MissingBox("moov"))?;
    let (movie_timescale, tracks) =
        parse_moov(moov_payload, moov_offset, 1, &mut budget, &limits)?;

    let is_color_candidate = |t: &RawTrack<'_>, handler: FourCc| {
        t.handler == Some(handler) && t.av01.is_some() && !t.is_alpha_aux && t.auxl_refs.is_empty()
    };
    let color_idx = tracks
        .iter()
        .position(|t| is_color_candidate(t, FourCc::PICT))
        .or_else(|| tracks.iter().position(|t| is_color_candidate(t, VIDE)))
        .ok_or(AvifError::MissingBox("av01"))?;

    let color_raw = &tracks[color_idx];
    let color_id = color_raw.track_id;
    let alpha_idx = tracks.iter().enumerate().position(|(i, t)| {
        i != color_idx
            && t.track_id != color_id
            && matches!(t.handler, Some(AUXV | FourCc::PICT))
            && t.is_alpha_aux
            && t.auxl_refs.contains(&color_id)
    });

    let mut total_sample_bytes = 0usize;
    let mut color_track =
        stbl::build_track(color_raw, &mdats, &limits, &mut total_sample_bytes)?;
    let (alpha_track, premultiplied_alpha) = match alpha_idx {
        Some(idx) => {
            let alpha_raw = &tracks[idx];
            if alpha_raw.av01.is_none() {
                return Err(AvifError::Unsupported("alpha sequence track must use 'av01'"));
            }
            let alpha = stbl::build_track(alpha_raw, &mdats, &limits, &mut total_sample_bytes)?;
            if alpha.samples.len() != color_track.samples.len() {
                return Err(AvifError::InvalidBox(
                    "alpha track sample count does not match color track",
                ));
            }
            let prem = color_raw.prem_refs.contains(&alpha.track_id)
                || alpha_raw.prem_refs.contains(&color_id);
            (Some(alpha), prem)
        }
        None => (None, false),
    };

    let has_meta = meta.is_some();
    if let Some(meta) = &meta {
        apply_meta_fallbacks(meta, &mut color_track)?;
    }
    let plays = compute_plays(color_raw.elst, color_raw.tkhd_duration);

    Ok(AvifSequence {
        file_type,
        movie_timescale,
        color_track,
        alpha_track,
        premultiplied_alpha,
        plays,
        has_meta,
    })
}

fn apply_meta_fallbacks(meta: &Meta<'_>, track: &mut AvifTrack) -> Result<()> {
    let primary_id = meta.primary_item_id;
    let mut has_nclx = track.nclx().is_some();
    let mut has_icc = track.icc_profile().is_some();
    let inherit_transforms = track.matrix == IDENTITY_MATRIX && track.transforms.is_empty();
    for assoc in meta.associations() {
        if assoc.item_id != primary_id {
            continue;
        }
        let Some(prop) = meta.property(assoc.property_index) else {
            continue;
        };
        match prop {
            Property::ColrNclx(nclx) if !has_nclx => {
                has_nclx = true;
                try_push(&mut track.color_information, ColorInformation::Nclx(nclx))?;
            }
            Property::ColrRestrictedIcc(icc) if !has_icc => {
                has_icc = true;
                try_push(
                    &mut track.color_information,
                    ColorInformation::RestrictedIcc(try_copy_slice(icc)?),
                )?;
            }
            Property::ColrUnrestrictedIcc(icc) if !has_icc => {
                has_icc = true;
                try_push(
                    &mut track.color_information,
                    ColorInformation::UnrestrictedIcc(try_copy_slice(icc)?),
                )?;
            }
            Property::Irot(rot) if inherit_transforms => {
                try_push(&mut track.transforms, Transform::Rotation(rot))?;
            }
            Property::Imir(mir) if inherit_transforms => {
                try_push(&mut track.transforms, Transform::Mirror(mir))?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct EditListInfo {
    repeat: bool,
    entry_count: u32,
    total_segment_duration: u64,
}

fn compute_plays(elst: Option<EditListInfo>, tkhd_duration: Option<u64>) -> Option<u32> {
    let elst = elst?;
    if elst.entry_count == 0 {
        return None;
    }
    if !elst.repeat {
        return Some(elst.entry_count.max(1));
    }
    let tkhd_dur = tkhd_duration?;
    if elst.total_segment_duration == 0 {
        return None;
    }
    let count = tkhd_dur / elst.total_segment_duration;
    if count <= 1 {
        None
    } else {
        Some(u32::try_from(count).unwrap_or(u32::MAX))
    }
}

struct Av01Entry {
    width: u32,
    height: u32,
    av1c: Option<Av1Config>,
    color_information: Vec<ColorInformation>,
    transforms: Vec<Transform>,
}

struct RawTrack<'a> {
    track_id: u32,
    tkhd_duration: Option<u64>,
    matrix: [i32; 9],
    elst: Option<EditListInfo>,
    auxl_refs: Vec<u32>,
    prem_refs: Vec<u32>,
    timescale: Option<u32>,
    handler: Option<FourCc>,
    av01: Option<Av01Entry>,
    is_alpha_aux: bool,
    stts: Option<&'a [u8]>,
    stsc: Option<&'a [u8]>,
    stsz: Option<&'a [u8]>,
    stco: Option<(&'a [u8], bool)>,
    stss: Option<&'a [u8]>,
}

fn parse_moov<'a>(
    payload: &'a [u8],
    base_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &SequenceLimits,
) -> Result<(u32, Vec<RawTrack<'a>>)> {
    let mut iter = BoxIter::new(payload, base_offset, depth);
    let mut movie_timescale: Option<u32> = None;
    let mut tracks: Vec<RawTrack<'a>> = Vec::new();
    while let Some(b) = iter.next_box(budget)? {
        match b.kind {
            MVHD => {
                if movie_timescale.is_some() {
                    return Err(AvifError::DuplicateBox("mvhd"));
                }
                let (ts, dur) = parse_timescale_duration(b.payload)?;
                if let Some(d) = dur {
                    check_duration(ts, u128::from(d), limits.max_duration_secs)?;
                }
                movie_timescale = Some(ts);
            }
            FourCc::TRAK => {
                if tracks.len() >= limits.max_tracks {
                    return Err(AvifError::LimitExceeded("AVIF sequence track count exceeds limit"));
                }
                let track = parse_trak(b.payload, b.file_offset, depth + 1, budget, limits)?;
                try_push(&mut tracks, track)?;
            }
            kind if is_plain_container(kind) => {
                validate_nested_container(b.payload, b.file_offset, depth + 1, budget)?;
            }
            _ => {}
        }
    }
    let ts = movie_timescale.ok_or(AvifError::MissingBox("mvhd"))?;
    Ok((ts, tracks))
}

fn parse_timescale_duration(payload: &[u8]) -> Result<(u32, Option<u64>)> {
    let fb = split_fullbox(payload)?;
    let mut d = fb.body;
    let (ts, dur, sentinel) = match fb.version {
        0 => {
            let _ = read_u32(&mut d)?;
            let _ = read_u32(&mut d)?;
            let ts = read_u32(&mut d)?;
            let dur = u64::from(read_u32(&mut d)?);
            (ts, dur, u64::from(u32::MAX))
        }
        1 => {
            let _ = read_u64(&mut d)?;
            let _ = read_u64(&mut d)?;
            let ts = read_u32(&mut d)?;
            let dur = read_u64(&mut d)?;
            (ts, dur, u64::MAX)
        }
        _ => return Err(AvifError::Unsupported("unsupported header box version")),
    };
    if ts == 0 {
        return Err(AvifError::InvalidBox("AVIF sequence timescale must be non-zero"));
    }
    let finite = (dur > 0 && dur != sentinel && dur != i64::MAX as u64).then_some(dur);
    Ok((ts, finite))
}

fn check_duration(timescale: u32, ticks: u128, max_secs: u64) -> Result<()> {
    let max_ticks = u128::from(timescale).saturating_mul(u128::from(max_secs));
    if ticks > max_ticks {
        return Err(AvifError::LimitExceeded("AVIF sequence duration exceeds limit"));
    }
    Ok(())
}

fn parse_trak<'a>(
    payload: &'a [u8],
    base_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &SequenceLimits,
) -> Result<RawTrack<'a>> {
    let mut iter = BoxIter::new(payload, base_offset, depth);
    let mut saw_tkhd = false;
    let mut saw_mdia = false;
    let mut track = RawTrack {
        track_id: 0,
        tkhd_duration: None,
        matrix: IDENTITY_MATRIX,
        elst: None,
        auxl_refs: Vec::new(),
        prem_refs: Vec::new(),
        timescale: None,
        handler: None,
        av01: None,
        is_alpha_aux: false,
        stts: None,
        stsc: None,
        stsz: None,
        stco: None,
        stss: None,
    };
    while let Some(b) = iter.next_box(budget)? {
        match b.kind {
            TKHD => {
                if saw_tkhd {
                    return Err(AvifError::DuplicateBox("tkhd"));
                }
                saw_tkhd = true;
                let (id, dur, matrix) = parse_tkhd(b.payload)?;
                track.track_id = id;
                track.tkhd_duration = dur;
                track.matrix = matrix;
            }
            FourCc::EDTS => {
                let mut eiter = BoxIter::new(b.payload, b.file_offset, depth + 1);
                while let Some(eb) = eiter.next_box(budget)? {
                    if eb.kind == ELST {
                        if track.elst.is_some() {
                            return Err(AvifError::DuplicateBox("elst"));
                        }
                        track.elst = Some(parse_elst(eb.payload, limits.max_samples)?);
                    }
                }
            }
            FourCc::TREF => {
                parse_tref(b.payload, b.file_offset, depth + 1, budget, limits, &mut track)?;
            }
            FourCc::MDIA => {
                if saw_mdia {
                    return Err(AvifError::DuplicateBox("mdia"));
                }
                saw_mdia = true;
                parse_mdia(b.payload, b.file_offset, depth + 1, budget, limits, &mut track)?;
            }
            kind if is_plain_container(kind) => {
                validate_nested_container(b.payload, b.file_offset, depth + 1, budget)?;
            }
            _ => {}
        }
    }
    if !saw_tkhd {
        return Err(AvifError::MissingBox("tkhd"));
    }
    Ok(track)
}

fn parse_tkhd(payload: &[u8]) -> Result<(u32, Option<u64>, [i32; 9])> {
    let fb = split_fullbox(payload)?;
    let mut d = fb.body;
    let (track_id, dur, sentinel) = match fb.version {
        0 => {
            let _ = read_u32(&mut d)?;
            let _ = read_u32(&mut d)?;
            let id = read_u32(&mut d)?;
            let _ = read_u32(&mut d)?;
            let dur = u64::from(read_u32(&mut d)?);
            (id, dur, u64::from(u32::MAX))
        }
        1 => {
            let _ = read_u64(&mut d)?;
            let _ = read_u64(&mut d)?;
            let id = read_u32(&mut d)?;
            let _ = read_u32(&mut d)?;
            let dur = read_u64(&mut d)?;
            (id, dur, u64::MAX)
        }
        _ => return Err(AvifError::Unsupported("unsupported tkhd version")),
    };
    if track_id == 0 {
        return Err(AvifError::InvalidBox("tkhd track_id must be non-zero"));
    }
    // reserved(8) + layer(2) + alternate_group(2) + volume(2) + reserved(2)
    d = d.get(16..).ok_or(AvifError::UnexpectedEof)?;
    let mut matrix = [0i32; 9];
    for slot in &mut matrix {
        *slot = read_i32(&mut d)?;
    }
    // width(4) + height(4)
    let _ = read_u32(&mut d)?;
    let _ = read_u32(&mut d)?;
    let finite = (dur > 0 && dur != sentinel && dur != i64::MAX as u64).then_some(dur);
    Ok((track_id, finite, matrix))
}

fn parse_elst(payload: &[u8], max_entries: usize) -> Result<EditListInfo> {
    let fb = split_fullbox(payload)?;
    let entry_bytes = match fb.version {
        0 => 12usize,
        1 => 20usize,
        _ => return Err(AvifError::Unsupported("unsupported elst version")),
    };
    let mut d = fb.body;
    let entry_count = read_u32(&mut d)?;
    let count = to_usize_u32(entry_count)?;
    if count > max_entries {
        return Err(AvifError::LimitExceeded("elst entry count exceeds limit"));
    }
    if count > d.len() / entry_bytes {
        return Err(AvifError::UnexpectedEof);
    }
    let mut total_segment_duration = 0u64;
    for _ in 0..count {
        let seg = if fb.version == 0 {
            let s = u64::from(read_u32(&mut d)?);
            let _ = read_i32(&mut d)?;
            s
        } else {
            let s = read_u64(&mut d)?;
            let _ = read_u64(&mut d)?;
            s
        };
        let _ = read_u32(&mut d)?; // media_rate_integer + media_rate_fraction
        total_segment_duration = total_segment_duration.saturating_add(seg);
    }
    Ok(EditListInfo { repeat: (fb.flags & 1) != 0, entry_count, total_segment_duration })
}

fn parse_tref(
    payload: &[u8],
    base_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &SequenceLimits,
    track: &mut RawTrack<'_>,
) -> Result<()> {
    let mut iter = BoxIter::new(payload, base_offset, depth);
    while let Some(b) = iter.next_box(budget)? {
        if b.kind != FourCc::AUXL && b.kind != FourCc::PREM {
            continue;
        }
        if b.payload.len() % 4 != 0 {
            return Err(AvifError::InvalidBox("tref entry length is not a multiple of 4"));
        }
        let count = b.payload.len() / 4;
        let dst = if b.kind == FourCc::AUXL { &mut track.auxl_refs } else { &mut track.prem_refs };
        if dst.len().saturating_add(count) > limits.parse.max_references {
            return Err(AvifError::LimitExceeded("tref reference count exceeds limit"));
        }
        let mut d = b.payload;
        for _ in 0..count {
            try_push(dst, read_u32(&mut d)?)?;
        }
    }
    Ok(())
}

fn parse_mdia<'a>(
    payload: &'a [u8],
    base_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &SequenceLimits,
    track: &mut RawTrack<'a>,
) -> Result<()> {
    let mut iter = BoxIter::new(payload, base_offset, depth);
    let mut saw_minf = false;
    while let Some(b) = iter.next_box(budget)? {
        match b.kind {
            MDHD => {
                if track.timescale.is_some() {
                    return Err(AvifError::DuplicateBox("mdhd"));
                }
                let (ts, dur) = parse_timescale_duration(b.payload)?;
                if let Some(d) = dur {
                    check_duration(ts, u128::from(d), limits.max_duration_secs)?;
                }
                track.timescale = Some(ts);
            }
            FourCc::HDLR => {
                if track.handler.is_some() {
                    return Err(AvifError::DuplicateBox("hdlr"));
                }
                let fb = split_fullbox(b.payload)?;
                if fb.version != 0 {
                    return Err(AvifError::Unsupported("unsupported hdlr version"));
                }
                let mut d = fb.body;
                let _ = read_u32(&mut d)?;
                track.handler = Some(read_fourcc(&mut d)?);
            }
            FourCc::MINF => {
                if saw_minf {
                    return Err(AvifError::DuplicateBox("minf"));
                }
                saw_minf = true;
                let mut miter = BoxIter::new(b.payload, b.file_offset, depth + 1);
                let mut saw_stbl = false;
                while let Some(mb) = miter.next_box(budget)? {
                    if mb.kind == FourCc::STBL {
                        if saw_stbl {
                            return Err(AvifError::DuplicateBox("stbl"));
                        }
                        saw_stbl = true;
                        stbl::parse_stbl(mb.payload, mb.file_offset, depth + 2, budget, limits, track)?;
                    } else if is_plain_container(mb.kind) {
                        validate_nested_container(mb.payload, mb.file_offset, depth + 2, budget)?;
                    }
                }
            }
            kind if is_plain_container(kind) => {
                validate_nested_container(b.payload, b.file_offset, depth + 1, budget)?;
            }
            _ => {}
        }
    }
    Ok(())
}
