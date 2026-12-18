//! Secrets kept in the platform's credential store between launches: an API token, a password,
//! a refresh token.
//!
//! [`Credentials::system`] is the store the platform keeps for the person: the Keychain on macOS
//! and iOS (generic passwords), Credential Manager on Windows (generic credentials), Android
//! Keystore (AES-256-GCM key with app-private `SharedPreferences` blobs) on Android, and the
//! Secret Service over D-Bus on Linux (GNOME Keyring, KWallet; needs Rune's `dbus` feature).
//! The web has no store and returns [`CredentialError::Unsupported`], so an app can fall back to
//! asking each launch.
//!
//! A credential is keyed by a service name (a URL or a reverse-DNS name such as
//! `com.example.notes.api`) and holds an account name and a secret as bytes. The service-only
//! methods ([`Credentials::read`], [`Credentials::write`], [`Credentials::delete`]) keep one
//! entry per service, so writing replaces what the service held whatever its account. For
//! services that hold multiple accounts (such as multiple profiles or environments under one
//! service name), use [`Credentials::read_account`], [`Credentials::write_account`] and
//! [`Credentials::delete_account`] consistently for that service rather than mixing them with the
//! service-only methods (Windows Credential Manager stores them under separate `TargetName`s).
//!
//! Every call blocks: the store can take a while and can show a system prompt (an unlock dialog,
//! a Keychain access request). Never call it on the UI thread; run it with
//! [`Latest::request`](crate::Latest::request) or [`task::spawn`](crate::task::spawn) and land
//! the answer in `poll`:
//!
//! ```no_run
//! use rune::credentials::Credentials;
//!
//! // Off the UI thread, in a `Latest::request` closure, say.
//! let store = Credentials::system();
//! store.write("com.example.images.api", "me", b"token").ok();
//! if let Ok(Some(found)) = store.read("com.example.images.api") {
//!     let _token: &[u8] = found.secret();
//! }
//! ```
//!
//! Headless work never touches the person's store: [`Credentials::system`] hands it one
//! in-memory store shared by the process, so a scripted run, an agent session or a test can
//! write and read without a prompt and leaves nothing behind. That is the case once the process
//! has a headless run (`--snap`, `--script`, `--tree`, `--html`; [`headless_run`](fn@crate::app::headless_run)
//! or [`crate::is_headless`]), once it has built an app with `App::headless_runtime`, and under
//! `RUNE_CREDENTIALS=memory`. Windows, overlays and an app's own [`Runtime::new`](crate::Runtime::new)
//! (for thumbnails or an export, say) keep the platform's store. So a test that drives a
//! `Runtime::new` itself, or makes no runtime at all, can't be told apart from the app: use
//! [`Credentials::memory`], a store of its own, or set `RUNE_CREDENTIALS=memory`.
//!
//! A failed `write` leaves what the service held before. A [`Credential`]'s `Debug` output never
//! shows its secret, and the copy it holds is zeroed when it is dropped; copies the platform's
//! own API or the D-Bus connection make are outside Rune's reach.
//!
//! Verification status: the Windows backend has been exercised against the real Credential
//! Manager through an opt-in ignored test. The macOS/iOS Keychain, Android Keystore, and Linux
//! Secret Service backends have been compiled and unit-tested behind internal seams, without live
//! calls to a real Keychain, Android Keystore, or Secret Service daemon.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::zeroize::Zeroizing;

#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub mod android;
#[cfg(any(test, feature = "test-hooks", target_vendor = "apple"))]
#[doc(hidden)] pub mod apple;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub mod secret_service;
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub mod windows;

/// The environment variable that, set to `memory`, gives [`Credentials::system`] the process's
/// in-memory store instead of the platform's.
pub const MEMORY_ENV: &str = "RUNE_CREDENTIALS";

/// Why a credential couldn't be read, written or deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialError {
    /// The service name was empty, or the account name was empty in an exact-account call.
    Empty,
    /// The service or account name can't be stored (it holds a NUL character or exceeds the
    /// store's length limit), or the secret is larger than the store keeps (Credential Manager
    /// keeps 2,560 bytes).
    Invalid,
    /// This platform has no credential store (the web, Linux without the `dbus` feature).
    Unsupported,
    /// The person declined a prompt, or the store stayed locked.
    Denied,
    /// The store failed; the message says how.
    Failed(String),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty service or account name"),
            Self::Invalid => f.write_str("the credential can't be stored"),
            Self::Unsupported => f.write_str("this platform has no credential store"),
            Self::Denied => f.write_str("access to the credential store was denied"),
            Self::Failed(why) => write!(f, "credential store failed: {why}"),
        }
    }
}
impl std::error::Error for CredentialError {}

/// A stored credential: its account name and secret. `Debug` never shows the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    #[doc(hidden)] pub account: String,
    #[doc(hidden)] pub secret: Zeroizing<Vec<u8>>,
}

impl Credential {
    #[doc(hidden)] pub fn new(account: String, secret: Vec<u8>) -> Self {
        Self::from_zeroizing(account, Zeroizing::new(secret))
    }

    #[doc(hidden)] pub fn from_zeroizing(account: String, secret: Zeroizing<Vec<u8>>) -> Self {
        Self { account, secret }
    }

    /// The account name it was written with.
    pub fn account(&self) -> &str { &self.account }

    /// The secret's bytes.
    pub fn secret(&self) -> &[u8] { &self.secret }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credential").field("account", &self.account).field("secret", &"<redacted>").finish()
    }
}

#[doc(hidden)] pub type Memory = Arc<Mutex<BTreeMap<String, BTreeMap<String, Credential>>>>;

#[derive(Clone)]
#[doc(hidden)] pub enum Store {
    System,
    Memory(Memory),
}

/// A credential store. See the [module docs](self).
#[derive(Clone)]
pub struct Credentials {
    #[doc(hidden)] pub store: Store,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.store {
            Store::System => "Credentials::system",
            Store::Memory(_) => "Credentials::memory",
        })
    }
}

impl Credentials {
    /// The platform's credential store; for headless work (see the [module docs](self)) and under
    /// `RUNE_CREDENTIALS=memory`, one in-memory store shared by the process.
    pub fn system() -> Self {
        if !headless() { return Self { store: Store::System } }
        static SHARED: OnceLock<Memory> = OnceLock::new();
        Self { store: Store::Memory(SHARED.get_or_init(Memory::default).clone()) }
    }

    /// A store that lives only as long as this value and its clones, for tests.
    pub fn memory() -> Self { Self { store: Store::Memory(Memory::default()) } }

    /// Whether this store outlives the process: false for in-memory stores.
    pub fn is_persistent(&self) -> bool { matches!(self.store, Store::System) }

    /// Stores `secret` for `service` under `account`, replacing what `service` held; a failed write
    /// leaves it as it was. Blocks; call it off the UI thread.
    ///
    /// On Linux the write is done once the new item is stored; removing other unlocked items for
    /// the service afterwards (including duplicates in other collections) is a tidy-up, and one
    /// it couldn't remove (in a locked collection, say) is older, so [`read`](Self::read) returns
    /// the new one.
    ///
    /// Rune keeps one item per service. On macOS and iOS, when another tool left several Keychain
    /// items for the service under different accounts, this fails with
    /// [`CredentialError::Failed`] and changes nothing; [`delete`](Self::delete) clears them.
    pub fn write(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), CredentialError> {
        check(service)?;
        if account.contains('\0') { return Err(CredentialError::Invalid) }
        match &self.store {
            Store::Memory(map) => {
                let mut accounts = BTreeMap::new();
                accounts.insert(account.to_owned(), Credential::new(account.to_owned(), secret.to_vec()));
                lock(map).insert(service.to_owned(), accounts);
                Ok(())
            }
            Store::System => system::write(service, account, secret),
        }
    }

    /// The credential stored for `service`, or `None` when there is none. Blocks; call it off
    /// the UI thread.
    pub fn read(&self, service: &str) -> Result<Option<Credential>, CredentialError> {
        check(service)?;
        match &self.store {
            Store::Memory(map) => Ok(lock(map).get(service).and_then(|accounts| accounts.values().next()).cloned()),
            Store::System => system::read(service),
        }
    }

    /// Removes the credential stored for `service`, returning `Ok(true)` if an entry existed and
    /// was deleted or `Ok(false)` if nothing was stored for `service` (idempotent). Never reads
    /// the secret's value. Blocks; call it off the UI thread.
    pub fn delete(&self, service: &str) -> Result<bool, CredentialError> {
        check(service)?;
        match &self.store {
            Store::Memory(map) => Ok(lock(map).remove(service).is_some()),
            Store::System => system::delete(service),
        }
    }

    /// Stores `secret` for the exact `(service, account)` pair, replacing only that account's
    /// entry while leaving sibling accounts under `service` untouched; a failed write leaves the
    /// existing credential as it was. Blocks; call it off the UI thread.
    ///
    /// Rejects empty `service` or `account` with [`CredentialError::Empty`] and embedded NUL
    /// characters (or platform length limits) with [`CredentialError::Invalid`].
    ///
    /// Use [`read_account`](Self::read_account), [`write_account`](Self::write_account) and
    /// [`delete_account`](Self::delete_account) consistently for a multi-account service rather
    /// than mixing them with service-only [`read`](Self::read) / [`write`](Self::write) /
    /// [`delete`](Self::delete): Windows Credential Manager stores exact-account entries under
    /// a separate composite `TargetName`, whereas Apple Keychain, Android Keystore, Linux Secret
    /// Service and in-memory stores share the underlying `(service, account)` items.
    pub fn write_account(
        &self,
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialError> {
        check(service)?;
        check(account)?;
        match &self.store {
            Store::Memory(map) => {
                lock(map)
                    .entry(service.to_owned())
                    .or_default()
                    .insert(account.to_owned(), Credential::new(account.to_owned(), secret.to_vec()));
                Ok(())
            }
            Store::System => system::write_account(service, account, secret),
        }
    }

    /// The credential stored for the exact `(service, account)` pair, or `None` when absent.
    /// Rejects empty `service` or `account` with [`CredentialError::Empty`]. Blocks; call it
    /// off the UI thread.
    pub fn read_account(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Credential>, CredentialError> {
        check(service)?;
        check(account)?;
        match &self.store {
            Store::Memory(map) => Ok(lock(map).get(service).and_then(|accounts| accounts.get(account)).cloned()),
            Store::System => system::read_account(service, account),
        }
    }

    /// Removes only the credential stored for the exact `(service, account)` pair, leaving
    /// sibling accounts under `service` untouched. Returns `Ok(true)` if that entry existed and
    /// was deleted or `Ok(false)` when absent (idempotent). Never reads the secret's value.
    /// Rejects empty `service` or `account` with [`CredentialError::Empty`]. Blocks; call it
    /// off the UI thread.
    pub fn delete_account(&self, service: &str, account: &str) -> Result<bool, CredentialError> {
        check(service)?;
        check(account)?;
        match &self.store {
            Store::Memory(map) => {
                let mut guard = lock(map);
                let (removed, empty) = match guard.get_mut(service) {
                    Some(accounts) => (accounts.remove(account).is_some(), accounts.is_empty()),
                    None => (false, false),
                };
                if empty {
                    guard.remove(service);
                }
                Ok(removed)
            }
            Store::System => system::delete_account(service, account),
        }
    }

    /// Opt-in migration helper for an existing `keyring` crate password entry (`set_password`).
    ///
    /// On Windows Credential Manager, `keyring` stores `(service, account)` under the legacy
    /// `{account}.{service}` `TargetName` encoded as UTF-16LE rather than Rune's composite
    /// exact-account target and UTF-8 bytes. When the Rune entry for `(service, account)` is
    /// absent and the legacy entry exists (with a matching or empty `UserName`), this decodes the
    /// UTF-16LE password into UTF-8 (zeroizing temporary copies), writes it via
    /// [`write_account`](Self::write_account), deletes the legacy entry only after the write
    /// succeeds, and returns `Ok(true)`. If deletion fails after the write succeeds, the new entry
    /// stays stored and the delete error is returned. Returns `Ok(false)` when the Rune entry
    /// already exists, no matching legacy entry is present, or this store is in-memory.
    ///
    /// On macOS, iOS, Linux, Android, and web, this is a safe no-op returning `Ok(false)` after
    /// validating `service` and `account` (in particular, Apple Keychain shares the same
    /// `(kSecAttrService, kSecAttrAccount)` slot as `keyring`, so live items are never deleted).
    ///
    /// Rejects empty `service` or `account` with [`CredentialError::Empty`] and embedded NUL
    /// characters, odd/invalid UTF-16LE payloads, or platform length overflows with
    /// [`CredentialError::Invalid`]. For legacy raw-byte entries written with
    /// `keyring::Entry::set_secret`, use
    /// [`migrate_legacy_keyring_secret`](Self::migrate_legacy_keyring_secret) instead. Blocks;
    /// call it off the UI thread.
    pub fn migrate_legacy_keyring_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<bool, CredentialError> {
        self.migrate_legacy_keyring_inner(service, account, true)
    }

    /// Opt-in migration helper for an existing `keyring` crate raw-byte entry (`set_secret`).
    ///
    /// Behaves identically to
    /// [`migrate_legacy_keyring_password`](Self::migrate_legacy_keyring_password), except that on
    /// Windows the legacy `{account}.{service}` credential blob is copied verbatim without
    /// UTF-16LE decoding so even-length binary or UTF-8 secrets are never reinterpreted. Safe
    /// no-op returning `Ok(false)` on non-Windows platforms and in-memory stores. Blocks; call it
    /// off the UI thread.
    pub fn migrate_legacy_keyring_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<bool, CredentialError> {
        self.migrate_legacy_keyring_inner(service, account, false)
    }

    fn migrate_legacy_keyring_inner(
        &self,
        service: &str,
        account: &str,
        decode_utf16le: bool,
    ) -> Result<bool, CredentialError> {
        check(service)?;
        check(account)?;
        match &self.store {
            Store::Memory(_) => Ok(false),
            Store::System => {
                #[cfg(target_os = "windows")]
                {
                    windows::migrate_legacy_keyring(service, account, decode_utf16le)
                }
                #[cfg(not(target_os = "windows"))]
                {
                    let _ = decode_utf16le;
                    Ok(false)
                }
            }
        }
    }
}

#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::headless_run::{
    HeadlessRuntimeGuard, any_scoped_headless_active, headless_runtime_noted, note_headless_runtime,
};

#[doc(hidden)] pub fn headless() -> bool {
    cfg!(any(test, feature = "test-hooks"))
        || headless_runtime_noted()
        || rune_core::env::var(MEMORY_ENV).is_some_and(|v| v == "memory")
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
}

#[doc(hidden)] pub fn check(name: &str) -> Result<(), CredentialError> {
    if name.is_empty() { return Err(CredentialError::Empty) }
    if name.contains('\0') { return Err(CredentialError::Invalid) }
    Ok(())
}

#[doc(hidden)] pub fn lock(map: &Memory) -> std::sync::MutexGuard<'_, BTreeMap<String, BTreeMap<String, Credential>>> {
    map.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(target_os = "android")]
use android as system;
#[cfg(target_vendor = "apple")]
use apple as system;
#[cfg(all(target_os = "linux", feature = "dbus"))]
use secret_service as system;
#[cfg(target_os = "windows")]
use windows as system;

#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    target_os = "windows",
    all(target_os = "linux", feature = "dbus"),
)))]
#[doc(hidden)] pub mod system {
    use super::{Credential, CredentialError};

    #[doc(hidden)] pub fn write(_: &str, _: &str, _: &[u8]) -> Result<(), CredentialError> { Err(CredentialError::Unsupported) }
    #[doc(hidden)] pub fn read(_: &str) -> Result<Option<Credential>, CredentialError> { Err(CredentialError::Unsupported) }
    #[doc(hidden)] pub fn delete(_: &str) -> Result<bool, CredentialError> { Err(CredentialError::Unsupported) }
    #[doc(hidden)] pub fn write_account(_: &str, _: &str, _: &[u8]) -> Result<(), CredentialError> { Err(CredentialError::Unsupported) }
    #[doc(hidden)] pub fn read_account(_: &str, _: &str) -> Result<Option<Credential>, CredentialError> { Err(CredentialError::Unsupported) }
    #[doc(hidden)] pub fn delete_account(_: &str, _: &str) -> Result<bool, CredentialError> { Err(CredentialError::Unsupported) }
}
