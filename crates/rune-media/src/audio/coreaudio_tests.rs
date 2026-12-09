#![allow(unsafe_code)]

use super::coreaudio::{
    AUDIO_BUFFER_LIST_BUFFERS_OFFSET, AudioBuffer, AudioBufferList, audio_buffer_list_buffers,
    audio_buffer_list_buffers_mut, audio_buffer_list_byte_len, audio_buffer_list_total_channels,
};
use std::ffi::c_void;
use std::mem::offset_of;
use std::ptr;

#[repr(C)]
struct FixedBufferList<const N: usize> {
    number_buffers: u32,
    buffers: [AudioBuffer; N],
}

fn encode_u64_storage(declared_count: u32, entries: &[(u32, u32)]) -> (Vec<u64>, usize) {
    let byte_len = AUDIO_BUFFER_LIST_BUFFERS_OFFSET + entries.len() * size_of::<AudioBuffer>();
    let mut storage = vec![0u64; byte_len.div_ceil(size_of::<u64>())];
    let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut storage);
    bytes[..size_of::<u32>()].copy_from_slice(&declared_count.to_ne_bytes());
    for (idx, &(channels, data_byte_size)) in entries.iter().enumerate() {
        let base = AUDIO_BUFFER_LIST_BUFFERS_OFFSET + idx * size_of::<AudioBuffer>();
        let ch_off = base + offset_of!(AudioBuffer, number_channels);
        let sz_off = base + offset_of!(AudioBuffer, data_byte_size);
        bytes[ch_off..ch_off + size_of::<u32>()].copy_from_slice(&channels.to_ne_bytes());
        bytes[sz_off..sz_off + size_of::<u32>()].copy_from_slice(&data_byte_size.to_ne_bytes());
    }
    (storage, byte_len)
}

#[test]
fn layout_invariants_match_coreaudio_c_abi() {
    assert_eq!(offset_of!(AudioBufferList, number_buffers), 0);
    assert_eq!(
        offset_of!(AudioBufferList, buffers),
        AUDIO_BUFFER_LIST_BUFFERS_OFFSET
    );
    assert_eq!(align_of::<AudioBufferList>(), align_of::<AudioBuffer>());
    assert!(align_of::<u64>() >= align_of::<AudioBufferList>());
    assert_eq!(
        size_of::<FixedBufferList<0>>(),
        AUDIO_BUFFER_LIST_BUFFERS_OFFSET
    );
    assert_eq!(
        Some(size_of::<FixedBufferList<1>>()),
        audio_buffer_list_byte_len(1)
    );
    assert_eq!(
        Some(size_of::<FixedBufferList<4>>()),
        audio_buffer_list_byte_len(4)
    );
    assert_eq!(
        offset_of!(FixedBufferList<4>, buffers),
        AUDIO_BUFFER_LIST_BUFFERS_OFFSET
    );

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(AUDIO_BUFFER_LIST_BUFFERS_OFFSET, 8);
        assert_eq!(size_of::<AudioBuffer>(), 16);
        assert_eq!(size_of::<AudioBufferList>(), 24);
    }
}

#[test]
fn zero_buffer_header_only_allocation_is_empty_and_sound() {
    // Exact header-only allocation: strictly smaller than `size_of::<AudioBufferList>()`, and on
    // 64-bit targets `FixedBufferList<0>` leaves its 4-byte trailing padding uninitialized.
    let mut header = Box::new(FixedBufferList::<0> {
        number_buffers: 0,
        buffers: [],
    });
    assert!(size_of::<FixedBufferList<0>>() < size_of::<AudioBufferList>());

    let raw_const = ptr::from_ref(&*header).cast::<AudioBufferList>();
    // SAFETY: `header` is an aligned `FixedBufferList<0>` allocation with initialized `number_buffers`.
    let parsed = unsafe { audio_buffer_list_buffers(raw_const, size_of::<FixedBufferList<0>>()) };
    assert!(parsed.is_some_and(<[AudioBuffer]>::is_empty));

    // SAFETY: Same valid header-only allocation as above.
    let total =
        unsafe { audio_buffer_list_total_channels(raw_const, size_of::<FixedBufferList<0>>()) };
    assert_eq!(total, 0);

    let raw_mut = ptr::from_mut(&mut *header).cast::<AudioBufferList>();
    // SAFETY: `header` is exclusively owned, aligned, and has initialized `number_buffers == 0`.
    let parsed_mut = unsafe { audio_buffer_list_buffers_mut(raw_mut) };
    assert!(parsed_mut.is_some_and(|b| b.is_empty()));

    // Also mirror the `Vec<u64>` property-read buffer with exact 8-byte (64-bit) allocation.
    let (storage, byte_len) = encode_u64_storage(0, &[]);
    // SAFETY: `storage` is aligned and zero-initialized for `byte_len` bytes.
    let from_u64 = unsafe { audio_buffer_list_buffers(storage.as_ptr().cast(), byte_len) };
    assert!(from_u64.is_some_and(<[AudioBuffer]>::is_empty));
}

#[test]
fn single_buffer_list_parses_exact_and_with_trailing_bytes() {
    let mut samples = [0.25_f32, -0.5_f32];
    let data_ptr = samples.as_mut_ptr().cast::<c_void>();
    let list = FixedBufferList {
        number_buffers: 1,
        buffers: [AudioBuffer {
            number_channels: 2,
            data_byte_size: size_of_val(&samples) as u32,
            data: data_ptr,
        }],
    };
    let raw = ptr::from_ref(&list).cast::<AudioBufferList>();
    // SAFETY: `list` is an aligned, fully initialized 1-buffer `AudioBufferList`.
    let parsed = unsafe { audio_buffer_list_buffers(raw, size_of_val(&list)) }.unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].number_channels, 2);
    assert_eq!(parsed[0].data_byte_size, 8);
    assert_eq!(parsed[0].data, data_ptr);

    // Extra trailing capacity beyond `required_bytes` is allowed and ignored.
    let (mut storage, byte_len) = encode_u64_storage(1, &[(6, 48)]);
    storage.push(0xDEAD_BEEF_CAFE_BABE);
    let extended_len = byte_len + size_of::<u64>();
    // SAFETY: `storage` holds at least `extended_len` initialized, aligned bytes.
    let parsed_ext =
        unsafe { audio_buffer_list_buffers(storage.as_ptr().cast(), extended_len) }.unwrap();
    assert_eq!(parsed_ext.len(), 1);
    assert_eq!(parsed_ext[0].number_channels, 6);
    assert_eq!(parsed_ext[0].data_byte_size, 48);
    // SAFETY: Same valid `storage` buffer.
    let total_ext =
        unsafe { audio_buffer_list_total_channels(storage.as_ptr().cast(), extended_len) };
    assert_eq!(total_ext, 6);
}

#[test]
fn multi_buffer_list_preserves_full_allocation_provenance() {
    let mut ch0 = [1.0_f32, 2.0];
    let mut ch1 = [3.0_f32, 4.0];
    let mut ch2 = [5.0_f32, 6.0];
    let mut ch3 = [7.0_f32, 8.0];
    let list = FixedBufferList {
        number_buffers: 4,
        buffers: [
            AudioBuffer {
                number_channels: 1,
                data_byte_size: 8,
                data: ch0.as_mut_ptr().cast(),
            },
            AudioBuffer {
                number_channels: 2,
                data_byte_size: 8,
                data: ch1.as_mut_ptr().cast(),
            },
            AudioBuffer {
                number_channels: 1,
                data_byte_size: 8,
                data: ch2.as_mut_ptr().cast(),
            },
            AudioBuffer {
                number_channels: 4,
                data_byte_size: 8,
                data: ch3.as_mut_ptr().cast(),
            },
        ],
    };
    let raw = ptr::from_ref(&list).cast::<AudioBufferList>();
    // SAFETY: `list` is an aligned, fully initialized 4-buffer allocation.
    let parsed = unsafe { audio_buffer_list_buffers(raw, size_of_val(&list)) }.unwrap();
    let channels: Vec<u32> = parsed.iter().map(|b| b.number_channels).collect();
    assert_eq!(channels, vec![1, 2, 1, 4]);
    // Verify provenance of trailing `data` pointers beyond the 1-element header array.
    // SAFETY: `parsed[3].data` points to `ch3` (two initialized `f32` values).
    let last_sample = unsafe { parsed[3].data.cast::<f32>().add(1).read() };
    assert_eq!(last_sample, 8.0);

    // SAFETY: Same valid 4-buffer allocation.
    let total = unsafe { audio_buffer_list_total_channels(raw, size_of_val(&list)) };
    assert_eq!(total, 8);

    let (storage, byte_len) = encode_u64_storage(3, &[(2, 16), (2, 16), (2, 16)]);
    // SAFETY: `storage` is aligned and fully initialized for `byte_len` bytes.
    let total_u64 = unsafe { audio_buffer_list_total_channels(storage.as_ptr().cast(), byte_len) };
    assert_eq!(total_u64, 6);
}

#[test]
fn multi_buffer_list_mut_preserves_provenance_for_trailing_entries() {
    let mut b0 = [1.0_f32; 2];
    let mut b1 = [2.0_f32; 2];
    let mut b2 = [3.0_f32; 2];
    let mut list = FixedBufferList {
        number_buffers: 3,
        buffers: [
            AudioBuffer {
                number_channels: 1,
                data_byte_size: 8,
                data: b0.as_mut_ptr().cast(),
            },
            AudioBuffer {
                number_channels: 1,
                data_byte_size: 8,
                data: b1.as_mut_ptr().cast(),
            },
            AudioBuffer {
                number_channels: 1,
                data_byte_size: 8,
                data: b2.as_mut_ptr().cast(),
            },
        ],
    };

    let raw = ptr::from_mut(&mut list).cast::<AudioBufferList>();
    // SAFETY: `list` is exclusively owned, aligned, and holds 3 initialized `AudioBuffer` entries.
    let buffers = unsafe { audio_buffer_list_buffers_mut(raw) }.unwrap();
    assert_eq!(buffers.len(), 3);
    for (idx, entry) in buffers.iter_mut().enumerate() {
        entry.data_byte_size = ((idx + 1) * 4) as u32;
        // SAFETY: Each `entry.data` points exclusively to its 2-element `f32` array above.
        unsafe { ptr::write_bytes(entry.data.cast::<u8>(), 0, 8) };
    }

    assert_eq!(list.buffers[0].data_byte_size, 4);
    assert_eq!(list.buffers[1].data_byte_size, 8);
    assert_eq!(list.buffers[2].data_byte_size, 12);
    assert_eq!(b0, [0.0; 2]);
    assert_eq!(b1, [0.0; 2]);
    assert_eq!(b2, [0.0; 2]);
}

#[test]
fn truncated_headers_are_rejected() {
    let storage = [0u64; 1];
    let raw = storage.as_ptr().cast::<AudioBufferList>();
    for short_len in 0..AUDIO_BUFFER_LIST_BUFFERS_OFFSET {
        // SAFETY: `raw` is aligned and readable for `short_len < AUDIO_BUFFER_LIST_BUFFERS_OFFSET`.
        let parsed = unsafe { audio_buffer_list_buffers(raw, short_len) };
        assert!(
            parsed.is_none(),
            "byte_len={short_len} must be rejected as truncated header"
        );
        // SAFETY: Same buffer and short length.
        let total = unsafe { audio_buffer_list_total_channels(raw, short_len) };
        assert_eq!(total, 0);
    }
}

#[test]
fn short_byte_buffers_for_declared_count_are_rejected() {
    // Declares 1 buffer; test every byte length shorter than header + 1 * size_of::<AudioBuffer>().
    let (storage_one, full_one) = encode_u64_storage(1, &[(2, 16)]);
    let raw_one = storage_one.as_ptr().cast::<AudioBufferList>();
    for short_len in AUDIO_BUFFER_LIST_BUFFERS_OFFSET..full_one {
        // SAFETY: `storage_one` holds `full_one > short_len` aligned, initialized bytes.
        let parsed = unsafe { audio_buffer_list_buffers(raw_one, short_len) };
        assert!(
            parsed.is_none(),
            "declared 1 buffer with byte_len={short_len} (need {full_one}) must return None"
        );
        // SAFETY: Same buffer and short length.
        let total = unsafe { audio_buffer_list_total_channels(raw_one, short_len) };
        assert_eq!(total, 0);
    }

    // Declares 2 buffers inside storage sized for only 1 (or 1 byte short of 2).
    let (storage_two, full_two) = encode_u64_storage(2, &[(2, 16), (2, 16)]);
    let raw_two = storage_two.as_ptr().cast::<AudioBufferList>();
    for short_len in [full_one, full_two - 1] {
        // SAFETY: `storage_two` holds `full_two > short_len` aligned, initialized bytes.
        let parsed = unsafe { audio_buffer_list_buffers(raw_two, short_len) };
        assert!(parsed.is_none());
        // SAFETY: Same buffer and short length.
        let total = unsafe { audio_buffer_list_total_channels(raw_two, short_len) };
        assert_eq!(total, 0);
    }
}

#[test]
fn number_buffers_overflow_is_rejected() {
    let elem = size_of::<AudioBuffer>();
    let max_fit_isize = (isize::MAX as usize - AUDIO_BUFFER_LIST_BUFFERS_OFFSET) / elem;
    assert!(audio_buffer_list_byte_len(max_fit_isize).is_some());
    assert!(audio_buffer_list_byte_len(max_fit_isize + 1).is_none());
    assert!(audio_buffer_list_byte_len(usize::MAX / elem).is_none());
    assert!(audio_buffer_list_byte_len(usize::MAX / elem + 1).is_none());
    assert!(audio_buffer_list_byte_len(usize::MAX).is_none());

    for bogus_count in [u32::MAX, u32::MAX - 1, 0x8000_0000, 0x1000_0001] {
        let (storage, byte_len) = encode_u64_storage(bogus_count, &[(2, 16)]);
        let raw = storage.as_ptr().cast::<AudioBufferList>();
        // SAFETY: `storage` is aligned and initialized for `byte_len` bytes.
        let parsed = unsafe { audio_buffer_list_buffers(raw, byte_len) };
        assert!(
            parsed.is_none(),
            "bogus mNumberBuffers={bogus_count:#x} must be rejected"
        );
        // SAFETY: Same valid `storage` buffer.
        let total = unsafe { audio_buffer_list_total_channels(raw, byte_len) };
        assert_eq!(total, 0);
    }

    #[cfg(target_pointer_width = "32")]
    {
        let (mut storage, _) = encode_u64_storage(u32::MAX, &[]);
        // SAFETY: `storage` is aligned and `number_buffers` is initialized; `audio_buffer_list_byte_len`
        // rejects `u32::MAX` before forming any slice.
        let parsed = unsafe { audio_buffer_list_buffers_mut(storage.as_mut_ptr().cast()) };
        assert!(parsed.is_none());
    }
}

#[test]
fn null_and_unaligned_pointers_are_rejected() {
    for len in [
        0,
        AUDIO_BUFFER_LIST_BUFFERS_OFFSET,
        size_of::<AudioBufferList>(),
    ] {
        // SAFETY: Null pointers are explicitly handled and return `None`.
        let parsed = unsafe { audio_buffer_list_buffers(ptr::null(), len) };
        assert!(parsed.is_none());
        // SAFETY: Null pointers are explicitly handled and return `0`.
        let total = unsafe { audio_buffer_list_total_channels(ptr::null(), len) };
        assert_eq!(total, 0);
    }
    // SAFETY: Null pointers are explicitly handled and return `None`.
    let parsed_mut = unsafe { audio_buffer_list_buffers_mut(ptr::null_mut()) };
    assert!(parsed_mut.is_none());

    // Place a valid 1-buffer payload at every misaligned byte offset `1..align_of::<AudioBufferList>()`.
    let align = align_of::<AudioBufferList>();
    let payload_len = audio_buffer_list_byte_len(1).unwrap();
    let (valid_words, _) = encode_u64_storage(1, &[(2, 16)]);
    let valid_bytes: &[u8] = bytemuck::cast_slice(&valid_words);

    let mut backing = vec![0u64; (payload_len + align).div_ceil(size_of::<u64>())];
    for offset in 1..align {
        let raw_bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut backing);
        raw_bytes[offset..offset + payload_len].copy_from_slice(&valid_bytes[..payload_len]);
        let misaligned_const = raw_bytes[offset..].as_ptr().cast::<AudioBufferList>();
        assert!(!misaligned_const.is_aligned());
        // SAFETY: Misaligned pointers are explicitly rejected before any read occurs.
        let parsed = unsafe { audio_buffer_list_buffers(misaligned_const, payload_len) };
        assert!(parsed.is_none());
        // SAFETY: Misaligned pointers are explicitly rejected before any read occurs.
        let total = unsafe { audio_buffer_list_total_channels(misaligned_const, payload_len) };
        assert_eq!(total, 0);

        let misaligned_mut = raw_bytes[offset..].as_mut_ptr().cast::<AudioBufferList>();
        // SAFETY: Misaligned pointers are explicitly rejected before any read occurs.
        let parsed_mut = unsafe { audio_buffer_list_buffers_mut(misaligned_mut) };
        assert!(parsed_mut.is_none());
    }
}

#[test]
fn total_channels_saturates_to_u16_max_without_u32_overflow() {
    for (entries, expected) in [
        (&[(0, 0), (0, 0), (0, 0)][..], 0_u16),
        (&[(u32::from(u16::MAX), 0)][..], u16::MAX),
        (&[(50_000, 0), (50_000, 0)][..], u16::MAX),
        (&[(u32::MAX, 0), (2, 0)][..], u16::MAX),
    ] {
        let (storage, byte_len) = encode_u64_storage(entries.len() as u32, entries);
        // SAFETY: `storage` is aligned and initialized for `byte_len` bytes.
        let total = unsafe { audio_buffer_list_total_channels(storage.as_ptr().cast(), byte_len) };
        assert_eq!(total, expected, "entries={entries:?}");
    }
}
