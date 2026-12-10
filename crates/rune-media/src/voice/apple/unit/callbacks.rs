use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use super::{AudioUnitRender, INPUT_SCRATCH_FRAMES, K_INPUT_BUS, StreamRings};
use crate::audio::coreaudio::{AudioBuffer, AudioBufferList, audio_buffer_list_buffers_mut};

const K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE: u32 = 1 << 4;

/// Shared callback context owned via `Arc` by [`super::AppleVoiceUnit`] and referenced from both
/// real-time CoreAudio callbacks. Never contains a mutex or performs heap allocation once built.
pub(super) struct CallbackCtx {
    pub(super) rings: Arc<StreamRings>,
    pub(super) unit: AtomicPtr<c_void>,
    pub(super) stopping: AtomicBool,
    in_input: AtomicBool,
    scratch_ptr: NonNull<f32>,
    scratch_cap_frames: usize,
    channels: usize,
}

// SAFETY: `rings` is `Send + Sync`, atomic fields are lock-free, and `scratch_ptr` is accessed
// exclusively by `input_callback` guarded by `in_input` (and reclaimed only in `Drop` after
// `AudioOutputUnitStop` has completed).
unsafe impl Send for CallbackCtx {}

// SAFETY: Same exclusive-access invariant as `Send`.
unsafe impl Sync for CallbackCtx {}

impl Drop for CallbackCtx {
    fn drop(&mut self) {
        let total = self.scratch_cap_frames * self.channels;
        let slice_ptr = ptr::slice_from_raw_parts_mut(self.scratch_ptr.as_ptr(), total);
        // SAFETY: `scratch_ptr` originated from `Box::into_raw` on a boxed `[f32]` of length
        // `total`, and `Drop` runs only after all callback raw references have been reclaimed.
        unsafe { drop(Box::from_raw(slice_ptr)) };
    }
}

impl CallbackCtx {
    pub(super) fn new(rings: Arc<StreamRings>, channels: u16) -> Self {
        let ch = usize::from(channels.max(1));
        let total = INPUT_SCRATCH_FRAMES * ch;
        let boxed = vec![0.0_f32; total].into_boxed_slice();
        let raw = Box::into_raw(boxed).cast::<f32>();
        // SAFETY: `total > 0`, so `Box::into_raw` returns a non-null pointer.
        let scratch_ptr = unsafe { NonNull::new_unchecked(raw) };
        Self {
            rings,
            unit: AtomicPtr::new(ptr::null_mut()),
            stopping: AtomicBool::new(false),
            in_input: AtomicBool::new(false),
            scratch_ptr,
            scratch_cap_frames: INPUT_SCRATCH_FRAMES,
            channels: ch,
        }
    }
}

/// Real-time CoreAudio render callback supplying far-end speaker frames into Bus 0 (Input scope).
/// Strictly lock-free, allocation-free, and panic-safe.
pub(super) unsafe extern "C" fn render_callback(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    _in_time_stamp: *const c_void,
    _in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> i32 {
    if in_ref_con.is_null() || io_data.is_null() || !io_data.is_aligned() {
        return 0;
    }
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `in_ref_con` stays valid until `AudioOutputUnitStop` and
        // `AudioComponentInstanceDispose` complete in `AppleVoiceUnit::drop`.
        let ctx = unsafe { &*(in_ref_con.cast::<CallbackCtx>()) };
        // SAFETY: CoreAudio provides an aligned, exclusively writable `AudioBufferList` whose
        // trailing array holds `number_buffers` initialized `AudioBuffer` entries for this call.
        let Some(buffers) = (unsafe { audio_buffer_list_buffers_mut(io_data) }) else {
            return;
        };
        if buffers.is_empty() {
            return;
        }
        let primary = &mut buffers[0];
        let mut played = 0_usize;
        let cap_samples = (primary.data_byte_size as usize) / size_of::<f32>();
        let want_samples = (in_number_frames as usize)
            .saturating_mul(ctx.channels)
            .min(cap_samples);
        let primary_ptr = primary.data.cast::<f32>();
        if want_samples > 0 && !primary_ptr.is_null() && primary_ptr.is_aligned() {
            // SAFETY: `primary_ptr` is non-null, 4-byte aligned, and valid for `want_samples`
            // writable `f32` values within `primary.data_byte_size`.
            let dst = unsafe { std::slice::from_raw_parts_mut(primary_ptr, want_samples) };
            if ctx.stopping.load(Ordering::Acquire) {
                dst.fill(0.0);
            } else {
                played = ctx.rings.pop_speaker(dst);
                let filled = played.saturating_mul(ctx.channels).min(dst.len());
                if filled < dst.len() {
                    dst[filled..].fill(0.0);
                }
                if played > 0 {
                    ctx.rings
                        .played_frames
                        .fetch_add(played as u64, Ordering::Relaxed);
                }
            }
        }
        // Defensively zero any extra buffers if a host delivers more than one.
        for extra in &mut buffers[1..] {
            if !extra.data.is_null() && extra.data_byte_size > 0 {
                // SAFETY: `extra.data` is valid for `extra.data_byte_size` writable bytes.
                unsafe {
                    ptr::write_bytes(extra.data.cast::<u8>(), 0, extra.data_byte_size as usize);
                }
            }
        }
        if played == 0 && !io_action_flags.is_null() {
            // SAFETY: CoreAudio passes a valid writable `AudioUnitRenderActionFlags` pointer.
            unsafe { *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE };
        }
    }))
    .is_ok();
    0
}

/// Real-time CoreAudio input callback pulling echo-cancelled microphone frames from Bus 1 via
/// `AudioUnitRender` into the pre-allocated scratch buffer and pushing to `rings.mic`.
/// Strictly lock-free, allocation-free, and panic-safe.
pub(super) unsafe extern "C" fn input_callback(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    in_time_stamp: *const c_void,
    _in_bus_number: u32,
    in_number_frames: u32,
    _io_data: *mut AudioBufferList,
) -> i32 {
    if in_ref_con.is_null() {
        return 0;
    }
    let result = catch_unwind(AssertUnwindSafe(|| -> i32 {
        // SAFETY: `in_ref_con` stays valid until `AudioOutputUnitStop` and
        // `AudioComponentInstanceDispose` complete in `AppleVoiceUnit::drop`.
        let ctx = unsafe { &*(in_ref_con.cast::<CallbackCtx>()) };
        if ctx.stopping.load(Ordering::Acquire) {
            return 0;
        }
        let unit = ctx.unit.load(Ordering::Acquire);
        if unit.is_null() {
            return 0;
        }
        let frames = in_number_frames as usize;
        if frames == 0 || frames > ctx.scratch_cap_frames {
            return 0;
        }
        if ctx.in_input.swap(true, Ordering::Acquire) {
            return 0;
        }

        let sample_count = frames * ctx.channels;
        let byte_size = (sample_count * size_of::<f32>()) as u32;
        let mut buffer_list = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: ctx.channels as u32,
                data_byte_size: byte_size,
                data: ctx.scratch_ptr.as_ptr().cast::<c_void>(),
            }],
        };

        // Always call `AudioUnitRender` even while muted so VPIO's internal AEC loop stays clocked.
        // SAFETY: `unit` is a live started `AudioUnit`, `buffer_list` points to our exclusively
        // held `scratch_ptr` covering `byte_size` writable bytes, and `in_time_stamp` comes from
        // CoreAudio's callback invocation.
        let status = unsafe {
            AudioUnitRender(
                unit,
                io_action_flags,
                in_time_stamp,
                K_INPUT_BUS,
                in_number_frames,
                &raw mut buffer_list,
            )
        };

        if status == 0 && !ctx.stopping.load(Ordering::Acquire) {
            // SAFETY: `in_input` guarantees exclusive access to `scratch_ptr[..sample_count]`.
            let samples = unsafe { std::slice::from_raw_parts_mut(ctx.scratch_ptr.as_ptr(), sample_count) };
            if ctx.rings.muted.load(Ordering::Relaxed) {
                samples.fill(0.0);
            }
            let _counts = ctx.rings.push_mic(samples);
        }

        ctx.in_input.store(false, Ordering::Release);
        status
    }));
    result.unwrap_or(0)
}
