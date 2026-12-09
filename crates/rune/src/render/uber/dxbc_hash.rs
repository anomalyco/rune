// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "9be2d90cf3d7de554f6a6f560ba6cd26d75acaadc851c97b7c71c96b12119ac4";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x7f05859cd6399f77;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "80502f2d9f5cb5bb4e674d0ebd648904f728e3f6ce230b9b3e0f74a090426b19";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "3e4398b550735027b96a0dbb689ea237b7d3ec76b04d3a3548502ebd34159e47";
