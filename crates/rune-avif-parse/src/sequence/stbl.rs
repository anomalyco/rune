//! Sample-table (`stbl`) parsing and `mdat`-bounded sample resolution for `avis` tracks.

use alloc::vec::Vec;

use super::Av01Entry;
use super::AvifSample;
use super::AvifTrack;
use super::RawTrack;
use super::SequenceLimits;
use super::check_duration;
use crate::boxes::BoxIter;
use crate::boxes::FourCc;
use crate::boxes::Mdat;
use crate::boxes::read_u16;
use crate::boxes::read_u32;
use crate::boxes::read_u64;
use crate::boxes::split_fullbox;
use crate::error::AvifError;
use crate::error::BoxBudget;
use crate::error::Result;
use crate::error::checked_add_u64;
use crate::error::checked_add_usize;
use crate::error::to_usize;
use crate::error::to_usize_u32;
use crate::error::try_copy_slice;
use crate::error::try_push;
use crate::error::try_vec_with_capacity;
use crate::props::ColorInformation;
use crate::props::Property;
use crate::props::Transform;
use crate::props::parse_property;

const STSD: FourCc = FourCc(*b"stsd");
const STTS: FourCc = FourCc(*b"stts");
const STSC: FourCc = FourCc(*b"stsc");
const STSZ: FourCc = FourCc(*b"stsz");
const STCO: FourCc = FourCc(*b"stco");
const CO64: FourCc = FourCc(*b"co64");
const STSS: FourCc = FourCc(*b"stss");
const AUXI: FourCc = FourCc(*b"auxi");

/// Fixed byte length of an ISO/IEC 14496-12 `VisualSampleEntry` body before child boxes.
const VISUAL_SAMPLE_ENTRY_BYTES: usize = 78;
pub(super) fn parse_stbl<'a>(
    payload: &'a [u8],
    base_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &SequenceLimits,
    track: &mut RawTrack<'a>,
) -> Result<()> {
    let mut iter = BoxIter::new(payload, base_offset, depth);
    let mut saw_stsd = false;
    while let Some(b) = iter.next_box(budget)? {
        match b.kind {
            STSD => {
                if saw_stsd {
                    return Err(AvifError::DuplicateBox("stsd"));
                }
                saw_stsd = true;
                parse_stsd(b.payload, b.file_offset, depth + 1, budget, limits, track)?;
            }
            STTS => {
                if track.stts.is_some() {
                    return Err(AvifError::DuplicateBox("stts"));
                }
                track.stts = Some(b.payload);
            }
            STSC => {
                if track.stsc.is_some() {
                    return Err(AvifError::DuplicateBox("stsc"));
                }
                track.stsc = Some(b.payload);
            }
            STSZ => {
                if track.stsz.is_some() {
                    return Err(AvifError::DuplicateBox("stsz"));
                }
                track.stsz = Some(b.payload);
            }
            STCO | CO64 => {
                if track.stco.is_some() {
                    return Err(AvifError::DuplicateBox("stco"));
                }
                track.stco = Some((b.payload, b.kind == CO64));
            }
            STSS => {
                if track.stss.is_some() {
                    return Err(AvifError::DuplicateBox("stss"));
                }
                track.stss = Some(b.payload);
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_stsd(
    payload: &[u8],
    base_offset: u64,
    depth: usize,
    budget: &mut BoxBudget,
    limits: &SequenceLimits,
    track: &mut RawTrack<'_>,
) -> Result<()> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 {
        return Err(AvifError::Unsupported("unsupported stsd version"));
    }
    let mut d = fb.body;
    let entry_count = to_usize_u32(read_u32(&mut d)?)?;
    if entry_count > limits.parse.max_properties {
        return Err(AvifError::LimitExceeded("stsd entry count exceeds limit"));
    }
    let mut iter = BoxIter::new(d, checked_add_u64(base_offset, 8)?, depth);
    let mut seen = 0usize;
    while seen < entry_count {
        let Some(entry) = iter.next_box(budget)? else {
            return Err(AvifError::UnexpectedEof);
        };
        seen += 1;
        if entry.kind != FourCc::AV01 || track.av01.is_some() {
            continue;
        }
        let (head, children) = entry
            .payload
            .split_at_checked(VISUAL_SAMPLE_ENTRY_BYTES)
            .ok_or(AvifError::UnexpectedEof)?;
        let mut dims = &head[24..28];
        let width = u32::from(read_u16(&mut dims)?);
        let height = u32::from(read_u16(&mut dims)?);
        if width == 0 || height == 0 {
            return Err(AvifError::InvalidBox("av01 sample entry has zero dimensions"));
        }
        let mut av1c = None;
        let mut color_information = Vec::new();
        let mut transforms = Vec::new();
        let (mut has_nclx, mut has_icc) = (false, false);
        let child_base = checked_add_u64(entry.file_offset, VISUAL_SAMPLE_ENTRY_BYTES as u64)?;
        let mut citer = BoxIter::new(children, child_base, depth + 1);
        while let Some(cb) = citer.next_box(budget)? {
            let prop_kind = if cb.kind == AUXI { FourCc::AUXC } else { cb.kind };
            match parse_property(prop_kind, cb.payload, &limits.parse)? {
                Property::Av1C(cfg) if av1c.is_none() => av1c = Some(cfg.into_owned()?),
                Property::ColrNclx(nclx) if !has_nclx => {
                    has_nclx = true;
                    try_push(&mut color_information, ColorInformation::Nclx(nclx))?;
                }
                Property::ColrRestrictedIcc(icc) if !has_icc => {
                    has_icc = true;
                    try_push(
                        &mut color_information,
                        ColorInformation::RestrictedIcc(try_copy_slice(icc)?),
                    )?;
                }
                Property::ColrUnrestrictedIcc(icc) if !has_icc => {
                    has_icc = true;
                    try_push(
                        &mut color_information,
                        ColorInformation::UnrestrictedIcc(try_copy_slice(icc)?),
                    )?;
                }
                Property::AuxAlpha if cb.kind == AUXI => track.is_alpha_aux = true,
                Property::Irot(rot) => try_push(&mut transforms, Transform::Rotation(rot))?,
                Property::Imir(mir) => try_push(&mut transforms, Transform::Mirror(mir))?,
                _ => {}
            }
        }
        track.av01 = Some(Av01Entry { width, height, av1c, color_information, transforms });
    }
    Ok(())
}

pub(super) fn build_track(
    raw: &RawTrack<'_>,
    mdats: &[Mdat<'_>],
    limits: &SequenceLimits,
    total_sample_bytes: &mut usize,
) -> Result<AvifTrack> {
    let timescale = raw.timescale.ok_or(AvifError::MissingBox("mdhd"))?;
    let av01 = raw.av01.as_ref().ok_or(AvifError::MissingBox("av01"))?;
    let sizes = parse_stsz(raw.stsz.ok_or(AvifError::MissingBox("stsz"))?, limits.max_samples)?;
    let sample_count = sizes.len();
    let (durations, duration_ticks) = parse_stts(
        raw.stts.ok_or(AvifError::MissingBox("stts"))?,
        sample_count,
        timescale,
        limits.max_duration_secs,
    )?;
    let stsc = parse_stsc(raw.stsc.ok_or(AvifError::MissingBox("stsc"))?, limits.max_samples)?;
    let (stco_bytes, is_co64) = raw.stco.ok_or(AvifError::MissingBox("stco"))?;
    let chunks = parse_stco(stco_bytes, is_co64, limits.max_samples)?;
    let sync_flags = parse_stss(raw.stss, sample_count, limits.max_samples)?;

    let mut samples = try_vec_with_capacity(sample_count)?;
    let mut run_idx = 0usize;
    let mut sample_idx = 0usize;
    for (chunk_idx, &chunk_offset) in chunks.iter().enumerate() {
        let chunk_num = u32::try_from(chunk_idx + 1).map_err(|_| AvifError::IntegerOverflow)?;
        while run_idx + 1 < stsc.len() && stsc[run_idx + 1].0 <= chunk_num {
            run_idx += 1;
        }
        let per_chunk = stsc[run_idx].1;
        let mut cursor = chunk_offset;
        for _ in 0..per_chunk {
            if sample_idx >= sample_count {
                return Err(AvifError::InvalidBox("stsc references more samples than stsz"));
            }
            let size = sizes[sample_idx];
            if size == 0 {
                return Err(AvifError::InvalidBox("AVIF sequence sample has zero size"));
            }
            let offset = verify_in_mdat(cursor, size, mdats)?;
            *total_sample_bytes = checked_add_usize(*total_sample_bytes, size)?;
            if *total_sample_bytes > limits.parse.max_item_bytes {
                return Err(AvifError::LimitExceeded("AVIF sequence sample bytes exceed limit"));
            }
            samples.push(AvifSample {
                offset,
                size,
                duration_ticks: durations[sample_idx],
                is_sync: sync_flags[sample_idx],
            });
            cursor = checked_add_u64(cursor, size as u64)?;
            sample_idx += 1;
        }
    }
    if sample_idx != sample_count {
        return Err(AvifError::InvalidBox("stsc/stco do not cover all stsz samples"));
    }

    Ok(AvifTrack {
        track_id: raw.track_id,
        width: av01.width,
        height: av01.height,
        timescale,
        duration_ticks,
        matrix: raw.matrix,
        av1c: av01.av1c.clone(),
        color_information: av01.color_information.clone(),
        transforms: av01.transforms.clone(),
        samples,
    })
}

fn verify_in_mdat(offset: u64, size: usize, mdats: &[Mdat<'_>]) -> Result<usize> {
    for mdat in mdats {
        let Some(rel_u64) = offset.checked_sub(mdat.offset) else {
            continue;
        };
        let Ok(rel) = usize::try_from(rel_u64) else {
            continue;
        };
        if rel >= mdat.data.len() {
            continue;
        }
        let Some(end) = rel.checked_add(size) else {
            return Err(AvifError::InvalidLocation("sample length overflows mdat"));
        };
        if end > mdat.data.len() {
            return Err(AvifError::InvalidLocation("sample crosses mdat boundary"));
        }
        return to_usize(offset);
    }
    Err(AvifError::InvalidLocation("sample is not inside an mdat box"))
}

fn parse_stsz(payload: &[u8], max_samples: usize) -> Result<Vec<usize>> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 {
        return Err(AvifError::Unsupported("unsupported stsz version"));
    }
    let mut d = fb.body;
    let default_size = to_usize_u32(read_u32(&mut d)?)?;
    let count = to_usize_u32(read_u32(&mut d)?)?;
    if count == 0 {
        return Err(AvifError::InvalidBox("stsz sample count must be non-zero"));
    }
    if count > max_samples {
        return Err(AvifError::LimitExceeded("AVIF sequence frame count exceeds limit"));
    }
    if default_size == 0 && count > d.len() / 4 {
        return Err(AvifError::UnexpectedEof);
    }
    let mut sizes = try_vec_with_capacity(count)?;
    for _ in 0..count {
        let sz = if default_size == 0 { to_usize_u32(read_u32(&mut d)?)? } else { default_size };
        sizes.push(sz);
    }
    Ok(sizes)
}

fn parse_stts(
    payload: &[u8],
    expected_samples: usize,
    timescale: u32,
    max_duration_secs: u64,
) -> Result<(Vec<u32>, u64)> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 {
        return Err(AvifError::Unsupported("unsupported stts version"));
    }
    let mut d = fb.body;
    let entry_count = to_usize_u32(read_u32(&mut d)?)?;
    if entry_count == 0 || entry_count > expected_samples {
        return Err(AvifError::InvalidBox("invalid stts entry count"));
    }
    if entry_count > d.len() / 8 {
        return Err(AvifError::UnexpectedEof);
    }
    let mut durations = try_vec_with_capacity(expected_samples)?;
    let mut total_ticks = 0u128;
    for _ in 0..entry_count {
        let count = to_usize_u32(read_u32(&mut d)?)?;
        let delta = read_u32(&mut d)?;
        if count > expected_samples.saturating_sub(durations.len()) {
            return Err(AvifError::InvalidBox("stts sample count exceeds stsz"));
        }
        total_ticks = total_ticks.saturating_add((count as u128) * u128::from(delta));
        check_duration(timescale, total_ticks, max_duration_secs)?;
        for _ in 0..count {
            durations.push(delta);
        }
    }
    if durations.len() != expected_samples {
        return Err(AvifError::InvalidBox("stts sample count does not match stsz"));
    }
    let total_u64 = u64::try_from(total_ticks).map_err(|_| AvifError::IntegerOverflow)?;
    Ok((durations, total_u64))
}

fn parse_stsc(payload: &[u8], max_entries: usize) -> Result<Vec<(u32, u32)>> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 {
        return Err(AvifError::Unsupported("unsupported stsc version"));
    }
    let mut d = fb.body;
    let entry_count = to_usize_u32(read_u32(&mut d)?)?;
    if entry_count == 0 {
        return Err(AvifError::InvalidBox("stsc entry count must be non-zero"));
    }
    if entry_count > max_entries {
        return Err(AvifError::LimitExceeded("stsc entry count exceeds limit"));
    }
    if entry_count > d.len() / 12 {
        return Err(AvifError::UnexpectedEof);
    }
    let mut runs = try_vec_with_capacity(entry_count)?;
    let mut prev_first = 0u32;
    for i in 0..entry_count {
        let first_chunk = read_u32(&mut d)?;
        let samples_per_chunk = read_u32(&mut d)?;
        let _sample_desc_idx = read_u32(&mut d)?;
        if (i == 0 && first_chunk != 1) || first_chunk <= prev_first || samples_per_chunk == 0 {
            return Err(AvifError::InvalidBox("invalid stsc run"));
        }
        prev_first = first_chunk;
        runs.push((first_chunk, samples_per_chunk));
    }
    Ok(runs)
}

fn parse_stco(payload: &[u8], is_co64: bool, max_chunks: usize) -> Result<Vec<u64>> {
    let fb = split_fullbox(payload)?;
    if fb.version != 0 {
        return Err(AvifError::Unsupported("unsupported chunk offset box version"));
    }
    let mut d = fb.body;
    let count = to_usize_u32(read_u32(&mut d)?)?;
    if count == 0 {
        return Err(AvifError::InvalidBox("chunk offset table is empty"));
    }
    if count > max_chunks {
        return Err(AvifError::LimitExceeded("chunk offset count exceeds limit"));
    }
    let width = if is_co64 { 8usize } else { 4usize };
    if count > d.len() / width {
        return Err(AvifError::UnexpectedEof);
    }
    let mut offsets = try_vec_with_capacity(count)?;
    for _ in 0..count {
        let off = if is_co64 { read_u64(&mut d)? } else { u64::from(read_u32(&mut d)?) };
        offsets.push(off);
    }
    Ok(offsets)
}

fn parse_stss(
    payload: Option<&[u8]>,
    sample_count: usize,
    max_entries: usize,
) -> Result<Vec<bool>> {
    let mut flags = try_vec_with_capacity(sample_count)?;
    let Some(payload) = payload else {
        flags.resize(sample_count, true);
        return Ok(flags);
    };
    let fb = split_fullbox(payload)?;
    if fb.version != 0 {
        return Err(AvifError::Unsupported("unsupported stss version"));
    }
    let mut d = fb.body;
    let count = to_usize_u32(read_u32(&mut d)?)?;
    if count > max_entries {
        return Err(AvifError::LimitExceeded("stss entry count exceeds limit"));
    }
    if count > d.len() / 4 {
        return Err(AvifError::UnexpectedEof);
    }
    flags.resize(sample_count, false);
    for _ in 0..count {
        let idx = to_usize_u32(read_u32(&mut d)?)?;
        if idx == 0 || idx > sample_count {
            return Err(AvifError::InvalidBox("stss sample number out of range"));
        }
        flags[idx - 1] = true;
    }
    Ok(flags)
}
