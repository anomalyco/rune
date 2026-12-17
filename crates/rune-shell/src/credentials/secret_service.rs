//! The freedesktop Secret Service over D-Bus (GNOME Keyring, KWallet, KeePassXC): one item per
//! service in the default collection, with the attributes `xdg:schema` ([`SCHEMA`]), `service`
//! and `account`, so `secret-tool lookup xdg:schema dev.rune.Credential service <service>` finds
//! it. The schema keeps Rune's items apart from other apps' that also key by `service` (the
//! `keyring` crate's, say). Secrets travel over the session bus in the `plain` session, as
//! libsecret's do without its optional encryption. A locked collection or item is unlocked
//! through the service's own prompt.

use std::borrow::Cow;
use std::collections::HashSet;

use rune_core::zeroize::Zeroizing;

use super::{Credential, CredentialError};

/// The `xdg:schema` attribute of every item Rune stores, as libsecret names its schemas.
#[doc(hidden)] pub const SCHEMA: &str = "dev.rune.Credential";

/// Whether a D-Bus error name unambiguously reports that a Secret Service item object path no
/// longer exists (for example, when removed concurrently after `SearchItems` returned it).
#[doc(hidden)] pub fn is_missing_object_error_name(name: &str) -> bool {
    matches!(
        name,
        "org.freedesktop.Secret.Error.NoSuchObject" | "org.freedesktop.DBus.Error.UnknownObject"
    )
}

/// Whether a D-Bus error name is `org.freedesktop.DBus.Error.UnknownMethod`. GDBus (used by
/// `gnome-keyring`) returns `UnknownMethod` ("Object does not exist at path") when an item is
/// unexported concurrently between `SearchItems` and `Item.Delete`.
#[doc(hidden)] pub fn is_unknown_method_error_name(name: &str) -> bool {
    name == "org.freedesktop.DBus.Error.UnknownMethod"
}

/// Outcome of attempting to delete a single Secret Service item object path.
#[doc(hidden)] pub enum DeleteItemOutcome {
    /// The daemon accepted the delete (`"/"` when no prompt is required).
    Deleted(String),
    /// The daemon unambiguously reported the item path absent (`NoSuchObject` / `UnknownObject`).
    Missing,
    /// The daemon returned `org.freedesktop.DBus.Error.UnknownMethod`; callers re-run
    /// `SearchItems` to distinguish concurrent unexport from a real daemon error.
    MaybeMissing(CredentialError),
}

/// Plaintext secret bytes that zero themselves on drop, including across early returns, future
/// cancellation, and panics.
#[doc(hidden)] pub struct SecretPayload(Zeroizing<Vec<u8>>);

impl SecretPayload {
    #[doc(hidden)] pub fn new(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    #[doc(hidden)] pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }

    #[doc(hidden)] pub fn into_zeroizing(self) -> Zeroizing<Vec<u8>> {
        self.0
    }
}

/// Minimal seam over the freedesktop Secret Service D-Bus protocol so unit tests can drive unlock
/// verification, prompt results, cross-collection tidy-up, and secret zeroing without a live
/// session bus or keyring daemon.
#[doc(hidden)] pub trait SecretOps {
    async fn search_items(
        &self,
        service: &str,
        account: Option<&str>,
    ) -> Result<(Vec<String>, Vec<String>), CredentialError>;
    async fn unlock(&self, objects: &[String]) -> Result<(Vec<String>, String), CredentialError>;
    async fn prompt_unlock(&self, prompt: &str) -> Result<Vec<String>, CredentialError>;
    async fn read_alias(&self, alias: &str) -> Result<String, CredentialError>;
    async fn create_collection(&self, label: &str, alias: &str) -> Result<(String, String), CredentialError>;
    async fn prompt_object_path(&self, prompt: &str) -> Result<String, CredentialError>;
    async fn create_item(
        &self,
        collection: &str,
        service: &str,
        account: &str,
        label: &str,
        secret: &SecretPayload,
    ) -> Result<(String, String), CredentialError>;
    async fn item_modified(&self, item: &str) -> Result<u64, CredentialError>;
    async fn item_account(&self, item: &str) -> Result<String, CredentialError>;
    async fn get_secret(&self, item: &str) -> Result<SecretPayload, CredentialError>;
    /// Deletes `item`, distinguishing accepted deletion, unambiguous absence, and
    /// `org.freedesktop.DBus.Error.UnknownMethod` requiring a `SearchItems` re-check.
    async fn delete_item(&self, item: &str) -> Result<DeleteItemOutcome, CredentialError>;
    async fn prompt_unit(&self, prompt: &str) -> Result<(), CredentialError>;
}

/// Unlocks every object path in `objects` per Secret Service 0.2 `Service.Unlock`: checks both
/// the immediately-unlocked list and the prompt's `Completed` result so a partial or refused
/// unlock returns [`CredentialError::Denied`].
async fn unlock_with<O: SecretOps>(ops: &O, objects: &[String]) -> Result<(), CredentialError> {
    if objects.is_empty() {
        return Ok(());
    }
    let (already_unlocked, prompt) = ops.unlock(objects).await?;
    if prompt == "/" && objects.len() == 1 {
        return if already_unlocked.iter().any(|path| path == &objects[0]) {
            Ok(())
        } else {
            Err(CredentialError::Denied)
        };
    }
    let mut unlocked: HashSet<String> = already_unlocked.into_iter().collect();
    if prompt != "/" {
        // Cold prompt branch: box the sub-future so prompt/signal-stream state does not bloat
        // `unlock_with`'s stack frame.
        unlocked.extend(Box::pin(ops.prompt_unlock(&prompt)).await?);
    }
    if objects.iter().all(|path| unlocked.contains(path)) {
        Ok(())
    } else {
        Err(CredentialError::Denied)
    }
}

/// The items stored for `service` (and, when `account` is `Some`, that exact account): every
/// one, unlocked (with the service's prompt), or with `unlock` false, only those already unlocked.
async fn items_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: Option<&str>,
    unlock: bool,
) -> Result<Vec<String>, CredentialError> {
    let (mut unlocked, locked) = ops.search_items(service, account).await?;
    if unlock && !locked.is_empty() {
        // Cold locked-items branch: box `unlock_with` so unlock + prompt futures stay off
        // `items_with`'s stack frame on the already-unlocked hot path.
        Box::pin(unlock_with(ops, &locked)).await?;
        unlocked.extend(locked);
    }
    Ok(unlocked)
}

/// Cold path for creating the default collection when none exists yet.
async fn create_default_collection_with<O: SecretOps>(ops: &O) -> Result<String, CredentialError> {
    let (made, prompt) = ops.create_collection("Login", "default").await?;
    let from_prompt = if prompt == "/" {
        None
    } else {
        let p = Box::pin(ops.prompt_object_path(&prompt)).await?;
        (p != "/").then_some(p)
    };
    let path = if let Some(p) = from_prompt {
        p
    } else if made != "/" {
        made
    } else {
        ops.read_alias("default").await?
    };
    if path == "/" {
        return Err(CredentialError::Denied);
    }
    Ok(path)
}

/// The default collection, unlocked; made (with the service's prompt) when there is none.
async fn collection_with<O: SecretOps>(ops: &O) -> Result<String, CredentialError> {
    let mut path = ops.read_alias("default").await?;
    if path == "/" {
        path = Box::pin(create_default_collection_with(ops)).await?;
    }
    Box::pin(unlock_with(ops, std::slice::from_ref(&path))).await?;
    Ok(path)
}

async fn item_exists_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: Option<&str>,
    item: &str,
) -> Result<bool, CredentialError> {
    let (unlocked, locked) = ops.search_items(service, account).await?;
    Ok(unlocked.iter().chain(locked.iter()).any(|p| p == item))
}

/// Deletes every matching item for `service` (and, when `account` is `Some`, that exact
/// account), or with `keep_path`, every unlocked matching item whose object path is not
/// `keep_path` (a write's tidy-up, which removes duplicates in other collections without
/// prompting to unlock locked ones).
async fn delete_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: Option<&str>,
    keep_path: Option<&str>,
) -> Result<bool, CredentialError> {
    let mut deleted = false;
    for item in items_with(ops, service, account, keep_path.is_none()).await? {
        if keep_path == Some(item.as_str()) {
            continue;
        }
        let prompt = match ops.delete_item(&item).await? {
            DeleteItemOutcome::Deleted(prompt) => prompt,
            DeleteItemOutcome::Missing => continue,
            DeleteItemOutcome::MaybeMissing(err) => {
                if Box::pin(item_exists_with(ops, service, account, &item)).await? {
                    return Err(err);
                }
                continue;
            }
        };
        if prompt != "/" {
            Box::pin(ops.prompt_unit(&prompt)).await?;
        }
        deleted = true;
    }
    Ok(deleted)
}

async fn write_scoped_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: &str,
    secret: &[u8],
    tidy_account: Option<&str>,
) -> Result<(), CredentialError> {
    let collection = Box::pin(collection_with(ops)).await?;
    let label = if account.is_empty() {
        Cow::Borrowed(service)
    } else {
        Cow::Owned([account, " @ ", service].concat())
    };
    let payload = SecretPayload::new(secret.to_vec());
    let (made, prompt) = ops.create_item(&collection, service, account, &label, &payload).await?;
    drop(payload);
    let created_path = if prompt == "/" {
        made
    } else {
        let from_prompt = Box::pin(ops.prompt_object_path(&prompt)).await?;
        if from_prompt != "/" { from_prompt } else { made }
    };
    // Committed: tidy up any other unlocked matching items (other accounts or duplicates in
    // other collections for service-wide writes; only same-account duplicates in other
    // collections for exact-account writes). If a daemon did not return the created item's
    // path, skip tidy-up rather than risk deleting the item just stored.
    if created_path != "/" {
        Box::pin(delete_with(ops, service, tidy_account, Some(&created_path))).await.ok();
    }
    Ok(())
}

#[doc(hidden)] pub async fn write_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    write_scoped_with(ops, service, account, secret, None).await
}

#[doc(hidden)] pub async fn write_account_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    write_scoped_with(ops, service, account, secret, Some(account)).await
}

async fn read_matching_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: Option<&str>,
) -> Result<Option<Credential>, CredentialError> {
    // The most recently modified item, then the greatest path, so several items (a write's
    // tidy-up that failed, or items in more than one collection) always give the same answer.
    let mut newest: Option<(u64, String)> = None;
    for path in items_with(ops, service, account, true).await? {
        let modified = ops.item_modified(&path).await?;
        if newest.as_ref().is_none_or(|(m, p)| (modified, path.as_str()) > (*m, p.as_str())) {
            newest = Some((modified, path));
        }
    }
    let Some((_, path)) = newest else { return Ok(None) };
    let account = ops.item_account(&path).await?;
    // Last, so the secret goes straight into `Credential`, which keeps it zeroed on drop.
    let secret = ops.get_secret(&path).await?;
    Ok(Some(Credential::from_zeroizing(account, secret.into_zeroizing())))
}

#[doc(hidden)] pub async fn read_with<O: SecretOps>(ops: &O, service: &str) -> Result<Option<Credential>, CredentialError> {
    read_matching_with(ops, service, None).await
}

#[doc(hidden)] pub async fn read_account_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: &str,
) -> Result<Option<Credential>, CredentialError> {
    read_matching_with(ops, service, Some(account)).await
}

#[doc(hidden)] pub async fn delete_all_with<O: SecretOps>(ops: &O, service: &str) -> Result<bool, CredentialError> {
    delete_with(ops, service, None, None).await
}

#[doc(hidden)] pub async fn delete_account_with<O: SecretOps>(
    ops: &O,
    service: &str,
    account: &str,
) -> Result<bool, CredentialError> {
    delete_with(ops, service, Some(account), None).await
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod dbus;

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use dbus::{delete, delete_account, read, read_account, write, write_account};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use dbus::{is_missing_object, is_unknown_method};
