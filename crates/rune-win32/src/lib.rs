//! Zero-dependency, minimal Win32 FFI bindings derived from `windows-sys` 0.61.2
//! and `windows-link` 0.2.1 (MIT; Copyright (c) Microsoft Corporation — see
//! `LICENSE-MIT` and repository `THIRD_PARTY_NOTICES.md`), matching upstream
//! ABI layouts, constant values, and module paths for the Win32 surface used
//! by the Rune workspace.
//!
//! On non-Windows targets this crate compiles to an empty `#![no_std]` crate.

#![no_std]
// Pure FFI binding crate: Win32 symbols retain their upstream casing, all
// `unsafe extern` imports follow `windows-sys` 0.61.2 verbatim, and every
// `Default` impl calls `::core::mem::zeroed()` on a plain-old-data C-ABI
// `#[repr(C)]` struct/union whose fields are all zero-valid (matching `windows-sys`).
#![allow(
    unsafe_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    clippy::all,
    clippy::undocumented_unsafe_blocks
)]

#[cfg(target_os = "windows")]
#[path = "win32/mod.rs"]
pub mod Win32;

#[cfg(target_os = "windows")]
pub mod core;

#[cfg(target_os = "windows")]
mod link;
