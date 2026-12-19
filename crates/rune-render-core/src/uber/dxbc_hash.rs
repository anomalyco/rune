// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub const UBER_DXBC_WGSL_BLAKE3: &str = "e3e019c70ce03f7df37f5c7c2400b859533039550cb2a6c08f8992e4a0aba94c";
pub const UBER_DXBC_ABI_FNV64: u64 = 0xbe5a1b8c20362c8a;
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_HLSL_BLAKE3: &str = "898e44e9faf75e983e11a0524a06deca7a9537fc729b734f8cb329cc02c59702";
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "46485cbf8de1d38047d6b1a6331b3857b602086221d5bfe97ddcdd31e6782f7c";
