// Written by `cargo run -p rune --example regen_dxbc` on Windows with uber.fs-k0/k1/k2.dxbc; nothing else writes them.
/// BLAKE3 of the WGSL each pinned fragment was compiled from (render/variant.rs `pinned_wgsl`, `PINNED` order).
pub(super) const UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; 3] = ["cd4ffa3c8a3c98cab190b0b6cd721fe953e3feb9062fc26a73c29ea4669b6842", "b6ad82a1e4571a2c218b95c69c327fc495aaeedbef839e83e1f6717acaba9242", "54c0541f50897281cce134b3d95f840fe8cb38b7a267a114f18c839ffd3db986"];
/// BLAKE3 of each pinned fragment's file, and of the `uber.vs.dxbc` it was compiled beside.
pub(super) const UBER_DXBC_PINNED_FS_BLAKE3: [&str; 3] = ["f49f4f1ee1969c448f107a5eecc228ba4e691078499f04a0b265e409715758ee", "373bbf31ceaaab776daec4f86934850633e3c84dc76f650cb9afba72756cfcd6", "206a8411f8fc76a2c247a08d8f8f6a3f73c07d666dedf73b7ca8b59eb2b8104e"];
pub(super) const UBER_DXBC_PINNED_VS_BLAKE3: &str = "2e197ee1ea6913446754422374db220130a31444a1df0ac62930ca7facc1d816";
