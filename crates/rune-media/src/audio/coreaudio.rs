//! Shared CoreAudio `AudioBuffer` / `AudioBufferList` ABI definitions and strict-provenance
//! parsing helpers.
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

/// Shared macOS CoreAudio and AudioToolbox C-ABI types, framework bindings, and property readers
/// used by both audio output (`audio::macos`) and audio input (`audio::input::macos`).
#[cfg(target_os = "macos")]
mod macos_ffi {
    use super::{
        AUDIO_BUFFER_LIST_BUFFERS_OFFSET, AudioBufferList, audio_buffer_list_total_channels,
    };
    use std::ffi::c_void;

    pub(crate) const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
    pub(crate) const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
    pub(crate) const K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT: u32 = u32::from_be_bytes(*b"inpt");
    pub(crate) const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: u32 = u32::from_be_bytes(*b"outp");
    pub(crate) const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
    pub(crate) const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE: u32 =
        u32::from_be_bytes(*b"dIn ");
    pub(crate) const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 =
        u32::from_be_bytes(*b"dOut");
    pub(crate) const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: u32 =
        u32::from_be_bytes(*b"nsrt");
    pub(crate) const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: u32 =
        u32::from_be_bytes(*b"slay");

    pub(crate) const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    pub(crate) const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
    pub(crate) const K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
    pub(crate) const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
    pub(crate) const NUM_AUDIO_QUEUE_BUFFERS: usize = 3;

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

    pub(crate) type AudioQueueInputCallback = unsafe extern "C" fn(
        in_user_data: *mut c_void,
        in_aq: *mut c_void,
        in_buffer: *mut AudioQueueBuffer,
        in_start_time: *const c_void,
        in_num_packets: u32,
        in_packet_descs: *const c_void,
    );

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
        pub(crate) fn AudioQueueNewInput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueInputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *const c_void,
            in_flags: u32,
            out_aq: *mut *mut c_void,
        ) -> i32;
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
        pub(crate) fn AudioQueueStart(in_aq: *mut c_void, in_start_time: *const c_void) -> i32;
        pub(crate) fn AudioQueueStop(in_aq: *mut c_void, in_immediate: u8) -> i32;
        pub(crate) fn AudioQueueReset(in_aq: *mut c_void) -> i32;
        pub(crate) fn AudioQueueDispose(in_aq: *mut c_void, in_immediate: u8) -> i32;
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

    pub(crate) fn read_nominal_sample_rate(device: u32) -> u32 {
        let address =
            AudioObjectPropertyAddress::global(K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE);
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
}

#[cfg(target_os = "macos")]
pub(crate) use macos_ffi::*;
