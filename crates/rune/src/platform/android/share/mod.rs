//! Android outgoing share-sheet planner (`Tx::share`) and JNI bridge.
//!
//! All payload validation, MIME folding, token-store mirroring, and wire decoding live in
//! [`plan`] under `#![forbid(unsafe_code)]`; Android-only FFI is isolated in `jni`.

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub(in crate::platform::android) mod jni;
pub(crate) mod plan;

pub(crate) use plan::*;
