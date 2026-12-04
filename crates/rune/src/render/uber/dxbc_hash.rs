// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub(super) const UBER_DXBC_WGSL_BLAKE3: &str = "a69a200db6365826a581a408b778fd7aa0b5c9afeeea913e00e8e8e12125a40f";
pub(super) const UBER_DXBC_ABI_FNV64: u64 = 0x6b9932e7795ec011;
#[cfg(test)]
pub(super) const UBER_DXBC_HLSL_BLAKE3: &str = "ad0f12d39b19ac1c83c0755323bee576e6f08616bb7b2a37cff3427a041cc250";
#[cfg(test)]
pub(super) const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "3af2caa9a5e348933280972778f18c3e22c18015b670c06fda7b6fecf6e2d63b";
