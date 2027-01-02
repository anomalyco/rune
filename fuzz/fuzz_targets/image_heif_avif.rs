#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_image::{ImageLimits, probe_raster, raster_rgba_contain};

const LIMITS: ImageLimits = ImageLimits::new()
    .with_max_side(512)
    .with_max_pixels(512 * 512)
    .with_max_alloc(4 * 1024 * 1024)
    .with_max_source_side(512)
    .with_max_source_pixels(512 * 512)
    .with_max_source_alloc(4 * 1024 * 1024)
    .with_max_encoded_bytes(1024 * 1024)
    .with_first_frame_only(true)
    .with_mips(false);

fuzz_target!(|data: &[u8]| {
    let _ = probe_raster(data, LIMITS);
    let _ = raster_rgba_contain(data, 256, 256, LIMITS);
});
