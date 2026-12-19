// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub const UBER_DXBC_WGSL_BLAKE3: &str = "d55d28a918db7a1555c89e6b671c52841b90f37fc2e9d0ffda661c060cb3fc3c";
pub const UBER_DXBC_ABI_FNV64: u64 = 0xbe5a1b8c20362c8a;
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_HLSL_BLAKE3: &str = "814d3867c3ffa5a16eff26c673c62d6b8e78ebd03c6626c853a394d698ecb422";
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "1d80fe1164896549368992f8b1e13c49639a43db0d6ca04917b7043fb9f7d7ce";
