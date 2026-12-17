#![allow(unsafe_code)]

use super::wasapi::{
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_ENDPOINT_CREATE_FAILED,
    AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, BufferLayout, E_NOTFOUND,
    F32_BITS_PER_SAMPLE, F32_BYTES_PER_SAMPLE, WAVE_FORMAT_IEEE_FLOAT, WasapiBufferError,
    WasapiErrorKind, WasapiSampleFormat, checked_buffer_bytes, checked_f32_buffer_layout,
    classify_wasapi_hresult, is_wasapi_rebind_hresult, write_wasapi_bytes, write_wasapi_f32_buffer,
};
use std::mem::MaybeUninit;
use std::ptr;

fn samples_to_ne_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_ne_bytes()).collect()
}

fn read_initialized_bytes(slice: &[MaybeUninit<u8>]) -> Vec<u8> {
    slice
        .iter()
        .map(|b| {
            // SAFETY: Test callers pass only the exact slice written by a successful helper call.
            unsafe { b.assume_init() }
        })
        .collect()
}

#[test]
fn ieee_float_constructor_validates_channel_bounds() {
    assert_eq!(WasapiSampleFormat::ieee_float(0), Err(WasapiBufferError::FormatMismatch));

    let mono = WasapiSampleFormat::ieee_float(1).unwrap();
    assert_eq!(mono.format_tag, WAVE_FORMAT_IEEE_FLOAT);
    assert_eq!(mono.channels, 1);
    assert_eq!(mono.bits_per_sample, F32_BITS_PER_SAMPLE);
    assert_eq!(mono.block_align, 4);
    assert_eq!(mono.validate_ieee_float(), Ok(1));

    let surround = WasapiSampleFormat::ieee_float(8).unwrap();
    assert_eq!(surround.block_align, 32);
    assert_eq!(surround.validate_ieee_float(), Ok(8));

    let max_channels = u16::MAX / F32_BYTES_PER_SAMPLE as u16;
    assert_eq!(max_channels, 16_383);
    assert_eq!(WasapiSampleFormat::ieee_float(max_channels).unwrap().block_align, max_channels * 4);
    assert_eq!(
        WasapiSampleFormat::ieee_float(max_channels + 1),
        Err(WasapiBufferError::FormatMismatch)
    );
}

#[test]
fn zero_frames_rejected_without_touching_destination() {
    let stereo = WasapiSampleFormat::ieee_float(2).unwrap();
    let mut canary = [0xA5u8; 16];

    // SAFETY: `frames == 0` is rejected before dereferencing `dst`.
    let res = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), 0, stereo, &[]) };
    assert_eq!(res, Err(WasapiBufferError::ZeroFrames));
    assert_eq!(canary, [0xA5u8; 16]);

    // SAFETY: `frames == 0` is rejected before dereferencing null `dst`.
    let null_res = unsafe { write_wasapi_f32_buffer(ptr::null_mut(), 0, stereo, &[]) };
    assert_eq!(null_res, Err(WasapiBufferError::ZeroFrames));

    // SAFETY: `frames == 0` is rejected before dereferencing `dst`.
    let bytes_res = unsafe { write_wasapi_bytes(canary.as_mut_ptr(), 0, 8, &[]) };
    assert_eq!(bytes_res, Err(WasapiBufferError::ZeroFrames));
    assert_eq!(canary, [0xA5u8; 16]);

    assert_eq!(checked_f32_buffer_layout(0, 2), Err(WasapiBufferError::ZeroFrames));
    assert_eq!(checked_buffer_bytes(0, 4), Err(WasapiBufferError::ZeroFrames));
}

#[test]
fn null_pointer_rejected_for_non_empty_write() {
    let stereo = WasapiSampleFormat::ieee_float(2).unwrap();
    let src = [0.25_f32, -0.75_f32];

    // SAFETY: Helper checks `dst.is_null()` before any write.
    let res = unsafe { write_wasapi_f32_buffer(ptr::null_mut(), 1, stereo, &src) };
    assert_eq!(res, Err(WasapiBufferError::NullPointer));

    let raw = samples_to_ne_bytes(&src);
    // SAFETY: Helper checks `dst.is_null()` before any write.
    let bytes_res = unsafe { write_wasapi_bytes(ptr::null_mut(), 1, 8, &raw) };
    assert_eq!(bytes_res, Err(WasapiBufferError::NullPointer));
}

#[test]
fn overflow_and_isize_max_bounds_are_rejected() {
    let stereo = WasapiSampleFormat::ieee_float(2).unwrap();
    let mono = WasapiSampleFormat::ieee_float(1).unwrap();
    let mut canary = [0x5Au8; 16];

    // `frames * channels` overflows `usize`.
    let frames_mul_overflow = usize::MAX / 2 + 1;
    assert_eq!(
        checked_f32_buffer_layout(frames_mul_overflow, 2),
        Err(WasapiBufferError::LengthOverflow)
    );
    // SAFETY: Overflowing extent is rejected before dereferencing `dst`.
    let res = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), frames_mul_overflow, stereo, &[]) };
    assert_eq!(res, Err(WasapiBufferError::LengthOverflow));

    // SAFETY: Overflowing extent is rejected before dereferencing `dst`.
    let res = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), usize::MAX, stereo, &[]) };
    assert_eq!(res, Err(WasapiBufferError::LengthOverflow));

    // `frames * channels` fits in `usize`, but `samples * 4` overflows `usize`.
    let bytes_mul_overflow = usize::MAX / F32_BYTES_PER_SAMPLE + 1;
    assert_eq!(
        checked_f32_buffer_layout(bytes_mul_overflow, 1),
        Err(WasapiBufferError::LengthOverflow)
    );
    // SAFETY: Overflowing extent is rejected before dereferencing `dst`.
    let res = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), bytes_mul_overflow, mono, &[]) };
    assert_eq!(res, Err(WasapiBufferError::LengthOverflow));

    // `samples * 4` fits in `usize`, right at and just above `isize::MAX`.
    let max_f32_samples = isize::MAX as usize / F32_BYTES_PER_SAMPLE;
    assert_eq!(
        checked_f32_buffer_layout(max_f32_samples, 1),
        Ok(BufferLayout {
            samples: max_f32_samples,
            byte_len: max_f32_samples * F32_BYTES_PER_SAMPLE,
        })
    );
    assert_eq!(
        checked_f32_buffer_layout(max_f32_samples + 1, 1),
        Err(WasapiBufferError::LengthOverflow)
    );
    // SAFETY: Over-`isize::MAX` extent is rejected before dereferencing `dst`.
    let res = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), max_f32_samples + 1, mono, &[]) };
    assert_eq!(res, Err(WasapiBufferError::LengthOverflow));

    // Generic byte-stride bounds.
    assert_eq!(checked_buffer_bytes(isize::MAX as usize, 1), Ok(isize::MAX as usize));
    assert_eq!(
        checked_buffer_bytes(isize::MAX as usize + 1, 1),
        Err(WasapiBufferError::LengthOverflow)
    );
    assert_eq!(checked_buffer_bytes(usize::MAX, 4), Err(WasapiBufferError::LengthOverflow));
    // SAFETY: Overflowing extent is rejected before dereferencing `dst`.
    let res = unsafe { write_wasapi_bytes(canary.as_mut_ptr(), usize::MAX, 4, &[]) };
    assert_eq!(res, Err(WasapiBufferError::LengthOverflow));

    assert_eq!(canary, [0x5Au8; 16]);
}

#[test]
fn format_mismatch_rejected_without_touching_destination() {
    let mut canary = [0xC3u8; 32];
    let src = [0.5_f32, -0.5_f32];
    let bad_formats = [
        // Wrong format tag (WAVE_FORMAT_PCM instead of WAVE_FORMAT_IEEE_FLOAT).
        WasapiSampleFormat { format_tag: 1, channels: 2, bits_per_sample: 32, block_align: 8 },
        // WAVE_FORMAT_EXTENSIBLE without matching plain IEEE float tag.
        WasapiSampleFormat { format_tag: 0xFFFE, channels: 2, bits_per_sample: 32, block_align: 8 },
        // Zero channels.
        WasapiSampleFormat { format_tag: 3, channels: 0, bits_per_sample: 32, block_align: 0 },
        // Wrong bit depth (16-bit instead of 32-bit).
        WasapiSampleFormat { format_tag: 3, channels: 2, bits_per_sample: 16, block_align: 8 },
        // Wrong bit depth (64-bit float).
        WasapiSampleFormat { format_tag: 3, channels: 2, bits_per_sample: 64, block_align: 8 },
        // Mismatched block alignment (too small / too large / zero).
        WasapiSampleFormat { format_tag: 3, channels: 2, bits_per_sample: 32, block_align: 4 },
        WasapiSampleFormat { format_tag: 3, channels: 2, bits_per_sample: 32, block_align: 12 },
        WasapiSampleFormat { format_tag: 3, channels: 2, bits_per_sample: 32, block_align: 0 },
        // Channel count whose `channels * 4` overflows `u16`.
        WasapiSampleFormat { format_tag: 3, channels: 16_384, bits_per_sample: 32, block_align: 0 },
    ];

    for bad in bad_formats {
        assert_eq!(bad.validate_ieee_float(), Err(WasapiBufferError::FormatMismatch), "{bad:?}");
        // SAFETY: Invalid format is rejected before dereferencing `dst`.
        let res = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), 1, bad, &src) };
        assert_eq!(res, Err(WasapiBufferError::FormatMismatch), "{bad:?}");
        // Even with zero frames, an invalid format is reported as `FormatMismatch`.
        // SAFETY: Invalid format is rejected before dereferencing `dst`.
        let res_zero = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), 0, bad, &[]) };
        assert_eq!(res_zero, Err(WasapiBufferError::FormatMismatch), "{bad:?}");
    }

    assert_eq!(checked_f32_buffer_layout(4, 0), Err(WasapiBufferError::FormatMismatch));
    assert_eq!(checked_buffer_bytes(4, 0), Err(WasapiBufferError::FormatMismatch));
    // SAFETY: Zero frame stride is rejected before dereferencing `dst`.
    let res = unsafe { write_wasapi_bytes(canary.as_mut_ptr(), 4, 0, &[]) };
    assert_eq!(res, Err(WasapiBufferError::FormatMismatch));
    assert_eq!(canary, [0xC3u8; 32]);
}

#[test]
fn source_length_mismatch_rejected_without_touching_destination() {
    let stereo = WasapiSampleFormat::ieee_float(2).unwrap();
    let mut canary = [0x3Cu8; 32];

    // Too few samples for 2 stereo frames (needs 4).
    // SAFETY: `canary` has 32 writable bytes; helper rejects mismatched length before writing.
    let short_res = unsafe { write_wasapi_f32_buffer(canary.as_mut_ptr(), 2, stereo, &[0.1, 0.2, 0.3]) };
    assert_eq!(short_res, Err(WasapiBufferError::SourceLengthMismatch));

    // Too many samples for 2 stereo frames.
    // SAFETY: `canary` has 32 writable bytes; helper rejects mismatched length before writing.
    let long_res = unsafe {
        write_wasapi_f32_buffer(canary.as_mut_ptr(), 2, stereo, &[0.1, 0.2, 0.3, 0.4, 0.5])
    };
    assert_eq!(long_res, Err(WasapiBufferError::SourceLengthMismatch));

    // Generic bytes helper mismatch.
    // SAFETY: `canary` has 32 writable bytes; helper rejects mismatched length before writing.
    let bytes_res = unsafe { write_wasapi_bytes(canary.as_mut_ptr(), 2, 4, &[1, 2, 3, 4, 5]) };
    assert_eq!(bytes_res, Err(WasapiBufferError::SourceLengthMismatch));
    assert_eq!(canary, [0x3Cu8; 32]);
}

#[test]
fn writes_exact_samples_into_uninitialized_and_unaligned_destinations() {
    let stereo = WasapiSampleFormat::ieee_float(2).unwrap();
    let samples = [
        0.0_f32,
        -0.0_f32,
        1.0_f32,
        -1.0_f32,
        0.125_f32,
        f32::MIN_POSITIVE,
        f32::INFINITY,
        f32::from_bits(0x7FC0_1234), // explicit NaN payload preserved verbatim
    ];
    let frames = 4;
    let expected = samples_to_ne_bytes(&samples);
    assert_eq!(expected.len(), frames * 2 * F32_BYTES_PER_SAMPLE);

    // Every byte offset 0..8 covers aligned (0, 4) and misaligned (1, 2, 3, 5, 6, 7) addresses.
    for offset in 0..8 {
        // 1) Truly uninitialized backing memory (mirrors WASAPI GetBuffer ring memory).
        let mut uninit = [MaybeUninit::<u8>::uninit(); 64];
        // SAFETY: `offset + expected.len() <= uninit.len()` and `uninit` is exclusively owned.
        let dst = unsafe { uninit.as_mut_ptr().cast::<u8>().add(offset) };
        // SAFETY: `dst` points to `expected.len()` writable bytes inside `uninit`, disjoint from
        // `samples`.
        let written = unsafe { write_wasapi_f32_buffer(dst, frames, stereo, &samples) }.unwrap();
        assert_eq!(written, expected.len(), "offset {offset}");
        assert_eq!(
            read_initialized_bytes(&uninit[offset..offset + written]),
            expected,
            "uninit offset {offset}"
        );

        // 2) Canary-padded buffer verifies zero writes outside `[offset..offset + written]`.
        let mut padded = [0xEEu8; 64];
        // SAFETY: `offset + expected.len() <= padded.len()` and `padded` is exclusively owned.
        let padded_dst = unsafe { padded.as_mut_ptr().add(offset) };
        // SAFETY: `padded_dst` points to `expected.len()` writable bytes disjoint from `samples`.
        let padded_written =
            unsafe { write_wasapi_f32_buffer(padded_dst, frames, stereo, &samples) }.unwrap();
        assert_eq!(padded_written, expected.len(), "padded offset {offset}");
        assert!(padded[..offset].iter().all(|&b| b == 0xEE), "leading canary clobbered at {offset}");
        assert_eq!(&padded[offset..offset + padded_written], expected.as_slice());
        assert!(
            padded[offset + padded_written..].iter().all(|&b| b == 0xEE),
            "trailing canary clobbered at {offset}"
        );
    }
}

#[test]
fn writes_multichannel_and_i16_byte_buffers_exact_length() {
    // 6-channel (5.1) interleaved f32.
    let fmt_51 = WasapiSampleFormat::ieee_float(6).unwrap();
    let samples: Vec<f32> = (0..18).map(|i| (i as f32 - 9.0) * 0.1).collect();
    let expected = samples_to_ne_bytes(&samples);
    let mut uninit = vec![MaybeUninit::<u8>::uninit(); expected.len() + 3];
    // SAFETY: Offset 3 leaves `expected.len()` writable bytes in `uninit`.
    let dst = unsafe { uninit.as_mut_ptr().cast::<u8>().add(3) };
    // SAFETY: `dst` is valid for `3 * 6 * 4 == expected.len()` writable bytes disjoint from `samples`.
    let written = unsafe { write_wasapi_f32_buffer(dst, 3, fmt_51, &samples) }.unwrap();
    assert_eq!(written, 72);
    assert_eq!(read_initialized_bytes(&uninit[3..3 + written]), expected);

    // 2-channel i16 PCM via `write_wasapi_bytes` (frame_bytes = 4) at odd offset 1.
    let pcm_i16: Vec<u8> = [i16::MIN, -1234, 0, 1234, i16::MAX, 42]
        .into_iter()
        .flat_map(i16::to_ne_bytes)
        .collect();
    let mut raw_dst = [MaybeUninit::<u8>::uninit(); 16];
    // SAFETY: Offset 1 leaves 15 writable bytes (`pcm_i16.len() == 12`).
    let ptr_i16 = unsafe { raw_dst.as_mut_ptr().cast::<u8>().add(1) };
    // SAFETY: `ptr_i16` is valid for `3 * 4 == 12` writable bytes disjoint from `pcm_i16`.
    let written_i16 = unsafe { write_wasapi_bytes(ptr_i16, 3, 4, &pcm_i16) }.unwrap();
    assert_eq!(written_i16, 12);
    assert_eq!(read_initialized_bytes(&raw_dst[1..13]), pcm_i16);
}

#[test]
fn classify_wasapi_hresult_distinguishes_invalidation_service_loss_and_missing_endpoint() {
    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_DEVICE_INVALIDATED),
        WasapiErrorKind::DeviceInvalidated
    );
    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_RESOURCES_INVALIDATED),
        WasapiErrorKind::DeviceInvalidated
    );
    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_SERVICE_NOT_RUNNING),
        WasapiErrorKind::ServiceNotRunning
    );
    assert_eq!(
        classify_wasapi_hresult(AUDCLNT_E_ENDPOINT_CREATE_FAILED),
        WasapiErrorKind::EndpointCreateFailed
    );
    assert_eq!(classify_wasapi_hresult(E_NOTFOUND), WasapiErrorKind::EndpointNotFound);
    assert_eq!(classify_wasapi_hresult(0), WasapiErrorKind::Other);
    assert_eq!(classify_wasapi_hresult(0x8000_4005_u32 as i32), WasapiErrorKind::Other);

    assert!(is_wasapi_rebind_hresult(AUDCLNT_E_DEVICE_INVALIDATED));
    assert!(is_wasapi_rebind_hresult(AUDCLNT_E_RESOURCES_INVALIDATED));
    assert!(is_wasapi_rebind_hresult(AUDCLNT_E_SERVICE_NOT_RUNNING));
    assert!(is_wasapi_rebind_hresult(AUDCLNT_E_ENDPOINT_CREATE_FAILED));
    assert!(is_wasapi_rebind_hresult(E_NOTFOUND));
    assert!(!is_wasapi_rebind_hresult(0));
    assert!(!is_wasapi_rebind_hresult(0x8000_4005_u32 as i32));
}
