//! macOS-only CoreAudio HAL (`CoreAudio.framework`) device property queries and default-device
//! change listeners.
//!
//! Kept separate from [`super::coreaudio`] so AudioToolbox `AudioQueue` FFI and shared pool-sizing
//! / hardware-tail helpers compile cleanly on iOS without linking macOS CoreAudio HAL symbols.

#![allow(unsafe_code)]

use super::apple::{QueueSignal, RebindReason};
use super::coreaudio::{
    AUDIO_BUFFER_LIST_BUFFERS_OFFSET, AudioBufferList, CoreAudioOutputTiming,
    audio_buffer_list_total_channels,
};
use std::ffi::c_void;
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
pub(crate) const K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE: u32 = u32::from_be_bytes(*b"livn");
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

fn read_first_output_stream_latency(device: u32) -> u32 {
    let address = AudioObjectPropertyAddress::scoped(
        K_AUDIO_DEVICE_PROPERTY_STREAMS,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
    );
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
        stream_latency_frames: read_first_output_stream_latency(device),
    }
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