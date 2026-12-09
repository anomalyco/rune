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
