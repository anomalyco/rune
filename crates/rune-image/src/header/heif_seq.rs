//! Zero-dependency, bounded ISO-BMFF preflight for animated HEIF/HEIC image sequences.
//!
//! Compiles under `feature = "runtime"` independently of the `heif` and `animated` features so
//! `probe_raster`, `probe_raster_with_format`, and pre-decode validation inspect `ftyp`, `meta`
//! `ispe` properties, and `moov`/`trak` headers before opening `ImageIO` or `libheif`.
//! Top-level `mdat` payloads are skipped in O(1) by box header size because encoders such as
//! Apple's `ImageIO` place `moov` after `mdat`.
#![forbid(unsafe_code)]

use super::{be_u32, be_u64, bmff, bytes_at, read_bmff_box};
use crate::{HeifError, ImageError, ImageLimits};

/// Maximum number of frames accepted in a HEIF/HEIC image sequence.
pub(crate) const MAX_HEIF_SEQ_FRAMES: u32 = 3_600;
/// Maximum single-play duration (in seconds) accepted in a HEIF/HEIC image sequence.
pub(crate) const MAX_HEIF_SEQ_DURATION_SECS: u64 = 300;
/// Maximum size (in bytes) of a `moov` box inspected during HEIF sequence preflight.
pub(crate) const MAX_HEIF_SEQ_MOOV_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of ISO-BMFF boxes visited during a single HEIF sequence preflight.
const MAX_HEIF_SEQ_BOXES: usize = 4_096;

/// ISO-BMFF `ftyp` brands identifying HEIF/HEIC image sequences (ISO/IEC 23008-12).
const HEIF_SEQ_BRANDS: &[[u8; 4]] = &[*b"msf1", *b"hevc", *b"hevx", *b"hevm", *b"hevs"];

/// Validated metadata for a HEIF/HEIC image sequence container.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub(crate) struct HeifSeqInfo {
    /// Primary visual track width in pixels.
    pub(crate) width: u32,
    /// Primary visual track height in pixels.
    pub(crate) height: u32,
    /// Sample count of the primary visual track (one unrepeated media pass).
    pub(crate) frame_count: u32,
    /// Whether the container also carries a top-level `meta` box (for still fallback).
    pub(crate) has_meta: bool,
    /// Loop count derived from `mvhd`/`elst` (`None` loops forever).
    pub(crate) plays: Option<u32>,
    /// Per-sample durations in milliseconds when requested via [`parse_with_delays`].
    pub(crate) delays_ms: Vec<f64>,
}

/// Returns `true` when `bytes` is a HEIF/HEIC container that carries a top-level `moov` box
/// (including a truncated `moov` header so preflight rejects it cleanly) or advertises a HEIF
/// sequence `ftyp` brand (`msf1`, `hevc`, `hevx`, `hevm`, `hevs`) without a top-level `meta` box.
///
/// AVIF stills and `avis` sequences are excluded via [`bmff::is_heif`].
pub(crate) fn is_heif_sequence(bytes: &[u8]) -> bool {
    if !bmff::is_heif(bytes) {
        return false;
    }
    let has_seq_brand = has_sequence_brand(bytes);
    let mut pos = 0usize;
    let mut boxes = 0usize;
    let mut saw_meta = false;
    while pos < bytes.len() && boxes < MAX_HEIF_SEQ_BOXES {
        boxes += 1;
        if bytes.get(pos + 4..pos + 8) == Some(b"moov") {
            return true;
        }
        let Ok(Some((kind, _, next))) = read_bmff_box(bytes, pos, || ImageError(String::new()))
        else {
            break;
        };
        if &kind == b"meta" {
            saw_meta = true;
        }
        pos = next;
    }
    has_seq_brand && !saw_meta
}

fn has_sequence_brand(bytes: &[u8]) -> bool {
    let Ok(Some((kind, body, _))) = read_bmff_box(bytes, 0, || ImageError(String::new())) else {
        return false;
    };
    if &kind != b"ftyp" {
        return false;
    }
    let Some(major) = bytes_at::<4>(body, 0) else {
        return false;
    };
    if HEIF_SEQ_BRANDS.contains(&major) {
        return true;
    }
    body.get(8..).is_some_and(|compat| {
        compat
            .as_chunks::<4>()
            .0
            .iter()
            .take(bmff::MAX_COMPATIBLE_BRANDS)
            .any(|b| HEIF_SEQ_BRANDS.contains(b))
    })
}

/// Validates a HEIF/HEIC still or sequence header against `limits`, returning `(width, height)`.
pub(crate) fn dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), HeifError> {
    if is_heif_sequence(bytes) {
        parse_with_limits(bytes, limits).map(|info| (info.width, info.height))
    } else {
        bmff::heif_parse_with_limits(bytes, limits)
    }
}

/// Validates a HEIF/HEIC image sequence container against `limits` without allocating per-frame
/// delay storage.
pub(crate) fn parse_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<HeifSeqInfo, HeifError> {
    parse_inner(bytes, limits, false)
}

/// Validates a HEIF/HEIC image sequence container against `limits` and collects per-sample
/// durations in milliseconds from the primary visual track's `stts` box.
#[allow(dead_code)]
pub(crate) fn parse_with_delays(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<HeifSeqInfo, HeifError> {
    parse_inner(bytes, limits, true)
}

/// Returns `true` if a HEIF container contains a complete top-level `meta` box.
#[allow(dead_code)]
pub(crate) fn has_top_level_meta(bytes: &[u8]) -> bool {
    let mut pos = 0usize;
    let mut boxes = 0usize;
    while pos < bytes.len() && boxes < MAX_HEIF_SEQ_BOXES {
        boxes += 1;
        let Ok(Some((kind, _, next))) = read_bmff_box(bytes, pos, || ImageError(String::new()))
        else {
            return false;
        };
        if &kind == b"meta" {
            return true;
        }
        pos = next;
    }
    false
}

#[cold]
#[inline(never)]
fn invalid(msg: &'static str) -> HeifError {
    HeifError::InvalidInput(msg.into())
}

fn check_rgba(w: u32, h: u32, limits: ImageLimits) -> Result<(), HeifError> {
    if w == 0 || h == 0 {
        return Err(invalid("sequence image has zero dimension"));
    }
    if w > limits.max_side() || h > limits.max_side() {
        return Err(HeifError::OverBudget { width: w, height: h });
    }
    let px = u64::from(w) * u64::from(h);
    let ok = px <= limits.max_pixels()
        && px
            .checked_mul(4)
            .is_some_and(|n| n <= limits.max_alloc() && usize::try_from(n).is_ok());
    if !ok {
        return Err(HeifError::OverBudget { width: w, height: h });
    }
    Ok(())
}

fn next_box<'a>(
    data: &'a [u8],
    pos: &mut usize,
    budget: &mut usize,
) -> Result<Option<([u8; 4], &'a [u8])>, HeifError> {
    if *pos == data.len() {
        return Ok(None);
    }
    if *budget == 0 {
        return Err(invalid("box count limit exceeded"));
    }
    *budget -= 1;
    let raw = read_bmff_box(data, *pos, || ImageError(String::new()))
        .map_err(|_| invalid("truncated ISO-BMFF box"))?;
    let Some((kind, payload, end)) = raw else {
        return Ok(None);
    };
    *pos = end;
    Ok(Some((kind, payload)))
}

fn parse_inner(
    bytes: &[u8],
    limits: ImageLimits,
    collect_delays: bool,
) -> Result<HeifSeqInfo, HeifError> {
    if bytes.is_empty() {
        return Err(invalid("empty HEIF input"));
    }
    if limits.effective_max_pixels() == 0 {
        return Err(HeifError::OverBudget { width: 0, height: 0 });
    }
    if (bytes.len() as u64) > limits.max_encoded_bytes() {
        return Err(HeifError::OverBudget { width: 0, height: 0 });
    }
    if !bmff::is_heif(bytes) {
        return Err(invalid("not a HEIF/HEIC container"));
    }

    let mut budget = MAX_HEIF_SEQ_BOXES;
    let mut pos = 0usize;
    let mut has_meta = false;
    let mut moov: Option<&[u8]> = None;

    while let Some((kind, payload)) = next_box(bytes, &mut pos, &mut budget)? {
        match &kind {
            b"meta" => {
                if has_meta {
                    return Err(invalid("duplicate meta box"));
                }
                has_meta = true;
                check_meta_ispe(payload, limits, &mut budget)?;
            }
            b"moov" => {
                if moov.is_some() {
                    return Err(invalid("duplicate moov box"));
                }
                if payload.len() > MAX_HEIF_SEQ_MOOV_BYTES {
                    return Err(invalid("HEIF sequence moov box exceeds size limit"));
                }
                moov = Some(payload);
            }
            _ => {}
        }
    }

    let moov = moov.ok_or_else(|| invalid("missing moov box"))?;
    parse_moov(moov, has_meta, limits, collect_delays, &mut budget)
}

/// Validates any `ispe` item properties inside a companion `meta` box without requiring `pitm`.
fn check_meta_ispe(
    data: &[u8],
    limits: ImageLimits,
    budget: &mut usize,
) -> Result<(), HeifError> {
    let rest = data.get(4..).ok_or_else(|| invalid("truncated meta box"))?;
    if data[0] != 0 || data[1..4] != [0, 0, 0] {
        return Err(invalid("unsupported meta header"));
    }
    let mut pos = 0usize;
    while let Some((kind, payload)) = next_box(rest, &mut pos, budget)? {
        if &kind != b"iprp" {
            continue;
        }
        let mut ip = 0usize;
        while let Some((ck, cp)) = next_box(payload, &mut ip, budget)? {
            if &ck != b"ipco" {
                continue;
            }
            let mut pp = 0usize;
            while let Some((pk, pbody)) = next_box(cp, &mut pp, budget)? {
                if &pk == b"ispe" {
                    let head = pbody.get(..12).ok_or_else(|| invalid("truncated ispe box"))?;
                    if head[..4] != [0, 0, 0, 0] {
                        return Err(invalid("unsupported ispe header"));
                    }
                    let w = be_u32(head, 4).ok_or_else(|| invalid("truncated ispe box"))?;
                    let h = be_u32(head, 8).ok_or_else(|| invalid("truncated ispe box"))?;
                    check_rgba(w, h, limits)?;
                }
            }
        }
    }
    Ok(())
}

/// Parses `(timescale, finite_duration, is_indefinite)` from an ISO-BMFF v0/v1 `mvhd` or `mdhd`.
fn read_timescale_duration(payload: &[u8]) -> Result<(u32, Option<u64>, bool), HeifError> {
    let ver = *payload.first().ok_or_else(|| invalid("truncated header box"))?;
    let (ts, dur, unknown) = match ver {
        0 => {
            let d = payload.get(..20).ok_or_else(|| invalid("truncated v0 header box"))?;
            let ts = be_u32(d, 12).ok_or_else(|| invalid("truncated v0 header box"))?;
            let dur = u64::from(be_u32(d, 16).ok_or_else(|| invalid("truncated v0 header box"))?);
            (ts, dur, u64::from(u32::MAX))
        }
        1 => {
            let d = payload.get(..32).ok_or_else(|| invalid("truncated v1 header box"))?;
            let ts = be_u32(d, 20).ok_or_else(|| invalid("truncated v1 header box"))?;
            let dur = be_u64(d, 24).ok_or_else(|| invalid("truncated v1 header box"))?;
            (ts, dur, u64::MAX)
        }
        _ => return Err(invalid("unsupported mvhd/mdhd version")),
    };
    let indefinite = dur == unknown || dur == i64::MAX as u64;
    let finite = (dur > 0 && !indefinite).then_some(dur);
    Ok((ts, finite, indefinite))
}

fn check_single_play_duration(timescale: u32, ticks: u128) -> Result<(), HeifError> {
    if timescale == 0 {
        return Err(invalid("HEIF sequence has zero timescale"));
    }
    let max_ticks = u128::from(timescale) * u128::from(MAX_HEIF_SEQ_DURATION_SECS);
    if ticks > max_ticks {
        return Err(invalid("HEIF sequence duration exceeds limit"));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackKind {
    Pict,
    Vide,
    Aux,
}

struct ParsedTrack {
    kind: TrackKind,
    width: u32,
    height: u32,
    frame_count: u32,
    timescale: u32,
    total_ticks: u128,
    elst_repeat: bool,
    delays_ms: Vec<f64>,
}

fn parse_moov(
    data: &[u8],
    has_meta: bool,
    limits: ImageLimits,
    collect_delays: bool,
    budget: &mut usize,
) -> Result<HeifSeqInfo, HeifError> {
    let mut pos = 0usize;
    let mut mvhd: Option<(u32, Option<u64>, bool)> = None;
    let mut primary: Option<ParsedTrack> = None;

    while let Some((kind, payload)) = next_box(data, &mut pos, budget)? {
        match &kind {
            b"mvhd" => {
                if mvhd.is_some() {
                    return Err(invalid("duplicate mvhd box"));
                }
                let info = read_timescale_duration(payload)?;
                if info.1.is_some() && info.0 == 0 {
                    return Err(invalid("HEIF sequence mvhd has zero timescale"));
                }
                mvhd = Some(info);
            }
            b"trak" => {
                let want_delays =
                    collect_delays && !primary.as_ref().is_some_and(|p| p.kind == TrackKind::Pict);
                if let Some(track) = parse_track(payload, limits, want_delays, budget)? {
                    let replace = match (track.kind, primary.as_ref().map(|p| p.kind)) {
                        (TrackKind::Pict, Some(TrackKind::Pict)) => false,
                        (TrackKind::Pict, _) => true,
                        (TrackKind::Vide, None) => true,
                        _ => false,
                    };
                    if replace {
                        primary = Some(track);
                    }
                }
            }
            _ => {}
        }
    }

    let primary = primary.ok_or_else(|| invalid("HEIF sequence has no visual track"))?;
    let plays = derive_plays(mvhd, &primary);
    Ok(HeifSeqInfo {
        width: primary.width,
        height: primary.height,
        frame_count: primary.frame_count,
        has_meta,
        plays,
        delays_ms: primary.delays_ms,
    })
}

fn derive_plays(mvhd: Option<(u32, Option<u64>, bool)>, track: &ParsedTrack) -> Option<u32> {
    let Some((mvhd_ts, mvhd_dur, indefinite)) = mvhd else {
        return Some(1);
    };
    if indefinite {
        return None;
    }
    if !track.elst_repeat {
        return Some(1);
    }
    let Some(dur) = mvhd_dur else {
        return None;
    };
    if mvhd_ts == 0 || track.timescale == 0 || track.total_ticks == 0 {
        return Some(1);
    }
    let movie_secs = (dur as f64) / f64::from(mvhd_ts);
    let play_secs = (track.total_ticks as f64) / f64::from(track.timescale);
    if !movie_secs.is_finite() || !play_secs.is_finite() || play_secs <= 0.0 {
        return Some(1);
    }
    let ratio = (movie_secs / play_secs).round();
    if !ratio.is_finite() || ratio >= f64::from(u32::MAX) {
        None
    } else {
        Some((ratio as u32).max(1))
    }
}

fn parse_track(
    data: &[u8],
    limits: ImageLimits,
    collect_delays: bool,
    budget: &mut usize,
) -> Result<Option<ParsedTrack>, HeifError> {
    let mut pos = 0usize;
    let mut tkhd_dims: Option<(u32, u32)> = None;
    let mut elst_repeat = false;
    let mut mdia: Option<&[u8]> = None;

    while let Some((kind, payload)) = next_box(data, &mut pos, budget)? {
        match &kind {
            b"tkhd" => {
                let ver = *payload.first().ok_or_else(|| invalid("truncated tkhd box"))?;
                let (off, need) = match ver {
                    0 => (76usize, 84usize),
                    1 => (88, 96),
                    _ => return Err(invalid("unsupported tkhd version")),
                };
                let d = payload.get(..need).ok_or_else(|| invalid("truncated tkhd box"))?;
                let w_fp = be_u32(d, off).ok_or_else(|| invalid("truncated tkhd box"))?;
                let h_fp = be_u32(d, off + 4).ok_or_else(|| invalid("truncated tkhd box"))?;
                if w_fp != 0 || h_fp != 0 {
                    let tw = w_fp.saturating_add(0xffff) >> 16;
                    let th = h_fp.saturating_add(0xffff) >> 16;
                    check_rgba(tw, th, limits)?;
                    tkhd_dims = Some((tw, th));
                }
            }
            b"edts" => {
                let mut ep = 0usize;
                while let Some((ek, epayload)) = next_box(payload, &mut ep, budget)? {
                    if &ek == b"elst" {
                        let head =
                            epayload.get(..4).ok_or_else(|| invalid("truncated elst box"))?;
                        // ISO/IEC 14496-12 `flags & 1` marks a repeating edit list.
                        elst_repeat |= (head[3] & 1) != 0;
                    }
                }
            }
            b"mdia" => mdia = Some(payload),
            _ => {}
        }
    }

    let Some(mdia) = mdia else {
        return Ok(None);
    };
    let mut mp = 0usize;
    let mut handler: Option<[u8; 4]> = None;
    let mut mdhd: Option<(u32, Option<u64>)> = None;
    let mut stbl: Option<&[u8]> = None;
    while let Some((mk, mpayload)) = next_box(mdia, &mut mp, budget)? {
        match &mk {
            b"hdlr" => {
                handler = Some(
                    bytes_at::<4>(mpayload, 8).ok_or_else(|| invalid("truncated hdlr box"))?,
                );
            }
            b"mdhd" => {
                let (ts, finite, _) = read_timescale_duration(mpayload)?;
                mdhd = Some((ts, finite));
            }
            b"minf" => {
                let mut np = 0usize;
                while let Some((nk, npayload)) = next_box(mpayload, &mut np, budget)? {
                    if &nk == b"stbl" {
                        stbl = Some(npayload);
                    }
                }
            }
            _ => {}
        }
    }

    let track_kind = match handler.as_ref() {
        Some(b"pict") => TrackKind::Pict,
        Some(b"vide") => TrackKind::Vide,
        Some(b"auxv") => TrackKind::Aux,
        _ => return Ok(None),
    };

    let (timescale, mdhd_dur) = mdhd.ok_or_else(|| invalid("missing mdhd box in visual track"))?;
    if timescale == 0 {
        return Err(invalid("HEIF sequence track has zero timescale"));
    }
    if let Some(dur) = mdhd_dur {
        check_single_play_duration(timescale, u128::from(dur))?;
    }
    let stbl = stbl.ok_or_else(|| invalid("missing stbl box in visual track"))?;
    let want_delays = collect_delays && track_kind != TrackKind::Aux;
    let (stsd_dims, stsz_frames, stts_frames, total_ticks, delays_ms) =
        parse_stbl(stbl, timescale, limits, want_delays, budget)?;
    check_single_play_duration(timescale, total_ticks)?;

    let (width, height) = stsd_dims
        .or(tkhd_dims)
        .ok_or_else(|| invalid("missing dimensions in HEIF sequence visual track"))?;
    let frame_count = stsz_frames.min(stts_frames);
    Ok(Some(ParsedTrack {
        kind: track_kind,
        width,
        height,
        frame_count,
        timescale,
        total_ticks,
        elst_repeat,
        delays_ms,
    }))
}

type StblSummary = (Option<(u32, u32)>, u32, u32, u128, Vec<f64>);

fn parse_stbl(
    data: &[u8],
    timescale: u32,
    limits: ImageLimits,
    collect_delays: bool,
    budget: &mut usize,
) -> Result<StblSummary, HeifError> {
    let mut pos = 0usize;
    let mut dims: Option<(u32, u32)> = None;
    let mut stsz_frames: Option<u32> = None;
    let mut stts: Option<(u32, u128)> = None;
    let mut delays_ms = Vec::new();

    while let Some((kind, payload)) = next_box(data, &mut pos, budget)? {
        match &kind {
            b"stsd" => {
                let entries = payload.get(8..).ok_or_else(|| invalid("truncated stsd box"))?;
                let mut ep = 0usize;
                while let Some((_ek, epayload)) = next_box(entries, &mut ep, budget)? {
                    let raw = epayload
                        .get(24..28)
                        .ok_or_else(|| invalid("truncated visual sample entry"))?;
                    let w = u32::from(u16::from_be_bytes([raw[0], raw[1]]));
                    let h = u32::from(u16::from_be_bytes([raw[2], raw[3]]));
                    check_rgba(w, h, limits)?;
                    dims = Some(match dims {
                        Some((pw, ph)) => (pw.max(w), ph.max(h)),
                        None => (w, h),
                    });
                }
            }
            b"stsz" => {
                let head = payload.get(..12).ok_or_else(|| invalid("truncated stsz box"))?;
                let sample_size = be_u32(head, 4).ok_or_else(|| invalid("truncated stsz box"))?;
                let sample_count = be_u32(head, 8).ok_or_else(|| invalid("truncated stsz box"))?;
                if sample_count == 0 || sample_count > MAX_HEIF_SEQ_FRAMES {
                    return Err(invalid("HEIF sequence frame count exceeds limit"));
                }
                if sample_size == 0 {
                    let needed = (sample_count as usize)
                        .checked_mul(4)
                        .and_then(|n| n.checked_add(12))
                        .ok_or_else(|| invalid("stsz size overflow"))?;
                    if payload.len() < needed {
                        return Err(invalid("truncated stsz sample table"));
                    }
                }
                stsz_frames = Some(sample_count);
            }
            b"stts" => {
                let head = payload.get(..8).ok_or_else(|| invalid("truncated stts box"))?;
                let entry_count = be_u32(head, 4).ok_or_else(|| invalid("truncated stts box"))?;
                if entry_count == 0 || entry_count > MAX_HEIF_SEQ_FRAMES {
                    return Err(invalid("HEIF sequence frame count exceeds limit"));
                }
                let table = payload.get(8..).ok_or_else(|| invalid("truncated stts box"))?;
                let needed = (entry_count as usize)
                    .checked_mul(8)
                    .ok_or_else(|| invalid("stts size overflow"))?;
                if table.len() < needed {
                    return Err(invalid("truncated stts table"));
                }
                let mut total_frames = 0u32;
                let mut total_ticks = 0u128;
                delays_ms.clear();
                let ts_f64 = f64::from(timescale);
                for chunk in table[..needed].as_chunks::<8>().0 {
                    let count = be_u32(chunk, 0).ok_or_else(|| invalid("truncated stts entry"))?;
                    let delta = be_u32(chunk, 4).ok_or_else(|| invalid("truncated stts entry"))?;
                    total_frames = total_frames.saturating_add(count);
                    if total_frames > MAX_HEIF_SEQ_FRAMES {
                        return Err(invalid("HEIF sequence frame count exceeds limit"));
                    }
                    total_ticks = total_ticks.saturating_add(u128::from(count) * u128::from(delta));
                    if collect_delays && count > 0 {
                        let ms = f64::from(delta) * 1000.0 / ts_f64;
                        delays_ms
                            .try_reserve(count as usize)
                            .map_err(|_| HeifError::OverBudget { width: 0, height: 0 })?;
                        delays_ms.extend(std::iter::repeat_n(ms, count as usize));
                    }
                }
                if total_frames == 0 {
                    return Err(invalid("HEIF sequence has zero frames"));
                }
                stts = Some((total_frames, total_ticks));
            }
            _ => {}
        }
    }

    let stsz_frames = stsz_frames.ok_or_else(|| invalid("missing stsz box in visual track"))?;
    let (stts_frames, total_ticks) =
        stts.ok_or_else(|| invalid("missing stts box in visual track"))?;
    Ok((dims, stsz_frames, stts_frames, total_ticks, delays_ms))
}
