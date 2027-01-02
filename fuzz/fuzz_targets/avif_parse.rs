#![no_main]

use libfuzzer_sys::fuzz_target;
use rune_avif_parse::{
    ParseLimits, SequenceLimits, read_avif_sequence_with_limits, read_avif_with_limits,
};

const PARSE_LIMITS: ParseLimits = ParseLimits {
    max_box_depth: 16,
    max_box_count: 512,
    max_items: 128,
    max_properties: 256,
    max_associations: 512,
    max_extents: 256,
    max_references: 256,
    max_item_bytes: 4 * 1024 * 1024,
    max_metadata_bytes: 256 * 1024,
    max_grid_tiles: 64,
    ignore_oversized_icc: false,
};

const SEQ_LIMITS: SequenceLimits = SequenceLimits {
    parse: PARSE_LIMITS,
    max_tracks: 8,
    max_samples: 128,
    max_duration_secs: 300,
};

fuzz_target!(|data: &[u8]| {
    if let Ok(avif) = read_avif_with_limits(data, PARSE_LIMITS) {
        let _ = avif.nclx();
    }
    let _ = read_avif_sequence_with_limits(data, SEQ_LIMITS);
});
