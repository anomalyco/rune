//! Windows Media Foundation live camera capture running a synchronous `IMFSourceReader::ReadSample`
//! loop on a dedicated MTA worker thread.
//!
//! When the presenting adapter LUID is known and matches a D3D11 device created for that LUID, an
//! `IMFDXGIDeviceManager` is attached and GPU-backed `NV12` / `BGRA8` samples are copied GPU-only
//! through `D3d11FrameBridge` into [`NativeSurface::push_shared_oriented`]. Otherwise (or on
//! adapter change / shared-bridge failure), samples unpack on the CPU (`NV12`, `YUY2`, `RGB32`,
//! `ARGB32`) into pooled [`NativeSurface`] buffers via [`PlaneBufferPool`].
//!
//! Dropping [`WindowsSession`] marks `closed` and `CaptureState` stopped without synchronously
//! joining the worker thread, preventing deadlocks if a caller drops `Camera` while holding a
//! mutex or inside a `NativeSurface` waker callback.

#![allow(unsafe_code)]

use super::device::{ActiveCapture, MediaFormat, map_mf_error, open_capture, read_current_format};
use super::imp::{CameraMfApi, MfGuard};
use super::{
    MfPixelFormat, allows_shared_texture, resolve_1d_scanline0_offset, unpack_cpu_frame,
    unpack_cpu_frame_pooled,
};
use crate::audio::wasapi::ComGuard;
use crate::camera::{CameraConfig, CameraError, CaptureState};
use crate::frame::plane_pool::{PlaneBufferPool, PooledByteFrame};
use crate::native_surface::windows::{adapter_luid, device_generation};
use crate::native_surface::{ByteFrame, NativeSurface, Orient};
use crate::win_com::mf::{
    IMF2DBuffer2, IMFDXGIBuffer, IMFMediaBuffer, IMFSample, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED,
    MF_SOURCE_READERF_STREAMTICK, MF2DBuffer_LockFlags_Read,
};
use crate::win_com::{ComInterface, DxWrapper, hr_message};
use rune_gpu::win_com::{
    D3D11_TEXTURE2D_DESC, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, ID3D11Device,
    ID3D11Texture2D,
};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONSECUTIVE_FRAME_FAILURES: u32 = 8;

/// Active Windows Media Foundation capture session handle owned by `Camera`.
pub(in crate::camera) struct WindowsSession {
    closed: Arc<AtomicBool>,
    state: Arc<CaptureState>,
    plane_pool: Arc<PlaneBufferPool>,
}

impl Drop for WindowsSession {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.state.mark_stopped();
        self.plane_pool.close();
    }
}

enum BufferLock<'a> {
    TwoD(&'a IMF2DBuffer2),
    OneD(&'a IMFMediaBuffer),
}

impl Drop for BufferLock<'_> {
    fn drop(&mut self) {
        match self {
            Self::TwoD(buf) => {
                // SAFETY: `TwoD` is constructed only while `buf` holds a live `Lock2DSize` lock.
                unsafe { buf.Unlock2D() }.ok();
            }
            Self::OneD(buf) => {
                // SAFETY: `OneD` is constructed only while `buf` holds a live `Lock` lock.
                unsafe { buf.Unlock() }.ok();
            }
        }
    }
}

enum DeliverError {
    Transient(CameraError),
    Fatal(CameraError),
}

fn fail_if_open(closed: &AtomicBool, state: &CaptureState, err: CameraError) {
    if !closed.load(Ordering::Acquire) && !state.is_stopped() {
        state.fail(err);
    }
}

fn device_is_removed(device: &ID3D11Device) -> bool {
    // SAFETY: Plain device-removed status query on a live `ID3D11Device`.
    unsafe { device.GetDeviceRemovedReason() }.is_err()
}

fn extract_dxgi_texture(sample: &IMFSample) -> Option<(ID3D11Texture2D, u32)> {
    // SAFETY: Queries buffer 0 of a live `IMFSample` for an `IMFDXGIBuffer` and its D3D11 texture.
    unsafe {
        let buffer = sample.GetBufferByIndex(0).ok()?;
        let dxgi = buffer.cast::<IMFDXGIBuffer>().ok()?;
        let mut raw = ptr::null_mut();
        dxgi.GetResource(&<ID3D11Texture2D as ComInterface>::IID, &mut raw)
            .ok()?;
        let texture = ID3D11Texture2D::from_raw_opt(raw)?;
        let slice = dxgi.GetSubresourceIndex().ok()?;
        Some((texture, slice))
    }
}

enum CpuSample {
    Pooled(PooledByteFrame),
    Owned(ByteFrame),
}

fn read_cpu_sample(
    sample: &IMFSample,
    fmt: &MediaFormat,
    pool: Option<&PlaneBufferPool>,
) -> Result<CpuSample, String> {
    // SAFETY: `sample` is a live `IMFSample` returned by `IMFSourceReader::ReadSample`.
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(hr_message)?;
    let two_d = buffer.cast::<IMF2DBuffer2>().ok();

    let mut scanline0: *mut u8 = ptr::null_mut();
    let mut buf_start: *mut u8 = ptr::null_mut();
    let mut pitch: i32 = 0;
    let mut buf_len: u32 = 0;
    let mut lock_2d = None;
    if let Some(ref b2) = two_d {
        // SAFETY: `b2` is a live `IMF2DBuffer2`; balanced by `BufferLock::TwoD` below.
        let locked = unsafe {
            b2.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut scanline0,
                &mut pitch,
                &mut buf_start,
                &mut buf_len,
            )
        }
        .is_ok();
        if locked {
            if !scanline0.is_null() && !buf_start.is_null() && buf_len > 0 {
                lock_2d = Some(BufferLock::TwoD(b2));
            } else {
                // SAFETY: Releases the `Lock2DSize` acquired above when pointers are invalid.
                unsafe { b2.Unlock2D() }.ok();
            }
        }
    }

    let (slice_ptr, slice_len, scanline0_offset, effective_pitch, _guard) =
        if let Some(guard) = lock_2d {
            let len = usize::try_from(buf_len)
                .ok()
                .filter(|&n| n <= isize::MAX as usize)
                .ok_or_else(|| "camera 2D buffer length overflow".to_owned())?;
            let offset = (scanline0 as usize)
                .checked_sub(buf_start as usize)
                .filter(|&o| o < len)
                .ok_or_else(|| "camera 2D buffer scanline pointer out of range".to_owned())?;
            (buf_start.cast_const(), len, offset, pitch, guard)
        } else {
            let mut base: *mut u8 = ptr::null_mut();
            let mut cur_len: u32 = 0;
            // SAFETY: `buffer` is a live `IMFMediaBuffer`; balanced by `BufferLock::OneD`.
            unsafe { buffer.Lock(&mut base, None, Some(&mut cur_len)) }.map_err(hr_message)?;
            let guard = BufferLock::OneD(&buffer);
            let len = usize::try_from(cur_len)
                .ok()
                .filter(|&n| n > 0 && n <= isize::MAX as usize)
                .ok_or_else(|| "camera buffer is empty or oversized".to_owned())?;
            if base.is_null() {
                return Err("camera buffer lock returned null pointer".into());
            }
            let default_pitch = fmt
                .default_stride
                .unwrap_or_else(|| fmt.pixel.default_row_bytes_i32(fmt.width));
            let offset = resolve_1d_scanline0_offset(len, default_pitch, fmt.height)
                .ok_or_else(|| "camera buffer is smaller than expected".to_owned())?;
            (base.cast_const(), len, offset, default_pitch, guard)
        };

    // SAFETY: `slice_ptr` is non-null, valid for `slice_len` readable bytes (`<= isize::MAX`), and
    // stays locked by `_guard` until after `unpack_cpu_frame` returns.
    let bytes = unsafe { std::slice::from_raw_parts(slice_ptr, slice_len) };
    let out = match pool {
        Some(pool) => unpack_cpu_frame_pooled(
            fmt.pixel,
            bytes,
            scanline0_offset,
            effective_pitch,
            fmt.width,
            fmt.height,
            fmt.full_range,
            fmt.color,
            pool,
        )
        .map(CpuSample::Pooled),
        None => unpack_cpu_frame(
            fmt.pixel,
            bytes,
            scanline0_offset,
            effective_pitch,
            fmt.width,
            fmt.height,
            fmt.full_range,
            fmt.color,
        )
        .map(CpuSample::Owned),
    };
    drop(_guard);
    out
}

fn deliver_sample(
    capture: &mut ActiveCapture,
    sample: &IMFSample,
    surface: &NativeSurface,
    plane_pool: &PlaneBufferPool,
) -> Result<(), DeliverError> {
    capture.frame_id = capture.frame_id.wrapping_add(1).max(1);
    let frame_id = capture.frame_id;

    if let Some(gpu) = capture.gpu.as_mut() {
        if gpu.bridge.is_some()
            && (device_generation() != gpu.initial_gen
                || !allows_shared_texture(adapter_luid(), Some(gpu.pinned_luid)))
        {
            gpu.bridge = None;
        }
        if gpu.bridge.is_some()
            && let Some((texture, slice)) = extract_dxgi_texture(sample)
        {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: `texture` is a live `ID3D11Texture2D` extracted from `sample`.
            unsafe { texture.GetDesc(&mut desc) };
            let is_nv12 = desc.Format == DXGI_FORMAT_NV12;
            let is_bgra = desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM;
            if is_nv12 || is_bgra {
                let mut cw = capture.format.width.min(desc.Width);
                let mut ch = capture.format.height.min(desc.Height);
                if is_nv12 {
                    cw &= !1;
                    ch &= !1;
                }
                let min_side = if is_nv12 { 2 } else { 1 };
                if cw >= min_side && ch >= min_side {
                    let import_res = gpu.bridge.as_mut().map(|bridge| {
                        bridge.import_slice_rect(&gpu.context, &texture, slice, [0, 0, cw, ch])
                    });
                    if let Some(res) = import_res {
                        match res {
                            Ok(mut shared) => {
                                if is_nv12 {
                                    shared = shared
                                        .with_color(capture.format.color)
                                        .with_full_range(capture.format.full_range);
                                }
                                surface
                                    .push_shared_oriented(shared, frame_id, capture.format.orient)
                                    .map_err(|msg| {
                                        DeliverError::Transient(CameraError::Backend(msg))
                                    })?;
                                plane_pool.on_external_frame();
                                return Ok(());
                            }
                            Err(_) => {
                                if device_is_removed(&gpu.device) {
                                    return Err(DeliverError::Fatal(CameraError::Backend(
                                        "graphics device was lost during camera capture".into(),
                                    )));
                                }
                                gpu.bridge = None;
                            }
                        }
                    }
                }
            }
        }
    }

    let can_pool = capture.format.orient == Orient::UP
        || matches!(
            capture.format.pixel,
            MfPixelFormat::Rgb32 | MfPixelFormat::Argb32
        );
    let pool = if can_pool {
        Some(plane_pool)
    } else {
        plane_pool.on_external_frame();
        None
    };
    let sample_frame = read_cpu_sample(sample, &capture.format, pool).map_err(|msg| {
        if capture
            .gpu
            .as_ref()
            .is_some_and(|g| device_is_removed(&g.device))
        {
            DeliverError::Fatal(CameraError::Backend(
                "graphics device was lost during camera capture".into(),
            ))
        } else {
            DeliverError::Transient(CameraError::Backend(msg))
        }
    })?;
    match sample_frame {
        CpuSample::Pooled(pooled) => {
            pooled.push_oriented_to(surface, frame_id, capture.format.orient)
        }
        CpuSample::Owned(frame) => {
            surface.push_bytes_oriented(frame, frame_id, capture.format.orient)
        }
    }
    .map_err(|msg| DeliverError::Transient(CameraError::Backend(msg)))
}

fn run_worker(
    api: &'static CameraMfApi,
    config: CameraConfig,
    surface: NativeSurface,
    state: Arc<CaptureState>,
    closed: Arc<AtomicBool>,
    plane_pool: Arc<PlaneBufferPool>,
    tx: mpsc::SyncSender<Result<(), CameraError>>,
) {
    // Declare `_com` first, `_mf` second, and `capture` last so all Media Foundation and D3D11
    // COM objects release before `MFShutdown`, which runs before `CoUninitialize`.
    let _com = match ComGuard::init() {
        Ok(guard) => guard,
        Err(msg) => {
            tx.send(Err(CameraError::Backend(msg))).ok();
            return;
        }
    };
    let Some(_mf) = MfGuard::startup(api) else {
        tx.send(Err(CameraError::Backend(
            "Media Foundation startup failed".into(),
        )))
        .ok();
        return;
    };
    let mut capture = match open_capture(api, &config) {
        Ok(active) => active,
        Err(err) => {
            tx.send(Err(err)).ok();
            return;
        }
    };
    if closed.load(Ordering::Acquire) || state.is_stopped() || tx.send(Ok(())).is_err() {
        return;
    }

    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let err_flag = MF_SOURCE_READERF_ERROR.0 as u32;
    let eos_flag = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;
    let type_changed_flags = (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
        | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32;
    let tick_flag = MF_SOURCE_READERF_STREAMTICK.0 as u32;
    let mut consecutive_failures: u32 = 0;

    while !closed.load(Ordering::Acquire) && !state.is_stopped() {
        let mut flags: u32 = 0;
        let mut sample: Option<IMFSample> = None;
        // SAFETY: Synchronous `ReadSample` on `capture.reader` owned exclusively by this worker.
        let res = unsafe {
            capture
                .reader
                .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
        };
        if closed.load(Ordering::Acquire) || state.is_stopped() {
            break;
        }
        if let Err(hr) = res {
            fail_if_open(&closed, &state, map_mf_error("read camera frame", hr));
            break;
        }
        if (flags & err_flag) != 0 {
            fail_if_open(
                &closed,
                &state,
                CameraError::Backend("camera stream reported an error".into()),
            );
            break;
        }
        if (flags & eos_flag) != 0 {
            fail_if_open(
                &closed,
                &state,
                CameraError::DeviceNotFound("camera stream ended".into()),
            );
            break;
        }
        if (flags & type_changed_flags) != 0 {
            match read_current_format(&capture.reader, stream) {
                Ok(fmt) => capture.format = fmt,
                Err(err) => {
                    fail_if_open(&closed, &state, err);
                    break;
                }
            }
        }
        if (flags & tick_flag) != 0 {
            continue;
        }
        let Some(sample) = sample else {
            continue;
        };
        match deliver_sample(&mut capture, &sample, &surface, &plane_pool) {
            Ok(()) => consecutive_failures = 0,
            Err(DeliverError::Fatal(err)) => {
                fail_if_open(&closed, &state, err);
                break;
            }
            Err(DeliverError::Transient(err)) => {
                consecutive_failures += 1;
                if consecutive_failures >= MAX_CONSECUTIVE_FRAME_FAILURES {
                    fail_if_open(&closed, &state, err);
                    break;
                }
            }
        }
    }
    plane_pool.close();
}

pub(in crate::camera) fn start(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<WindowsSession, CameraError> {
    let Some(api) = CameraMfApi::get().filter(|a| a.supports_capture()) else {
        return Err(CameraError::Unsupported(
            "Media Foundation isn't installed on this system".into(),
        ));
    };
    let closed = Arc::new(AtomicBool::new(false));
    let plane_pool = Arc::new(PlaneBufferPool::new());
    let (tx, rx) = mpsc::sync_channel::<Result<(), CameraError>>(1);
    let worker_config = config.clone();
    let worker_surface = surface.clone();
    let worker_state = Arc::clone(&state);
    let worker_closed = Arc::clone(&closed);
    let worker_pool = Arc::clone(&plane_pool);
    std::thread::Builder::new()
        .name("rune-camera-mf".into())
        .spawn(move || {
            run_worker(
                api,
                worker_config,
                worker_surface,
                worker_state,
                worker_closed,
                worker_pool,
                tx,
            );
        })
        .map_err(|err| {
            CameraError::Backend(format!("failed to spawn camera worker thread: {err}"))
        })?;

    match rx.recv_timeout(STARTUP_TIMEOUT) {
        Ok(Ok(())) => Ok(WindowsSession {
            closed,
            state,
            plane_pool,
        }),
        Ok(Err(err)) => {
            closed.store(true, Ordering::Release);
            state.mark_stopped();
            plane_pool.close();
            Err(err)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            closed.store(true, Ordering::Release);
            state.mark_stopped();
            plane_pool.close();
            Err(CameraError::Backend(
                "timed out starting Windows camera capture".into(),
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            closed.store(true, Ordering::Release);
            state.mark_stopped();
            plane_pool.close();
            Err(CameraError::Backend(
                "Windows camera worker exited during startup".into(),
            ))
        }
    }
}
