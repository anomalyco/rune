// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "592483cf5362d089816f2b9dc14ed7a3b29ad9da008fbdffaff64205452ed382";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x6b9932e7795ec011;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "131907ca67ce21fa28f2c3ae4bc8e4b80fdcf992b4767384f414b4491316d47e";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "bc760505ec15ac1efdbe95bbc2e7f9c48ff0d7a128580ff9beb75a1cd9e4f695";
