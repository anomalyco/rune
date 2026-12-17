//! Integration tests for `rune-text-raster` that exercise `TextSystem`, layout, `measure`, or
//! `rune-json` snapshot fixtures. Kept inside `rune-text` so `rune-text-raster` has zero
//! `[dev-dependencies]` cycle back to it.

mod atlas {
    mod fill {
        mod cpu_flush_tests;
        mod readback_tests;
    }
    mod mask_cache_tests;
    mod shelf_tests;
    mod sparse_tests;
    mod tests;
    mod trim_tests;
}
mod icon {
    mod clip_tests;
    mod color_tests;
    mod dash_tests;
    mod dynamic_tests;
    mod stroke_scale_tests;
    mod tests;
}
mod outline {
    mod fill_tests;
    mod hinter_tests;
    mod store_tests;
}
mod raster {
    mod coretext_match_tests;
    mod effects_tests;
    mod macos {
        mod smoothing_scratch_tests;
        mod smoothing_tests;
    }
    mod subpixel_tests;
    #[cfg(target_os = "windows")]
    mod windows {
        mod direct_write_tests;
    }
}
