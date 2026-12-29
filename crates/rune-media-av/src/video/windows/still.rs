//! Headless runs: a clip's facts and its picture at a virtual time, decoded synchronously on
//! the CPU, so `--snap` and `--frames` are the same every run. No player, no sound.

use super::super::thumbnails::{DecodedFrame, ThumbnailPrecision};
use super::super::{Kind, MediaSource, Meta, nv12};
use super::mf::{self, Decode, Picture};
use crate::native_surface::{ByteFrame, ColorInfo, Format, Orient};
use crate::win_com::mf::{MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR};
use crate::win_com::{HResult, hr_message};
use core::marker::PhantomData;
use rune_win32::Win32::Foundation::RPC_E_CHANGED_MODE;
use rune_win32::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Consecutive sample-less `ReadSample` iterations (stream ticks, format notices) before giving up.
const MAX_EMPTY_READS: usize = 64;

/// Synchronous headless reader. Intentionally does **not** hold a thread-affine [`ComGuard`]:
/// `Still` lives inside `Native` (`Send`) and may be dropped on another thread, so every entry
/// point and `Drop` binds a scoped local `ComGuard` on the calling thread instead.
pub(crate) struct Still {
    reader: Option<mf::Reader>,
    video: u32,
    picture: Picture,
    /// The last picture read at or before the time asked, and the one read after it: a later
    /// time reads on from them rather than seeking.
    current: Option<(f64, ByteFrame)>,
    next: Option<(f64, ByteFrame)>,
}

impl Drop for Still {
    fn drop(&mut self) {
        let _com = ComGuard::enter();
        self.reader = None;
    }
}

/// Opens `source` and reads its facts; for video, a reader for its pictures too.
pub(super) fn open(source: &MediaSource, kind: Kind) -> Result<(Option<Still>, Meta), String> {
    if source.is_live() {
        return Err("live media streams cannot be decoded as headless stills".into());
    }
    let target = mf::Target::from_source(source)?;
    let _com = ComGuard::init_mta()?;
    let lib = mf::library()?;
    let opened = match kind {
        Kind::Audio => mf::open_audio(lib, &target)?,
        Kind::Video => mf::open(lib, lib.resolve(&target)?, kind, Decode::Cpu, false)?,
    };
    let meta = Meta { duration: opened.duration, size: opened.picture.map(|p| p.natural), frame: opened.picture.and_then(|p| p.frame_duration), sound: opened.has_sound };
    let still = match (opened.video, opened.picture) {
        (Some(video), Some(picture)) => Some(Still { reader: Some(opened.reader), video, picture, current: None, next: None }),
        _ => None,
    };
    Ok((still, meta))
}

impl Still {
    #[inline]
    fn reader_mut(&mut self) -> &mut mf::Reader {
        self.reader.as_mut().expect("live reader")
    }

    /// The picture showing at clip second `at` and its presentation timestamp.
    pub(super) fn frame(&mut self, at: f64) -> Result<(ByteFrame, f64), String> {
        let _com = ComGuard::init_mta()?;
        let shows = |t: f64| t <= at + 1e-6;
        let reads_on = self.current.as_ref().is_some_and(|(t, _)| shows(*t) && at - t < 1.0);
        if !reads_on {
            mf::seek(self.reader_mut(), at)?;
            (self.current, self.next) = (None, None);
        }
        if let Some((t, _)) = &self.next {
            if !shows(*t) {
                return self.current.as_ref().map(|(t, f)| (copy(f), *t)).ok_or_else(|| "no picture at that time".into());
            }
            self.current = self.next.take();
        }
        self.scan_until(at)?;
        self.current.as_ref().map(|(t, f)| (copy(f), *t)).ok_or_else(|| "no picture at that time".into())
    }

    fn scan_until(&mut self, max_time: f64) -> Result<(), String> {
        let _com = ComGuard::init_mta()?;
        let shows = |t: f64| t <= max_time + 1e-6;
        let video = self.video;
        let mut empty_reads = 0usize;
        loop {
            let read = mf::read(self.reader_mut(), video)?;
            if read.flags & MF_SOURCE_READERF_ERROR.0 != 0 {
                return Err("the decoder stopped with an error".into());
            }
            if let Some(sample) = &read.sample {
                empty_reads = 0;
                let frame = mf::nv12_bytes(sample, &self.picture)?;
                if !shows(read.time) && self.current.is_some() {
                    self.next = Some((read.time, frame));
                    break;
                }
                self.current = Some((read.time, frame));
            } else if read.flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                break;
            } else {
                empty_reads += 1;
                if empty_reads >= MAX_EMPTY_READS {
                    break;
                }
            }
            if read.flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                break;
            }
        }
        Ok(())
    }
}

fn copy(f: &ByteFrame) -> ByteFrame {
    ByteFrame { width: f.width, height: f.height, format: f.format, color: f.color, planes: f.planes.clone() }
}


/// Thread-affine (`!Send + !Sync`) RAII guard balancing `CoInitializeEx(COINIT_MULTITHREADED)`
/// on the exact thread that created it.
#[allow(unsafe_code)]
pub(super) struct ComGuard(bool, PhantomData<*const ()>);

#[allow(unsafe_code)]
impl ComGuard {
    /// Initializes MTA COM on the calling thread, balancing `S_OK` / `S_FALSE` with
    /// `CoUninitialize` on drop and leaving pre-existing STA threads (`RPC_E_CHANGED_MODE`) alone.
    pub(super) fn init_mta() -> Result<Self, String> {
        // SAFETY: initializes COM for the calling thread; `PhantomData<*const ()>` keeps this
        // guard `!Send` so `CoUninitialize` always runs on the same thread.
        let hr = HResult(unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) });
        if hr.is_ok() {
            Ok(Self(true, PhantomData))
        } else if hr.0 == RPC_E_CHANGED_MODE {
            Ok(Self(false, PhantomData))
        } else {
            Err(format!("COM initialization failed: {}", hr_message(hr)))
        }
    }

    pub(super) fn enter() -> Self {
        Self::init_mta().unwrap_or(Self(false, PhantomData))
    }
}

#[allow(unsafe_code)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches `CoInitializeEx` above; `ThumbnailDecoder::still` dropped first.
            unsafe { CoUninitialize() };
        }
    }
}

/// CPU Media Foundation still-frame decoder for a single thumbnail batch.
pub(in crate::video) struct ThumbnailDecoder {
    still: Still,
    duration: f64,
    // Declared last so `still` (and its `IMFSourceReader`) drops before `CoUninitialize`.
    _com: ComGuard,
}

/// Opens `source` once on the current worker thread for CPU thumbnail decoding.
pub(in crate::video) fn open_thumbnails(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<ThumbnailDecoder, String> {
    if !headers.is_empty() {
        return Err("request headers aren't supported for clips on Windows yet".into());
    }
    let target = mf::Target::from_source(source)?;
    let com = ComGuard::init_mta()?;
    let lib = mf::library()?;
    let opened = mf::open(lib, lib.resolve(&target)?, Kind::Video, Decode::Cpu, false)?;
    let (Some(video), Some(picture)) = (opened.video, opened.picture) else {
        return Err("no playable video track".into());
    };
    let still = Still { reader: Some(opened.reader), video, picture, current: None, next: None };
    Ok(ThumbnailDecoder { still, duration: opened.duration, _com: com })
}

impl ThumbnailDecoder {
    pub(in crate::video) fn decode(
        &mut self,
        at: f64,
        max_size: u32,
        precision: ThumbnailPrecision,
    ) -> Result<DecodedFrame, String> {
        let target = if self.duration > 0.0 { at.min(self.duration) } else { at }.max(0.0);
        let (frame, pts) = match precision {
            ThumbnailPrecision::Exact => self.decode_exact(target)?,
            ThumbnailPrecision::NearestKeyframe => self.decode_keyframe(target)?,
        };
        let (width, height, rgba) = decode_thumbnail_frame(
            &frame,
            self.still.picture.orient,
            self.still.picture.natural,
            max_size,
        )?;
        Ok(DecodedFrame { width, height, rgba, gamut: frame.color.gamut, actual_time: pts.max(0.0) })
    }

    fn decode_exact(&mut self, target: f64) -> Result<(ByteFrame, f64), String> {
        match self.still.frame(target) {
            Ok(decoded) => Ok(decoded),
            Err(first_err) if self.duration > 0.0 => {
                let fallback = (self.duration - self.still.picture.frame()).max(0.0);
                if let Ok(Some(decoded)) = self.seek_and_scan_last(fallback, target) {
                    return Ok(decoded);
                }
                if fallback > 0.0
                    && let Ok(Some(decoded)) = self.seek_and_scan_last(0.0, target)
                {
                    return Ok(decoded);
                }
                Err(first_err)
            }
            Err(err) => Err(err),
        }
    }

    fn seek_and_scan_last(&mut self, seek_to: f64, max_time: f64) -> Result<Option<(ByteFrame, f64)>, String> {
        mf::seek(self.still.reader_mut(), seek_to)?;
        (self.still.current, self.still.next) = (None, None);
        self.still.scan_until(max_time)?;
        Ok(self.still.current.as_ref().map(|(t, f)| (copy(f), *t)))
    }

    fn decode_keyframe(&mut self, target: f64) -> Result<(ByteFrame, f64), String> {
        (self.still.current, self.still.next) = (None, None);
        match self.read_first_after_seek(target) {
            Ok(Some(decoded)) => Ok(decoded),
            first => {
                if self.duration > 0.0 {
                    let fallback = (self.duration - self.still.picture.frame()).max(0.0);
                    if let Ok(Some(decoded)) = self.read_first_after_seek(fallback) {
                        return Ok(decoded);
                    }
                    if fallback > 0.0
                        && let Ok(Some(decoded)) = self.read_first_after_seek(0.0)
                    {
                        return Ok(decoded);
                    }
                }
                match first {
                    Err(err) => Err(err),
                    Ok(None) => Err("no picture at that time".into()),
                    Ok(Some(decoded)) => Ok(decoded),
                }
            }
        }
    }

    fn read_first_after_seek(&mut self, seek_to: f64) -> Result<Option<(ByteFrame, f64)>, String> {
        mf::seek(self.still.reader_mut(), seek_to)?;
        let video = self.still.video;
        let mut empty_reads = 0usize;
        loop {
            let read = mf::read(self.still.reader_mut(), video)?;
            if read.flags & MF_SOURCE_READERF_ERROR.0 != 0 {
                return Err("the decoder stopped with an error".into());
            }
            if let Some(sample) = &read.sample {
                let frame = mf::nv12_bytes(sample, &self.still.picture)?;
                return Ok(Some((frame, read.time)));
            }
            if read.flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                return Ok(None);
            }
            empty_reads += 1;
            if empty_reads >= MAX_EMPTY_READS {
                return Ok(None);
            }
        }
    }
}

fn thumbnail_target_size(upright: [u32; 2], natural: (u32, u32), max_size: u32) -> (u32, u32) {
    let [uw, uh] = upright;
    let (nw, nh) = natural;
    let (tw, th) = rune_image::scaled_dimensions(nw.max(1), nh.max(1), max_size);
    if uw > 0 && uh > 0 && (tw > uw || th > uh) {
        let scale = (f64::from(uw) / f64::from(tw)).min(f64::from(uh) / f64::from(th));
        (
            (f64::from(tw) * scale).round().clamp(1.0, f64::from(uw)) as u32,
            (f64::from(th) * scale).round().clamp(1.0, f64::from(uh)) as u32,
        )
    } else {
        (tw, th)
    }
}

/// Converts a decoded frame into an upright thumbnail, streaming NV12 rows through linear-light
/// area averaging whenever the target is smaller than the frame (avoiding a 31.6–126.6 MiB
/// intermediate 4K/8K RGBA8 buffer while preserving full color-conversion parity via `nv12`).
fn decode_thumbnail_frame(
    frame: &ByteFrame,
    orient: Orient,
    natural: (u32, u32),
    max_size: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    if frame.width == 0 || frame.height == 0 {
        return Err("decoded an empty frame".into());
    }
    let upright @ [uw, uh] = orient.upright([frame.width, frame.height]);
    let (tw, th) = thumbnail_target_size(upright, natural, max_size);
    if matches!(frame.format, Format::Nv12Video | Format::Nv12Full) && (tw < uw || th < uh) {
        let (dw, dh) = if orient.swaps() { (th, tw) } else { (tw, th) };
        let luma_stride = frame.width as usize;
        let chroma_stride = (frame.width.div_ceil(2) as usize)
            .checked_mul(2)
            .ok_or("NV12 chroma stride overflow")?;
        return downsample_nv12_to_rgba(
            &frame.planes[0],
            luma_stride,
            &frame.planes[1],
            chroma_stride,
            frame.width,
            frame.height,
            dw,
            dh,
            frame.format,
            frame.color,
            orient,
        );
    }
    let (uw, uh, rgba) = nv12::byte_frame_to_rgba(frame, orient)?;
    if (tw, th) == (uw, uh) {
        Ok((uw, uh, rgba))
    } else {
        let out = rune_image::downsample_rgba(uw, uh, &rgba, tw, th).map_err(|e| e.to_string())?;
        Ok((tw, th, out))
    }
}

/// Precomputed 8-bit sRGB -> linear light lookup table for streaming linear-light downsampling.
static SRGB_TO_LINEAR: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| rune_core::color::srgb_decode(i as f32 / 255.0))
});

#[inline]
fn linear_to_srgb_u8(v: f64) -> u8 {
    (rune_core::color::srgb_encode(v.clamp(0.0, 1.0) as f32).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Inverse (transpose) of `nv12::source_coord`: maps a downsampled buffer coordinate `(bx, by)` to
/// its upright coordinate `(ux, uy)` inside `(uw, uh)`.
#[inline]
fn upright_coord(orient: Orient, uw: usize, uh: usize, bx: usize, by: usize) -> (usize, usize) {
    let [m0, m1, m2, m3] = orient.0;
    let ux = match (m0, m2) {
        (1, 0) => bx,
        (-1, 0) => uw - 1 - bx,
        (0, 1) => by,
        (0, -1) => uw - 1 - by,
        _ => bx.min(uw - 1),
    };
    let uy = match (m1, m3) {
        (1, 0) => bx,
        (-1, 0) => uh - 1 - bx,
        (0, 1) => by,
        (0, -1) => uh - 1 - by,
        _ => by.min(uh - 1),
    };
    (ux.min(uw - 1), uy.min(uh - 1))
}

#[inline]
fn resample_row_linear(
    rgba_row: &[u8],
    src_w: usize,
    dst_w: usize,
    lut: &[f32; 256],
    out: &mut [[f64; 3]],
) {
    let sw = src_w as u64;
    let dw = dst_w as u64;
    let mut sx = 0usize;
    let mut sx_rem = dw;
    for acc in out.iter_mut() {
        let mut need = sw;
        let mut r = 0.0f64;
        let mut g = 0.0f64;
        let mut b = 0.0f64;
        while need > 0 {
            let take = need.min(sx_rem);
            let w = take as f64;
            let base = sx * 4;
            r += f64::from(lut[rgba_row[base] as usize]) * w;
            g += f64::from(lut[rgba_row[base + 1] as usize]) * w;
            b += f64::from(lut[rgba_row[base + 2] as usize]) * w;
            need -= take;
            sx_rem -= take;
            if sx_rem == 0 {
                sx += 1;
                sx_rem = dw;
            }
        }
        *acc = [r, g, b];
    }
}

/// Streams NV12 luma (`R8`) and interleaved chroma (`RG8`) 1–2 source rows at a time through a
/// reused `nv12::Nv12RowDecoder`, decodes sRGB to linear light via a 256-entry LUT, area-averages
/// into a single-row `f64` accumulator, and encodes each finished thumbnail row directly into its
/// oriented upright sRGB RGBA8 position.
///
/// Keeps scratch memory bounded to `~32–64 KiB` (avoiding the `31.6 MiB` 4K / `126.6 MiB` 8K
/// full-frame RGBA8 intermediate) while preserving linear-light brightness (`188` for 50/50
/// black/white) and full BT.601/BT.709/BT.2020/HDR conversion parity.
#[allow(clippy::too_many_arguments)]
fn downsample_nv12_to_rgba(
    luma: &[u8],
    luma_stride: usize,
    chroma: &[u8],
    chroma_stride: usize,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    format: Format,
    color: ColorInfo,
    orient: Orient,
) -> Result<(u32, u32, Vec<u8>), String> {
    if !matches!(format, Format::Nv12Video | Format::Nv12Full) {
        return Err("expected NV12 frame format".into());
    }
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("NV12 thumbnail dimensions must be non-zero".into());
    }
    if dst_w > src_w || dst_h > src_h {
        return Err("NV12 thumbnail target exceeds source dimensions".into());
    }
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    let cw = sw.div_ceil(2);
    let ch = sh.div_ceil(2);
    let uv_row_bytes = cw.checked_mul(2).ok_or("NV12 chroma row size overflow")?;
    if luma_stride < sw || chroma_stride < uv_row_bytes {
        return Err("NV12 plane stride is narrower than row width".into());
    }
    let luma_needed = (sh - 1)
        .checked_mul(luma_stride)
        .and_then(|off| off.checked_add(sw))
        .ok_or("NV12 luma buffer size overflow")?;
    let chroma_needed = (ch - 1)
        .checked_mul(chroma_stride)
        .and_then(|off| off.checked_add(uv_row_bytes))
        .ok_or("NV12 chroma buffer size overflow")?;
    if luma.len() < luma_needed || chroma.len() < chroma_needed {
        return Err("decoded NV12 buffer is truncated".into());
    }

    let [uw_u32, uh_u32] = orient.upright([dst_w, dst_h]);
    let (uw, uh) = (uw_u32 as usize, uh_u32 as usize);
    let out_len = uw
        .checked_mul(uh)
        .and_then(|px| px.checked_mul(4))
        .ok_or("NV12 thumbnail buffer size overflow")?;
    let mut out = vec![0u8; out_len];

    // Cap each decoded strip at ~32 KiB of RGBA8 (2 rows sharing one chroma row up to 4K width,
    // 1 row for wider frames such as 8K or odd trailing rows).
    let max_strip_rows = if sw <= 4096 { 2 } else { 1 };
    let rgba_row_bytes = sw.checked_mul(4).ok_or("NV12 row RGBA size overflow")?;
    let decoder = nv12::Nv12RowDecoder::new(color, format == Format::Nv12Video);
    let mut strip_rgba: Vec<u8> = Vec::new();
    strip_rgba
        .try_reserve_exact(rgba_row_bytes * max_strip_rows.min(sh))
        .map_err(|_| "NV12 strip RGBA allocation failed")?;
    let mut strip_start = usize::MAX;
    let mut strip_len = 0usize;

    let lut = &*SRGB_TO_LINEAR;
    let mut row_buf = vec![[0.0f64; 3]; dw];
    let mut col_acc = vec![[0.0f64; 3]; dw];
    let sh_u64 = sh as u64;
    let dh_u64 = dh as u64;
    let inv_weight = 1.0 / (sw as f64 * sh as f64);
    let mut sy = 0usize;
    let mut sy_rem = dh_u64;
    let mut loaded_sy = usize::MAX;

    for dy in 0..dh {
        let mut need = sh_u64;
        col_acc.fill([0.0; 3]);
        while need > 0 {
            if loaded_sy != sy {
                if sy < strip_start || sy >= strip_start.saturating_add(strip_len) {
                    let rows = if max_strip_rows == 2 && sy.is_multiple_of(2) && sy + 1 < sh {
                        2
                    } else {
                        1
                    };
                    // `rows == 2` only occurs on even `sy`, so both rows share chroma row `sy / 2`.
                    decoder.decode_strided_rows_up(
                        &luma[sy * luma_stride..],
                        luma_stride,
                        &chroma[(sy / 2) * chroma_stride..],
                        chroma_stride,
                        sw,
                        rows,
                        &mut strip_rgba,
                    )?;
                    strip_start = sy;
                    strip_len = rows;
                }
                let local_row = sy - strip_start;
                let row_slice = &strip_rgba[local_row * rgba_row_bytes..(local_row + 1) * rgba_row_bytes];
                resample_row_linear(row_slice, sw, dw, lut, &mut row_buf);
                loaded_sy = sy;
            }
            let take = need.min(sy_rem);
            let w = take as f64;
            for (acc, &[r, g, b]) in col_acc.iter_mut().zip(&row_buf) {
                acc[0] += r * w;
                acc[1] += g * w;
                acc[2] += b * w;
            }
            need -= take;
            sy_rem -= take;
            if sy_rem == 0 {
                sy += 1;
                sy_rem = dh_u64;
            }
        }
        for (dx, &[r, g, b]) in col_acc.iter().enumerate() {
            let (ux, uy) = upright_coord(orient, uw, uh, dx, dy);
            let dst = (uy * uw + ux) * 4;
            out[dst] = linear_to_srgb_u8(r * inv_weight);
            out[dst + 1] = linear_to_srgb_u8(g * inv_weight);
            out[dst + 2] = linear_to_srgb_u8(b * inv_weight);
            out[dst + 3] = 255;
        }
    }
    Ok((uw_u32, uh_u32, out))
}
#[cfg(test)]
#[path = "still_tests.rs"]
mod tests;
