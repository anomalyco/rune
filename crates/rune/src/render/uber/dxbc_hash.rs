// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "662bdc953910203413000964a04f9a60819910e7d0476ea223a496c55fbb060d";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x6b9932e7795ec011;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "a901f094c8c0a5bd49798b83262915d19a726b3312e010ac59d6072b58fe5ff8";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "9b43f5d3d84884fbaa767685ec8bc8291d38daf8a550b465f5c6e23186d4c0c7";
