// Written by `cargo run -p rune --example regen_dxbc` on Windows with uber.fs-k0/k1/k2.dxbc; nothing else writes them.
/// BLAKE3 of the WGSL each pinned fragment was compiled from (render/variant.rs `pinned_wgsl`, `PINNED` order).
pub(super) const UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; 3] = ["04de028e480946a0d893126ba837ee7d1efaeb9cf04f28c33d30d45c60d44238", "9f5b243d6614fee7aca75bea4c1546983baad897e43e5d9e9949531e657963c9", "bdf21827cdc6d3b9ad857b9c042732dc4a83d510235e7ddc1008df15d1d13a86"];
/// BLAKE3 of each pinned fragment's file, and of the `uber.vs.dxbc` it was compiled beside.
pub(super) const UBER_DXBC_PINNED_FS_BLAKE3: [&str; 3] = ["fe890cd379c763bed9a0527a91c5c5dc7eabca8e14758564d09601ff9097923f", "2815d5c48b3da54650b294814be217b034dbecc4a9f6dab4563c80b35562fd3e", "013d6c865670168806b777fe33d1a9bc4ef6cb2c0631ded27c7ab35881e9d5d5"];
pub(super) const UBER_DXBC_PINNED_VS_BLAKE3: &str = "2e197ee1ea6913446754422374db220130a31444a1df0ac62930ca7facc1d816";
