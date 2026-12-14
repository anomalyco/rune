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
//! has a headless run (`--snap`, `--script`, `--tree`, `--html`; [`crate::tooling::headless_run`]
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
#[cfg(not(test))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use zeroize::Zeroizing;

#[cfg(test)]
mod account_tests;
#[cfg(any(test, target_os = "android"))]
pub(crate) mod android;
#[cfg(test)]
mod android_tests;
#[cfg(any(test, target_vendor = "apple"))]
mod apple;
#[cfg(test)]
mod delete_tests;
#[cfg(any(test, all(target_os = "linux", feature = "dbus")))]
mod secret_service;
#[cfg(test)]
mod tests;
#[cfg(any(test, target_os = "windows"))]
mod windows;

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
    account: String,
    secret: Zeroizing<Vec<u8>>,
}

impl Credential {
    pub(crate) fn new(account: String, secret: Vec<u8>) -> Self {
        Self::from_zeroizing(account, Zeroizing::new(secret))
    }

    pub(crate) fn from_zeroizing(account: String, secret: Zeroizing<Vec<u8>>) -> Self {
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

type Memory = Arc<Mutex<BTreeMap<String, BTreeMap<String, Credential>>>>;

#[derive(Clone)]
enum Store {
    System,
    Memory(Memory),
}

/// A credential store. See the [module docs](self).
#[derive(Clone)]
pub struct Credentials {
    store: Store,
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
}

#[cfg(not(test))]
static HEADLESS_RUNTIME: AtomicBool = AtomicBool::new(false);
// Per test thread, so tests that start headless runs don't change what other tests see.
#[cfg(test)]
thread_local!(static HEADLESS_RUNTIME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
// Thread-local scope for fallible `try_run*` headless runs across all builds (including
// integration tests and downstream `cargo test`, where `cfg!(test)` inside `rune` is false).
thread_local!(static SCOPED_HEADLESS_RUNTIME: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) });
// Count of active `HeadlessRuntimeGuard` instances across all threads so worker threads calling
// standalone `open_path` / `reveal_path` during a scoped `try_run*` stay suppressed without
// weakening thread-local `headless_runtime_noted()` isolation.
static ACTIVE_SCOPED_HEADLESS: AtomicUsize = AtomicUsize::new(0);

/// Scopes headless runtime and headless audio flags to the current thread, restoring both on drop
/// (including during unwind) without latching the process-wide atomics.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
pub(crate) struct HeadlessRuntimeGuard {
    prev_runtime: Option<bool>,
    prev_core: Option<bool>,
    #[cfg(feature = "media")]
    prev_audio: Option<bool>,
}

#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
impl HeadlessRuntimeGuard {
    pub(crate) fn enter() -> Self {
        let prev_runtime = SCOPED_HEADLESS_RUNTIME.with(|slot| slot.replace(Some(true)));
        let prev_core = rune_core::headless::swap_headless_for_thread(Some(true));
        rune_core::headless::enter_scoped_headless();
        #[cfg(feature = "media")]
        let prev_audio = crate::audio::swap_headless_audio_for_thread(Some(true));
        ACTIVE_SCOPED_HEADLESS.fetch_add(1, Ordering::Relaxed);
        Self {
            prev_runtime,
            prev_core,
            #[cfg(feature = "media")]
            prev_audio,
        }
    }
}

impl Drop for HeadlessRuntimeGuard {
    fn drop(&mut self) {
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(self.prev_audio);
        rune_core::headless::set_headless_for_thread(self.prev_core);
        rune_core::headless::exit_scoped_headless();
        SCOPED_HEADLESS_RUNTIME.with(|slot| slot.set(self.prev_runtime));
        ACTIVE_SCOPED_HEADLESS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Called by Rune's headless entry points (a scripted or snapshot run, the HTML export,
/// `App::headless_runtime`) before the app's state is made: from then on
/// [`Credentials::system`] is the in-memory store. Never called for a window, an overlay or an
/// app's own `Runtime::new`.
pub(crate) fn note_headless_runtime() {
    if SCOPED_HEADLESS_RUNTIME.with(std::cell::Cell::get) == Some(true) {
        return;
    }
    #[cfg(not(test))]
    {
        HEADLESS_RUNTIME.store(true, Ordering::Relaxed);
        rune_core::headless::set_headless(true);
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio(true);
    }
    #[cfg(test)]
    {
        HEADLESS_RUNTIME.with(|h| h.set(true));
        rune_core::headless::set_headless_for_thread(Some(true));
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(Some(true));
    }
}

/// Whether [`note_headless_runtime`] ran (or a scoped headless run is active on this thread).
pub(crate) fn headless_runtime_noted() -> bool {
    if let Some(scoped) = SCOPED_HEADLESS_RUNTIME.with(std::cell::Cell::get) {
        return scoped;
    }
    #[cfg(not(test))]
    { HEADLESS_RUNTIME.load(Ordering::Relaxed) }
    #[cfg(test)]
    { HEADLESS_RUNTIME.with(std::cell::Cell::get) }
}

/// Whether any thread currently holds a [`HeadlessRuntimeGuard`] (scoped headless `try_run*`).
pub(crate) fn any_scoped_headless_active() -> bool {
    ACTIVE_SCOPED_HEADLESS.load(Ordering::Relaxed) > 0
}

fn headless() -> bool {
    cfg!(test)
        || headless_runtime_noted()
        || rune_core::env::var(MEMORY_ENV).is_some_and(|v| v == "memory")
        || crate::tooling::headless_run().is_some()
        || crate::is_headless()
}

fn check(name: &str) -> Result<(), CredentialError> {
    if name.is_empty() { return Err(CredentialError::Empty) }
    if name.contains('\0') { return Err(CredentialError::Invalid) }
    Ok(())
}

fn lock(map: &Memory) -> std::sync::MutexGuard<'_, BTreeMap<String, BTreeMap<String, Credential>>> {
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
mod system {
    use super::{Credential, CredentialError};

    pub(super) fn write(_: &str, _: &str, _: &[u8]) -> Result<(), CredentialError> { Err(CredentialError::Unsupported) }
    pub(super) fn read(_: &str) -> Result<Option<Credential>, CredentialError> { Err(CredentialError::Unsupported) }
    pub(super) fn delete(_: &str) -> Result<bool, CredentialError> { Err(CredentialError::Unsupported) }
    pub(super) fn write_account(_: &str, _: &str, _: &[u8]) -> Result<(), CredentialError> { Err(CredentialError::Unsupported) }
    pub(super) fn read_account(_: &str, _: &str) -> Result<Option<Credential>, CredentialError> { Err(CredentialError::Unsupported) }
    pub(super) fn delete_account(_: &str, _: &str) -> Result<bool, CredentialError> { Err(CredentialError::Unsupported) }
}
