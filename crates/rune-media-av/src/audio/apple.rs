//! Shared Apple AudioToolbox (`AudioQueueNewOutput`) output sink behind [`SinkDevice`].
//!
//! Used by both macOS ([`super::macos`]) and iOS ([`super::ios`]). Uses a fixed-capacity
//! pre-allocated pool (zero heap allocations inside steady-state writes or `output_callback`)
//! sized to at least one platform I/O cycle per buffer, stages sub-slice pull quanta until a full
//! buffer is ready, tracks downstream hardware tail latency across drains, and coordinates
//! lock-free platform device/session observers (CoreAudio HAL default-device listener on macOS;
//! `AVAudioSession` route-change, interruption, and media-services-reset observers on iOS).

#![allow(unsafe_code)]

use super::coreaudio::{
    AudioQueueAllocateBuffer, AudioQueueBuffer, AudioQueueDispose, AudioQueueEnqueueBuffer,
    AudioQueueNewOutput, AudioQueuePrime, AudioQueueReset, AudioQueueStart, AudioQueueStop,
    AudioStreamBasicDescription, CoreAudioOutputTiming, CoreAudioTail,
    K_AUDIO_FORMAT_FLAG_IS_FLOAT, K_AUDIO_FORMAT_FLAG_IS_PACKED,
    K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER, MAX_AUDIO_QUEUE_BUFFERS, compute_hardware_tail_frames,
    plan_coreaudio_pool_for,
};
use super::{
    AudioBackend, AudioOutputError, OpenedSink, ReopenSpec, SampleFormat, SinkDevice, SinkError,
    SinkWaker,
};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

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

/// Default total queue buffer duration in push mode (ms; split across 3 buffers).
const DEFAULT_PUSH_BUFFER_MS: u64 = 36;
/// Maximum wait for a recycled `AudioQueueBuffer` before returning `0` so control ops stay prompt.
const WAIT_TIMEOUT: Duration = Duration::from_millis(5);

const REBIND_NONE: u8 = 0;
#[cfg(target_os = "ios")]
const INTERRUPTION_NONE: u8 = 0;
#[cfg(target_os = "ios")]
const INTERRUPTION_ACTIVE: u8 = 1;
#[cfg(target_os = "ios")]
const INTERRUPTION_HOLDING: u8 = 2;

/// Platform event requesting a transparent [`SinkError::Rebind`] on the active `AudioQueue`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RebindReason {
    #[cfg(target_os = "macos")]
    DefaultDeviceChanged = 1,
    #[cfg(target_os = "ios")]
    RouteChanged = 2,
    #[cfg(target_os = "ios")]
    InterruptionEnded = 3,
    #[cfg(target_os = "ios")]
    MediaServicesReset = 4,
    #[cfg(target_os = "macos")]
    DeviceDisconnected = 5,
}

fn rebind_message(code: u8) -> Option<&'static str> {
    match code {
        #[cfg(target_os = "macos")]
        1 => Some("default audio output device changed"),
        #[cfg(target_os = "ios")]
        2 => Some("iOS audio output route changed"),
        #[cfg(target_os = "ios")]
        3 => Some("iOS audio session interruption ended"),
        #[cfg(target_os = "ios")]
        4 => Some("iOS media services were reset"),
        #[cfg(target_os = "macos")]
        5 => Some("audio output device disconnected"),
        _ => None,
    }
}

/// Lock-free handle passed to macOS HAL listeners and iOS `NSNotificationCenter` observer blocks
/// to notify the active [`CoreAudioSink`] of route changes, interruptions, or server resets.
#[derive(Clone)]
pub(super) struct QueueSignal {
    pool: Arc<Pool>,
}

impl QueueSignal {
    pub(super) fn request_rebind(&self, reason: RebindReason) {
        if self.pool.stopping.load(Ordering::Acquire) {
            return;
        }
        self.pool.rebind_reason.store(reason as u8, Ordering::Release);
        self.pool.ready.notify_all();
        self.pool.wake_worker();
    }

    #[cfg(target_os = "ios")]
    pub(super) fn interruption_began(&self) {
        if self.pool.stopping.load(Ordering::Acquire) {
            return;
        }
        self.pool
            .interruption_state
            .store(INTERRUPTION_ACTIVE, Ordering::Release);
        self.pool
            .interruption_pending
            .store(true, Ordering::Release);
        self.pool.ready.notify_all();
        self.pool.wake_worker();
    }

    #[cfg(target_os = "ios")]
    pub(super) fn interruption_ended(&self, should_resume: bool) {
        if self.pool.stopping.load(Ordering::Acquire) {
            return;
        }
        if should_resume {
            // Publish the rebind reason BEFORE clearing `interruption_state` so the worker can
            // never observe `!is_interruption_active()` with `REBIND_NONE` and resume against the
            // stale `AudioQueue`. Leave `interruption_pending` set so rapid begin+end still emits
            // `AudioEvent::Interrupted` before rebinding and emitting `AudioEvent::Resumed`.
            self.pool
                .rebind_reason
                .store(RebindReason::InterruptionEnded as u8, Ordering::Release);
            self.pool
                .interruption_state
                .store(INTERRUPTION_NONE, Ordering::Release);
        } else {
            self.pool
                .interruption_state
                .store(INTERRUPTION_HOLDING, Ordering::Release);
        }
        self.pool.ready.notify_all();
        self.pool.wake_worker();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SendBuf(*mut AudioQueueBuffer);

// SAFETY: `AudioQueueBuffer` pointers are owned by the live `AudioQueue` and transferred
// exclusively between the worker thread (before enqueue) and `output_callback` (after drain).
unsafe impl Send for SendBuf {}

struct StagedBuffer {
    buf: SendBuf,
    frames: usize,
}

struct PoolState {
    free: [SendBuf; MAX_AUDIO_QUEUE_BUFFERS],
    free_len: usize,
    cap: usize,
    enqueued_buffers: usize,
    tail: CoreAudioTail,
}

impl PoolState {
    fn new(sample_rate: u32, hw_tail_frames: u64, cap: usize) -> Self {
        Self {
            free: [SendBuf(std::ptr::null_mut()); MAX_AUDIO_QUEUE_BUFFERS],
            free_len: 0,
            cap: cap.min(MAX_AUDIO_QUEUE_BUFFERS),
            enqueued_buffers: 0,
            tail: CoreAudioTail::new(sample_rate, hw_tail_frames),
        }
    }

    fn push_unique(&mut self, buf: SendBuf) {
        if buf.0.is_null() || self.free_len >= self.cap {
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
    rebind_reason: AtomicU8,
    #[cfg(target_os = "ios")]
    interruption_state: AtomicU8,
    /// Latched on `interruption_began` and cleared only when the worker enters `poll_interrupted`
    /// so a rapid begin+end before the worker wakes still emits `Interrupted` -> `Resumed`.
    #[cfg(target_os = "ios")]
    interruption_pending: AtomicBool,
    worker_waker: OnceLock<SinkWaker>,
}

impl Pool {
    fn wake_worker(&self) {
        if let Some(waker) = self.worker_waker.get() {
            waker.wake();
        }
    }
}

unsafe extern "C" fn output_callback(
    in_user_data: *mut c_void,
    _in_aq: *mut c_void,
    in_buffer: *mut AudioQueueBuffer,
) {
    if in_user_data.is_null() || in_buffer.is_null() {
        return;
    }
    let _ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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
        let now = rune_core::time::now();
        let mut g = pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.enqueued_buffers = g.enqueued_buffers.saturating_sub(1);
        g.tail.on_callback_drain(played_frames, now);
        g.push_unique(SendBuf(in_buffer));
        drop(g);
        pool.ready.notify_one();
    }))
    .is_ok();
}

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

fn classify_osstatus(status: i32, op: &str) -> SinkError {
    if is_rebind_osstatus(status) {
        SinkError::Rebind(format!("{op} invalidated device (OSStatus {status})"))
    } else {
        SinkError::Lost(format!("{op} failed (OSStatus {status})"))
    }
}

/// Active macOS / iOS `AudioQueue` output stream implementing [`SinkDevice`].
struct CoreAudioSink {
    queue: *mut c_void,
    pool: Arc<Pool>,
    callback_ctx: *const Pool,
    observer: Option<Box<dyn Send>>,
    frame_bytes: usize,
    frames_per_buf: usize,
    start_enqueued_buffers: usize,
    started: bool,
    staging: Option<StagedBuffer>,
}

// SAFETY: `CoreAudioSink` owns its `AudioQueue` handle exclusively and is driven only by the
// single audio output worker thread; `AudioQueue` callbacks coordinate via `Arc<Pool>`.
unsafe impl Send for CoreAudioSink {}

impl Drop for CoreAudioSink {
    fn drop(&mut self) {
        self.pool.stopping.store(true, Ordering::Release);
        self.pool.ready.notify_all();
        self.staging = None;
        if !self.queue.is_null() {
            // SAFETY: Synchronous `AudioQueueStop` + `AudioQueueDispose` ensure `output_callback`
            // cannot run again before `callback_ctx`'s `Arc` clone is released, and finish
            // releasing hardware resources before platform session teardown runs.
            unsafe {
                let _ = AudioQueueStop(self.queue, 1);
                let _ = AudioQueueDispose(self.queue, 1);
                drop(Arc::from_raw(self.callback_ctx));
            }
            self.queue = std::ptr::null_mut();
        }
        // Unregister OS device/session observers and release any iOS AVAudioSession lease now
        // that the AudioQueue has stopped and disposed cleanly.
        self.observer = None;
    }
}

impl CoreAudioSink {
    fn is_interruption_active(&self) -> bool {
        #[cfg(target_os = "ios")]
        {
            self.pool.interruption_state.load(Ordering::Acquire) != INTERRUPTION_NONE
        }
        #[cfg(not(target_os = "ios"))]
        {
            false
        }
    }

    fn is_session_interrupted(&self) -> bool {
        #[cfg(target_os = "ios")]
        {
            self.is_interruption_active()
                || self.pool.interruption_pending.load(Ordering::Acquire)
        }
        #[cfg(not(target_os = "ios"))]
        {
            false
        }
    }

    fn check_rebind(&self) -> Result<(), SinkError> {
        if let Some(msg) = rebind_message(self.pool.rebind_reason.load(Ordering::Acquire)) {
            // Check `is_session_interrupted()` AFTER observing `rebind_reason` (Acquire):
            // `interruption_began` sets `interruption_pending` before `interruption_ended`
            // publishes `rebind_reason` (Release), so rapid begin+end is guaranteed to defer
            // here and transition through `Interrupted` -> `Resumed` instead of silently rebinding.
            if self.is_session_interrupted() {
                return Ok(());
            }
            return Err(SinkError::Rebind(msg.to_owned()));
        }
        Ok(())
    }

    fn wait_for_free_buffer(&self) -> Result<bool, SinkError> {
        self.check_rebind()?;
        if self.is_session_interrupted() {
            return Ok(false);
        }
        let g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        if g.free_len > 0 {
            return Ok(true);
        }
        let (g, _) = self
            .pool
            .ready
            .wait_timeout(g, WAIT_TIMEOUT)
            .unwrap_or_else(PoisonError::into_inner);
        let has_free = g.free_len > 0;
        drop(g);
        self.check_rebind()?;
        if self.is_session_interrupted() {
            return Ok(false);
        }
        Ok(has_free)
    }

    fn return_unused_buffer(&self, buf: SendBuf) {
        // SAFETY: `buf.0` is exclusively owned by the worker (never enqueued or enqueue failed).
        unsafe { (&raw mut (*buf.0).user_data).write(std::ptr::null_mut()) };
        self.pool
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_unique(buf);
    }

    fn acquire_staging(&mut self) -> Result<Option<StagedBuffer>, SinkError> {
        self.check_rebind()?;
        if self.is_session_interrupted() {
            return Ok(None);
        }
        if let Some(staged) = self.staging.take() {
            if let Err(err) = self.check_rebind() {
                self.return_unused_buffer(staged.buf);
                return Err(err);
            }
            return Ok(Some(staged));
        }
        let popped = {
            let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            if g.free_len == 0 {
                let (waited, _) = self
                    .pool
                    .ready
                    .wait_timeout(g, WAIT_TIMEOUT)
                    .unwrap_or_else(PoisonError::into_inner);
                g = waited;
            }
            g.pop()
        };
        if let Err(err) = self.check_rebind() {
            if let Some(buf) = popped {
                self.return_unused_buffer(buf);
            }
            return Err(err);
        }
        if self.is_session_interrupted() {
            if let Some(buf) = popped {
                self.return_unused_buffer(buf);
            }
            return Ok(None);
        }
        Ok(popped.map(|buf| StagedBuffer { buf, frames: 0 }))
    }

    fn enqueue_buffer(&mut self, staged: StagedBuffer) -> Result<usize, SinkError> {
        if staged.frames == 0 {
            self.return_unused_buffer(staged.buf);
            return Ok(self
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .enqueued_buffers);
        }
        let byte_len = staged.frames * self.frame_bytes;
        // SAFETY: `staged.buf.0` is exclusively owned by the worker until `AudioQueueEnqueueBuffer`
        // hands it to AudioToolbox; `user_data` stores an integer frame count via
        // `without_provenance_mut` (never dereferenced).
        unsafe {
            (&raw mut (*staged.buf.0).audio_data_byte_size).write(byte_len as u32);
            (&raw mut (*staged.buf.0).user_data).write(std::ptr::without_provenance_mut(staged.frames));
        }
        let enqueued_after = {
            let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            g.enqueued_buffers = g.enqueued_buffers.saturating_add(1);
            g.tail.on_enqueue(staged.frames as u64);
            g.enqueued_buffers
        };
        // SAFETY: Transfers `staged.buf.0` to the live `AudioQueue` until `output_callback`.
        let enq_status =
            unsafe { AudioQueueEnqueueBuffer(self.queue, staged.buf.0, 0, std::ptr::null()) };
        if enq_status != 0 {
            // SAFETY: Enqueue failed so the worker still retains exclusive ownership of `staged.buf.0`.
            unsafe { (&raw mut (*staged.buf.0).user_data).write(std::ptr::null_mut()) };
            let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
            g.enqueued_buffers = g.enqueued_buffers.saturating_sub(1);
            g.tail.on_enqueue_failed(staged.frames as u64);
            g.push_unique(staged.buf);
            return Err(classify_osstatus(enq_status, "AudioQueueEnqueueBuffer"));
        }
        Ok(enqueued_after)
    }

    fn prime_and_start(&mut self) -> Result<(), SinkError> {
        if self.started || self.is_session_interrupted() {
            return Ok(());
        }
        // SAFETY: Primes queued PCM buffers into AudioToolbox before starting hardware I/O.
        let prime_status = unsafe { AudioQueuePrime(self.queue, 0, std::ptr::null_mut()) };
        if prime_status != 0 {
            if self.is_session_interrupted() {
                return Ok(());
            }
            return Err(classify_osstatus(prime_status, "AudioQueuePrime"));
        }
        // SAFETY: Starts playback on the live `AudioQueue`.
        let start_status = unsafe { AudioQueueStart(self.queue, std::ptr::null()) };
        if start_status != 0 {
            if self.is_session_interrupted() {
                return Ok(());
            }
            return Err(classify_osstatus(start_status, "AudioQueueStart"));
        }
        self.started = true;
        Ok(())
    }
}

impl SinkDevice for CoreAudioSink {
    fn backend(&self) -> AudioBackend {
        AudioBackend::CoreAudio
    }

    fn set_waker(&mut self, waker: SinkWaker) {
        self.pool.worker_waker.set(waker).ok();
        if self.is_session_interrupted()
            || self.pool.rebind_reason.load(Ordering::Acquire) != REBIND_NONE
        {
            self.pool.wake_worker();
        }
    }

    fn poll_status(&mut self) -> Result<(), SinkError> {
        self.check_rebind()
    }

    fn is_interrupted(&self) -> bool {
        self.is_session_interrupted()
    }

    fn poll_interrupted(&mut self) -> Result<bool, SinkError> {
        #[cfg(target_os = "ios")]
        self.pool
            .interruption_pending
            .store(false, Ordering::Release);
        if self.is_interruption_active() {
            return Ok(true);
        }
        if let Some(msg) = rebind_message(self.pool.rebind_reason.load(Ordering::Acquire)) {
            if self.is_interruption_active() {
                return Ok(true);
            }
            return Err(SinkError::Rebind(msg.to_owned()));
        }
        Ok(self.is_interruption_active())
    }

    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        self.check_rebind()?;
        if self.is_session_interrupted() {
            return Ok(Some(0));
        }
        if let Some(staged) = &self.staging {
            let remaining = self.frames_per_buf.saturating_sub(staged.frames);
            if remaining > 0 {
                return Ok(Some(remaining));
            }
        }
        let has_free = self.wait_for_free_buffer()?;
        Ok(Some(if has_free { self.frames_per_buf } else { 0 }))
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        let want_frames = pcm.len() / self.frame_bytes;
        if want_frames == 0 {
            self.check_rebind()?;
            return Ok(0);
        }
        let Some(mut staged) = self.acquire_staging()? else {
            return Ok(0);
        };
        let remaining = self.frames_per_buf.saturating_sub(staged.frames);
        if remaining == 0 {
            let enqueued = self.enqueue_buffer(staged)?;
            if !self.started && enqueued >= self.start_enqueued_buffers {
                self.prime_and_start()?;
            }
            return Ok(0);
        }
        let to_copy = want_frames.min(remaining);
        let byte_offset = staged.frames * self.frame_bytes;
        let copy_bytes = to_copy * self.frame_bytes;
        let end_bytes = byte_offset + copy_bytes;
        // SAFETY: `staged.buf.0` is exclusively owned by the worker and was allocated for
        // `self.frames_per_buf * self.frame_bytes` bytes; raw field projections verify `audio_data`
        // and `capacity` before writing `[byte_offset..end_bytes]`.
        unsafe {
            let audio_data = (&raw const (*staged.buf.0).audio_data).read();
            let capacity = (&raw const (*staged.buf.0).audio_data_bytes_capacity).read() as usize;
            if audio_data.is_null() || capacity < end_bytes {
                self.return_unused_buffer(staged.buf);
                return Err(SinkError::Lost(
                    "AudioQueue buffer capacity too small".to_owned(),
                ));
            }
            std::ptr::copy_nonoverlapping(
                pcm.as_ptr(),
                audio_data.cast::<u8>().add(byte_offset),
                copy_bytes,
            );
        }
        staged.frames += to_copy;
        if staged.frames >= self.frames_per_buf {
            let enqueued = self.enqueue_buffer(staged)?;
            if !self.started && enqueued >= self.start_enqueued_buffers {
                self.prime_and_start()?;
            }
        } else {
            self.staging = Some(staged);
        }
        Ok(to_copy)
    }

    fn flush_pending(&mut self) -> Result<(), SinkError> {
        self.check_rebind()?;
        if self.is_session_interrupted() {
            return Ok(());
        }
        if let Some(staged) = self.staging.take() {
            if staged.frames > 0 {
                let _enqueued = self.enqueue_buffer(staged)?;
            } else {
                self.return_unused_buffer(staged.buf);
            }
        }
        if !self.started {
            let has_in_flight = self
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .tail
                .in_flight_frames()
                > 0;
            if has_in_flight {
                self.prime_and_start()?;
            }
        }
        Ok(())
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        self.check_rebind()?;
        let staged = self.staging.as_ref().map_or(0, |s| s.frames);
        let now = rune_core::time::now();
        Ok(self
            .pool
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tail
            .latency_frames_at(staged, now))
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        self.check_rebind()?;
        if let Some(staged) = self.staging.take() {
            self.return_unused_buffer(staged.buf);
        }
        let interrupted = self.is_session_interrupted();
        // SAFETY: Synchronously resets and stops `self.queue`, returning queued buffers through
        // `output_callback` (deduplicated by `push_unique`).
        unsafe {
            let reset_status = AudioQueueReset(self.queue);
            if reset_status != 0 && !interrupted {
                return Err(classify_osstatus(reset_status, "AudioQueueReset"));
            }
            if self.started {
                let stop_status = AudioQueueStop(self.queue, 1);
                if stop_status != 0 && !interrupted {
                    return Err(classify_osstatus(stop_status, "AudioQueueStop"));
                }
                self.started = false;
            }
        }
        let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.enqueued_buffers = 0;
        g.tail.reset();
        drop(g);
        Ok(())
    }

    fn resume(&mut self) -> Result<(), SinkError> {
        #[cfg(target_os = "ios")]
        if self.is_interruption_active() {
            if super::ios::try_reactivate_session() {
                self.pool
                    .interruption_pending
                    .store(false, Ordering::Release);
                self.pool
                    .interruption_state
                    .store(INTERRUPTION_NONE, Ordering::Release);
                return Err(SinkError::Rebind(
                    "resuming iOS audio output after interruption".to_owned(),
                ));
            }
            return Ok(());
        }
        self.check_rebind()
    }

    fn pace(&self) -> Duration {
        Duration::ZERO
    }
}

/// Allocates and opens an AudioToolbox `AudioQueue` output sink configured for `(rate, channels)`
/// and `timing`, attaching the platform's device/session observer via `attach_observer`.
pub(super) fn open_audio_queue(
    spec: &ReopenSpec,
    rate: u32,
    channels: u16,
    timing: CoreAudioOutputTiming,
    default_buffers: usize,
    attach_observer: impl FnOnce(QueueSignal) -> Option<Box<dyn Send>>,
) -> Result<OpenedSink, AudioOutputError> {
    let frame_bytes = spec.format.bytes_per_sample() * usize::from(channels);
    let (format_flags, bits_per_channel) = match spec.format {
        SampleFormat::F32 => (K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED, 32),
        SampleFormat::I16 => (
            K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER | K_AUDIO_FORMAT_FLAG_IS_PACKED,
            16,
        ),
    };
    let asbd = AudioStreamBasicDescription::linear_pcm(
        f64::from(rate),
        channels,
        format_flags,
        bits_per_channel,
        frame_bytes as u32,
    );

    let total_ms = spec.target_latency_ms(DEFAULT_PUSH_BUFFER_MS);
    let plan = plan_coreaudio_pool_for(rate, total_ms, timing, default_buffers, spec.target_latency.is_some());
    let hw_tail_frames = compute_hardware_tail_frames(rate, timing);
    let buffer_bytes =
        u32::try_from(plan.frames_per_buf.saturating_mul(frame_bytes)).unwrap_or(u32::MAX);

    let pool = Arc::new(Pool {
        state: Mutex::new(PoolState::new(rate, hw_tail_frames, plan.buffer_count)),
        ready: Condvar::new(),
        stopping: AtomicBool::new(false),
        rebind_reason: AtomicU8::new(REBIND_NONE),
        #[cfg(target_os = "ios")]
        interruption_state: AtomicU8::new(INTERRUPTION_NONE),
        #[cfg(target_os = "ios")]
        interruption_pending: AtomicBool::new(false),
        worker_waker: OnceLock::new(),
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
        observer: None,
        frame_bytes,
        frames_per_buf: plan.frames_per_buf,
        start_enqueued_buffers: plan.start_enqueued_buffers,
        started: false,
        staging: None,
    };

    #[cfg(target_os = "macos")]
    if let Some(uid) = spec.device_id.as_deref() {
        // SAFETY: `sink.queue` is a live `AudioQueueRef` created above and owned by `sink`.
        unsafe { super::coreaudio_hal::bind_output_queue_device(sink.queue, uid)? };
    }

    for _ in 0..plan.buffer_count {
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

    sink.observer = attach_observer(QueueSignal { pool });

    Ok(OpenedSink {
        device: Box::new(sink),
        sample_rate: rate,
        channels,
    })
}