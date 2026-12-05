//! macOS Core Audio / AudioToolbox (`AudioQueueNewOutput`) audio output backend behind
//! [`SinkDevice`](super::SinkDevice).
//!
//! Uses a fixed 3-buffer pre-allocated pool (zero heap allocations inside steady-state writes or
//! `output_callback`), supports optional native mix format negotiation via CoreAudio properties,
//! and registers a lock-free `kAudioHardwarePropertyDefaultOutputDevice` property listener to
//! trigger transparent default-device handoff via [`SinkError::Rebind`].

#![allow(unsafe_code)]

use super::{
    AudioBackend, AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE,
    OpenedSink, ReopenSpec, SampleFormat, SinkDevice, SinkError,
};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = u32::from_be_bytes(*b"dOut");
const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: u32 = u32::from_be_bytes(*b"nsrt");
const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: u32 = u32::from_be_bytes(*b"slay");

const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;

const K_AUDIO_HARDWARE_BAD_DEVICE_ERROR: i32 = i32::from_be_bytes(*b"!dev");
const K_AUDIO_HARDWARE_BAD_OBJECT_ERROR: i32 = i32::from_be_bytes(*b"!obj");
const K_AUDIO_QUEUE_ERR_INVALID_DEVICE: i32 = -66673;

/// Number of pre-allocated `AudioQueueBuffer`s in rotation.
const NUM_AUDIO_QUEUE_BUFFERS: usize = 3;
/// Default total queue buffer duration in push mode (ms; split across 3 buffers).
const DEFAULT_PUSH_BUFFER_MS: u64 = 36;
/// Maximum wait for a recycled `AudioQueueBuffer` before returning `0` so control ops stay prompt.
const WAIT_TIMEOUT: Duration = Duration::from_millis(5);

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; 1],
}

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    audio_data_bytes_capacity: u32,
    audio_data: *mut c_void,
    audio_data_byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

type AudioQueueOutputCallback = unsafe extern "C" fn(
    in_user_data: *mut c_void,
    in_aq: *mut c_void,
    in_buffer: *mut AudioQueueBuffer,
);

type AudioObjectPropertyListenerProc = unsafe extern "C" fn(
    in_object_id: u32,
    in_number_addresses: u32,
    in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        out_size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        io_size: *mut u32,
        out_data: *mut c_void,
    ) -> i32;
    fn AudioObjectAddPropertyListener(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        listener: AudioObjectPropertyListenerProc,
        client_data: *mut c_void,
    ) -> i32;
    fn AudioObjectRemovePropertyListener(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        listener: AudioObjectPropertyListenerProc,
        client_data: *mut c_void,
    ) -> i32;
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewOutput(
        in_format: *const AudioStreamBasicDescription,
        in_callback_proc: AudioQueueOutputCallback,
        in_user_data: *mut c_void,
        in_callback_run_loop: *mut c_void,
        in_callback_run_loop_mode: *const c_void,
        in_flags: u32,
        out_aq: *mut *mut c_void,
    ) -> i32;
    fn AudioQueueAllocateBuffer(
        in_aq: *mut c_void,
        in_buffer_byte_size: u32,
        out_buffer: *mut *mut AudioQueueBuffer,
    ) -> i32;
    fn AudioQueueEnqueueBuffer(
        in_aq: *mut c_void,
        in_buffer: *mut AudioQueueBuffer,
        in_num_packet_descs: u32,
        in_packet_descs: *const c_void,
    ) -> i32;
    fn AudioQueueStart(in_aq: *mut c_void, in_start_time: *const c_void) -> i32;
    fn AudioQueueStop(in_aq: *mut c_void, in_immediate: u8) -> i32;
    fn AudioQueueReset(in_aq: *mut c_void) -> i32;
    fn AudioQueueDispose(in_aq: *mut c_void, in_immediate: u8) -> i32;
}

fn default_output_device_id() -> Option<u32> {
    let address = AudioObjectPropertyAddress {
        selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut device = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: Queries the 4-byte default output `AudioDeviceID` on the system object.
    let status = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            (&raw mut device).cast(),
        )
    };
    (status == 0 && device != 0).then_some(device)
}

fn read_nominal_sample_rate(device: u32) -> u32 {
    let address = AudioObjectPropertyAddress {
        selector: K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut rate = 0.0f64;
    let mut size = size_of::<f64>() as u32;
    // SAFETY: `size` matches the 8-byte `f64` out-buffer.
    let status = unsafe {
        AudioObjectGetPropertyData(device, &address, 0, std::ptr::null(), &mut size, (&raw mut rate).cast())
    };
    if status == 0 && rate.is_finite() && rate > 0.0 {
        rate.round() as u32
    } else {
        0
    }
}

fn read_output_channels(device: u32) -> u16 {
    let address = AudioObjectPropertyAddress {
        selector: K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut size = 0u32;
    // SAFETY: Queries byte size of the device's output `AudioBufferList`.
    let status = unsafe { AudioObjectGetPropertyDataSize(device, &address, 0, std::ptr::null(), &mut size) };
    let header_offset = std::mem::offset_of!(AudioBufferList, buffers);
    if status != 0 || (size as usize) < header_offset {
        return 0;
    }
    let mut storage = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `storage` is 8-byte aligned and at least `size` bytes long.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            storage.as_mut_ptr().cast::<c_void>(),
        )
    };
    if status != 0 || (size as usize) < header_offset {
        return 0;
    }
    // SAFETY: `storage` contains a valid `AudioBufferList` of `size` bytes.
    unsafe {
        let list = &*(storage.as_ptr().cast::<AudioBufferList>());
        let max_buffers = (size as usize - header_offset) / size_of::<AudioBuffer>();
        let count = (list.number_buffers as usize).min(max_buffers);
        let buffers = std::slice::from_raw_parts(list.buffers.as_ptr(), count);
        let total: u32 = buffers.iter().map(|b| b.number_channels).sum();
        total.min(u32::from(u16::MAX)) as u16
    }
}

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
        // SAFETY: AudioToolbox returned ownership of `in_buffer` to this callback.
        let played_frames = unsafe {
            let frames = (*in_buffer).user_data as usize as u64;
            (*in_buffer).user_data = std::ptr::null_mut();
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
            let address = AudioObjectPropertyAddress {
                selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
                scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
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
        // least `self.frames_per_buf * self.frame_bytes` bytes.
        unsafe {
            let aq_buf = &mut *send_buf.0;
            if aq_buf.audio_data.is_null() || (aq_buf.audio_data_bytes_capacity as usize) < byte_len {
                let mut g = self.pool.state.lock().unwrap_or_else(PoisonError::into_inner);
                g.push_unique(send_buf);
                return Err(SinkError::Lost("AudioQueue buffer capacity too small".to_owned()));
            }
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), aq_buf.audio_data.cast::<u8>(), byte_len);
            aq_buf.audio_data_byte_size = byte_len as u32;
            aq_buf.user_data = to_write as *mut c_void;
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
            unsafe { (*send_buf.0).user_data = std::ptr::null_mut() };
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
    let device_id = default_output_device_id()
        .ok_or_else(|| AudioOutputError::OpenFailed("no default audio output device".to_owned()))?;

    let (mut rate, mut channels) = (spec.sample_rate, spec.channels);
    if spec.negotiate_format {
        let native_rate = read_nominal_sample_rate(device_id);
        if (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&native_rate) {
            rate = native_rate;
        }
        let native_channels = read_output_channels(device_id);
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
    let asbd = AudioStreamBasicDescription {
        sample_rate: f64::from(rate),
        format_id: K_AUDIO_FORMAT_LINEAR_PCM,
        format_flags,
        bytes_per_packet: frame_bytes as u32,
        frames_per_packet: 1,
        bytes_per_frame: frame_bytes as u32,
        channels_per_frame: u32::from(channels),
        bits_per_channel,
        reserved: 0,
    };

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
        unsafe { (*buf).user_data = std::ptr::null_mut() };
        sink.pool
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_unique(SendBuf(buf));
    }

    let listener_ptr = Arc::into_raw(pool);
    let address = AudioObjectPropertyAddress {
        selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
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