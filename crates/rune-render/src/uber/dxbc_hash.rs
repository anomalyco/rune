// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub const UBER_DXBC_WGSL_BLAKE3: &str = "5855895c923b9f2c1b91b24758f9cc6ebb20fdbd02560bc7219e81d2d7643036";
pub const UBER_DXBC_ABI_FNV64: u64 = 0xbc5bf311530ef8f0;
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_HLSL_BLAKE3: &str = "d9ac5416aa5c06af4e0f518a6461d28e7192ddfb482d9642c002346b5bfda876";
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "b61360772553c8ebd822329c96d0a398abe2121503c65117c2694b13d2009506";
