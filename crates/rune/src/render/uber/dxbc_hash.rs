// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "039bc4b05a34a123fdf288fb6fdd1414983facc0954b2f173f66794b82833b6a";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x6b9932e7795ec011;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "34a560f28c043c5881b2b18e6dc10070589b5574b8153a43d9b5eb8a3f815f70";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "a33e1c323a9c1a6232c27e301ac7be87cc7db905291be34ffbb402915dba9c18";
