#![allow(unsafe_code)]

use super::coreaudio::{
    AUDIO_BUFFER_LIST_BUFFERS_OFFSET, AudioBuffer, AudioBufferList, CoreAudioOutputTiming,
    CoreAudioPoolPlan, CoreAudioTail, DEFAULT_HAL_BUFFER_FRAMES, MAX_HAL_BUFFER_FRAMES,
    MAX_HW_TAIL_SECONDS, MAX_QUEUE_BUFFER_FRAMES, MIN_QUEUE_BUFFER_FRAMES,
    NUM_AUDIO_QUEUE_BUFFERS, RESAMPLE_LOOKAHEAD_FRAMES, audio_buffer_list_buffers,
    audio_buffer_list_buffers_mut, audio_buffer_list_byte_len, audio_buffer_list_total_channels,
    compute_hardware_tail_frames, plan_coreaudio_pool, scale_device_frames,
    timing_from_ios_session,
};
use super::machine::frames_to_duration;
use super::{
    AudioBackend, AudioClip, AudioClipPlayer, AudioEvent, AudioOutputError, AudioOutputSpec,
    AudioOutputState, ClockFn, OpenedSink, ReopenFn, SampleFormat, SinkDevice, SinkError,
};
use rune_core::time::Instant;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::offset_of;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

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
    assert_eq!(offset_of!(AudioBufferList, buffers), AUDIO_BUFFER_LIST_BUFFERS_OFFSET);
    assert_eq!(align_of::<AudioBufferList>(), align_of::<AudioBuffer>());
    assert!(align_of::<u64>() >= align_of::<AudioBufferList>());
    assert_eq!(size_of::<FixedBufferList<0>>(), AUDIO_BUFFER_LIST_BUFFERS_OFFSET);
    assert_eq!(Some(size_of::<FixedBufferList<1>>()), audio_buffer_list_byte_len(1));
    assert_eq!(Some(size_of::<FixedBufferList<4>>()), audio_buffer_list_byte_len(4));
    assert_eq!(offset_of!(FixedBufferList<4>, buffers), AUDIO_BUFFER_LIST_BUFFERS_OFFSET);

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
            AudioBuffer { number_channels: 1, data_byte_size: 8, data: ch0.as_mut_ptr().cast() },
            AudioBuffer { number_channels: 2, data_byte_size: 8, data: ch1.as_mut_ptr().cast() },
            AudioBuffer { number_channels: 1, data_byte_size: 8, data: ch2.as_mut_ptr().cast() },
            AudioBuffer { number_channels: 4, data_byte_size: 8, data: ch3.as_mut_ptr().cast() },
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
            AudioBuffer { number_channels: 1, data_byte_size: 8, data: b0.as_mut_ptr().cast() },
            AudioBuffer { number_channels: 1, data_byte_size: 8, data: b1.as_mut_ptr().cast() },
            AudioBuffer { number_channels: 1, data_byte_size: 8, data: b2.as_mut_ptr().cast() },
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

fn timing_for(nominal_sample_rate: u32, buffer_frame_size: u32) -> CoreAudioOutputTiming {
    CoreAudioOutputTiming {
        nominal_sample_rate,
        buffer_frame_size,
        ..CoreAudioOutputTiming::default()
    }
}

#[test]
fn pool_plan_floors_default_10ms_pull_mode_above_512_frame_hal_cycle() {
    let default_hw = CoreAudioOutputTiming {
        nominal_sample_rate: 48_000,
        buffer_frame_size: 512,
        safety_offset_frames: 64,
        device_latency_frames: 128,
        stream_latency_frames: 32,
    };
    let plan = plan_coreaudio_pool(48_000, 10, default_hw);
    assert_eq!(plan.hal_slice_frames, 512);
    assert_eq!(plan.frames_per_buf, 512);
    assert!(plan.frames_per_buf * NUM_AUDIO_QUEUE_BUFFERS >= 3 * 512);
    assert_eq!(plan.start_enqueued_buffers, 2);

    // Unknown HAL buffer frame size (0) falls back conservatively to 512 frames.
    let unknown = plan_coreaudio_pool(48_000, 10, CoreAudioOutputTiming::default());
    assert_eq!(unknown.hal_slice_frames, DEFAULT_HAL_BUFFER_FRAMES as usize);
    assert_eq!(unknown.frames_per_buf, DEFAULT_HAL_BUFFER_FRAMES as usize);
    assert_eq!(unknown.start_enqueued_buffers, 2);

    // Larger HAL slices raise the floor; larger target latency is honored above the floor.
    let large_hal = plan_coreaudio_pool(48_000, 10, timing_for(48_000, 1_024));
    assert_eq!((large_hal.hal_slice_frames, large_hal.frames_per_buf), (1_024, 1_024));
    assert_eq!(plan_coreaudio_pool(48_000, 60, default_hw).frames_per_buf, 960);

    // Clamps protect against tiny or absurd HAL reports.
    assert_eq!(plan_coreaudio_pool(48_000, 1, timing_for(48_000, 16)).frames_per_buf, MIN_QUEUE_BUFFER_FRAMES);
    let huge = plan_coreaudio_pool(48_000, 10, timing_for(48_000, 100_000));
    assert_eq!(huge.hal_slice_frames, MAX_HAL_BUFFER_FRAMES as usize);
    assert!(huge.frames_per_buf <= MAX_QUEUE_BUFFER_FRAMES);
}

#[test]
fn pool_plan_scales_hal_slice_and_adds_lookahead_when_resampling() {
    assert_eq!(scale_device_frames(512, 48_000, 48_000), 512);
    assert_eq!(scale_device_frames(512, 48_000, 0), 512);
    assert_eq!(scale_device_frames(512, 44_100, 48_000), 471);
    assert_eq!(scale_device_frames(512, 96_000, 48_000), 1_024);

    let hw_48k = timing_for(48_000, 512);
    let down = plan_coreaudio_pool(44_100, 10, hw_48k);
    assert_eq!((down.hal_slice_frames, down.frames_per_buf), (471, 471 + RESAMPLE_LOOKAHEAD_FRAMES));

    let up = plan_coreaudio_pool(96_000, 10, hw_48k);
    assert_eq!((up.hal_slice_frames, up.frames_per_buf), (1_024, 1_024 + RESAMPLE_LOOKAHEAD_FRAMES));

    // Matching rates skip the resampler lookahead; extreme upsampling clamps cleanly.
    assert_eq!(plan_coreaudio_pool(48_000, 10, hw_48k).frames_per_buf, 512);
    assert_eq!(
        plan_coreaudio_pool(192_000, 10, timing_for(48_000, MAX_HAL_BUFFER_FRAMES)).frames_per_buf,
        MAX_QUEUE_BUFFER_FRAMES
    );
}

#[test]
fn ios_iphone_48khz_1024_frame_timing_pool_plan_and_tail_prevent_starvation() {
    // Typical iPhone AVAudioSession route: 48 kHz, 1024-frame (21.33 ms) IOBufferDuration, 5 ms outputLatency.
    let timing = timing_from_ios_session(48_000.0, 1_024.0 / 48_000.0, 0.005);
    assert_eq!(
        timing,
        CoreAudioOutputTiming {
            nominal_sample_rate: 48_000,
            buffer_frame_size: 1_024,
            safety_offset_frames: 0,
            device_latency_frames: 240,
            stream_latency_frames: 0,
        }
    );
    assert_eq!(timing_from_ios_session(48_000.0, 0.02133, 0.005).buffer_frame_size, 1_024);

    // Pull mode (10 ms target -> 160 requested frames/buf) and push mode (36 ms -> 576) both floor
    // to the 1024-frame iOS I/O slice so 21.33 ms hardware callbacks never starve.
    let pull_plan = plan_coreaudio_pool(48_000, 10, timing);
    assert_eq!((pull_plan.hal_slice_frames, pull_plan.frames_per_buf, pull_plan.start_enqueued_buffers), (1_024, 1_024, 2));
    assert_eq!(plan_coreaudio_pool(48_000, 36, timing).frames_per_buf, 1_024);

    // Resampled 44.1 kHz stream into a 48 kHz / 1024-frame iOS route scales up with lookahead.
    let resampled = plan_coreaudio_pool(44_100, 10, timing);
    assert_eq!((resampled.hal_slice_frames, resampled.frames_per_buf), (941, 941 + RESAMPLE_LOOKAHEAD_FRAMES));

    // Hardware tail accounts for 2 * 1024 I/O cycles + 240 frames outputLatency (2288 at 48 kHz, 2103 at 44.1 kHz).
    assert_eq!(compute_hardware_tail_frames(48_000, timing), 2_288);
    assert_eq!(compute_hardware_tail_frames(44_100, timing), 2_103);

    // High Bluetooth outputLatency is preserved up to MAX_HW_TAIL_SECONDS; invalid values fall back cleanly.
    let bt = timing_from_ios_session(48_000.0, 1_024.0 / 48_000.0, 0.25);
    assert_eq!(compute_hardware_tail_frames(48_000, bt), 2 * 1_024 + 12_000);
    let huge = timing_from_ios_session(48_000.0, 1_024.0 / 48_000.0, 10.0);
    assert_eq!(compute_hardware_tail_frames(48_000, huge), 48_000 * MAX_HW_TAIL_SECONDS);
    let invalid = timing_from_ios_session(f64::NAN, -0.02, f64::INFINITY);
    assert_eq!(invalid, CoreAudioOutputTiming::default());
    assert_eq!(plan_coreaudio_pool(48_000, 10, invalid).frames_per_buf, DEFAULT_HAL_BUFFER_FRAMES as usize);
}

#[test]
fn hardware_tail_frames_accounts_for_mixer_hal_safety_and_latencies_with_ceiling() {
    let timing = CoreAudioOutputTiming {
        nominal_sample_rate: 48_000,
        buffer_frame_size: 512,
        safety_offset_frames: 64,
        device_latency_frames: 128,
        stream_latency_frames: 32,
    };
    assert_eq!(compute_hardware_tail_frames(48_000, timing), 1_248);
    assert_eq!(
        compute_hardware_tail_frames(48_000, CoreAudioOutputTiming::default()),
        u64::from(DEFAULT_HAL_BUFFER_FRAMES) * 2
    );
    // Resampling scales with `div_ceil`: (1_248 * 44_100) / 48_000 = 1_146.6 -> 1_147.
    assert_eq!(compute_hardware_tail_frames(44_100, timing), 1_147);

    let huge = CoreAudioOutputTiming {
        nominal_sample_rate: 48_000,
        buffer_frame_size: 512,
        safety_offset_frames: 100_000,
        device_latency_frames: 500_000,
        stream_latency_frames: 50_000,
    };
    assert_eq!(compute_hardware_tail_frames(48_000, huge), 48_000 * MAX_HW_TAIL_SECONDS);
}

#[test]
fn coreaudio_tail_decays_smoothly_across_short_clip_steady_drain_and_flush() {
    let t0 = rune_core::time::now();
    let mut tail = CoreAudioTail::new(48_000, 1_200); // 25 ms hardware tail at 48 kHz.
    assert_eq!(tail.in_flight_frames(), 0);
    assert_eq!(tail.tail_remaining_at(t0), 0);
    assert_eq!(tail.latency_frames_at(0, t0), 0);
    assert_eq!(tail.latency_frames_at(120, t0), 120);

    // Short clip (120 frames): enqueued -> callback drains -> hardware tail decays smoothly to 0.
    tail.on_enqueue(120);
    assert_eq!((tail.in_flight_frames(), tail.latency_frames_at(0, t0)), (120, 1_320));
    tail.on_callback_drain(120, t0);
    assert_eq!((tail.in_flight_frames(), tail.tail_remaining_at(t0), tail.latency_frames_at(0, t0)), (0, 1_200, 1_200));
    assert_eq!(tail.tail_remaining_at(t0 + Duration::from_millis(10)), 720);
    assert_eq!(tail.tail_remaining_at(t0 + Duration::from_millis(20)), 240);
    assert_eq!((tail.tail_remaining_at(t0 + Duration::from_millis(25)), tail.latency_frames_at(0, t0 + Duration::from_millis(25))), (0, 0));

    // Failed enqueue rolls back in-flight frames cleanly.
    let t1 = t0 + Duration::from_millis(30);
    tail.on_enqueue(512);
    assert_eq!(tail.in_flight_frames(), 512);
    tail.on_enqueue_failed(512);
    assert_eq!((tail.in_flight_frames(), tail.latency_frames_at(0, t1)), (0, 0));

    // Steady 3-buffer drain: latency decreases monotonically across callbacks and hardware tail.
    tail.on_enqueue(512);
    tail.on_enqueue(512);
    tail.on_enqueue(512);
    let mut prev = tail.latency_frames_at(0, t1);
    assert_eq!(prev, 1_536 + 1_200);
    for step in 0..3u64 {
        let now = t1 + Duration::from_millis(step * 10);
        tail.on_callback_drain(512, now);
        let lat = tail.latency_frames_at(0, now);
        assert!(lat < prev, "callback drain {step} must reduce latency ({lat} < {prev})");
        prev = lat;
    }
    assert_eq!(prev, 1_200);
    for extra_ms in [5u64, 10, 15, 20, 25] {
        let lat = tail.latency_frames_at(0, t1 + Duration::from_millis(20 + extra_ms));
        assert!(lat <= prev, "tail must decay monotonically ({lat} <= {prev})");
        prev = lat;
    }
    assert_eq!(prev, 0);

    // Flush clears both queued frames and active hardware tail anchor immediately.
    let t2 = t1 + Duration::from_millis(60);
    tail.on_enqueue(512);
    tail.on_callback_drain(512, t2);
    assert_eq!(tail.latency_frames_at(0, t2), 1_200);
    tail.reset();
    assert_eq!((tail.in_flight_frames(), tail.tail_remaining_at(t2), tail.latency_frames_at(0, t2)), (0, 0, 0));
}

struct FakeCoreAudioState {
    plan: CoreAudioPoolPlan,
    sample_rate: u32,
    frame_bytes: usize,
    free_buffers: usize,
    enqueued: VecDeque<Vec<u8>>,
    staging: Option<Vec<u8>>,
    started: bool,
    primed: bool,
    tail: CoreAudioTail,
    clock: Arc<Mutex<Instant>>,
    hal_consumed: Vec<f32>,
    hal_underrun_cycles: usize,
    total_enqueued_frames: usize,
    total_written_frames: usize,
    write_cap: Option<usize>,
    inject_error: Option<SinkError>,
    flushed_pending: bool,
    post_flush_latency_polls: usize,
    flushes: usize,
    waker_notified: bool,
}

#[derive(Clone)]
struct FakeCoreAudioHandle(Arc<(Mutex<FakeCoreAudioState>, Condvar)>);

struct FakeCoreAudioQueueSink(Arc<(Mutex<FakeCoreAudioState>, Condvar)>);

fn fake_clock() -> (Arc<Mutex<Instant>>, ClockFn) {
    let clock = Arc::new(Mutex::new(rune_core::time::now()));
    let c = clock.clone();
    let clock_fn: ClockFn = Arc::new(move || *c.lock().unwrap_or_else(PoisonError::into_inner));
    (clock, clock_fn)
}

impl FakeCoreAudioHandle {
    fn new(
        sample_rate: u32,
        target_latency_ms: u64,
        timing: CoreAudioOutputTiming,
        clock: Arc<Mutex<Instant>>,
    ) -> (Self, Box<dyn SinkDevice>) {
        let plan = plan_coreaudio_pool(sample_rate, target_latency_ms, timing);
        let hw_tail = compute_hardware_tail_frames(sample_rate, timing);
        let shared = Arc::new((
            Mutex::new(FakeCoreAudioState {
                plan,
                sample_rate,
                frame_bytes: SampleFormat::F32.bytes_per_sample(),
                free_buffers: NUM_AUDIO_QUEUE_BUFFERS,
                enqueued: VecDeque::new(),
                staging: None,
                started: false,
                primed: false,
                tail: CoreAudioTail::new(sample_rate, hw_tail),
                clock,
                hal_consumed: Vec::new(),
                hal_underrun_cycles: 0,
                total_enqueued_frames: 0,
                total_written_frames: 0,
                write_cap: None,
                inject_error: None,
                flushed_pending: false,
                post_flush_latency_polls: 0,
                flushes: 0,
                waker_notified: false,
            }),
            Condvar::new(),
        ));
        (Self(shared.clone()), Box::new(FakeCoreAudioQueueSink(shared)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeCoreAudioState> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waker(&self) -> rune_core::Waker {
        let shared = self.0.clone();
        Arc::new(move || {
            shared.0.lock().unwrap_or_else(PoisonError::into_inner).waker_notified = true;
            shared.1.notify_all();
        })
    }

    fn set_write_cap(&self, cap: Option<usize>) {
        self.lock().write_cap = cap;
        self.0.1.notify_all();
    }

    fn inject_error(&self, err: SinkError) {
        self.lock().inject_error = Some(err);
        self.0.1.notify_all();
    }

    fn wait_for(&self, what: &str, pred: impl Fn(&FakeCoreAudioState) -> bool) {
        let deadline = rune_core::time::now() + Duration::from_secs(5);
        let mut g = self.lock();
        while !pred(&g) {
            let left = deadline.saturating_duration_since(rune_core::time::now());
            assert!(!left.is_zero(), "timed out waiting for fake CoreAudio queue: {what}");
            g = self.0.1.wait_timeout(g, left.min(Duration::from_millis(10))).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn step_hal_cycle(&self, expect_full_slice: bool, advance_clock: bool) -> usize {
        let mut g = self.lock();
        let (slice_frames, frame_bytes) = (g.plan.hal_slice_frames, g.frame_bytes);
        let now = *g.clock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut pulled = 0usize;
        while pulled < slice_frames {
            let Some(mut front) = g.enqueued.pop_front() else { break };
            let front_frames = front.len() / frame_bytes;
            let take_frames = (slice_frames - pulled).min(front_frames);
            let take_bytes = take_frames * frame_bytes;
            for c in front[..take_bytes].chunks_exact(4) {
                g.hal_consumed.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
            }
            pulled += take_frames;
            if take_bytes < front.len() {
                front.drain(..take_bytes);
                g.enqueued.push_front(front);
            } else {
                g.free_buffers += 1;
                g.tail.on_callback_drain(front_frames as u64, now);
            }
        }
        if expect_full_slice && pulled < slice_frames {
            g.hal_underrun_cycles += 1;
        }
        if advance_clock {
            let dt = frames_to_duration(slice_frames as u64, g.sample_rate);
            *g.clock.lock().unwrap_or_else(PoisonError::into_inner) += dt;
        }
        self.0.1.notify_all();
        pulled
    }
}

impl FakeCoreAudioState {
    fn enqueue_staged(&mut self, buf: Vec<u8>) {
        let frames = buf.len() / self.frame_bytes;
        if frames == 0 {
            self.free_buffers += 1;
            return;
        }
        self.enqueued.push_back(buf);
        self.total_enqueued_frames += frames;
        self.tail.on_enqueue(frames as u64);
    }

    fn prime_and_start(&mut self) {
        if !self.started {
            self.primed = true;
            self.started = true;
        }
    }
}

impl SinkDevice for FakeCoreAudioQueueSink {
    fn backend(&self) -> AudioBackend {
        AudioBackend::CoreAudio
    }

    fn available_frames(&mut self) -> Result<Option<usize>, SinkError> {
        let mut g = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(err) = g.inject_error.take() {
            return Err(err);
        }
        if g.write_cap.is_some_and(|cap| g.total_written_frames >= cap) {
            g = self.0.1.wait_timeout(g, Duration::from_millis(5)).unwrap_or_else(PoisonError::into_inner).0;
            if let Some(err) = g.inject_error.take() {
                return Err(err);
            }
            if g.write_cap.is_some_and(|cap| g.total_written_frames >= cap) {
                return Ok(Some(0));
            }
        }
        let avail = if let Some(staged) = &g.staging {
            g.plan.frames_per_buf.saturating_sub(staged.len() / g.frame_bytes)
        } else {
            if g.free_buffers == 0 {
                g = self.0.1.wait_timeout(g, Duration::from_millis(5)).unwrap_or_else(PoisonError::into_inner).0;
            }
            if g.free_buffers > 0 { g.plan.frames_per_buf } else { 0 }
        };
        let bounded = g.write_cap.map_or(avail, |cap| avail.min(cap.saturating_sub(g.total_written_frames)));
        Ok(Some(bounded))
    }

    fn write(&mut self, pcm: &[u8]) -> Result<usize, SinkError> {
        let mut g = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(err) = g.inject_error.take() {
            return Err(err);
        }
        let mut want = pcm.len() / g.frame_bytes;
        if let Some(cap) = g.write_cap {
            want = want.min(cap.saturating_sub(g.total_written_frames));
        }
        if want == 0 {
            return Ok(0);
        }
        let mut staged = match g.staging.take() {
            Some(buf) => buf,
            None => {
                if g.free_buffers == 0 {
                    g = self.0.1.wait_timeout(g, Duration::from_millis(5)).unwrap_or_else(PoisonError::into_inner).0;
                }
                if g.free_buffers == 0 {
                    return Ok(0);
                }
                g.free_buffers -= 1;
                Vec::with_capacity(g.plan.frames_per_buf * g.frame_bytes)
            }
        };
        let rem = g.plan.frames_per_buf.saturating_sub(staged.len() / g.frame_bytes);
        let to_copy = want.min(rem);
        staged.extend_from_slice(&pcm[..to_copy * g.frame_bytes]);
        g.total_written_frames += to_copy;
        if staged.len() / g.frame_bytes >= g.plan.frames_per_buf {
            g.enqueue_staged(staged);
            if !g.started && g.enqueued.len() >= g.plan.start_enqueued_buffers {
                g.prime_and_start();
            }
        } else {
            g.staging = Some(staged);
        }
        self.0.1.notify_all();
        Ok(to_copy)
    }

    fn flush_pending(&mut self) -> Result<(), SinkError> {
        let mut g = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(err) = g.inject_error.take() {
            return Err(err);
        }
        if let Some(staged) = g.staging.take() {
            g.enqueue_staged(staged);
        }
        if !g.started && g.tail.in_flight_frames() > 0 {
            g.prime_and_start();
        }
        g.flushed_pending = true;
        self.0.1.notify_all();
        Ok(())
    }

    fn latency_frames(&mut self) -> Result<u64, SinkError> {
        let mut g = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        let staged = g.staging.as_ref().map_or(0, |b| b.len() / g.frame_bytes);
        let now = *g.clock.lock().unwrap_or_else(PoisonError::into_inner);
        let lat = g.tail.latency_frames_at(staged, now);
        if g.flushed_pending && g.tail.in_flight_frames() == 0 && staged == 0 {
            g.post_flush_latency_polls += 1;
        }
        self.0.1.notify_all();
        Ok(lat)
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        let mut g = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        if g.staging.take().is_some() {
            g.free_buffers += 1;
        }
        g.free_buffers += g.enqueued.len();
        g.enqueued.clear();
        g.started = false;
        g.flushed_pending = false;
        g.post_flush_latency_polls = 0;
        g.total_enqueued_frames = 0;
        g.total_written_frames = 0;
        g.flushes += 1;
        g.tail.reset();
        self.0.1.notify_all();
        Ok(())
    }

    fn pace(&self) -> Duration {
        Duration::ZERO
    }
}

fn run_hal_cycles(handle: &FakeCoreAudioHandle, cycles: usize, total_frames: usize, advance_last: bool) {
    for cycle in 0..cycles {
        if cycle > 0 {
            handle.wait_for("refill", |g| g.enqueued.len() >= 2 || g.total_enqueued_frames >= total_frames);
        }
        let pulled = handle.step_hal_cycle(true, advance_last || cycle + 1 < cycles);
        assert_eq!(pulled, 512, "HAL cycle {cycle} starved");
    }
}

fn drain_hw_tail_and_assert_ended(
    handle: &FakeCoreAudioHandle,
    clock: &Arc<Mutex<Instant>>,
    player: &AudioClipPlayer,
    hw_tail_frames: u64,
    sample_rate: u32,
    expected_frames: u64,
) {
    let polls_before = {
        let mut g = handle.lock();
        g.waker_notified = false;
        g.post_flush_latency_polls
    };
    handle.wait_for("DrainPoll observes active hardware tail", |g| g.post_flush_latency_polls > polls_before);
    assert_eq!(player.state(), AudioOutputState::Draining);

    let tail_exact = frames_to_duration(hw_tail_frames, sample_rate);
    let tail_budget = tail_exact + Duration::from_millis(20);
    let wall_start = rune_core::time::now();
    let mut virtual_elapsed = Duration::ZERO;
    while virtual_elapsed < tail_exact {
        let step = Duration::from_millis(10);
        virtual_elapsed += step;
        let prev_polls = handle.lock().post_flush_latency_polls;
        *clock.lock().unwrap_or_else(PoisonError::into_inner) += step;
        handle.wait_for("DrainPoll observes stepped clock", |g| g.post_flush_latency_polls > prev_polls || g.waker_notified);
    }
    handle.wait_for("Ended waker after hardware tail reached zero", |g| g.waker_notified);
    assert_eq!(player.state(), AudioOutputState::Ended);
    assert!(virtual_elapsed <= tail_budget && virtual_elapsed < Duration::from_secs(1));
    assert!(rune_core::time::now().saturating_duration_since(wall_start) < Duration::from_secs(1));
    let events = player.take_events();
    assert!(events.contains(&AudioEvent::Ended), "expected Ended, got {events:?}");
    assert!(!events.contains(&AudioEvent::Underrun), "unexpected Underrun: {events:?}");
    assert_eq!(player.frame_position(), expected_frames);
}

#[test]
fn simulated_512_frame_hal_cycles_play_default_clip_player_without_underrun_or_tail_clip() {
    let timing = CoreAudioOutputTiming {
        nominal_sample_rate: 48_000,
        buffer_frame_size: 512,
        safety_offset_frames: 64,
        device_latency_frames: 128,
        stream_latency_frames: 32,
    };
    let hw_tail = compute_hardware_tail_frames(48_000, timing);

    // Case 1: Steady 40 x 512-frame ramp clip at default 10 ms pull latency.
    let total_frames = 40 * 512usize;
    let ramp: Vec<f32> = (0..total_frames).map(|i| (i as f32) / (total_frames as f32)).collect();
    let (clock, clock_fn) = fake_clock();
    let (handle, dev) = FakeCoreAudioHandle::new(48_000, 10, timing, clock.clone());
    let clip = AudioClip::from_pcm_f32(48_000, 1, ramp.clone()).unwrap();
    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1).waker(handle.waker());
    let player = AudioClipPlayer::from_device(clip, spec, dev, clock_fn).unwrap();
    player.play();

    handle.wait_for("initial 2-buffer prime and start", |g| {
        g.started && g.primed && g.enqueued.len() >= g.plan.start_enqueued_buffers
    });
    run_hal_cycles(&handle, 40, total_frames, false);
    assert_eq!(handle.lock().hal_underrun_cycles, 0);
    assert_eq!(handle.lock().hal_consumed, ramp);
    drain_hw_tail_and_assert_ended(&handle, &clock, &player, hw_tail, 48_000, total_frames as u64);

    // Case 2: Short 120-frame clip (< 512-frame HAL buffer) with tight 2 ms target latency.
    let short_ramp: Vec<f32> = (0..120).map(|i| (i as f32) / 120.0).collect();
    let (short_clock, short_clock_fn) = fake_clock();
    let (short_handle, short_dev) = FakeCoreAudioHandle::new(48_000, 2, timing, short_clock.clone());
    let short_clip = AudioClip::from_pcm_f32(48_000, 1, short_ramp.clone()).unwrap();
    let short_spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1)
        .target_latency(Duration::from_millis(2))
        .waker(short_handle.waker());
    let short_player =
        AudioClipPlayer::from_device(short_clip, short_spec, short_dev, short_clock_fn).unwrap();
    short_player.play();

    short_handle.wait_for("flush_pending starts 120-frame staged clip", |g| {
        g.started && g.primed && g.total_enqueued_frames == 120
    });
    assert_eq!(short_handle.step_hal_cycle(false, false), 120);
    assert_eq!(short_handle.lock().hal_consumed, short_ramp);
    drain_hw_tail_and_assert_ended(&short_handle, &short_clock, &short_player, hw_tail, 48_000, 120);
}

#[test]
fn pre_start_pause_and_rebind_replay_all_staged_frames() {
    let timing = CoreAudioOutputTiming {
        nominal_sample_rate: 48_000,
        buffer_frame_size: 512,
        safety_offset_frames: 64,
        ..CoreAudioOutputTiming::default()
    };
    let total_frames = 4 * 512usize;
    let ramp: Vec<f32> = (0..total_frames).map(|i| (i as f32) / (total_frames as f32)).collect();
    let clip = AudioClip::from_pcm_f32(48_000, 1, ramp.clone()).unwrap();
    let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1);
    let (clock, clock_fn) = fake_clock();

    // Pause after 640 frames staged/enqueued (< start_enqueued_buffers = 2).
    let (handle, dev) = FakeCoreAudioHandle::new(48_000, 10, timing, clock.clone());
    handle.set_write_cap(Some(640));
    let player = AudioClipPlayer::from_device(clip.clone(), spec.clone(), dev, clock_fn.clone()).unwrap();
    player.play();
    handle.wait_for("640 pre-start frames", |g| g.total_written_frames == 640 && !g.started);
    *clock.lock().unwrap_or_else(PoisonError::into_inner) += Duration::from_millis(100);
    assert_eq!(player.position().heard_frames(), 0);
    player.pause();
    handle.wait_for("pause flush", |g| g.flushes >= 1);
    assert_eq!(player.position().heard_frames(), 0);
    handle.set_write_cap(None);
    player.play();
    handle.wait_for("resumed start", |g| g.started);
    run_hal_cycles(&handle, 4, total_frames, true);
    assert_eq!(handle.lock().hal_consumed, ramp);

    // Default-device rebind before start also replays every frame from 0.
    let (h1, d1) = FakeCoreAudioHandle::new(48_000, 10, timing, clock.clone());
    let (h2, d2) = FakeCoreAudioHandle::new(48_000, 10, timing, clock.clone());
    h1.set_write_cap(Some(640));
    let d2_slot = Arc::new(Mutex::new(Some(d2)));
    let reopen: ReopenFn = Arc::new(move |_| {
        let device = d2_slot.lock().unwrap().take().ok_or_else(|| AudioOutputError::OpenFailed("no device".into()))?;
        Ok(OpenedSink { device, sample_rate: 48_000, channels: 1 })
    });
    let rebind_player = AudioClipPlayer::from_device_with_reopen(clip, spec, d1, reopen, clock_fn).unwrap();
    rebind_player.play();
    h1.wait_for("640 pre-rebind frames", |g| g.total_written_frames == 640 && !g.started);
    *clock.lock().unwrap_or_else(PoisonError::into_inner) += Duration::from_millis(100);
    assert_eq!(rebind_player.position().heard_frames(), 0);
    h1.inject_error(SinkError::Rebind("default device changed".into()));
    h2.wait_for("rebound start", |g| g.started);
    run_hal_cycles(&h2, 4, total_frames, true);
    assert_eq!(h2.lock().hal_consumed, ramp);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_live_clip_player_default_pull_mode_drains_cleanly() {
    use super::coreaudio::{K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE, default_device_id};
    if default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE).is_none() {
        return;
    }
    for frame_count in [4_800usize, 120usize] {
        let samples: Vec<f32> = (0..frame_count).map(|i| ((i as f32) / (frame_count as f32)) * 0.25).collect();
        let clip = AudioClip::from_pcm_f32(48_000, 1, samples).unwrap();
        let woke = Arc::new((Mutex::new(false), Condvar::new()));
        let woke_cb = woke.clone();
        let waker: rune_core::Waker = Arc::new(move || {
            *woke_cb.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
            woke_cb.1.notify_all();
        });
        let spec = AudioOutputSpec::new(SampleFormat::F32, 48_000, 1).muted(true).waker(waker);
        let player = AudioClipPlayer::open_with_spec(clip, spec).unwrap();
        if player.backend() != AudioBackend::CoreAudio {
            return;
        }
        let started = rune_core::time::now();
        let budget = Duration::from_millis(1_500);
        player.play();
        while player.state() != AudioOutputState::Ended {
            let elapsed = rune_core::time::now().saturating_duration_since(started);
            assert!(elapsed < budget, "{frame_count}-frame clip did not drain within {budget:?} (state={:?})", player.state());
            let mut g = woke.0.lock().unwrap_or_else(PoisonError::into_inner);
            if !*g {
                g = woke.1.wait_timeout(g, budget.saturating_sub(elapsed).min(Duration::from_millis(20))).unwrap_or_else(PoisonError::into_inner).0;
            }
            *g = false;
        }
        assert!(rune_core::time::now().saturating_duration_since(started) < budget);
        let events = player.take_events();
        assert!(events.contains(&AudioEvent::Ended), "expected Ended, got {events:?}");
        assert!(!events.contains(&AudioEvent::Underrun), "unexpected Underrun: {events:?}");
        assert_eq!(player.frame_position(), frame_count as u64);
    }
}
