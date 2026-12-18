//! First-party Windows DirectX COM vtables (`DXGI`, `D3D12`, `D3D11`, `DirectComposition`) and
//! System32 DLL loader cache built directly over `rune-core` and `rune-win32`.
//!
//! On non-Windows targets this crate compiles to an empty `#![no_std]` crate with zero
//! dependencies. Under `cfg(test)`, the pure-Rust `system_dll` cache module and its unit tests
//! remain enabled so cross-platform test runs keep covering it.

#![cfg_attr(not(any(target_os = "windows", test)), no_std)]

#[cfg(any(target_os = "windows", test))]
mod event_query;
#[cfg(any(target_os = "windows", test))]
mod system_dll;
#[cfg(target_os = "windows")]
mod win_com;

#[cfg(target_os = "windows")]
pub use win_com::*;
