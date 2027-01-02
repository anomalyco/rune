#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_webp::{
    AlphaMode, AnimDecoder, DecodeLimits, decode_info, decode_premul_rgba8, decode_rgb8,
    decode_rgba8,
};

const LIMITS: DecodeLimits = DecodeLimits {
    max_width: 512,
    max_height: 512,
    max_pixels: 512 * 512,
    max_bytes: 4 * 1024 * 1024,
    max_chunks: 128,
};

fuzz_target!(|data: &[u8]| {
    let _ = decode_info(data, LIMITS);
    let _ = decode_rgba8(data, LIMITS);
    let _ = decode_premul_rgba8(data, LIMITS);
    let _ = decode_rgb8(data, LIMITS);

    if let Ok(mut anim) = AnimDecoder::new(data, LIMITS) {
        for _ in 0..4 {
            match anim.next_composited(AlphaMode::Premultiplied) {
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            }
        }
    }
});
