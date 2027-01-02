#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_codecs::{DecodeLimits, gif};

const LIMITS: DecodeLimits = DecodeLimits::new(512, 512, 512 * 512, 4 * 1024 * 1024);

fuzz_target!(|data: &[u8]| {
    let _ = gif::read_info(data, LIMITS);
    let _ = gif::decode_first_frame_rgba8(data, LIMITS);

    if let Ok(mut dec) = gif::GifDecoder::new(data, LIMITS) {
        let _ = dec.icc_profile();
        for _ in 0..4 {
            match dec.next_frame() {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }
});
