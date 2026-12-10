// Written by `cargo run -p rune --example regen_dxbc` on Windows with uber.fs-k0/k1/k2/k6.dxbc; nothing else writes them.
/// BLAKE3 of the WGSL each pinned fragment was compiled from (render/variant.rs `pinned_wgsl`, `DXBC_PINNED` order).
pub(super) const UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; 4] = ["d7b103993ae852eaed79b978fc92d643d275090d3e9f215c9f0b16a161b2ed34", "58e0e4433171529705d3fc9bcde6e8dee5365d4ec3568d8a6937e3206bab36df", "ec499e2bf8f933793753374a112ffc47a0de08f5684ecd0e4a1d231cd6810c90", "ff15a46152ceee02f277c04eba79f25533204d91bd45922e5f88670eda4dd4b6"];
/// BLAKE3 of each pinned fragment's file, and of the `uber.vs.dxbc` it was compiled beside.
pub(super) const UBER_DXBC_PINNED_FS_BLAKE3: [&str; 4] = ["fe890cd379c763bed9a0527a91c5c5dc7eabca8e14758564d09601ff9097923f", "2815d5c48b3da54650b294814be217b034dbecc4a9f6dab4563c80b35562fd3e", "013d6c865670168806b777fe33d1a9bc4ef6cb2c0631ded27c7ab35881e9d5d5", "3d689d16647a9f3d2a61182e1e258f0a0f893ecb60a03ff25dc22b9660297259"];
pub(super) const UBER_DXBC_PINNED_VS_BLAKE3: &str = "2e197ee1ea6913446754422374db220130a31444a1df0ac62930ca7facc1d816";
