// Written by `cargo run -p rune --example regen_dxbc` on Windows, the one way to regenerate the uber bytecode:
// it also writes the pinned fragments and their hashes (dxbc_pinned_hash.rs), which nothing else updates.
pub const UBER_DXBC_WGSL_BLAKE3: &str = "d4da4ebc76c2be61bbdc1b1e2a67cdb433486926f857950a9e50aa15a8876dbb";
pub const UBER_DXBC_ABI_FNV64: u64 = 0xbc5bf311530ef8f0;
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_HLSL_BLAKE3: &str = "ad2afa5207f566bf948473e5030d5e6ae93dde391e85528d7cd52f26b3ada038";
#[cfg(any(test, feature = "test-hooks"))]
pub const UBER_DXBC_DUAL_HLSL_BLAKE3: &str = "f6929de4298592c911ae74b1502568a1e36029adb194093906cfa9df5f45e09d";
