// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "828916706b7ece5275176a88c705427ef3bab1d95e95b6b8e9531f963a3394fa";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x7f05859cd6399f77;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "eef95a92930520296b22f78438cc9e263762de7c1e747a78ff6e2e73e48413e8";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "d2986328f6333fd446280318e70c6ea65a445cabab1a10ad7ca5ee464589dcfa";
