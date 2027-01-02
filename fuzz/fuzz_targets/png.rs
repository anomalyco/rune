#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_codecs::{AlphaMode, DecodeLimits, png};

const LIMITS: DecodeLimits = DecodeLimits::new(512, 512, 512 * 512, 4 * 1024 * 1024);

fuzz_target!(|data: &[u8]| {
    let _ = png::read_header(data);
    let _ = png::read_info(data, LIMITS);
    let _ = png::decode_rgba8(data, LIMITS);
    let _ = png::decode_premultiplied_rgba8(data, LIMITS);
    let _ = png::decode_rgb8(data, LIMITS);
    let _ = png::decode_raw(data, LIMITS);

    if let Ok(mut apng) = png::ApngDecoder::new(data, LIMITS) {
        let _ = apng.read_default_image(AlphaMode::Straight);
        for _ in 0..4 {
            match apng.next_frame(AlphaMode::Premultiplied) {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }
});
