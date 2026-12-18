//! Minimal `#![no_std]` randomness crate providing OS cryptographic entropy, fast
//! deterministic pseudorandom number generators, and RFC 9562 UUID v4 support.
//!
//! # Modules
//!
//! - **OS entropy (`fill_os_random`, `os_u32`, `os_u64`):** Uses `libc::getrandom` on Linux
//!   (`gnu`, `musl`, `ohos`), DragonFly BSD (5.7+), and illumos (since Dec 2018 `getrandom(2)`),
//!   `libc::syscall(libc::SYS_getrandom, ...)` on Android (API 26+), `libc::getentropy` (in
//!   256-byte chunks) on Apple, FreeBSD, OpenBSD, and NetBSD, and `ProcessPrng` from
//!   `bcryptprimitives.dll` (`raw-dylib`) on Windows. On `wasm32`, callers may install a host
//!   callback (such as `crypto.getRandomValues`) with `set_wasm_entropy_hook`; otherwise
//!   [`fill_os_random`] returns [`EntropyError::Unsupported`].
//! - **PRNGs ([`WyRand`], [`Xoshiro256StarStar`], [`SplitMix64`]):** `#![forbid(unsafe_code)]`,
//!   non-cryptographic generators with unbiased Lemire range sampling, uniform `[0.0, 1.0)`
//!   floats, booleans, byte filling, and in-place Fisher-Yates shuffling.
//! - **UUIDs ([`Uuid`]):** `#![forbid(unsafe_code)]` RFC 9562 version 4 generation, stack-buffer
//!   lowercase hyphenated formatting (`[u8; 36]`), and strict ASCII-hex parsing that inspects
//!   raw UTF-8 bytes without slicing `&str`.
//!
//! # Safety
//!
//! All `unsafe` FFI and `wasm32` hook pointer conversion is isolated to the private `os`
//! module; `error`, `rng`, and `uuid` enforce `#![forbid(unsafe_code)]`.

#![no_std]

#[cfg(feature = "std")]
extern crate std;

mod error;
mod os;
mod rng;
mod uuid;

pub use error::EntropyError;
pub use error::UuidError;
#[cfg(target_arch = "wasm32")]
pub use os::WasmEntropyHook;
pub use os::fill_os_random;
pub use os::os_u32;
pub use os::os_u64;
#[cfg(target_arch = "wasm32")]
pub use os::set_wasm_entropy_hook;
pub use rng::RngCore;
pub use rng::SplitMix64;
pub use rng::WyRand;
pub use rng::Xoshiro256StarStar;
pub use uuid::HYPHENATED_LEN;
pub use uuid::Uuid;
