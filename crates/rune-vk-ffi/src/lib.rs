//! Minimal first-party Vulkan 1.0–1.3 and extension FFI replacing `ash` for Linux and Android.
//!
//! On other targets this crate compiles to an empty `#![no_std]` crate with zero dependencies.

#![cfg_attr(not(any(target_os = "linux", target_os = "android")), no_std)]

#[cfg(any(target_os = "linux", target_os = "android"))]
mod vk_ffi;

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use vk_ffi::*;
