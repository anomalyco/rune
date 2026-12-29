//! Video decode-mode selection, native D3D12 zero-copy sample wrapping, and fail-closed fallback
//! to the D3D11 shared-texture ring.

#![allow(unsafe_code)]

use super::super::gpu::{self, DirectPool, Ring};
use super::super::inbox::{News, Pic, Pipe};
use super::super::mf::{self, Decode, Opened};
use super::{DEVICE_CHANGED, Decoder, Job, log, logging};
use crate::video::{DecodePath, Kind};
use crate::win_com::mf::{IMFDXGIBuffer, IMFMediaSource, IMFSample};
use rune_gpu::win_com::{ComInterface, D3D11_BIND_DECODER, DxWrapper, ID3D11Texture2D};
use std::sync::Arc;

/// Override selected via `RUNE_VIDEO_DECODE` (`software`, `d3d11`, `d3d12`, or default `auto`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DecodeMode {
    /// Prefer Windows 11+ native D3D12 Media Foundation decode when the decoder MFT advertises
    /// `MF_SA_D3D12_AWARE`, falling back to D3D11 `Ring::copy` otherwise.
    Auto,
    /// Opt into trying Windows 11+ native D3D12 Media Foundation decode even when the decoder MFT
    /// does not advertise `MF_SA_D3D12_AWARE` (still validates every sample and fails closed to
    /// D3D11 on ineligible outputs).
    D3d12,
    /// Force the D3D11 `IMFDXGIDeviceManager` + shared-ring copy path.
    D3d11,
    /// Force software decoding (still uploaded from the decoder thread when a GPU ring exists).
    Software,
}

pub(super) fn decode_mode() -> DecodeMode {
    static MODE: std::sync::OnceLock<DecodeMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var_os("RUNE_VIDEO_DECODE") {
        Some(v) if v == "software" => DecodeMode::Software,
        Some(v) if v == "d3d11" => DecodeMode::D3d11,
        Some(v) if v == "d3d12" => DecodeMode::D3d12,
        _ => DecodeMode::Auto,
    })
}

/// Opens a video `IMFMediaSource`, preferring native D3D12 decode when `mode == Auto` and the OS
/// and decoder MFT support it. Returns `(opened, direct_pool)`.
pub(super) fn open_video_reader(
    lib: &'static mf::Library,
    source: IMFMediaSource,
    kind: Kind,
    device: Option<&Arc<gpu::Device>>,
    mode: DecodeMode,
    audio: bool,
) -> Result<(Opened, Option<DirectPool>), String> {
    let allow_p010 = || device.is_none_or(|d| d.supports_p010());
    let Some(device) = device.filter(|_| mode != DecodeMode::Software) else {
        let opened = mf::open_with_p010(lib, source, kind, Decode::Cpu, audio, allow_p010)?;
        return Ok((opened, None));
    };
    let d3d11_mgr = device.manager(lib)?;
    let try_d3d12 = matches!(mode, DecodeMode::Auto | DecodeMode::D3d12);
    let d3d12_mgr = try_d3d12.then(|| device.d3d12_manager(lib).ok()).flatten();
    let (opened, is_d3d12) = mf::open_gpu_prefer_d3d12(
        lib,
        source,
        kind,
        d3d12_mgr.as_ref(),
        &d3d11_mgr,
        mode == DecodeMode::Auto,
        audio,
        allow_p010,
    )?;
    if logging() {
        log!(
            "video reader opened on {} (mode={mode:?}, d3d12_mgr={})",
            if is_d3d12 { "D3D12 (direct)" } else { "D3D11 (ring copy)" },
            d3d12_mgr.is_some()
        );
    }
    Ok((opened, is_d3d12.then(DirectPool::new)))
}

/// Outcome of turning one decoded `IMFSample` into a queueable [`Pic`].
pub(super) enum PictureOutcome {
    Ready(Pic, Option<(ID3D11Texture2D, u32)>, DecodePath),
    /// Native D3D12 sample could not be sampled safely in place; rebuild on D3D11 `Ring::copy`.
    FallbackToD3d11(&'static str),
}

impl Decoder {
    pub(super) fn picture(&mut self, sample: &IMFSample) -> Result<PictureOutcome, String> {
        let picture = self.facts.picture.ok_or("no video stream")?;
        // Rune replaced its device (a lost one, a driver update): the ring's textures and fences
        // were opened on the old one, and the decoders' device went with it, so the decoder lets
        // go and the clip opens again at its picture on the new one.
        if self.ring.as_ref().is_some_and(Ring::stale) {
            let device = gpu::device()?;
            if !self.ring.as_mut().is_some_and(|r| r.adopt(&device)) {
                return Err(DEVICE_CHANGED.into());
            }
        }
        let Some(ring) = &mut self.ring else {
            let bytes = mf::nv12_bytes(sample, &picture)?;
            return Ok(PictureOutcome::Ready(Pic::Cpu(bytes), None, DecodePath::Software));
        };
        if let Some(direct) = &self.direct {
            let device = ring.device();
            return match direct.try_wrap(sample, &device, ring.fences(), &picture, ring.dxgi_format()) {
                Ok(planes) => {
                    self.facts.hardware = true;
                    self.reader.confirm_hardware();
                    Ok(PictureOutcome::Ready(
                        Pic::Gpu(planes, 0, DecodePath::Direct),
                        None,
                        DecodePath::Direct,
                    ))
                }
                Err(reason) => Ok(PictureOutcome::FallbackToD3d11(reason)),
            };
        }
        // SAFETY: COM reads on a sample this thread owns.
        let texture = unsafe {
            sample.GetBufferByIndex(0).ok().and_then(|b| b.cast::<IMFDXGIBuffer>().ok()).and_then(|b| {
                let mut raw = std::ptr::null_mut();
                b.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
                Some((ID3D11Texture2D::from_raw_opt(raw)?, b.GetSubresourceIndex().ok()?))
            })
        };
        let slot = ring.take()?.ok_or("no free video texture")?;
        let (planes, value, path) = match &texture {
            Some((texture, index)) => {
                // DXVA decoders write into textures bound for decoding.
                let mut desc = Default::default();
                // SAFETY: a plain query on a live texture.
                unsafe { texture.GetDesc(&mut desc) };
                self.facts.hardware = desc.BindFlags & D3D11_BIND_DECODER.0 as u32 != 0;
                if self.facts.hardware {
                    self.reader.confirm_hardware();
                }
                let (planes, value) = ring.copy(slot, texture, *index)?;
                (planes, value, DecodePath::GpuCopy)
            }
            None => {
                let (planes, value) = ring.upload(slot, &mf::nv12_bytes(sample, &picture)?)?;
                (planes, value, DecodePath::CpuUpload)
            }
        };
        Ok(PictureOutcome::Ready(Pic::Gpu(planes, value, path), texture, path))
    }

    /// Fails closed from native D3D12 Media Foundation decode back to the D3D11 shared-ring copy
    /// path on the same open `IMFMediaSource`, seeking back to `seek_to`.
    pub(super) fn fallback_to_d3d11(
        &mut self,
        pipe: &Pipe,
        job: &Job,
        reason: &str,
        seek_to: f64,
    ) -> Result<(), String> {
        if logging() {
            log!("D3D12 direct decode unavailable ({reason}); falling back to D3D11 ring copy");
        }
        self.direct = None;
        self.facts.hardware = false;
        let device = self.ring.as_ref().map(Ring::device).ok_or("no GPU device for D3D11 fallback")?;
        let lib = mf::library()?;
        let mgr = device.manager(lib)?;
        if let Some(next) = mf::switch_manager(&mut self.reader, mgr)? {
            let changed = self.facts.picture.is_none_or(|cur| {
                mf::sample_bytes(cur.format) != mf::sample_bytes(next.format) || cur.crop != next.crop
            });
            if changed {
                self.ring = Some(Ring::new(device, &next)?);
            }
            self.facts.picture = Some(next);
            pipe.lock().news.push(News::Picture(next));
            (job.notify)();
        }
        if seek_to > 0.0 {
            self.seek_readers(seek_to)?;
        }
        self.reopen_streams();
        Ok(())
    }
}
