// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub const UBER_DXBC_WGSL_BLAKE3: &str = "4f2efbfffb9cda8ad7d92c71a849eab76c94a9cf322fc7993bff8e143c00dc15";
pub const UBER_DXBC_ABI_FNV64: u64 = 0xbc5bf311530ef8f0;
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_HLSL_BLAKE3: &str = "40b261aef49df95e0b5f7ffbf0ba489f0fa07b6cdacdc2f297f5658a28e7e688";
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "c2b8ca5bc51b98d576bcc36b369564745f6ea9e940b1278bbef7924351433f43";
