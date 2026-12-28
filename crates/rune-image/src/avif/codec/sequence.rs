//! Native animated AVIF (`avis`) sequence validation and frame-by-frame decoding.
//!
//! Validates the ISO-BMFF `moov`/track/sample tables with `rune-avif-parse` and every track's AV1
//! sequence/frame headers with `crate::header::av1::check_sequence_samples` before loading or
//! invoking any OS/runtime decoder backend.
#![deny(unsafe_code)]

#[cfg(any(feature = "animated", test))]
use std::sync::Arc;

use super::super::checked_rgba_bytes_with;
#[cfg(target_vendor = "apple")]
use super::super::color::{ColorAction, ColorTransform};
use super::super::color::{NclxColor, parse_av1_seq_hdr_color, resolve_cicp};
use super::super::limits::too_large;
use super::super::orientation::AvifOrientation;
#[cfg(not(target_vendor = "apple"))]
use super::codec_unavailable;
use super::{DecodedAvif, avif_err, invalid};
#[cfg(any(feature = "animated", test))]
use crate::animated::RawAnimFrame;
use crate::header::av1::check_sequence_samples;
use crate::{ColorGamut, ImageError, ImageLimits, MAX_ALLOC};

/// Maximum encoded `avis` payload accepted by native sequence decoders (64 MiB).
const MAX_ENCODED_BYTES: u64 = MAX_ALLOC / 4;

/// Returns `true` when this target has a usable native animated AVIF (`avis`) sequence decoder.
#[cfg_attr(not(feature = "animated"), allow(dead_code))]
pub(in super::super) fn sequences_available() -> bool {
    #[cfg(target_vendor = "apple")]
    {
        super::apple::sequences_available()
    }
    #[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
    {
        super::dav1d::is_available()
    }
    #[cfg(not(any(target_vendor = "apple", unix, windows)))]
    {
        false
    }
}

fn sequence_limits() -> rune_avif_parse::SequenceLimits {
    let parse = rune_avif_parse::ParseLimits::new()
        .with_ignore_oversized_icc(true)
        .with_max_grid_tiles(0);
    rune_avif_parse::SequenceLimits::new()
        .with_parse_limits(parse)
        .with_max_samples(crate::header::MAX_AVIS_FRAMES as usize)
        .with_max_duration_secs(crate::header::MAX_AVIS_DURATION_SECS)
}

fn track_orientation(track: &rune_avif_parse::AvifTrack) -> AvifOrientation {
    let mut orient = AvifOrientation::from_tkhd_matrix(track.matrix);
    if orient == AvifOrientation::IDENTITY {
        for tf in &track.transforms {
            match *tf {
                rune_avif_parse::Transform::Rotation(r) => orient.apply_irot(r.angle),
                rune_avif_parse::Transform::Mirror(m) => orient.apply_imir(m.axis),
            }
        }
    }
    orient
}

fn resolve_sequence_cicp(
    bytes: &[u8],
    seq: &rune_avif_parse::AvifSequence,
) -> (Option<NclxColor>, NclxColor) {
    let container_nclx = seq.color_track.nclx().map(NclxColor::from_parsed);
    let first_sample = seq
        .color_track
        .samples
        .first()
        .and_then(|s| s.slice(bytes));
    let seq_cicp = first_sample
        .and_then(parse_av1_seq_hdr_color)
        .or_else(|| {
            seq.color_track
                .av1c
                .as_ref()
                .and_then(|c| parse_av1_seq_hdr_color(&c.config_obus))
        });
    (container_nclx, resolve_cicp(container_nclx, seq_cicp))
}

fn parse_and_validate_sequence(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(rune_avif_parse::AvifSequence, u32, Option<NclxColor>, NclxColor), ImageError> {
    let max_encoded = limits.max_encoded_bytes().min(MAX_ENCODED_BYTES);
    if (bytes.len() as u64) > max_encoded {
        return Err(too_large());
    }
    let frame_size_limit = limits.avif_frame_size_limit().ok_or_else(too_large)?;
    let seq = rune_avif_parse::read_avif_sequence_with_limits(bytes, sequence_limits())
        .map_err(|e| avif_err(&e))?;

    let cw = seq.color_track.width;
    let ch = seq.color_track.height;
    checked_rgba_bytes_with(cw as usize, ch as usize, limits)?;
    if let Some(alpha) = &seq.alpha_track {
        checked_rgba_bytes_with(alpha.width as usize, alpha.height as usize, limits)?;
        if alpha.width != cw || alpha.height != ch {
            return Err(invalid("alpha track dimensions do not match color track"));
        }
    }

    let has_alpha = seq.alpha_track.is_some();
    let color_cfg = seq
        .color_track
        .av1c
        .as_ref()
        .map_or(&[][..], |c| c.config_obus.as_slice());
    let color_samples = seq
        .color_track
        .samples
        .iter()
        .filter_map(|s| s.slice(bytes));
    check_sequence_samples(color_cfg, color_samples, false, has_alpha, limits)?;

    if let Some(alpha) = &seq.alpha_track {
        let alpha_cfg = alpha
            .av1c
            .as_ref()
            .map_or(&[][..], |c| c.config_obus.as_slice());
        let alpha_samples = alpha.samples.iter().filter_map(|s| s.slice(bytes));
        check_sequence_samples(alpha_cfg, alpha_samples, true, false, limits)?;
    }

    let (container_nclx, cicp) = resolve_sequence_cicp(bytes, &seq);
    if cicp.matrix_coefficients == 10 {
        return Err(invalid("unsupported BT.2020 constant-luminance matrix"));
    }
    Ok((seq, frame_size_limit, container_nclx, cicp))
}

/// Validates an `avis` sequence header and returns its upright `(width, height)` under `limits`.
pub(in super::super) fn sequence_dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    let (seq, _, _, _) = parse_and_validate_sequence(bytes, limits)?;
    let orient = track_orientation(&seq.color_track);
    let (w, h) = (seq.color_track.width, seq.color_track.height);
    Ok(if orient.swaps_axes() { (h, w) } else { (w, h) })
}

/// Scans an `avis` sequence's sample table for cumulative frame end times in seconds without
/// loading a decoder backend or decompressing pixels.
#[cfg(any(feature = "animated", test))]
pub(in super::super) fn scan_sequence_ends(bytes: &[u8]) -> Option<Vec<f64>> {
    if (bytes.len() as u64) > MAX_ENCODED_BYTES {
        return None;
    }
    let seq = rune_avif_parse::read_avif_sequence_with_limits(bytes, sequence_limits()).ok()?;
    let ts = f64::from(seq.color_track.timescale);
    if ts <= 0.0 {
        return None;
    }
    let mut ends = Vec::with_capacity(seq.color_track.samples.len());
    let mut elapsed = 0.0;
    for sample in &seq.color_track.samples {
        let ms = f64::from(sample.duration_ticks) * 1000.0 / ts;
        elapsed += crate::animated::scan::frame_duration_secs(ms);
        ends.push(elapsed);
    }
    Some(ends)
}

enum SequenceBackend {
    #[cfg(target_vendor = "apple")]
    Apple {
        decoder: super::apple::AppleSequenceDecoder,
        retag_raw_rgb: bool,
        transform: Option<ColorTransform>,
    },
    #[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
    Dav1d(super::dav1d::Dav1dSequenceDecoder),
}

fn open_backend(
    bytes: &[u8],
    seq: &rune_avif_parse::AvifSequence,
    limits: ImageLimits,
    frame_size_limit: u32,
    cicp: NclxColor,
    has_icc: bool,
) -> Result<(SequenceBackend, usize), ImageError> {
    let sample_count = seq.color_track.samples.len();

    #[cfg(target_vendor = "apple")]
    {
        let _ = frame_size_limit;
        let transform = if has_icc {
            None
        } else {
            match cicp.action() {
                ColorAction::Transform(tf) => Some(tf),
                ColorAction::SrgbFastPath | ColorAction::PreserveGamut(_) => None,
            }
        };
        let retag_raw_rgb =
            has_icc || transform.is_some() || cicp.is_preserved_srgb_transfer_wide_gamut();
        let decoder =
            super::apple::AppleSequenceDecoder::open(bytes, limits, seq.premultiplied_alpha)?;
        let count = sample_count.min(decoder.len());
        Ok((
            SequenceBackend::Apple {
                decoder,
                retag_raw_rgb,
                transform,
            },
            count,
        ))
    }

    #[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
    {
        let _ = (bytes, limits, cicp, has_icc);
        let color_cfg = seq
            .color_track
            .av1c
            .as_ref()
            .map_or_else(Vec::new, |c| c.config_obus.clone());
        let alpha_cfg = seq
            .alpha_track
            .as_ref()
            .and_then(|t| t.av1c.as_ref())
            .map_or_else(Vec::new, |c| c.config_obus.clone());
        match super::dav1d::Dav1dSequenceDecoder::open(
            frame_size_limit,
            seq.alpha_track.is_some(),
            color_cfg,
            alpha_cfg,
        ) {
            Ok(dec) => Ok((SequenceBackend::Dav1d(dec), sample_count)),
            Err(super::BackendError::Fatal(err)) => Err(err),
            Err(super::BackendError::Unavailable(msg)) => Err(codec_unavailable(&msg)),
        }
    }

    #[cfg(not(any(target_vendor = "apple", unix, windows)))]
    {
        let _ = (bytes, seq, limits, frame_size_limit, cicp, has_icc, sample_count);
        Err(codec_unavailable(
            "no native animated AVIF decoder backend on this target",
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_backend_frame(
    backend: &mut SequenceBackend,
    bytes: &[u8],
    seq: &rune_avif_parse::AvifSequence,
    index: usize,
    container_nclx: Option<NclxColor>,
    cicp: NclxColor,
    has_icc: bool,
    limits: ImageLimits,
) -> Result<DecodedAvif, ImageError> {
    match backend {
        #[cfg(target_vendor = "apple")]
        SequenceBackend::Apple {
            decoder,
            retag_raw_rgb,
            transform,
        } => {
            let _ = (bytes, seq, container_nclx, has_icc);
            let mut decoded =
                decoder.decode_frame(index, limits, *retag_raw_rgb, *transform)?;
            decoded.cicp = cicp;
            Ok(decoded)
        }
        #[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
        SequenceBackend::Dav1d(decoder) => {
            let _ = cicp;
            let color_sample = seq
                .color_track
                .samples
                .get(index)
                .and_then(|s| s.slice(bytes))
                .ok_or_else(|| invalid("AVIF sequence sample out of bounds"))?;
            let alpha_sample = match &seq.alpha_track {
                Some(alpha) => Some(
                    alpha
                        .samples
                        .get(index)
                        .and_then(|s| s.slice(bytes))
                        .ok_or_else(|| invalid("AVIF sequence alpha sample out of bounds"))?,
                ),
                None => None,
            };
            decoder.decode_frame(
                color_sample,
                alpha_sample,
                container_nclx,
                seq.premultiplied_alpha,
                has_icc,
                limits,
            )
        }
        #[cfg(not(any(target_vendor = "apple", unix, windows)))]
        _ => {
            let _ = (bytes, seq, index, container_nclx, cicp, has_icc, limits);
            Err(codec_unavailable(
                "no native animated AVIF decoder backend on this target",
            ))
        }
    }
}

fn finish_frame(
    mut decoded: DecodedAvif,
    icc: Option<&[u8]>,
    orientation: AvifOrientation,
    preserve_gamut: bool,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), ImageError> {
    let mut gamut = if decoded.color_applied {
        decoded.gamut
    } else if icc.is_some() {
        if preserve_gamut {
            crate::icc::apply_rgba(icc, None, &mut decoded.pixels)
        } else {
            crate::icc::convert_rgba_to_srgb(icc, &mut decoded.pixels);
            ColorGamut::Srgb
        }
    } else {
        decoded.cicp.apply_rgba8(&mut decoded.pixels)
    };
    if !preserve_gamut {
        match gamut {
            ColorGamut::Srgb => {}
            ColorGamut::DisplayP3 => crate::mips::convert_straight_p3_to_srgb(&mut decoded.pixels),
            ColorGamut::Bt2020 => crate::mips::convert_straight_bt2020_to_srgb(&mut decoded.pixels),
        }
        gamut = ColorGamut::Srgb;
    }
    let (w, h, pixels) = if decoded.orientation_applied {
        (decoded.width, decoded.height, decoded.pixels)
    } else {
        orientation.apply_rgba(decoded.width, decoded.height, decoded.pixels)?
    };
    Ok((w, h, pixels, gamut))
}

/// Decodes frame 0 of an animated AVIF (`avis`) sequence as a still straight-alpha RGBA8 image.
pub(in super::super) fn decode_sequence_first_frame(
    bytes: &[u8],
    limits: ImageLimits,
    preserve_gamut: bool,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), ImageError> {
    let (seq, frame_size_limit, container_nclx, cicp) =
        parse_and_validate_sequence(bytes, limits)?;
    let has_icc = seq.color_track.icc_profile().is_some();
    let (mut backend, count) =
        open_backend(bytes, &seq, limits, frame_size_limit, cicp, has_icc)?;
    if count == 0 {
        return Err(invalid("AVIF sequence contains no frames"));
    }
    let decoded = decode_backend_frame(
        &mut backend,
        bytes,
        &seq,
        0,
        container_nclx,
        cicp,
        has_icc,
        limits,
    )?;
    let orientation = track_orientation(&seq.color_track);
    finish_frame(decoded, seq.color_track.icc_profile(), orientation, preserve_gamut)
}

/// Sequential frame iterator over a validated animated AVIF (`avis`) container, yielding
/// straight-alpha sRGB RGBA8 [`RawAnimFrame`]s with orientation and colour already applied.
#[cfg(any(feature = "animated", test))]
pub(crate) struct AvifFrames {
    bytes: Arc<[u8]>,
    seq: rune_avif_parse::AvifSequence,
    limits: ImageLimits,
    container_nclx: Option<NclxColor>,
    cicp: NclxColor,
    orientation: AvifOrientation,
    canvas_size: (u32, u32),
    next_index: usize,
    frame_limit: usize,
    backend: SequenceBackend,
}

#[cfg(any(feature = "animated", test))]
impl AvifFrames {
    /// Opens a validated `avis` sequence, returning `(frames, oriented_size, plays)`.
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<(Self, (u32, u32), Option<u32>), ImageError> {
        let decode_limits = if scaled {
            limits.for_source_decode()
        } else {
            limits
        };
        let (seq, frame_size_limit, container_nclx, cicp) =
            parse_and_validate_sequence(&bytes, decode_limits)?;
        let has_icc = seq.color_track.icc_profile().is_some();
        let (backend, count) =
            open_backend(&bytes, &seq, decode_limits, frame_size_limit, cicp, has_icc)?;
        if count == 0 {
            return Err(invalid("AVIF sequence contains no frames"));
        }
        let orientation = track_orientation(&seq.color_track);
        let (cw, ch) = (seq.color_track.width, seq.color_track.height);
        let canvas_size = if orientation.swaps_axes() {
            (ch, cw)
        } else {
            (cw, ch)
        };
        let frame_limit = if limits.first_frame_only() {
            count.min(1)
        } else {
            count
        };
        let plays = seq.plays;
        Ok((
            Self {
                bytes,
                seq,
                limits: decode_limits,
                container_nclx,
                cicp,
                orientation,
                canvas_size,
                next_index: 0,
                frame_limit,
                backend,
            },
            canvas_size,
            plays,
        ))
    }

    /// Decodes and returns the next frame, or `None` once all frames have been yielded.
    pub(crate) fn next_frame(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
        if self.next_index >= self.frame_limit {
            return None;
        }
        let index = self.next_index;
        self.next_index += 1;
        let sample = self.seq.color_track.samples.get(index)?;
        let delay_ms =
            f64::from(sample.duration_ticks) * 1000.0 / f64::from(self.seq.color_track.timescale);
        let has_icc = self.seq.color_track.icc_profile().is_some();
        let decoded = match decode_backend_frame(
            &mut self.backend,
            &self.bytes,
            &self.seq,
            index,
            self.container_nclx,
            self.cicp,
            has_icc,
            self.limits,
        ) {
            Ok(d) => d,
            Err(e) => {
                self.next_index = self.frame_limit;
                return Some(Err(e));
            }
        };
        let (w, h, rgba, _) = match finish_frame(
            decoded,
            self.seq.color_track.icc_profile(),
            self.orientation,
            false,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.next_index = self.frame_limit;
                return Some(Err(e));
            }
        };
        if index == 0 {
            self.canvas_size = (w, h);
        } else if (w, h) != self.canvas_size {
            self.next_index = self.frame_limit;
            return Some(Err(invalid("AVIF sequence frame dimensions changed")));
        }
        Some(Ok(RawAnimFrame {
            width: w,
            height: h,
            rgba,
            delay_ms,
        }))
    }
}
