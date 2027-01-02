//! Shared CoreAudio `AudioBuffer` / `AudioBufferList` ABI definitions, strict-provenance parsing
//! helpers, cross-platform Apple output pool-sizing / hardware-tail helpers, and AudioToolbox
//! `AudioQueue` FFI bindings shared between macOS and iOS.
//!
//! CoreAudio models variable-length buffer lists using a C flexible-array pattern (`mBuffers[1]`).
//! Materializing `&AudioBufferList` or `&mut AudioBufferList` over a raw allocation is undefined
//! behavior both when `mNumberBuffers == 0` (the allocation may only cover the header up to
//! `offset_of!(AudioBufferList, buffers)`, smaller than `size_of::<AudioBufferList>()`) and when
//! `mNumberBuffers > 1` (references narrow provenance to the 1-element `[AudioBuffer; 1]` field).
//!
//! Every helper here operates on raw pointers projected directly from the allocation base with
//! `core::ptr::addr_of!` and `byte_add(AUDIO_BUFFER_LIST_BUFFERS_OFFSET)`, validating alignment
//! and byte bounds with checked arithmetic before forming any slice.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::offset_of;

/// C-ABI mirror of CoreAudio's `AudioBuffer`.
#[repr(C)]
pub(crate) struct AudioBuffer {
    #[cfg_attr(target_os = "ios", allow(dead_code))]
    pub(crate) number_channels: u32,
    pub(crate) data_byte_size: u32,
    pub(crate) data: *mut c_void,
}

/// C-ABI mirror of CoreAudio's variable-length `AudioBufferList` header.
///
/// Only construct by value for single-buffer lists (`number_buffers == 1`). For variable-length
/// allocations provided by CoreAudio, keep the pointer raw and use [`audio_buffer_list_buffers`]
/// or [`audio_buffer_list_buffers_mut`].
#[repr(C)]
pub(crate) struct AudioBufferList {
    pub(crate) number_buffers: u32,
    pub(crate) buffers: [AudioBuffer; 1],
}

/// Byte offset of `AudioBufferList::buffers` (8 bytes on 64-bit Apple targets, 4 bytes on 32-bit).
pub(crate) const AUDIO_BUFFER_LIST_BUFFERS_OFFSET: usize = offset_of!(AudioBufferList, buffers);

const _: () = {
    assert!(
        offset_of!(AudioBufferList, number_buffers) + size_of::<u32>()
            <= AUDIO_BUFFER_LIST_BUFFERS_OFFSET
    );
    assert!(align_of::<AudioBufferList>() >= align_of::<u32>());
    assert!(align_of::<AudioBufferList>() >= align_of::<AudioBuffer>());
    assert!(align_of::<u64>() >= align_of::<AudioBufferList>());
    assert!(AUDIO_BUFFER_LIST_BUFFERS_OFFSET.is_multiple_of(align_of::<AudioBuffer>()));
};

/// Returns the minimum byte size of an `AudioBufferList` containing `num_buffers` trailing
/// [`AudioBuffer`] entries, or `None` if the size overflows `usize` or exceeds `isize::MAX`.
pub(crate) const fn audio_buffer_list_byte_len(num_buffers: usize) -> Option<usize> {
    let Some(payload_bytes) = num_buffers.checked_mul(size_of::<AudioBuffer>()) else {
        return None;
    };
    let Some(total_bytes) = AUDIO_BUFFER_LIST_BUFFERS_OFFSET.checked_add(payload_bytes) else {
        return None;
    };
    if total_bytes > isize::MAX as usize {
        return None;
    }
    Some(total_bytes)
}

/// Returns a shared slice over the [`AudioBuffer`] entries inside a raw CoreAudio
/// `AudioBufferList` allocation of `byte_len` bytes, or `None` if `list` is null, misaligned,
/// shorter than `AUDIO_BUFFER_LIST_BUFFERS_OFFSET`, or declares more buffers than fit in
/// `byte_len`.
///
/// # Safety
///
/// When `list` is non-null, aligned to `align_of::<AudioBufferList>()`, and
/// `byte_len >= AUDIO_BUFFER_LIST_BUFFERS_OFFSET`:
/// - `list` must carry readable provenance over at least `byte_len` bytes for lifetime `'a` with
///   no concurrent mutable aliasing.
/// - The `number_buffers` field at offset `offset_of!(AudioBufferList, number_buffers)` must be
///   initialized.
/// - If `audio_buffer_list_byte_len(number_buffers)` is `Some(req)` with `req <= byte_len`, all
///   `number_buffers` trailing [`AudioBuffer`] entries must be initialized. Padding bytes between
///   `number_buffers` and `buffers` are never read.
#[cfg(any(target_os = "macos", test))]
pub(crate) unsafe fn audio_buffer_list_buffers<'a>(
    list: *const AudioBufferList,
    byte_len: usize,
) -> Option<&'a [AudioBuffer]> {
    if list.is_null() || !list.is_aligned() || byte_len < AUDIO_BUFFER_LIST_BUFFERS_OFFSET {
        return None;
    }
    // SAFETY: `list` is non-null, aligned to `align_of::<AudioBufferList>()` (>= `align_of::<u32>()`),
    // and valid for at least `AUDIO_BUFFER_LIST_BUFFERS_OFFSET` bytes (>= `size_of::<u32>()`).
    // Reading via `core::ptr::addr_of!` avoids creating `&AudioBufferList`, which would claim
    // `size_of::<AudioBufferList>()` readable bytes on a 0-buffer header.
    let raw_count = unsafe { core::ptr::addr_of!((*list).number_buffers).read() };
    let num_buffers = usize::try_from(raw_count).ok()?;
    let required_bytes = audio_buffer_list_byte_len(num_buffers)?;
    if required_bytes > byte_len {
        return None;
    }
    if num_buffers == 0 {
        return Some(&[]);
    }
    // SAFETY:
    // - `list` carries provenance over at least `byte_len >= required_bytes` readable bytes;
    //   stepping via `byte_add(AUDIO_BUFFER_LIST_BUFFERS_OFFSET)` preserves full allocation
    //   provenance without narrowing to `[AudioBuffer; 1]`.
    // - `list` is aligned for `AudioBufferList` (>= `align_of::<AudioBuffer>()`), and
    //   `AUDIO_BUFFER_LIST_BUFFERS_OFFSET` is a multiple of `align_of::<AudioBuffer>()`, so
    //   `base` is non-null and properly aligned for `AudioBuffer`.
    // - `required_bytes <= isize::MAX`, so `num_buffers * size_of::<AudioBuffer>() <= isize::MAX`.
    // - All `num_buffers` elements are initialized and immutably valid for `'a`.
    unsafe {
        let base = list
            .byte_add(AUDIO_BUFFER_LIST_BUFFERS_OFFSET)
            .cast::<AudioBuffer>();
        Some(std::slice::from_raw_parts(base, num_buffers))
    }
}

/// Sums `number_channels` across every [`AudioBuffer`] in a raw `AudioBufferList` allocation of
/// `byte_len` bytes, saturating to `u16::MAX` and returning `0` when the list is empty or invalid.
///
/// # Safety
///
/// Caller must uphold the preconditions of [`audio_buffer_list_buffers`] for `(list, byte_len)`.
#[cfg(any(target_os = "macos", test))]
pub(crate) unsafe fn audio_buffer_list_total_channels(
    list: *const AudioBufferList,
    byte_len: usize,
) -> u16 {
    // SAFETY: Caller upholds the `audio_buffer_list_buffers` preconditions for `list`/`byte_len`.
    let Some(buffers) = (unsafe { audio_buffer_list_buffers(list, byte_len) }) else {
        return 0;
    };
    let total = buffers
        .iter()
        .fold(0u32, |acc, buf| acc.saturating_add(buf.number_channels));
    total.min(u32::from(u16::MAX)) as u16
}

/// Returns a mutable slice over the [`AudioBuffer`] entries inside a CoreAudio callback's
/// `AudioBufferList`, or `None` if `list` is null, misaligned, or its `number_buffers` overflows
/// pointer-offset arithmetic (`isize::MAX`).
///
/// # Safety
///
/// When `list` is non-null and aligned to `align_of::<AudioBufferList>()`:
/// - `list` must point to a live allocation whose `number_buffers` field is initialized.
/// - If `number_buffers > 0`, `list` must carry exclusive mutable provenance over all
///   `AUDIO_BUFFER_LIST_BUFFERS_OFFSET + number_buffers * size_of::<AudioBuffer>()` bytes for
///   lifetime `'a`, and all `number_buffers` trailing [`AudioBuffer`] entries must be initialized.
pub(crate) unsafe fn audio_buffer_list_buffers_mut<'a>(
    list: *mut AudioBufferList,
) -> Option<&'a mut [AudioBuffer]> {
    if list.is_null() || !list.is_aligned() {
        return None;
    }
    // SAFETY: `list` is non-null, aligned to `align_of::<AudioBufferList>()` (>= `align_of::<u32>()`),
    // and its `number_buffers` field is initialized. Using `core::ptr::addr_of!` avoids forming
    // `&mut AudioBufferList` over a 0-buffer header or narrowing provenance to `[AudioBuffer; 1]`.
    let raw_count = unsafe { core::ptr::addr_of!((*list).number_buffers).read() };
    let num_buffers = usize::try_from(raw_count).ok()?;
    let _total_bytes = audio_buffer_list_byte_len(num_buffers)?;
    if num_buffers == 0 {
        return Some(&mut []);
    }
    // SAFETY:
    // - `list` carries exclusive mutable provenance over all `_total_bytes <= isize::MAX` bytes;
    //   stepping via `byte_add(AUDIO_BUFFER_LIST_BUFFERS_OFFSET)` preserves full allocation
    //   provenance without narrowing to `[AudioBuffer; 1]`.
    // - `list` is aligned for `AudioBufferList` (>= `align_of::<AudioBuffer>()`), and
    //   `AUDIO_BUFFER_LIST_BUFFERS_OFFSET` is a multiple of `align_of::<AudioBuffer>()`, so
    //   `base` is non-null and properly aligned for `AudioBuffer`.
    // - All `num_buffers` elements are initialized and exclusively accessible for `'a`.
    unsafe {
        let base = list
            .byte_add(AUDIO_BUFFER_LIST_BUFFERS_OFFSET)
            .cast::<AudioBuffer>();
        Some(std::slice::from_raw_parts_mut(base, num_buffers))
    }
}

/// Shared macOS/iOS CoreAudio output pool-sizing, hardware-tail estimation, and smooth latency
/// decay helpers. Compiled on macOS, iOS, and in cross-platform unit tests.
#[cfg(any(target_os = "macos", target_os = "ios", test))]
mod output_timing {
    use super::super::machine::duration_to_frames;
    use rune_core::time::Instant;

    /// Fixed upper bound on pre-allocated `AudioQueueBuffer`s held in `PoolState` (zero heap
    /// allocations during steady-state playback).
    pub(crate) const MAX_AUDIO_QUEUE_BUFFERS: usize = 8;
    /// Default macOS `AudioQueue` output buffer count (low-latency triple-buffered pool).
    pub(crate) const MACOS_AUDIO_QUEUE_BUFFERS: usize = 3;
    /// Default iOS `AudioQueue` output buffer count (~170 ms at 48 kHz / 1024-frame I/O slices so
    /// locked-screen and background playback absorb scheduling jitter without underruns).
    #[cfg(any(target_os = "ios", test))]
    pub(crate) const IOS_AUDIO_QUEUE_BUFFERS: usize = 8;
    /// Legacy alias for the 3-buffer macOS pool used by CoreAudio input capture and macOS pool tests.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) const NUM_AUDIO_QUEUE_BUFFERS: usize = MACOS_AUDIO_QUEUE_BUFFERS;
    /// Conservative CoreAudio HAL I/O cycle fallback (frames) when the platform I/O slice size
    /// cannot be queried (matches macOS built-in speakers/headphones default 512-frame HAL slice).
    pub(crate) const DEFAULT_HAL_BUFFER_FRAMES: u32 = 512;
    /// Upper sanity clamp on a reported HAL / session buffer frame size (frames).
    pub(crate) const MAX_HAL_BUFFER_FRAMES: u32 = 16_384;
    /// Extra per-buffer frame headroom when AudioToolbox resamples between stream and device rates.
    pub(crate) const RESAMPLE_LOOKAHEAD_FRAMES: usize = 64;
    /// Minimum per-`AudioQueueBuffer` frame count.
    pub(crate) const MIN_QUEUE_BUFFER_FRAMES: usize = 64;
    /// Maximum per-`AudioQueueBuffer` frame count.
    pub(crate) const MAX_QUEUE_BUFFER_FRAMES: usize = 32_768;
    /// Upper clamp (seconds at the stream sample rate) on estimated downstream hardware tail latency.
    pub(crate) const MAX_HW_TAIL_SECONDS: u64 = 2;

    /// Output timing properties queried from macOS CoreAudio HAL or iOS `AVAudioSession`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct CoreAudioOutputTiming {
        pub(crate) nominal_sample_rate: u32,
        pub(crate) buffer_frame_size: u32,
        pub(crate) safety_offset_frames: u32,
        pub(crate) device_latency_frames: u32,
        pub(crate) stream_latency_frames: u32,
    }

    /// Computed `AudioQueue` buffer-pool sizing and start-threshold plan for a CoreAudio output stream.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct CoreAudioPoolPlan {
        pub(crate) buffer_count: usize,
        pub(crate) frames_per_buf: usize,
        #[cfg_attr(not(test), allow(dead_code))]
        pub(crate) hal_slice_frames: usize,
        pub(crate) start_enqueued_buffers: usize,
    }

    /// Builds [`CoreAudioOutputTiming`] from iOS `AVAudioSession` floating-point timing properties
    /// (`sampleRate` in Hz, `IOBufferDuration` in seconds, and `outputLatency` in seconds).
    #[cfg(any(target_os = "ios", test))]
    pub(crate) fn timing_from_ios_session(
        sample_rate: f64,
        io_buffer_duration_secs: f64,
        output_latency_secs: f64,
    ) -> CoreAudioOutputTiming {
        let nominal_sample_rate = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate.round().min(f64::from(u32::MAX)) as u32
        } else {
            0
        };
        let duration_to_device_frames = |secs: f64| -> u32 {
            if nominal_sample_rate == 0 || !secs.is_finite() || secs <= 0.0 {
                return 0;
            }
            let frames = (secs * f64::from(nominal_sample_rate)).round();
            if !frames.is_finite() || frames <= 0.0 {
                0
            } else {
                frames.min(f64::from(u32::MAX)) as u32
            }
        };
        CoreAudioOutputTiming {
            nominal_sample_rate,
            buffer_frame_size: duration_to_device_frames(io_buffer_duration_secs),
            safety_offset_frames: 0,
            device_latency_frames: duration_to_device_frames(output_latency_secs),
            stream_latency_frames: 0,
        }
    }

    /// Converts a frame count at `device_rate` Hz to the equivalent frame count at `stream_rate` Hz,
    /// rounding up (`div_ceil`) so HAL slices and downstream hardware tails are never underestimated.
    pub(crate) fn scale_device_frames(device_frames: u64, stream_rate: u32, device_rate: u32) -> u64 {
        if device_frames == 0 || stream_rate == 0 || device_rate == 0 || stream_rate == device_rate {
            return device_frames;
        }
        let scaled = u128::from(device_frames)
            .saturating_mul(u128::from(stream_rate))
            .div_ceil(u128::from(device_rate));
        scaled.min(u128::from(u64::MAX)) as u64
    }

    /// Plans the `AudioQueue` buffer count, per-buffer frame size, and start threshold for
    /// `stream_rate` Hz and `target_latency_ms` ms against the active device's `timing`.
    ///
    /// Floors each `AudioQueueBuffer` to at least one scaled I/O cycle (plus resampler lookahead
    /// when `stream_rate != timing.nominal_sample_rate`). Keeps macOS at
    /// [`MACOS_AUDIO_QUEUE_BUFFERS`] (3 buffers, `start_enqueued_buffers = 2`), defaults iOS
    /// (`explicit_target_latency == false`) to [`IOS_AUDIO_QUEUE_BUFFERS`] (8 buffers with the same
    /// `start_enqueued_buffers = 2` fast startup), and clamps iOS streams with an explicit
    /// `target_latency` to `3..=8` buffers matching the requested latency budget.
    pub(crate) fn plan_coreaudio_pool_for(
        stream_rate: u32,
        target_latency_ms: u64,
        timing: CoreAudioOutputTiming,
        default_buffers: usize,
        explicit_target_latency: bool,
    ) -> CoreAudioPoolPlan {
        let max_buffers =
            default_buffers.clamp(MACOS_AUDIO_QUEUE_BUFFERS, MAX_AUDIO_QUEUE_BUFFERS);
        let dev_buf = if timing.buffer_frame_size == 0 {
            DEFAULT_HAL_BUFFER_FRAMES
        } else {
            timing.buffer_frame_size.min(MAX_HAL_BUFFER_FRAMES)
        };
        let hal_slice_frames = scale_device_frames(
            u64::from(dev_buf),
            stream_rate,
            timing.nominal_sample_rate,
        )
        .min(usize::MAX as u64) as usize;
        let resampling =
            timing.nominal_sample_rate != 0 && timing.nominal_sample_rate != stream_rate;
        let min_hal_buf = hal_slice_frames.saturating_add(if resampling {
            RESAMPLE_LOOKAHEAD_FRAMES
        } else {
            0
        });
        let target_total_frames = u128::from(stream_rate)
            .saturating_mul(u128::from(target_latency_ms))
            .div_ceil(1_000)
            .min(usize::MAX as u128) as usize;
        let buffer_count = if explicit_target_latency && max_buffers > MACOS_AUDIO_QUEUE_BUFFERS {
            let min_buf = min_hal_buf.max(MIN_QUEUE_BUFFER_FRAMES);
            target_total_frames
                .div_ceil(min_buf)
                .clamp(MACOS_AUDIO_QUEUE_BUFFERS, max_buffers)
        } else {
            max_buffers
        };
        let requested_per_buf = target_total_frames.div_ceil(buffer_count);
        let frames_per_buf = requested_per_buf
            .max(min_hal_buf)
            .clamp(MIN_QUEUE_BUFFER_FRAMES, MAX_QUEUE_BUFFER_FRAMES);
        let start_enqueued_buffers = buffer_count.saturating_sub(1).clamp(1, 2);
        CoreAudioPoolPlan {
            buffer_count,
            frames_per_buf,
            hal_slice_frames,
            start_enqueued_buffers,
        }
    }

    /// Plans a default 3-buffer macOS `AudioQueue` pool.
    #[cfg(test)]
    pub(crate) fn plan_coreaudio_pool(
        stream_rate: u32,
        target_latency_ms: u64,
        timing: CoreAudioOutputTiming,
    ) -> CoreAudioPoolPlan {
        plan_coreaudio_pool_for(
            stream_rate,
            target_latency_ms,
            timing,
            MACOS_AUDIO_QUEUE_BUFFERS,
            false,
        )
    }

    /// Estimates the downstream CoreAudio mixer + HAL + device + stream hardware tail (in stream
    /// frames) still ahead of the physical speakers after `AudioQueue` returns a buffer callback.
    pub(crate) fn compute_hardware_tail_frames(
        stream_rate: u32,
        timing: CoreAudioOutputTiming,
    ) -> u64 {
        let dev_buf = if timing.buffer_frame_size == 0 {
            DEFAULT_HAL_BUFFER_FRAMES
        } else {
            timing.buffer_frame_size.min(MAX_HAL_BUFFER_FRAMES)
        };
        let device_frames = u64::from(dev_buf)
            .saturating_mul(2)
            .saturating_add(u64::from(timing.safety_offset_frames))
            .saturating_add(u64::from(timing.device_latency_frames))
            .saturating_add(u64::from(timing.stream_latency_frames));
        let scaled = scale_device_frames(device_frames, stream_rate, timing.nominal_sample_rate);
        let max_tail = u64::from(stream_rate).saturating_mul(MAX_HW_TAIL_SECONDS);
        if max_tail > 0 {
            scaled.min(max_tail)
        } else {
            scaled
        }
    }

    /// Tracks queued `AudioQueue` frames together with the decaying downstream hardware tail after
    /// the final callback drains, preventing premature `Ended` transitions and clipped clip tails.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct CoreAudioTail {
        in_flight_frames: u64,
        hw_tail_frames: u64,
        sample_rate: u32,
        tail_anchor: Option<Instant>,
    }

    impl CoreAudioTail {
        pub(crate) fn new(sample_rate: u32, hw_tail_frames: u64) -> Self {
            Self {
                in_flight_frames: 0,
                hw_tail_frames,
                sample_rate,
                tail_anchor: None,
            }
        }

        pub(crate) fn in_flight_frames(&self) -> u64 {
            self.in_flight_frames
        }

        pub(crate) fn on_enqueue(&mut self, frames: u64) {
            if frames == 0 {
                return;
            }
            self.in_flight_frames = self.in_flight_frames.saturating_add(frames);
        }

        pub(crate) fn on_enqueue_failed(&mut self, frames: u64) {
            self.in_flight_frames = self.in_flight_frames.saturating_sub(frames);
        }

        pub(crate) fn on_callback_drain(&mut self, played_frames: u64, now: Instant) {
            self.in_flight_frames = self.in_flight_frames.saturating_sub(played_frames);
            if played_frames > 0 && self.hw_tail_frames > 0 {
                self.tail_anchor = Some(now);
            }
        }

        pub(crate) fn reset(&mut self) {
            self.in_flight_frames = 0;
            self.tail_anchor = None;
        }

        pub(crate) fn tail_remaining_at(&self, now: Instant) -> u64 {
            if self.hw_tail_frames == 0 {
                return 0;
            }
            if self.in_flight_frames > 0 {
                return self.hw_tail_frames;
            }
            let Some(anchor) = self.tail_anchor else {
                return 0;
            };
            let elapsed =
                duration_to_frames(now.saturating_duration_since(anchor), self.sample_rate);
            self.hw_tail_frames.saturating_sub(elapsed)
        }

        pub(crate) fn latency_frames_at(&self, staged_frames: usize, now: Instant) -> u64 {
            (staged_frames as u64)
                .saturating_add(self.in_flight_frames)
                .saturating_add(self.tail_remaining_at(now))
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", test))]
pub(crate) use output_timing::*;

/// Shared macOS and iOS AudioToolbox (`AudioQueue`) C-ABI types and framework bindings.
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod audiotoolbox_ffi {
    use std::ffi::c_void;

    pub(crate) const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    pub(crate) const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
    pub(crate) const K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
    pub(crate) const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;

    #[repr(C)]
    pub(crate) struct AudioStreamBasicDescription {
        pub(crate) sample_rate: f64,
        pub(crate) format_id: u32,
        pub(crate) format_flags: u32,
        pub(crate) bytes_per_packet: u32,
        pub(crate) frames_per_packet: u32,
        pub(crate) bytes_per_frame: u32,
        pub(crate) channels_per_frame: u32,
        pub(crate) bits_per_channel: u32,
        pub(crate) reserved: u32,
    }

    impl AudioStreamBasicDescription {
        pub(crate) const fn linear_pcm(
            sample_rate: f64,
            channels: u16,
            format_flags: u32,
            bits_per_channel: u32,
            bytes_per_frame: u32,
        ) -> Self {
            Self {
                sample_rate,
                format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                format_flags,
                bytes_per_packet: bytes_per_frame,
                frames_per_packet: 1,
                bytes_per_frame,
                channels_per_frame: channels as u32,
                bits_per_channel,
                reserved: 0,
            }
        }
    }

    #[repr(C)]
    pub(crate) struct AudioQueueBuffer {
        pub(crate) audio_data_bytes_capacity: u32,
        pub(crate) audio_data: *mut c_void,
        pub(crate) audio_data_byte_size: u32,
        pub(crate) user_data: *mut c_void,
        pub(crate) packet_description_capacity: u32,
        pub(crate) packet_descriptions: *mut c_void,
        pub(crate) packet_description_count: u32,
    }

    pub(crate) type AudioQueueOutputCallback = unsafe extern "C" fn(
        in_user_data: *mut c_void,
        in_aq: *mut c_void,
        in_buffer: *mut AudioQueueBuffer,
    );

    /// C-ABI mirror of CoreAudio's `SMPTETime` (`CoreAudioBaseTypes.h`, 24 bytes).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct SmpteTime {
        pub(crate) subframes: i16,
        pub(crate) subframe_divisor: i16,
        pub(crate) counter: u32,
        pub(crate) smpte_type: u32,
        pub(crate) flags: u32,
        pub(crate) hours: i16,
        pub(crate) minutes: i16,
        pub(crate) seconds: i16,
        pub(crate) frames: i16,
    }

    /// C-ABI mirror of CoreAudio's `AudioTimeStamp` (`CoreAudioBaseTypes.h`, 64 bytes).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub(crate) struct AudioTimeStamp {
        pub(crate) sample_time: f64,
        pub(crate) host_time: u64,
        pub(crate) rate_scalar: f64,
        pub(crate) word_clock_time: u64,
        pub(crate) smpte_time: SmpteTime,
        pub(crate) flags: u32,
        pub(crate) reserved: u32,
    }

    const _: () = {
        assert!(size_of::<SmpteTime>() == 24);
        assert!(size_of::<AudioTimeStamp>() == 64);
        assert!(core::mem::offset_of!(AudioTimeStamp, host_time) == 8);
        assert!(core::mem::offset_of!(AudioTimeStamp, flags) == 56);
    };

    #[cfg(target_os = "macos")]
    pub(crate) type AudioQueueInputCallback = unsafe extern "C" fn(
        in_user_data: *mut c_void,
        in_aq: *mut c_void,
        in_buffer: *mut AudioQueueBuffer,
        in_start_time: *const AudioTimeStamp,
        in_num_packets: u32,
        in_packet_descs: *const c_void,
    );

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        pub(crate) fn AudioQueueNewOutput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueOutputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *const c_void,
            in_flags: u32,
            out_aq: *mut *mut c_void,
        ) -> i32;
        #[cfg(target_os = "macos")]
        pub(crate) fn AudioQueueNewInput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueInputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *const c_void,
            in_flags: u32,
            out_aq: *mut *mut c_void,
        ) -> i32;
        #[cfg(target_os = "macos")]
        pub(crate) fn AudioQueueSetProperty(
            in_aq: *mut c_void,
            in_id: u32,
            in_data: *const c_void,
            in_data_size: u32,
        ) -> i32;
        pub(crate) fn AudioQueueAllocateBuffer(
            in_aq: *mut c_void,
            in_buffer_byte_size: u32,
            out_buffer: *mut *mut AudioQueueBuffer,
        ) -> i32;
        pub(crate) fn AudioQueueEnqueueBuffer(
            in_aq: *mut c_void,
            in_buffer: *mut AudioQueueBuffer,
            in_num_packet_descs: u32,
            in_packet_descs: *const c_void,
        ) -> i32;
        pub(crate) fn AudioQueuePrime(
            in_aq: *mut c_void,
            in_number_of_frames_to_prepare: u32,
            out_number_of_frames_prepared: *mut u32,
        ) -> i32;
        pub(crate) fn AudioQueueStart(in_aq: *mut c_void, in_start_time: *const c_void) -> i32;
        pub(crate) fn AudioQueueStop(in_aq: *mut c_void, in_immediate: u8) -> i32;
        pub(crate) fn AudioQueueReset(in_aq: *mut c_void) -> i32;
        pub(crate) fn AudioQueueDispose(in_aq: *mut c_void, in_immediate: u8) -> i32;
        pub(crate) fn AudioQueueGetCurrentTime(
            in_aq: *mut c_void,
            in_timeline: *mut c_void,
            out_time_stamp: *mut AudioTimeStamp,
            out_timeline_discontinuity: *mut u8,
        ) -> i32;
    }

    const K_AUDIO_HARDWARE_BAD_DEVICE_ERROR: i32 = i32::from_be_bytes(*b"!dev");
    const K_AUDIO_HARDWARE_BAD_OBJECT_ERROR: i32 = i32::from_be_bytes(*b"!obj");
    const K_AUDIO_QUEUE_ERR_INVALID_DEVICE: i32 = -66680;
    const K_AUDIO_QUEUE_ERR_QUEUE_INVALIDATED: i32 = -66671;
    #[cfg(target_os = "ios")]
    const K_AUDIO_QUEUE_ERR_CANNOT_START: i32 = -66681;
    #[cfg(target_os = "ios")]
    const K_AUDIO_QUEUE_ERR_CANNOT_START_YET: i32 = -66665;
    #[cfg(target_os = "ios")]
    const K_AV_AUDIO_SESSION_ERR_CANNOT_START_PLAYING: i32 = i32::from_be_bytes(*b"!pla");
    #[cfg(target_os = "ios")]
    const K_AV_AUDIO_SESSION_ERR_MEDIA_SERVICES_FAILED: i32 = i32::from_be_bytes(*b"msrv");

    fn is_rebind_osstatus(status: i32) -> bool {
        #[cfg(target_os = "ios")]
        if matches!(
            status,
            K_AUDIO_QUEUE_ERR_CANNOT_START
                | K_AUDIO_QUEUE_ERR_CANNOT_START_YET
                | K_AV_AUDIO_SESSION_ERR_CANNOT_START_PLAYING
                | K_AV_AUDIO_SESSION_ERR_MEDIA_SERVICES_FAILED
        ) {
            return true;
        }
        matches!(
            status,
            K_AUDIO_HARDWARE_BAD_DEVICE_ERROR
                | K_AUDIO_HARDWARE_BAD_OBJECT_ERROR
                | K_AUDIO_QUEUE_ERR_INVALID_DEVICE
                | K_AUDIO_QUEUE_ERR_QUEUE_INVALIDATED
        )
    }

    pub(crate) fn classify_osstatus(status: i32, op: &str) -> crate::audio::SinkError {
        if is_rebind_osstatus(status) {
            crate::audio::SinkError::Rebind(format!("{op} invalidated device (OSStatus {status})"))
        } else {
            crate::audio::SinkError::Lost(format!("{op} failed (OSStatus {status})"))
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) use audiotoolbox_ffi::*;

#[cfg(target_os = "macos")]
pub(crate) use super::coreaudio_hal::*;