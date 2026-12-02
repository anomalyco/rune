// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "5ddae8453daddc414ca5681598c98ef428526de5b63701b61ce0506ba7d2e7c5";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x6b9932e7795ec011;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "53a93a9193accb510eb3b1be4885e3ec1ff046fda946da7f1200e31d79a0e8a4";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "c31ee207a157e62bb0672ee84d20c649ef423aaf46977dab4a9a629679f5d106";
