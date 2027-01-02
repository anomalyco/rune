#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_exr::{ExrLimits, decode_display_f32, decode_info, decode_rgba_f16, decode_rgba_f32};

const LIMITS: ExrLimits = ExrLimits::new(256, 256, 256 * 256, 4 * 1024 * 1024, 16, 64 * 1024);

fuzz_target!(|data: &[u8]| {
    let _ = decode_info(data, LIMITS);
    let _ = decode_rgba_f32(data, LIMITS);
    let _ = decode_rgba_f16(data, LIMITS);
    let _ = decode_display_f32(data, LIMITS);
});
