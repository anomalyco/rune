use std::ffi::c_uint;

use super::element::{APPSRC_DEFAULT_CHUNK, APPSRC_MAX_CHUNK, appsrc_chunk_size};

#[test]
fn appsrc_chunk_size_honors_small_random_access_reads_and_bounds() {
    // Zero hint keeps the 64 KiB default.
    assert_eq!(APPSRC_DEFAULT_CHUNK, 64 * 1024);
    assert_eq!(APPSRC_MAX_CHUNK, 256 * 1024);
    assert_eq!(appsrc_chunk_size(0), APPSRC_DEFAULT_CHUNK);

    // Small random-access reads (< 4096 bytes, e.g. qtdemux MP4 box headers) are not clamped up.
    for small in [1, 8, 16, 24, 512, 4095] {
        assert_eq!(appsrc_chunk_size(small), small as usize);
    }

    // Normal lengths within bounds are returned verbatim.
    for normal in [4096, 16 * 1024, APPSRC_DEFAULT_CHUNK as c_uint, APPSRC_MAX_CHUNK as c_uint] {
        assert_eq!(appsrc_chunk_size(normal), normal as usize);
    }

    // Requests larger than APPSRC_MAX_CHUNK (including GStreamer's `(guint)-1` hint) cap at max.
    assert_eq!(appsrc_chunk_size(APPSRC_MAX_CHUNK as c_uint + 1), APPSRC_MAX_CHUNK);
    assert_eq!(appsrc_chunk_size(1024 * 1024), APPSRC_MAX_CHUNK);
    assert_eq!(appsrc_chunk_size(c_uint::MAX), APPSRC_MAX_CHUNK);
}
