//! Checked raw-buffer validation and byte-copy helpers for Windows WASAPI `GetBuffer` pointers.
//!
//! `IAudioRenderClient::GetBuffer` returns writable, potentially uninitialized `*mut u8` ring-buffer
//! memory without promising `f32` alignment. Constructing `&mut [f32]` directly over that pointer
//! is undefined behavior when the memory is uninitialized, null, misaligned, or when the element
//! count overflows `isize::MAX` bytes. These helpers validate nullness, stream format, and checked
//! byte extents, then transfer initialized samples via raw byte `ptr::copy_nonoverlapping` so no
//! reference over uninitialized or misaligned device memory is ever formed.

#![allow(unsafe_code)]

use std::ptr;

/// `WAVE_FORMAT_IEEE_FLOAT` (`mmreg.h`).
pub(crate) const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// Expected bit depth for interleaved 32-bit IEEE float PCM streams.
pub(crate) const F32_BITS_PER_SAMPLE: u16 = 32;

/// Expected byte width for a single `f32` sample.
pub(crate) const F32_BYTES_PER_SAMPLE: usize = size_of::<f32>();

/// `AUDCLNT_E_DEVICE_INVALIDATED` (`audioclient.h`).
pub(crate) const AUDCLNT_E_DEVICE_INVALIDATED: i32 = 0x8889_0004_u32 as i32;
/// `AUDCLNT_E_ENDPOINT_CREATE_FAILED` (`audioclient.h`).
pub(crate) const AUDCLNT_E_ENDPOINT_CREATE_FAILED: i32 = 0x8889_000F_u32 as i32;
/// `AUDCLNT_E_SERVICE_NOT_RUNNING` (`audioclient.h`).
pub(crate) const AUDCLNT_E_SERVICE_NOT_RUNNING: i32 = 0x8889_0010_u32 as i32;
/// `AUDCLNT_E_RESOURCES_INVALIDATED` (`audioclient.h`).
pub(crate) const AUDCLNT_E_RESOURCES_INVALIDATED: i32 = 0x8889_0026_u32 as i32;
/// `E_NOTFOUND` / `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)` (`winerror.h`): no default endpoint.
pub(crate) const E_NOTFOUND: i32 = 0x8007_0490_u32 as i32;

/// Classification of a Windows WASAPI / MMDevice `HRESULT` for stream invalidation and recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WasapiErrorKind {
    /// Active audio endpoint was removed, switched, or had its resources invalidated.
    DeviceInvalidated,
    /// Windows Audio service is stopped or restarting (`AUDCLNT_E_SERVICE_NOT_RUNNING`).
    ServiceNotRunning,
    /// Endpoint could not be created (`AUDCLNT_E_ENDPOINT_CREATE_FAILED`).
    EndpointCreateFailed,
    /// No default audio endpoint is currently available (`E_NOTFOUND`).
    EndpointNotFound,
    /// Other non-invalidation error.
    Other,
}

impl WasapiErrorKind {
    /// Returns `true` when the active WASAPI stream must be stopped, released, and rebound once a
    /// healthy endpoint is available.
    pub(crate) const fn requires_rebind(self) -> bool {
        !matches!(self, Self::Other)
    }
}

/// Classifies a raw Win32/WASAPI `HRESULT` (`code.0`) into its recovery category.
pub(crate) const fn classify_wasapi_hresult(code: i32) -> WasapiErrorKind {
    match code {
        AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED => {
            WasapiErrorKind::DeviceInvalidated
        }
        AUDCLNT_E_SERVICE_NOT_RUNNING => WasapiErrorKind::ServiceNotRunning,
        AUDCLNT_E_ENDPOINT_CREATE_FAILED => WasapiErrorKind::EndpointCreateFailed,
        E_NOTFOUND => WasapiErrorKind::EndpointNotFound,
        _ => WasapiErrorKind::Other,
    }
}

/// Returns `true` when raw `HRESULT` `code` indicates WASAPI endpoint invalidation, service loss,
/// or a missing default endpoint requiring stream teardown and rebind.
pub(crate) const fn is_wasapi_rebind_hresult(code: i32) -> bool {
    classify_wasapi_hresult(code).requires_rebind()
}

/// Validated `WAVEFORMATEX` subset describing an interleaved PCM stream buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WasapiSampleFormat {
    pub(crate) format_tag: u16,
    pub(crate) channels: u16,
    pub(crate) bits_per_sample: u16,
    pub(crate) block_align: u16,
}

impl WasapiSampleFormat {
    /// Builds the expected interleaved 32-bit IEEE float format for `channels`, returning
    /// [`WasapiBufferError::FormatMismatch`] when `channels == 0` or `channels * 4` overflows `u16`.
    pub(crate) fn ieee_float(channels: u16) -> Result<Self, WasapiBufferError> {
        if channels == 0 {
            return Err(WasapiBufferError::FormatMismatch);
        }
        let block_align = channels
            .checked_mul(F32_BYTES_PER_SAMPLE as u16)
            .ok_or(WasapiBufferError::FormatMismatch)?;
        Ok(Self {
            format_tag: WAVE_FORMAT_IEEE_FLOAT,
            channels,
            bits_per_sample: F32_BITS_PER_SAMPLE,
            block_align,
        })
    }

    /// Verifies that this descriptor matches interleaved 32-bit IEEE float PCM with a non-zero
    /// channel count and `block_align == channels * 4`, returning the channel count as `usize`.
    pub(crate) fn validate_ieee_float(self) -> Result<usize, WasapiBufferError> {
        if self.format_tag != WAVE_FORMAT_IEEE_FLOAT
            || self.channels == 0
            || self.bits_per_sample != F32_BITS_PER_SAMPLE
        {
            return Err(WasapiBufferError::FormatMismatch);
        }
        let expected_align = self
            .channels
            .checked_mul(F32_BYTES_PER_SAMPLE as u16)
            .ok_or(WasapiBufferError::FormatMismatch)?;
        if self.block_align != expected_align {
            return Err(WasapiBufferError::FormatMismatch);
        }
        Ok(usize::from(self.channels))
    }

    /// Computes checked sample and byte lengths for `frames` of interleaved 32-bit IEEE float PCM.
    pub(crate) fn f32_buffer_layout(
        self,
        frames: usize,
    ) -> Result<BufferLayout, WasapiBufferError> {
        let channels = self.validate_ieee_float()?;
        checked_f32_buffer_layout(frames, channels)
    }
}

/// Validated sample and byte lengths for a single WASAPI `GetBuffer` window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferLayout {
    pub(crate) samples: usize,
    pub(crate) byte_len: usize,
}

/// Reason a WASAPI raw buffer pointer or format could not be read or written safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WasapiBufferError {
    /// Zero frames were requested or reported.
    ZeroFrames,
    /// WASAPI returned a null buffer pointer for a non-empty frame window.
    NullPointer,
    /// Stream format does not match the expected channel count, sample width, tag, or stride.
    FormatMismatch,
    /// `frames * channels * bytes_per_sample` overflowed `usize` or exceeded `isize::MAX`.
    LengthOverflow,
    /// Source slice length does not match the validated buffer extent.
    SourceLengthMismatch,
}

/// Computes `frames * frame_bytes`, rejecting zero frames, zero frame stride, arithmetic overflow,
/// and byte counts exceeding `isize::MAX as usize`.
pub(crate) fn checked_buffer_bytes(
    frames: usize,
    frame_bytes: usize,
) -> Result<usize, WasapiBufferError> {
    if frames == 0 {
        return Err(WasapiBufferError::ZeroFrames);
    }
    if frame_bytes == 0 {
        return Err(WasapiBufferError::FormatMismatch);
    }
    let byte_len = frames
        .checked_mul(frame_bytes)
        .ok_or(WasapiBufferError::LengthOverflow)?;
    if byte_len > isize::MAX as usize {
        return Err(WasapiBufferError::LengthOverflow);
    }
    Ok(byte_len)
}

/// Computes `(samples, byte_len)` for `frames` of interleaved `f32` PCM with `channels` channels,
/// rejecting zero frames, zero channels, arithmetic overflow, and byte counts above `isize::MAX`.
pub(crate) fn checked_f32_buffer_layout(
    frames: usize,
    channels: usize,
) -> Result<BufferLayout, WasapiBufferError> {
    if frames == 0 {
        return Err(WasapiBufferError::ZeroFrames);
    }
    if channels == 0 {
        return Err(WasapiBufferError::FormatMismatch);
    }
    let samples = frames
        .checked_mul(channels)
        .ok_or(WasapiBufferError::LengthOverflow)?;
    let byte_len = samples
        .checked_mul(F32_BYTES_PER_SAMPLE)
        .ok_or(WasapiBufferError::LengthOverflow)?;
    if byte_len > isize::MAX as usize {
        return Err(WasapiBufferError::LengthOverflow);
    }
    Ok(BufferLayout { samples, byte_len })
}

/// Copies `frames` interleaved frames (`frames * frame_bytes` bytes) from `src` into raw WASAPI
/// render buffer `dst` without forming a Rust slice over uninitialized `dst` memory or requiring
/// alignment beyond 1 byte.
///
/// Returns the exact number of bytes written on success. On any validation error, `dst` is never
/// dereferenced or modified.
///
/// # Safety
///
/// When `dst` is non-null and `frames * frame_bytes` is a valid non-zero byte count `<= isize::MAX`,
/// `dst` must point to at least `frames * frame_bytes` writable bytes for the duration of this call
/// and must not overlap `src`.
pub(crate) unsafe fn write_wasapi_bytes(
    dst: *mut u8,
    frames: usize,
    frame_bytes: usize,
    src: &[u8],
) -> Result<usize, WasapiBufferError> {
    let byte_len = checked_buffer_bytes(frames, frame_bytes)?;
    if dst.is_null() {
        return Err(WasapiBufferError::NullPointer);
    }
    if src.len() != byte_len {
        return Err(WasapiBufferError::SourceLengthMismatch);
    }
    // SAFETY: `dst` is non-null, `src.as_ptr()` is valid for `byte_len` readable bytes (since
    // `src.len() == byte_len`), `byte_len <= isize::MAX as usize`, `u8` has alignment 1 (so
    // arbitrary destination offsets are sound), and the caller guarantees `dst` is valid for
    // `byte_len` writable bytes disjoint from `src`.
    unsafe {
        ptr::copy_nonoverlapping(src.as_ptr(), dst, byte_len);
    }
    Ok(byte_len)
}

/// Copies `frames` of interleaved native-endian `f32` samples from initialized `src` into raw
/// WASAPI render buffer `dst` without constructing `&mut [f32]` over uninitialized or misaligned
/// device memory.
///
/// Returns the exact number of bytes written on success. On any validation error, `dst` is never
/// dereferenced or modified.
///
/// # Safety
///
/// When `dst` is non-null, `format` is valid interleaved 32-bit IEEE float PCM, and
/// `frames * format.channels * 4` is a valid non-zero byte count `<= isize::MAX`, `dst` must point
/// to at least that many writable bytes for the duration of this call and must not overlap `src`.
pub(crate) unsafe fn write_wasapi_f32_buffer(
    dst: *mut u8,
    frames: usize,
    format: WasapiSampleFormat,
    src: &[f32],
) -> Result<usize, WasapiBufferError> {
    let layout = format.f32_buffer_layout(frames)?;
    if dst.is_null() {
        return Err(WasapiBufferError::NullPointer);
    }
    if src.len() != layout.samples {
        return Err(WasapiBufferError::SourceLengthMismatch);
    }
    let src_bytes: &[u8] = bytemuck::cast_slice(src);
    // SAFETY: `format.f32_buffer_layout(frames)` validated `format.block_align == channels * 4`
    // and `frames * block_align == layout.byte_len <= isize::MAX`. `dst` is non-null, `src_bytes`
    // contains `layout.samples * 4 == layout.byte_len` initialized bytes (`f32` has no padding),
    // and the caller guarantees `dst` points to `layout.byte_len` writable bytes disjoint from
    // `src`.
    unsafe { write_wasapi_bytes(dst, frames, usize::from(format.block_align), src_bytes) }
}

/// Shared Windows COM, Win32 event, and WASAPI buffer RAII guards used by both audio output
/// (`audio::windows`) and audio input (`audio::input::windows`).
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod win {
    use crate::win_com::wasapi::{IAudioCaptureClient, IAudioRenderClient};
    use crate::win_com::{ComResult, HResult, create_event, hr_message};
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE};
    use windows_sys::Win32::Media::Audio::{
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    };
    use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    /// Shared-mode WASAPI stream flags for event-driven auto-converted PCM streams.
    pub(crate) const SHARED_STREAM_FLAGS: u32 = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

    /// Builds a `WAVEFORMATEX` header for interleaved PCM / extensible WASAPI streams.
    pub(crate) const fn wave_format_ex(
        format_tag: u16,
        channels: u16,
        sample_rate: u32,
        avg_bytes_per_sec: u32,
        block_align: u16,
        bits_per_sample: u16,
        cb_size: u16,
    ) -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: format_tag,
            nChannels: channels,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: avg_bytes_per_sec,
            nBlockAlign: block_align,
            wBitsPerSample: bits_per_sample,
            cbSize: cb_size,
        }
    }

    /// Thread-affine (`!Send + !Sync`) COM MTA lifetime guard held by dedicated WASAPI workers.
    pub(crate) struct ComGuard {
        should_uninit: bool,
        _not_send: core::marker::PhantomData<*const ()>,
    }

    impl ComGuard {
        pub(crate) fn init() -> Result<Self, String> {
            // SAFETY: Initializes COM for this thread; `PhantomData<*const ()>` keeps this guard
            // `!Send` so `CoUninitialize` always runs on the same thread (never on `RPC_E_CHANGED_MODE`).
            let hr = HResult(unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32) });
            if hr.is_ok() {
                Ok(Self { should_uninit: true, _not_send: core::marker::PhantomData })
            } else if hr.0 == RPC_E_CHANGED_MODE {
                Ok(Self { should_uninit: false, _not_send: core::marker::PhantomData })
            } else {
                Err(format!("COM initialization failed: {}", hr_message(hr)))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Matches the successful `CoInitializeEx` in `ComGuard::init`.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// RAII wrapper around a Win32 event `HANDLE` created by `CreateEventW`.
    pub(crate) struct OwnedEvent(pub(crate) HANDLE);

    impl OwnedEvent {
        pub(crate) fn create(manual_reset: bool, initial_state: bool) -> ComResult<Self> {
            create_event(manual_reset, initial_state).map(Self)
        }
    }

    // SAFETY: Win32 event `HANDLE`s are kernel handles safe to signal or close from another thread.
    unsafe impl Send for OwnedEvent {}
    // SAFETY: Signaling an event via `SetEvent` is thread-safe in Win32.
    unsafe impl Sync for OwnedEvent {}

    impl Drop for OwnedEvent {
        fn drop(&mut self) {
            // SAFETY: `self.0` was created by `CreateEventW` and is closed exactly once here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Releases an acquired `IAudioRenderClient::GetBuffer` span with zero frames written if
    /// dropped early (for example, on validation failure or unwind) before [`Self::release`]
    /// commits it.
    pub(crate) struct RenderBufferGuard<'a> {
        render: &'a IAudioRenderClient,
        released: bool,
    }

    impl<'a> RenderBufferGuard<'a> {
        pub(crate) fn new(render: &'a IAudioRenderClient) -> Self {
            Self { render, released: false }
        }

        pub(crate) fn release(mut self, frames: u32, flags: u32) -> ComResult<()> {
            self.released = true;
            // SAFETY: Pairs with the `IAudioRenderClient::GetBuffer` call that created this guard.
            unsafe { self.render.ReleaseBuffer(frames, flags) }
        }
    }

    impl Drop for RenderBufferGuard<'_> {
        fn drop(&mut self) {
            if !self.released {
                // SAFETY: Abandons the acquired buffer with zero frames committed so uninitialized
                // device memory is never marked playable on early exit or unwind.
                unsafe {
                    self.render.ReleaseBuffer(0, 0).ok();
                }
            }
        }
    }

    /// Releases an acquired `IAudioCaptureClient::GetBuffer` packet if dropped early or on unwind.
    pub(crate) struct CaptureBufferGuard<'a> {
        capture: &'a IAudioCaptureClient,
        frames: u32,
        released: bool,
    }

    impl<'a> CaptureBufferGuard<'a> {
        pub(crate) fn new(capture: &'a IAudioCaptureClient, frames: u32) -> Self {
            Self { capture, frames, released: false }
        }

        pub(crate) fn release(mut self) -> ComResult<()> {
            self.released = true;
            // SAFETY: Pairs with the `IAudioCaptureClient::GetBuffer` call that created this guard.
            unsafe { self.capture.ReleaseBuffer(self.frames) }
        }
    }

    impl Drop for CaptureBufferGuard<'_> {
        fn drop(&mut self) {
            if !self.released {
                // SAFETY: Releases the acquired capture packet on early exit or unwind.
                unsafe {
                    self.capture.ReleaseBuffer(self.frames).ok();
                }
            }
        }
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(crate) use win::{
    CaptureBufferGuard, ComGuard, OwnedEvent, RenderBufferGuard, SHARED_STREAM_FLAGS,
    wave_format_ex,
};
