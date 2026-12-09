// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "497ba61e6ec1f1ea083f6bdad4025f49a6d6370d147b253c4ce7f2304dae47a5";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x7f05859cd6399f77;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "4469f9f33756bfa103c0e68af8cb4a738561a1a4d5f08017b489d66c2691c553";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "15e1f9e85d8e3214b120b085ba70664d00da8ae697cdaf460791e2d23f85feab";
