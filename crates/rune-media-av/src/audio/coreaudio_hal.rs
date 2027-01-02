//! macOS-only CoreAudio HAL (`CoreAudio.framework`) device property queries and default-device
//! change listeners.
//!
//! Kept separate from [`super::coreaudio`] so AudioToolbox `AudioQueue` FFI and shared pool-sizing
//! / hardware-tail helpers compile cleanly on iOS without linking macOS CoreAudio HAL symbols.

#![allow(unsafe_code)]

use super::apple::{QueueSignal, RebindReason};
use super::coreaudio::{
    AUDIO_BUFFER_LIST_BUFFERS_OFFSET, AudioBufferList, AudioQueueSetProperty,
    CoreAudioOutputTiming, audio_buffer_list_total_channels,
};
use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

pub(crate) const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
pub(crate) const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
pub(crate) const K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT: u32 = u32::from_be_bytes(*b"inpt");
pub(crate) const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
pub(crate) const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
pub(crate) const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE: u32 =
    u32::from_be_bytes(*b"dIn ");
pub(crate) const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 =
    u32::from_be_bytes(*b"dOut");
pub(crate) const K_AUDIO_HARDWARE_PROPERTY_DEVICES: u32 = u32::from_be_bytes(*b"dev#");
pub(crate) const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: u32 = u32::from_be_bytes(*b"uid ");
pub(crate) const K_AUDIO_OBJECT_PROPERTY_NAME: u32 = u32::from_be_bytes(*b"lnam");
pub(crate) const K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE: u32 = u32::from_be_bytes(*b"livn");
pub(crate) const K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE: u32 = u32::from_be_bytes(*b"aqcd");
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFStringGetLength(s: *const c_void) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(s: *const c_void, buf: *mut c_char, buf_size: isize, encoding: u32)
    -> u8;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external: u8,
    ) -> *const c_void;
}
pub(crate) const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: u32 = u32::from_be_bytes(*b"nsrt");
pub(crate) const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: u32 = u32::from_be_bytes(*b"slay");
pub(crate) const K_AUDIO_DEVICE_PROPERTY_LATENCY: u32 = u32::from_be_bytes(*b"ltnc");
pub(crate) const K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE: u32 = u32::from_be_bytes(*b"fsiz");
pub(crate) const K_AUDIO_DEVICE_PROPERTY_SAFETY_OFFSET: u32 = u32::from_be_bytes(*b"saft");
pub(crate) const K_AUDIO_DEVICE_PROPERTY_STREAMS: u32 = u32::from_be_bytes(*b"stm#");
pub(crate) const K_AUDIO_STREAM_PROPERTY_LATENCY: u32 = u32::from_be_bytes(*b"ltnc");

#[repr(C)]
pub(crate) struct AudioObjectPropertyAddress {
    pub(crate) selector: u32,
    pub(crate) scope: u32,
    pub(crate) element: u32,
}

impl AudioObjectPropertyAddress {
    pub(crate) const fn global(selector: u32) -> Self {
        Self::scoped(selector, K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL)
    }

    pub(crate) const fn scoped(selector: u32, scope: u32) -> Self {
        Self {
            selector,
            scope,
            element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        }
    }
}

pub(crate) type AudioObjectPropertyListenerProc = unsafe extern "C" fn(
    in_object_id: u32,
    in_number_addresses: u32,
    in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    pub(crate) fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        out_size: *mut u32,
    ) -> i32;
    pub(crate) fn AudioObjectGetPropertyData(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        io_size: *mut u32,
        out_data: *mut c_void,
    ) -> i32;
    pub(crate) fn AudioObjectAddPropertyListener(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        listener: AudioObjectPropertyListenerProc,
        client_data: *mut c_void,
    ) -> i32;
    pub(crate) fn AudioObjectRemovePropertyListener(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        listener: AudioObjectPropertyListenerProc,
        client_data: *mut c_void,
    ) -> i32;
}

pub(crate) fn default_device_id(selector: u32) -> Option<u32> {
    let address = AudioObjectPropertyAddress::global(selector);
    let mut device = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: Queries the 4-byte default `AudioDeviceID` on the system object.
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

pub(crate) fn is_device_alive(device: u32) -> bool {
    read_u32_property(
        device,
        K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
    .is_some_and(|v| v != 0)
}

pub(crate) fn read_nominal_sample_rate(device: u32) -> u32 {
    let address = AudioObjectPropertyAddress::global(K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE);
    let mut rate = 0.0f64;
    let mut size = size_of::<f64>() as u32;
    // SAFETY: `size` matches the 8-byte `f64` out-buffer.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            (&raw mut rate).cast(),
        )
    };
    if status == 0 && rate.is_finite() && rate > 0.0 {
        rate.round() as u32
    } else {
        0
    }
}

pub(crate) fn read_stream_channels(device: u32, scope: u32) -> u16 {
    let address =
        AudioObjectPropertyAddress::scoped(K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION, scope);
    let mut size = 0u32;
    // SAFETY: Queries byte size of the device's `AudioBufferList` for `scope`.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(device, &address, 0, std::ptr::null(), &mut size)
    };
    let alloc_bytes = size as usize;
    if status != 0 || alloc_bytes < AUDIO_BUFFER_LIST_BUFFERS_OFFSET {
        return 0;
    }
    // 8-byte aligned backing storage for `AudioBufferList`.
    let mut storage = vec![0u64; alloc_bytes.div_ceil(size_of::<u64>())];
    let mut out_size = size;
    // SAFETY: `storage` is 8-byte aligned and holds at least `out_size` writable bytes.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address,
            0,
            std::ptr::null(),
            &mut out_size,
            storage.as_mut_ptr().cast::<c_void>(),
        )
    };
    let written_bytes = out_size as usize;
    if status != 0 || written_bytes > alloc_bytes {
        return 0;
    }
    // SAFETY: `storage` is aligned, zero-initialized, and contains `written_bytes <= alloc_bytes`
    // bytes populated by CoreAudio.
    unsafe {
        audio_buffer_list_total_channels(
            storage.as_ptr().cast::<AudioBufferList>(),
            written_bytes,
        )
    }
}

fn read_u32_property(object: u32, selector: u32, scope: u32) -> Option<u32> {
    let address = AudioObjectPropertyAddress::scoped(selector, scope);
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `size` matches the 4-byte `u32` out-buffer.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            (&raw mut value).cast::<c_void>(),
        )
    };
    (status == 0 && size as usize >= size_of::<u32>()).then_some(value)
}

fn read_device_buffer_frame_size(device: u32) -> u32 {
    read_u32_property(
        device,
        K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
    )
    .filter(|&frames| frames > 0)
    .or_else(|| {
        read_u32_property(
            device,
            K_AUDIO_DEVICE_PROPERTY_BUFFER_FRAME_SIZE,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        )
        .filter(|&frames| frames > 0)
    })
    .unwrap_or(0)
}

fn read_first_stream_latency(device: u32, scope: u32) -> u32 {
    let address = AudioObjectPropertyAddress::scoped(K_AUDIO_DEVICE_PROPERTY_STREAMS, scope);
    let mut size = 0u32;
    // SAFETY: Queries byte size of the device's output `AudioStreamID` array.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(device, &address, 0, std::ptr::null(), &mut size)
    };
    let byte_len = size as usize;
    if status != 0 || byte_len < size_of::<u32>() {
        return 0;
    }
    let count = byte_len / size_of::<u32>();
    let mut inline = [0u32; 8];
    let mut spillover = Vec::new();
    let streams: &mut [u32] = if count <= inline.len() {
        &mut inline[..count]
    } else {
        spillover.resize(count, 0);
        &mut spillover
    };
    let mut out_size = std::mem::size_of_val(streams) as u32;
    // SAFETY: `streams` holds `out_size` writable bytes aligned for `u32` (`AudioStreamID`).
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address,
            0,
            std::ptr::null(),
            &mut out_size,
            streams.as_mut_ptr().cast::<c_void>(),
        )
    };
    let written = (out_size as usize).min(std::mem::size_of_val(streams)) / size_of::<u32>();
    if status != 0 || written == 0 || streams[0] == 0 {
        return 0;
    }
    read_u32_property(
        streams[0],
        K_AUDIO_STREAM_PROPERTY_LATENCY,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
    .unwrap_or(0)
}

pub(crate) fn read_output_device_timing(device: u32) -> CoreAudioOutputTiming {
    CoreAudioOutputTiming {
        nominal_sample_rate: read_nominal_sample_rate(device),
        buffer_frame_size: read_device_buffer_frame_size(device),
        safety_offset_frames: read_u32_property(
            device,
            K_AUDIO_DEVICE_PROPERTY_SAFETY_OFFSET,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        )
        .unwrap_or(0),
        device_latency_frames: read_u32_property(
            device,
            K_AUDIO_DEVICE_PROPERTY_LATENCY,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        )
        .unwrap_or(0),
        stream_latency_frames: read_first_stream_latency(
            device,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        ),
    }
}

/// Queries the combined CoreAudio HAL input device and first-stream latency for `device`.
pub(crate) fn read_input_hardware_latency(device: u32) -> Option<std::time::Duration> {
    let nominal_sample_rate = read_nominal_sample_rate(device);
    let device_latency = read_u32_property(
        device,
        K_AUDIO_DEVICE_PROPERTY_LATENCY,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT,
    )
    .unwrap_or(0);
    let stream_latency = read_first_stream_latency(device, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT);
    super::timestamp::coreaudio_hardware_latency(
        device_latency,
        stream_latency,
        nominal_sample_rate,
    )
}

unsafe extern "C" fn default_output_device_listener(
    _in_object_id: u32,
    _in_number_addresses: u32,
    _in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32 {
    if !in_client_data.is_null() {
        let _ok = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `in_client_data` stays valid until `AudioObjectRemovePropertyListener`
            // completes inside `DefaultOutputDeviceListener::drop`.
            let signal = unsafe { &*(in_client_data.cast::<QueueSignal>()) };
            signal.request_rebind(RebindReason::DefaultDeviceChanged);
        }))
        .is_ok();
    }
    0
}

/// Registered CoreAudio HAL listener for `kAudioHardwarePropertyDefaultOutputDevice` that wakes
/// the output queue to rebind on device changes and unregisters synchronously on `Drop`.
pub(super) struct DefaultOutputDeviceListener {
    ctx: *const QueueSignal,
}

// SAFETY: `ctx` is an owned `Arc<QueueSignal>` pointer that is only read by CoreAudio's property
// callback while registered and reclaimed in `Drop` after `AudioObjectRemovePropertyListener`.
unsafe impl Send for DefaultOutputDeviceListener {}

impl Drop for DefaultOutputDeviceListener {
    fn drop(&mut self) {
        let address =
            AudioObjectPropertyAddress::global(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE);
        // SAFETY: Removes the exact listener registered in `register_default_output_listener`.
        // Reclaim the `Arc<QueueSignal>` context only when CoreAudio confirms removal (`noErr`);
        // if removal fails, intentionally leak it so CoreAudio never invokes a dangling pointer.
        unsafe {
            let status = AudioObjectRemovePropertyListener(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &address,
                default_output_device_listener,
                self.ctx.cast_mut().cast::<c_void>(),
            );
            if status == 0 {
                drop(Arc::from_raw(self.ctx));
            }
        }
    }
}

/// Registers a lock-free CoreAudio HAL listener for default output device changes.
pub(super) fn register_default_output_listener(
    signal: QueueSignal,
) -> Option<DefaultOutputDeviceListener> {
    let address =
        AudioObjectPropertyAddress::global(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE);
    let ctx = Arc::into_raw(Arc::new(signal));
    // SAFETY: Registers `default_output_device_listener` with an owned `Arc<QueueSignal>` raw
    // pointer; reclaimed below on failure or in `DefaultOutputDeviceListener::drop`.
    let status = unsafe {
        AudioObjectAddPropertyListener(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            default_output_device_listener,
            ctx.cast_mut().cast::<c_void>(),
        )
    };
    if status == 0 {
        Some(DefaultOutputDeviceListener { ctx })
    } else {
        // SAFETY: Registration failed so CoreAudio holds no reference to `ctx`.
        unsafe { drop(Arc::from_raw(ctx)) };
        None
    }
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

pub(crate) fn read_cfstring_property(object: u32, selector: u32) -> Option<String> {
    let address = AudioObjectPropertyAddress::global(selector);
    let mut cf: *const c_void = std::ptr::null();
    let mut size = size_of::<*const c_void>() as u32;
    // SAFETY: `address` is valid and `size` matches the pointer-sized out-buffer.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            (&raw mut cf).cast(),
        )
    };
    if status != 0 {
        return None;
    }
    cfstring_to_rust_and_release(cf)
}

pub(crate) fn enumerate_audio_device_ids() -> Vec<u32> {
    let address = AudioObjectPropertyAddress::global(K_AUDIO_HARDWARE_PROPERTY_DEVICES);
    let mut size = 0u32;
    // SAFETY: Queries total byte size of the CoreAudio device ID array.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            0,
            std::ptr::null(),
            &mut size,
        )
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

pub(crate) fn find_device_id_by_uid(uid: &str, scope: u32) -> Option<u32> {
    for device_id in enumerate_audio_device_ids() {
        if read_stream_channels(device_id, scope) == 0 {
            continue;
        }
        if read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID).as_deref()
            == Some(uid)
        {
            return Some(device_id);
        }
    }
    None
}

/// Assigns `kAudioQueueProperty_CurrentDevice` on `queue` to `uid`.
///
/// Returns `Err(None)` if allocating the temporary `CFStringRef` failed, or `Err(Some(status))`
/// if `AudioQueueSetProperty` returned a non-zero `OSStatus`.
///
/// # Safety
/// `queue` must be a live `AudioQueueRef` owned by the caller for the duration of the call.
pub(crate) unsafe fn set_queue_current_device(
    queue: *mut c_void,
    uid: &str,
) -> Result<(), Option<i32>> {
    // SAFETY: Creates a temporary UTF-8 `CFStringRef` from `uid`.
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
        return Err(None);
    }
    // SAFETY: Caller guarantees `queue` is a live `AudioQueueRef`; passes pointer to `CFStringRef`.
    let status = unsafe {
        AudioQueueSetProperty(
            queue,
            K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE,
            (&raw const cf_uid).cast::<c_void>(),
            size_of::<*const c_void>() as u32,
        )
    };
    // SAFETY: Releases the temporary `CFStringRef` allocated above.
    unsafe { CFRelease(cf_uid) };
    if status == 0 {
        Ok(())
    } else {
        Err(Some(status))
    }
}

/// Assigns `kAudioQueueProperty_CurrentDevice` on `queue` to `uid`, mapping errors into
/// [`AudioOutputError`](super::AudioOutputError).
///
/// # Safety
/// `queue` must be a live `AudioQueueRef` owned by the caller.
pub(super) unsafe fn bind_output_queue_device(
    queue: *mut c_void,
    uid: &str,
) -> Result<(), super::AudioOutputError> {
    // SAFETY: Caller guarantees `queue` is a live `AudioQueueRef`.
    match unsafe { set_queue_current_device(queue, uid) } {
        Ok(()) => Ok(()),
        Err(None) => Err(super::AudioOutputError::OpenFailed(
            "couldn't allocate CoreFoundation device UID".to_owned(),
        )),
        Err(Some(status)) => Err(super::AudioOutputError::DeviceNotFound(format!(
            "couldn't bind audio queue to device '{uid}' (OSStatus {status})"
        ))),
    }
}

struct DeviceAliveListenerCtx {
    device_id: u32,
    signal: QueueSignal,
}

unsafe extern "C" fn device_alive_listener(
    _in_object_id: u32,
    _in_number_addresses: u32,
    _in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32 {
    if !in_client_data.is_null() {
        let _ok = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `in_client_data` stays valid until `AudioObjectRemovePropertyListener`
            // returns `0` inside `DeviceAliveListener::drop` (or stays leaked on failure).
            let ctx = unsafe { &*(in_client_data.cast::<DeviceAliveListenerCtx>()) };
            if !is_device_alive(ctx.device_id) {
                ctx.signal.request_rebind(RebindReason::DeviceDisconnected);
            }
        }))
        .is_ok();
    }
    0
}

/// Registered CoreAudio HAL listener for `kAudioDevicePropertyDeviceIsAlive` on a pinned output
/// device. Wakes the sink on disconnect and unregisters on `Drop`.
pub(super) struct DeviceAliveListener {
    device_id: u32,
    ctx: *const DeviceAliveListenerCtx,
}

// SAFETY: `ctx` is an owned `Arc<DeviceAliveListenerCtx>` pointer read only by CoreAudio's
// callback while registered and reclaimed in `Drop` when removal confirms `status == 0`.
unsafe impl Send for DeviceAliveListener {}

impl Drop for DeviceAliveListener {
    fn drop(&mut self) {
        let address = AudioObjectPropertyAddress::global(K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE);
        // SAFETY: Removes the exact listener registered in `register_device_alive_listener`.
        // Reclaim the `Arc` only when CoreAudio confirms removal (`0`); if removal fails after
        // unplug, intentionally leak it so CoreAudio never reads a dangling pointer.
        unsafe {
            let status = AudioObjectRemovePropertyListener(
                self.device_id,
                &address,
                device_alive_listener,
                self.ctx.cast_mut().cast::<c_void>(),
            );
            if status == 0 {
                drop(Arc::from_raw(self.ctx));
            }
        }
    }
}

/// Registers a lock-free CoreAudio HAL listener watching `device_id` for unplug / death.
pub(super) fn register_device_alive_listener(
    device_id: u32,
    signal: QueueSignal,
) -> Option<DeviceAliveListener> {
    let address = AudioObjectPropertyAddress::global(K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE);
    let ctx = Arc::into_raw(Arc::new(DeviceAliveListenerCtx { device_id, signal }));
    // SAFETY: Registers `device_alive_listener` with an owned `Arc<DeviceAliveListenerCtx>` raw
    // pointer; reclaimed below on failure or in `DeviceAliveListener::drop`.
    let status = unsafe {
        AudioObjectAddPropertyListener(
            device_id,
            &address,
            device_alive_listener,
            ctx.cast_mut().cast::<c_void>(),
        )
    };
    if status == 0 {
        Some(DeviceAliveListener { device_id, ctx })
    } else {
        // SAFETY: Registration failed so CoreAudio holds no reference to `ctx`.
        unsafe { drop(Arc::from_raw(ctx)) };
        None
    }
}