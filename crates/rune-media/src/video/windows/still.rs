//! Headless runs: a clip's facts and its picture at a virtual time, decoded synchronously on
//! the CPU, so `--snap` and `--frames` are the same every run. No player, no sound.

use super::super::thumbnails::{DecodedFrame, ThumbnailPrecision};
use super::super::{Kind, MediaSource, Meta, nv12};
use super::mf::{self, Decode, Picture};
use crate::native_surface::ByteFrame;
use crate::win_com::mf::{MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR};
use crate::win_com::{HResult, hr_message};
use core::marker::PhantomData;
use windows_sys::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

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
    let target = mf::Target::from_source(source)?;
    let _com = ComGuard::init_mta()?;
    let lib = mf::library()?;
    let opened = mf::open(lib, lib.resolve(&target)?, kind, Decode::Cpu, false)?;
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
        let (uw, uh, rgba) = nv12::byte_frame_to_rgba(&frame, self.still.picture.orient)?;
        let (nw, nh) = self.still.picture.natural;
        let (tw, th) = rune_image::scaled_dimensions(nw.max(1), nh.max(1), max_size);
        let (tw, th) = if uw > 0 && uh > 0 && (tw > uw || th > uh) {
            let scale = (f64::from(uw) / f64::from(tw)).min(f64::from(uh) / f64::from(th));
            (
                (f64::from(tw) * scale).round().clamp(1.0, f64::from(uw)) as u32,
                (f64::from(th) * scale).round().clamp(1.0, f64::from(uh)) as u32,
            )
        } else {
            (tw, th)
        };
        let (width, height, rgba) = if (tw, th) == (uw, uh) {
            (uw, uh, rgba)
        } else {
            let out = rune_image::downsample_rgba(uw, uh, &rgba, tw, th)
                .map_err(|e| e.to_string())?;
            (tw, th, out)
        };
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
