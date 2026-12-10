// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub const UBER_DXBC_WGSL_BLAKE3: &str = "880adc84da4e6da2b93af890fa58e993824f46628284097104d180c8e7267a53";
pub const UBER_DXBC_ABI_FNV64: u64 = 0x7f05859cd6399f77;
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_HLSL_BLAKE3: &str = "0b2d3b4ddb50daa1826efebe5c300dafd709876dc1ac2f5cb8f8dae8ac81cfc1";
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "3ecfe3c26251c96317cebbfb277ad0a58183756402847b443d074ed491130fd2";
