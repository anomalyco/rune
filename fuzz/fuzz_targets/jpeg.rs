#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_jpeg::{
    DecodeLimits, DecodeOptions, IdctScale, UpsampleFilter, decode_info, decode_raw,
    decode_rgba8_scaled, decode_rgba8_with_options,
};

const LIMITS: DecodeLimits = DecodeLimits {
    max_width: 512,
    max_height: 512,
    max_pixels: 512 * 512,
    max_bytes: 4 * 1024 * 1024,
    max_scans: 32,
};

fuzz_target!(|data: &[u8]| {
    let _ = decode_info(data, LIMITS);
    let opts = DecodeOptions::new(LIMITS);
    let _ = decode_rgba8_with_options(data, opts);
    let _ = decode_rgba8_with_options(data, opts.with_upsample(UpsampleFilter::Nearest));
    let _ = decode_rgba8_scaled(data, opts, IdctScale::Half);
    let _ = decode_rgba8_scaled(data, opts, IdctScale::Quarter);
    let _ = decode_rgba8_scaled(data, opts, IdctScale::Eighth);
    let _ = decode_raw(data, LIMITS);
});
