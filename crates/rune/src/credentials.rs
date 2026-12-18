//! Compatibility shim re-exporting [`rune_shell::credentials`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::credentials::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::collections::BTreeMap;
#[cfg(test)]
#[allow(unused_imports)]
use std::fmt;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(test)]
#[allow(unused_imports)]
use rune_core::zeroize::Zeroizing;
#[cfg(test)]
#[cfg(target_os = "android")]
#[allow(unused_imports)]
use android as system;
#[cfg(test)]
#[cfg(target_vendor = "apple")]
#[allow(unused_imports)]
use apple as system;
#[cfg(test)]
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[allow(unused_imports)]
use secret_service as system;
#[cfg(test)]
#[cfg(target_os = "windows")]
#[allow(unused_imports)]
use windows as system;
#[cfg(test)]
#[path = "credentials/account_tests.rs"]
mod account_tests;
#[cfg(test)]
#[path = "credentials/android_tests.rs"]
mod android_tests;
#[cfg(test)]
#[path = "credentials/delete_tests.rs"]
mod delete_tests;
#[cfg(test)]
#[path = "credentials/legacy_keyring_tests.rs"]
mod legacy_keyring_tests;
#[cfg(test)]
#[path = "credentials/tests.rs"]
#[allow(unsafe_code)]
mod tests;
