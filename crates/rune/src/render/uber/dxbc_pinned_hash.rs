// Written by `cargo run -p rune --example regen_dxbc` on Windows with uber.fs-k0/k1/k2.dxbc; nothing else writes them.
/// BLAKE3 of the WGSL each pinned fragment was compiled from (render/variant.rs `pinned_wgsl`, `PINNED` order).
pub(super) const UBER_DXBC_PINNED_WGSL_BLAKE3: [&str; 3] = ["94f8b448848ee52001bed8bd8fe26502e744846e45201da6b4b0a5e62c773c66", "e113a5e945132c2b333b8394e5eaecdab12ca25b8142e85ab4f8a9db39477cab", "86cd283784342e70f2ec66059c9a3ef680de8780fcbac343314afd9baf6dc3c3"];
/// BLAKE3 of each pinned fragment's file, and of the `uber.vs.dxbc` it was compiled beside.
pub(super) const UBER_DXBC_PINNED_FS_BLAKE3: [&str; 3] = ["fe890cd379c763bed9a0527a91c5c5dc7eabca8e14758564d09601ff9097923f", "2815d5c48b3da54650b294814be217b034dbecc4a9f6dab4563c80b35562fd3e", "013d6c865670168806b777fe33d1a9bc4ef6cb2c0631ded27c7ab35881e9d5d5"];
pub(super) const UBER_DXBC_PINNED_VS_BLAKE3: &str = "e6a25a34357594d88ffdbe2f8f6e242ee9b42aa46005cc71d067b4891bbdd42c";
