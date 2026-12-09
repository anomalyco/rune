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

/// Releases an acquired `IAudioRenderClient::GetBuffer` span with zero frames written if dropped
/// early (for example, on validation failure or unwind) before [`Self::release`] commits it.
#[cfg(target_os = "windows")]
pub(crate) struct RenderBufferGuard<'a> {
    render: &'a ::windows::Win32::Media::Audio::IAudioRenderClient,
    released: bool,
}

#[cfg(target_os = "windows")]
impl<'a> RenderBufferGuard<'a> {
    pub(crate) fn new(render: &'a ::windows::Win32::Media::Audio::IAudioRenderClient) -> Self {
        Self { render, released: false }
    }

    pub(crate) fn release(mut self, frames: u32, flags: u32) -> ::windows::core::Result<()> {
        self.released = true;
        // SAFETY: Pairs with the `IAudioRenderClient::GetBuffer` call that created this guard.
        unsafe { self.render.ReleaseBuffer(frames, flags) }
    }
}

#[cfg(target_os = "windows")]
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