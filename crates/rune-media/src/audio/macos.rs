//! macOS Core Audio / AudioToolbox (`AudioQueueNewOutput`) audio output backend behind
//! [`SinkDevice`](super::SinkDevice).
//!
//! Uses a fixed 3-buffer pre-allocated pool (zero heap allocations inside steady-state writes or
//! `output_callback`), supports optional native mix format negotiation via CoreAudio properties,
//! and registers a lock-free `kAudioHardwarePropertyDefaultOutputDevice` property listener to
//! trigger transparent default-device handoff via [`SinkError::Rebind`].

#![allow(unsafe_code)]

use super::coreaudio::{
    AudioObjectAddPropertyListener, AudioObjectPropertyAddress, AudioObjectRemovePropertyListener,
    AudioQueueAllocateBuffer, AudioQueueBuffer, AudioQueueDispose, AudioQueueEnqueueBuffer,
    AudioQueueNewOutput, AudioQueueReset, AudioQueueStart, AudioQueueStop,
    AudioStreamBasicDescription, K_AUDIO_FORMAT_FLAG_IS_FLOAT, K_AUDIO_FORMAT_FLAG_IS_PACKED,
    K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER, K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
    K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT, K_AUDIO_OBJECT_SYSTEM_OBJECT, NUM_AUDIO_QUEUE_BUFFERS,
    default_device_id, read_nominal_sample_rate, read_stream_channels,
};
use super::{
    AudioBackend, AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE,
    OpenedSink, ReopenSpec, SampleFormat, SinkDevice, SinkError,
};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

const K_AUDIO_HARDWARE_BAD_DEVICE_ERROR: i32 = i32::from_be_bytes(*b"!dev");
const K_AUDIO_HARDWARE_BAD_OBJECT_ERROR: i32 = i32::from_be_bytes(*b"!obj");
const K_AUDIO_QUEUE_ERR_INVALID_DEVICE: i32 = -66673;

/// Default total queue buffer duration in push mode (ms; split across 3 buffers).
const DEFAULT_PUSH_BUFFER_MS: u64 = 36;
/// Maximum wait for a recycled `AudioQueueBuffer` before returning `0` so control ops stay prompt.
const WAIT_TIMEOUT: Duration = Duration::from_millis(5);

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

#[derive(Clone, Copy, PartialEq, Eq)]
struct SendBuf(*mut AudioQueueBuffer);

// SAFETY: `AudioQueueBuffer` pointers are owned by the live `AudioQueue` and transferred
// exclusively between the worker thread (before enqueue) and `output_callback` (after drain).
unsafe impl Send for SendBuf {}

struct PoolState {
    free: [SendBuf; NUM_AUDIO_QUEUE_BUFFERS],
    free_len: usize,
    in_flight_frames: u64,
}

impl PoolState {
    fn new() -> Self {
        Self {
            free: [SendBuf(std::ptr::null_mut()); NUM_AUDIO_QUEUE_BUFFERS],
            free_len: 0,
            in_flight_frames: 0,
        }
    }

    fn push_unique(&mut self, buf: SendBuf) {
        if buf.0.is_null() || self.free_len >= NUM_AUDIO_QUEUE_BUFFERS {
            return;
        }
        if self.free[..self.free_len].contains(&buf) {
            return;
        }
        self.free[self.free_len] = buf;
        self.free_len += 1;
    }

    fn pop(&mut self) -> Option<SendBuf> {
        if self.free_len == 0 {
            return None;
        }
        self.free_len -= 1;
        let buf = self.free[self.free_len];
        self.free[self.free_len] = SendBuf(std::ptr::null_mut());
        Some(buf)
    }
}

struct Pool {
    state: Mutex<PoolState>,
    ready: Condvar,
    stopping: AtomicBool,
    default_changed: AtomicBool,
}

unsafe extern "C" fn output_callback(
    in_user_data: *mut c_void,
    _in_aq: *mut c_void,
    in_buffer: *mut AudioQueueBuffer,
) {
    if in_user_data.is_null() || in_buffer.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `in_user_data` stays valid until `AudioQueueDispose` completes in `Drop`.
        let pool = unsafe { &*(in_user_data.cast::<Pool>()) };
        if pool.stopping.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: AudioToolbox returned ownership of `in_buffer` to this callback; raw field
        // projections read and clear `user_data` without forming `&mut AudioQueueBuffer`.
        let played_frames = unsafe {
            let frames = (&raw const (*in_buffer).user_data).read().addr() as u64;
            (&raw mut (*in_buffer).user_data).write(std::ptr::null_mut());
            frames
        };
        let mut g = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.in_flight_frames = g.in_flight_frames.saturating_sub(played_frames);
        g.push_unique(SendBuf(in_buffer));
        drop(g);
        pool.ready.notify_one();
    }))
    .ok();
}

unsafe extern "C" fn default_device_listener(
    _in_object_id: u32,
    _in_number_addresses: u32,
    _in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32 {
    if !in_client_data.is_null() {
        // SAFETY: `in_client_data` stays valid until `AudioObjectRemovePropertyListener` completes
        // in `CoreAudioSink::drop`.
        let pool = unsafe { &*(in_client_data.cast::<Pool>()) };
        pool.default_changed.store(true, Ordering::Release);
        pool.ready.notify_all();
    }
    0
}

fn classify_osstatus(status: i32, op: &str) -> SinkError {
    if matches!(
        status,
        K_AUDIO_HARDWARE_BAD_DEVICE_ERROR
            | K_AUDIO_HARDWARE_BAD_OBJECT_ERROR
            | K_AUDIO_QUEUE_ERR_INVALID_DEVICE
    ) {
        SinkError::Rebind(format!("{op} invalidated device (OSStatus {status})"))
    } else {
        SinkError::Lost(format!("{op} failed (OSStatus {status})"))
    }
}

/// Active macOS `AudioQueue` output stream implementing [`SinkDevice`].
struct CoreAudioSink {
    queue: *mut c_void,
    pool: Arc<Pool>,
    callback_ctx: *const Pool,
    listener_ctx: Option<*const Pool>,
    frame_bytes: usize,
    frames_per_buf: usize,
    started: bool,
    last_full: bool,
}

// SAFETY: `CoreAudioSink` owns its `AudioQueue` handle exclusively and is driven only by the
// single audio output worker thread; `AudioQueue` callbacks coordinate via `Arc<Pool>`.
unsafe impl Send for CoreAudioSink {}

impl Drop for CoreAudioSink {
    fn drop(&mut self) {
        self.pool.stopping.store(true, Ordering::Release);
        self.pool.ready.notify_all();
        if let Some(listener_ptr) = self.listener_ctx.take() {
            let address = AudioObjectPropertyAddress::global(
                K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
            );
            // SAFETY: Removes the listener registered in `open` before dropping its `Arc` clone.
            unsafe {
                let _ = AudioObjectRemovePropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &address,
                    default_device_listener,
                    listener_ptr.cast_mut().cast::<c_void>(),
                );
                drop(Arc::from_raw(listener_ptr));
            }
        }
        if !self.queue.is_null() {
            // SAFETY: Synchronous `AudioQueueStop` + `AudioQueueDispose` ensure `output_callback`
            // cannot run again before `callback_ctx`'s `Arc` clone is released.
            unsafe {
                let _ = AudioQueueStop(self.queue, 1);
                let _ = AudioQueueDispose(self.queue, 1);
                drop(Arc::from_raw(self.callback_ctx));
            }
            self.queue = std::ptr::null_mut();
        }
    }
}

impl CoreAudioSink {
    fn check_default_changed(&self) -> Result<(), SinkError> {
        if self.pool.default_changed.load(Ordering::Acquire) {
            return Err(SinkError::Rebind("default audio output device changed".to_owned()));
        }
        Ok(())
    }

    fn wait_for_free_buffer(&self) -> Result<bool, SinkError> {
        self.check_default_changed()?;
        let g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        if g.free_len > 0 {
            return Ok(true);
        }
        let (g, _) = self.pool.ready.wait_timeout(g, WAIT_TIMEOUT).unwrap_or_else(PoisonError::into_inner);
        let has_free = g.free_len > 0;
        drop(g);
        self.check_default_changed()?;
        Ok(has_free)
    }
}

impl SinkDevice for CoreAudioSink {
    fn backend(&self) -> AudioBackend {
        AudioBackend::CoreAudio
    }

    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        let has_free = self.wait_for_free_buffer()?;
        self.last_full = !has_free;
        Ok(Some(if has_free { self.frames_per_buf } else { 0 }))
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        let want_frames = pcm.len() / self.frame_bytes;
        if want_frames == 0 {
            self.check_default_changed()?;
            return Ok(0);
        }
        let buf = {
            let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            if g.free_len == 0 {
                let (waited, _) = self
                    .pool
                    .ready
                    .wait_timeout(g, WAIT_TIMEOUT)
                    .unwrap_or_else(PoisonError::into_inner);
                g = waited;
            }
            let popped = g.pop();
            self.last_full = g.free_len == 0;
            popped
        };
        if let Err(err) = self.check_default_changed() {
            if let Some(send_buf) = buf {
                self.pool.state.lock().unwrap_or_else(PoisonError::into_inner).push_unique(send_buf);
            }
            return Err(err);
        }
        let Some(send_buf) = buf else {
            self.last_full = true;
            return Ok(0);
        };
        let to_write = want_frames.min(self.frames_per_buf);
        let byte_len = to_write * self.frame_bytes;
        // SAFETY: `send_buf.0` was popped exclusively from `pool.free` and has capacity for at
        // least `self.frames_per_buf * self.frame_bytes` bytes; raw field projections avoid
        // forming `&mut AudioQueueBuffer` over AudioToolbox's C allocation, and `user_data`
        // stores an integer frame count via `without_provenance_mut` (never dereferenced).
        unsafe {
            let audio_data = (&raw const (*send_buf.0).audio_data).read();
            let capacity = (&raw const (*send_buf.0).audio_data_bytes_capacity).read() as usize;
            if audio_data.is_null() || capacity < byte_len {
                let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
                g.push_unique(send_buf);
                return Err(SinkError::Lost("AudioQueue buffer capacity too small".to_owned()));
            }
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), audio_data.cast::<u8>(), byte_len);
            (&raw mut (*send_buf.0).audio_data_byte_size).write(byte_len as u32);
            (&raw mut (*send_buf.0).user_data).write(std::ptr::without_provenance_mut(to_write));
        }
        {
            let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            g.in_flight_frames = g.in_flight_frames.saturating_add(to_write as u64);
        }
        // SAFETY: Transfers `send_buf.0` back to the live `AudioQueue` until `output_callback`.
        let enq_status = unsafe {
            AudioQueueEnqueueBuffer(self.queue, send_buf.0, 0, std::ptr::null())
        };
        if enq_status != 0 {
            let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            g.in_flight_frames = g.in_flight_frames.saturating_sub(to_write as u64);
            // SAFETY: Enqueue failed so we still retain exclusive ownership of `send_buf.0`.
            unsafe { (&raw mut (*send_buf.0).user_data).write(std::ptr::null_mut()) };
            g.push_unique(send_buf);
            return Err(classify_osstatus(enq_status, "AudioQueueEnqueueBuffer"));
        }
        if !self.started {
            // SAFETY: Starts playback on the live `AudioQueue`.
            let start_status = unsafe { AudioQueueStart(self.queue, std::ptr::null()) };
            if start_status != 0 {
                return Err(classify_osstatus(start_status, "AudioQueueStart"));
            }
            self.started = true;
        }
        Ok(to_write)
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        self.check_default_changed()?;
        Ok(self.pool.state.lock().unwrap_or_else(PoisonError::into_inner).in_flight_frames)
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        self.check_default_changed()?;
        // SAFETY: Synchronously resets and stops `self.queue`, returning queued buffers through
        // `output_callback` (deduplicated by `push_unique`).
        unsafe {
            let reset_status = AudioQueueReset(self.queue);
            if reset_status != 0 {
                return Err(classify_osstatus(reset_status, "AudioQueueReset"));
            }
            if self.started {
                let stop_status = AudioQueueStop(self.queue, 1);
                if stop_status != 0 {
                    return Err(classify_osstatus(stop_status, "AudioQueueStop"));
                }
                self.started = false;
            }
        }
        let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.in_flight_frames = 0;
        self.last_full = false;
        Ok(())
    }

    fn pace(&self) -> Duration {
        if self.last_full {
            Duration::from_millis(1)
        } else {
            Duration::ZERO
        }
    }
}

/// Opens a Core Audio / AudioToolbox output queue on the system default output device.
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    let device_id = default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE)
        .ok_or_else(|| AudioOutputError::OpenFailed("no default audio output device".to_owned()))?;

    let (mut rate, mut channels) = (spec.sample_rate, spec.channels);
    if spec.negotiate_format {
        let native_rate = read_nominal_sample_rate(device_id);
        if (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&native_rate) {
            rate = native_rate;
        }
        let native_channels = read_stream_channels(device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT);
        if (MIN_CHANNELS..=MAX_CHANNELS).contains(&native_channels) {
            channels = native_channels;
        } else if native_channels > MAX_CHANNELS {
            channels = MAX_CHANNELS;
        }
    }

    let frame_bytes = spec.format.bytes_per_sample() * usize::from(channels);
    let (format_flags, bits_per_channel) = match spec.format {
        SampleFormat::F32 => (K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED, 32),
        SampleFormat::I16 => (K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER | K_AUDIO_FORMAT_FLAG_IS_PACKED, 16),
    };
    let asbd = AudioStreamBasicDescription::linear_pcm(
        f64::from(rate),
        channels,
        format_flags,
        bits_per_channel,
        frame_bytes as u32,
    );

    let total_ms = spec.target_latency_ms(DEFAULT_PUSH_BUFFER_MS);
    let total_frames = ((u64::from(rate) * total_ms) / 1_000) as usize;
    let frames_per_buf = (total_frames / NUM_AUDIO_QUEUE_BUFFERS).clamp(64, 2_048);
    let buffer_bytes = (frames_per_buf.saturating_mul(frame_bytes)) as u32;

    let pool = Arc::new(Pool {
        state: Mutex::new(PoolState::new()),
        ready: Condvar::new(),
        stopping: AtomicBool::new(false),
        default_changed: AtomicBool::new(false),
    });
    let callback_ctx = Arc::into_raw(pool.clone());
    let mut queue: *mut c_void = std::ptr::null_mut();
    // SAFETY: Passes valid ASBD, `output_callback`, and an owned `Arc<Pool>` raw pointer.
    let status = unsafe {
        AudioQueueNewOutput(
            &asbd,
            output_callback,
            callback_ctx.cast_mut().cast::<c_void>(),
            std::ptr::null_mut(),
            std::ptr::null(),
            0,
            &mut queue,
        )
    };
    if status != 0 || queue.is_null() {
        // SAFETY: Queue creation failed so no callback can run; reclaim the `Arc<Pool>` clone.
        unsafe { drop(Arc::from_raw(callback_ctx)) };
        return Err(AudioOutputError::OpenFailed(format!(
            "AudioQueueNewOutput failed (OSStatus {status})"
        )));
    }

    // Build `CoreAudioSink` early so any subsequent allocation failure cleans up via `Drop`.
    let mut sink = CoreAudioSink {
        queue,
        pool: pool.clone(),
        callback_ctx,
        listener_ctx: None,
        frame_bytes,
        frames_per_buf,
        started: false,
        last_full: false,
    };

    for _ in 0..NUM_AUDIO_QUEUE_BUFFERS {
        let mut buf: *mut AudioQueueBuffer = std::ptr::null_mut();
        // SAFETY: Allocates an output buffer owned by `sink.queue`.
        let alloc_status = unsafe { AudioQueueAllocateBuffer(sink.queue, buffer_bytes, &mut buf) };
        if alloc_status != 0 || buf.is_null() {
            return Err(AudioOutputError::OpenFailed(format!(
                "AudioQueueAllocateBuffer failed (OSStatus {alloc_status})"
            )));
        }
        // SAFETY: `buf` is freshly allocated and exclusively owned by `sink`.
        unsafe { (&raw mut (*buf).user_data).write(std::ptr::null_mut()) };
        sink.pool
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_unique(SendBuf(buf));
    }

    let listener_ptr = Arc::into_raw(pool);
    let address =
        AudioObjectPropertyAddress::global(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE);
    // SAFETY: Registers a listener on the CoreAudio system object; removed in `CoreAudioSink::drop`.
    let listener_status = unsafe {
        AudioObjectAddPropertyListener(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            default_device_listener,
            listener_ptr.cast_mut().cast::<c_void>(),
        )
    };
    if listener_status == 0 {
        sink.listener_ctx = Some(listener_ptr);
    } else {
        // SAFETY: Listener registration failed, so reclaim the unused `Arc<Pool>` clone now.
        unsafe { drop(Arc::from_raw(listener_ptr)) };
    }

    Ok(OpenedSink {
        device: Box::new(sink),
        sample_rate: rate,
        channels,
    })
}