// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "732f8eff91e6027c20d7aba09048099d7761fedfe33ce29017e5fce5fc85237f";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x7f05859cd6399f77;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "71166f5fa560d503c38e2ab2504e2b399f6a9b78e01ceb019e84283c12344669";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "62a0e8c2c840587329ce6396335e708049ce42051cc84669f49ebe55762ca616";
