//! macOS CoreAudio input device enumeration (`AudioObjectGetPropertyData`) and live
//! AudioToolbox `AudioQueueNewInput` `f32` PCM capture.

#![allow(unsafe_code)]

use super::ring::decode_f32_le_into;
use super::{AudioInputDevice, AudioInputError, SharedInput};
use std::ffi::{CStr, c_char, c_void};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT: u32 = u32::from_be_bytes(*b"inpt");
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
const K_AUDIO_HARDWARE_PROPERTY_DEVICES: u32 = u32::from_be_bytes(*b"dev#");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE: u32 = u32::from_be_bytes(*b"dIn ");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: u32 = u32::from_be_bytes(*b"uid ");
const K_AUDIO_OBJECT_PROPERTY_NAME: u32 = u32::from_be_bytes(*b"lnam");
const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: u32 = u32::from_be_bytes(*b"nsrt");
const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: u32 = u32::from_be_bytes(*b"slay");

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
const K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE: u32 = u32::from_be_bytes(*b"aqcd");
const NUM_AUDIO_QUEUE_BUFFERS: usize = 3;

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

type AudioQueueInputCallback = unsafe extern "C" fn(
    in_user_data: *mut c_void,
    in_aq: *mut c_void,
    in_buffer: *mut AudioQueueBuffer,
    in_start_time: *const c_void,
    in_num_packets: u32,
    in_packet_descs: *const c_void,
);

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
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFStringGetLength(s: *const c_void) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(s: *const c_void, buf: *mut c_char, buf_size: isize, encoding: u32) -> u8;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external: u8,
    ) -> *const c_void;
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewInput(
        in_format: *const AudioStreamBasicDescription,
        in_callback_proc: AudioQueueInputCallback,
        in_user_data: *mut c_void,
        in_callback_run_loop: *mut c_void,
        in_callback_run_loop_mode: *const c_void,
        in_flags: u32,
        out_aq: *mut *mut c_void,
    ) -> i32;
    fn AudioQueueSetProperty(
        in_aq: *mut c_void,
        in_id: u32,
        in_data: *const c_void,
        in_data_size: u32,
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
    fn AudioQueueDispose(in_aq: *mut c_void, in_immediate: u8) -> i32;
}

thread_local! {
    static IN_AUDIO_CALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn cfstring_to_rust_and_release(cf: *const c_void) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: `cf` is a non-null owned `CFStringRef` returned by CoreAudio.
    let result = unsafe {
        let len = CFStringGetLength(cf);
        let max_bytes = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        if max_bytes <= 0 {
            None
        } else {
            let mut buf = vec![0u8; max_bytes as usize];
            let ok = CFStringGetCString(
                cf,
                buf.as_mut_ptr().cast::<c_char>(),
                max_bytes,
                K_CF_STRING_ENCODING_UTF8,
            );
            if ok != 0 {
                CStr::from_ptr(buf.as_ptr().cast::<c_char>()).to_str().ok().map(str::to_owned)
            } else {
                None
            }
        }
    };
    // SAFETY: Balances the +1 retain count from `AudioObjectGetPropertyData`.
    unsafe { CFRelease(cf) };
    result
}

fn read_cfstring_property(object: u32, selector: u32) -> Option<String> {
    let address = AudioObjectPropertyAddress {
        selector,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut cf: *const c_void = std::ptr::null();
    let mut size = size_of::<*const c_void>() as u32;
    // SAFETY: `address` is valid and `size` matches the pointer-sized out-buffer.
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&raw mut cf).cast())
    };
    if status != 0 {
        return None;
    }
    cfstring_to_rust_and_release(cf)
}

fn read_input_channels(device: u32) -> u16 {
    let address = AudioObjectPropertyAddress {
        selector: K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut size = 0u32;
    // SAFETY: Queries byte size of the device's input `AudioBufferList`.
    let status = unsafe { AudioObjectGetPropertyDataSize(device, &address, 0, std::ptr::null(), &mut size) };
    let header_offset = std::mem::offset_of!(AudioBufferList, buffers);
    if status != 0 || (size as usize) < header_offset {
        return 0;
    }
    // 8-byte aligned backing storage for `AudioBufferList`.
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

pub(crate) fn default_input_device_id() -> Option<u32> {
    let address = AudioObjectPropertyAddress {
        selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut device = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: Queries the 4-byte default input `AudioDeviceID` on the system object.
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

/// Resolves a CoreAudio `AudioDeviceID` for an input device UID, if present and active.
pub(crate) fn find_input_device_id(uid: &str) -> Option<u32> {
    for device_id in enumerate_audio_device_ids() {
        if read_input_channels(device_id) == 0 {
            continue;
        }
        if read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID).as_deref() == Some(uid) {
            return Some(device_id);
        }
    }
    None
}

fn enumerate_audio_device_ids() -> Vec<u32> {
    let address = AudioObjectPropertyAddress {
        selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut size = 0u32;
    // SAFETY: Queries total byte size of the CoreAudio device ID array.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(K_AUDIO_OBJECT_SYSTEM_OBJECT, &address, 0, std::ptr::null(), &mut size)
    };
    if status != 0 || size == 0 {
        return Vec::new();
    }
    let count = (size as usize) / size_of::<u32>();
    let mut ids = vec![0u32; count];
    // SAFETY: `ids` has capacity for `count` `u32` device IDs (`size` bytes).
    let status = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            ids.as_mut_ptr().cast::<c_void>(),
        )
    };
    if status != 0 {
        return Vec::new();
    }
    ids.truncate((size as usize) / size_of::<u32>());
    ids
}

pub(super) fn list_devices() -> Vec<AudioInputDevice> {
    let default_id = default_input_device_id();
    let mut out = Vec::new();
    for device_id in enumerate_audio_device_ids() {
        let channels = read_input_channels(device_id);
        if channels == 0 {
            continue;
        }
        let Some(uid) = read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID) else {
            continue;
        };
        let name = read_cfstring_property(device_id, K_AUDIO_OBJECT_PROPERTY_NAME).unwrap_or_else(|| uid.clone());
        let sample_rate = read_nominal_sample_rate(device_id);
        let is_default = default_id == Some(device_id);
        out.push(AudioInputDevice::new(uid, name, is_default, channels, sample_rate));
    }
    out
}

struct CallbackContext {
    shared: Arc<SharedInput>,
    stopping: AtomicBool,
    scratch: Mutex<Vec<f32>>,
}

struct CallbackFlagGuard;

impl Drop for CallbackFlagGuard {
    fn drop(&mut self) {
        IN_AUDIO_CALLBACK.set(false);
    }
}

struct SendQueue(*mut c_void);
// SAFETY: AudioQueue handles are thread-safe to stop and dispose from another thread.
unsafe impl Send for SendQueue {}

struct SendCtx(*mut CallbackContext);
// SAFETY: Ownership of the boxed `CallbackContext` transfers to the stop/drop path after
// `AudioQueueDispose` guarantees no more callbacks execute.
unsafe impl Send for SendCtx {}

pub(super) struct PlatformHandle {
    queue: SendQueue,
    ctx: SendCtx,
}

/// The queue and context of a stream that is still opening: disposed unless
/// [`Opening::disarm`] hands them to the live [`PlatformHandle`], so every failed step of
/// `open_stream` tears the queue down without its own `dispose_queue` call.
struct Opening(Option<(SendQueue, SendCtx)>);

impl Opening {
    /// Takes ownership of the queue `AudioQueueNewInput` made and the boxed callback context.
    fn new(queue: *mut c_void, ctx: *mut CallbackContext) -> Self {
        Self(Some((SendQueue(queue), SendCtx(ctx))))
    }

    /// The live handle. The queue stays running and the context stays owned by it.
    fn disarm(mut self) -> PlatformHandle {
        let (queue, ctx) = self.0.take().expect("an opening is armed until it is disarmed");
        PlatformHandle { queue, ctx }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some((queue, ctx)) = self.0.take() {
            dispose_queue(queue, ctx);
        }
    }
}

impl PlatformHandle {
    pub(super) fn stop(self) {
        // SAFETY: `ctx.0` remains alive until after `AudioQueueDispose` finishes.
        unsafe { (*self.ctx.0).stopping.store(true, Ordering::Release) };
        if IN_AUDIO_CALLBACK.try_with(|c| c.get()).unwrap_or(false) {
            // Avoid synchronous dispose deadlock if invoked from inside the AudioQueue callback.
            let queue = self.queue;
            let ctx = self.ctx;
            std::thread::Builder::new()
                .name("rune-audio-input-stop".into())
                .spawn(move || dispose_queue(queue, ctx))
                .ok();
        } else {
            dispose_queue(self.queue, self.ctx);
        }
    }
}

fn dispose_queue(queue: SendQueue, ctx: SendCtx) {
    // SAFETY: Synchronous `AudioQueueStop` + `AudioQueueDispose` ensure the callback cannot
    // run again before `CallbackContext` is reclaimed.
    unsafe {
        let _ = AudioQueueStop(queue.0, 1);
        let _ = AudioQueueDispose(queue.0, 1);
        drop(Box::from_raw(ctx.0));
    }
}

unsafe extern "C" fn input_callback(
    in_user_data: *mut c_void,
    in_aq: *mut c_void,
    in_buffer: *mut AudioQueueBuffer,
    _in_start_time: *const c_void,
    _in_num_packets: u32,
    _in_packet_descs: *const c_void,
) {
    if in_user_data.is_null() || in_buffer.is_null() {
        return;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        IN_AUDIO_CALLBACK.set(true);
        let _flag_guard = CallbackFlagGuard;
        // SAFETY: `in_user_data` points to the live `CallbackContext` owned by `PlatformHandle`.
        let ctx = unsafe { &*(in_user_data.cast::<CallbackContext>()) };
        if !ctx.stopping.load(Ordering::Acquire) && !ctx.shared.is_stopped() {
            // SAFETY: AudioToolbox owns `in_buffer` for the duration of this callback.
            let buf = unsafe { &*in_buffer };
            let byte_len = buf.audio_data_byte_size as usize;
            if !buf.audio_data.is_null()
                && byte_len >= 4
                && let Ok(mut scratch) = ctx.scratch.try_lock()
            {
                // SAFETY: `audio_data` is valid for `audio_data_byte_size` bytes.
                let bytes = unsafe { std::slice::from_raw_parts(buf.audio_data.cast::<u8>(), byte_len) };
                decode_f32_le_into(bytes, &mut scratch);
                ctx.shared.push_captured(&scratch);
            }
            if !ctx.stopping.load(Ordering::Acquire) && !ctx.shared.is_stopped() {
                // SAFETY: Re-enqueues the buffer into the active input queue.
                let _ = unsafe { AudioQueueEnqueueBuffer(in_aq, in_buffer, 0, std::ptr::null()) };
            }
        }
    }))
    .ok();
}

pub(super) fn open_stream(
    shared: &Arc<SharedInput>,
    device_id: Option<&str>,
    sample_rate: u32,
    channels: u16,
) -> Result<PlatformHandle, AudioInputError> {
    if let Some(uid) = device_id {
        if find_input_device_id(uid).is_none() {
            return Err(AudioInputError::DeviceNotFound(uid.to_owned()));
        }
    } else if default_input_device_id().is_none() {
        return Err(AudioInputError::DeviceNotFound("no default audio input device".to_owned()));
    }

    let resolved_uid = match device_id {
        Some(uid) => Some(uid.to_owned()),
        None => default_input_device_id().and_then(|id| read_cfstring_property(id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID)),
    };

    let bytes_per_frame = 4 * u32::from(channels);
    let format = AudioStreamBasicDescription {
        sample_rate: f64::from(sample_rate),
        format_id: K_AUDIO_FORMAT_LINEAR_PCM,
        format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
        bytes_per_packet: bytes_per_frame,
        frames_per_packet: 1,
        bytes_per_frame,
        channels_per_frame: u32::from(channels),
        bits_per_channel: 32,
        reserved: 0,
    };

    let frames_per_buf = (sample_rate / 50).clamp(256, 4_096);
    let scratch_cap = (frames_per_buf as usize).saturating_mul(usize::from(channels));
    let ctx_ptr = Box::into_raw(Box::new(CallbackContext {
        shared: Arc::clone(shared),
        stopping: AtomicBool::new(false),
        scratch: Mutex::new(Vec::with_capacity(scratch_cap)),
    }));
    let mut queue: *mut c_void = std::ptr::null_mut();
    // SAFETY: Passes valid ASBD, C callback, and heap-allocated `CallbackContext`.
    let status = unsafe {
        AudioQueueNewInput(
            &format,
            input_callback,
            ctx_ptr.cast::<c_void>(),
            std::ptr::null_mut(),
            std::ptr::null(),
            0,
            &mut queue,
        )
    };
    if status != 0 || queue.is_null() {
        // SAFETY: Queue creation failed so no callback can run; free `ctx_ptr`.
        unsafe { drop(Box::from_raw(ctx_ptr)) };
        return Err(AudioInputError::OpenFailed(format!("AudioQueueNewInput failed (OSStatus {status})")));
    }
    // From here on every failure disposes the queue and its callback context through this guard.
    let opening = Opening::new(queue, ctx_ptr);

    if let Some(uid) = device_id {
        // SAFETY: Creates a temporary UTF-8 `CFStringRef` and assigns it as the queue's device.
        let cf_uid = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                uid.as_ptr(),
                uid.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        if cf_uid.is_null() {
            return Err(AudioInputError::OpenFailed("couldn't allocate CoreFoundation device UID".to_owned()));
        }
        // SAFETY: Sets `kAudioQueueProperty_CurrentDevice` using a pointer to the `CFStringRef`.
        let prop_status = unsafe {
            AudioQueueSetProperty(
                queue,
                K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE,
                (&raw const cf_uid).cast::<c_void>(),
                size_of::<*const c_void>() as u32,
            )
        };
        // SAFETY: Releases the temporary `CFStringRef`.
        unsafe { CFRelease(cf_uid) };
        if prop_status != 0 {
            return Err(AudioInputError::DeviceNotFound(format!(
                "couldn't bind audio queue to device '{uid}' (OSStatus {prop_status})"
            )));
        }
    }

    let buffer_bytes = frames_per_buf.saturating_mul(bytes_per_frame);
    for _ in 0..NUM_AUDIO_QUEUE_BUFFERS {
        let mut buf: *mut AudioQueueBuffer = std::ptr::null_mut();
        // SAFETY: Allocates and enqueues capture buffers owned by `queue`.
        let alloc_status = unsafe { AudioQueueAllocateBuffer(queue, buffer_bytes, &mut buf) };
        if alloc_status != 0 || buf.is_null() {
            return Err(AudioInputError::OpenFailed(format!(
                "AudioQueueAllocateBuffer failed (OSStatus {alloc_status})"
            )));
        }
        // SAFETY: Enqueues the newly allocated buffer.
        let enq_status = unsafe { AudioQueueEnqueueBuffer(queue, buf, 0, std::ptr::null()) };
        if enq_status != 0 {
            return Err(AudioInputError::OpenFailed(format!(
                "AudioQueueEnqueueBuffer failed (OSStatus {enq_status})"
            )));
        }
    }

    // SAFETY: Starts the configured input queue.
    let start_status = unsafe { AudioQueueStart(queue, std::ptr::null()) };
    if start_status != 0 {
        return Err(AudioInputError::OpenFailed(format!("AudioQueueStart failed (OSStatus {start_status})")));
    }

    shared.set_resolved_device_id(resolved_uid);
    Ok(opening.disarm())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_flag_guard_resets_thread_local_on_panic_and_scratch_reuses_capacity() {
        assert!(!IN_AUDIO_CALLBACK.get());
        let res = std::panic::catch_unwind(|| {
            IN_AUDIO_CALLBACK.set(true);
            let _guard = CallbackFlagGuard;
            assert!(IN_AUDIO_CALLBACK.get());
            panic!("simulated unwind inside audio callback");
        });
        assert!(res.is_err());
        assert!(!IN_AUDIO_CALLBACK.get(), "RAII guard must reset IN_AUDIO_CALLBACK on unwind");

        let mut scratch = Vec::with_capacity(512);
        let initial_ptr = scratch.as_ptr();
        let initial_cap = scratch.capacity();
        let pcm_bytes: Vec<u8> = (0..256).flat_map(|i| ((i as f32) * 0.001).to_le_bytes()).collect();
        for _ in 0..8 {
            decode_f32_le_into(&pcm_bytes, &mut scratch);
            assert_eq!(scratch.len(), 256);
            assert_eq!(scratch.as_ptr(), initial_ptr);
            assert_eq!(scratch.capacity(), initial_cap);
        }
    }
}
