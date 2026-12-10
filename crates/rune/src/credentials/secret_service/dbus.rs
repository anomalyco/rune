use std::collections::HashMap;
use std::time::Duration;

use futures_lite::StreamExt;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy, fdo};

use super::{
    DeleteItemOutcome, SCHEMA, SecretOps, SecretPayload, delete_account_with, delete_all_with,
    is_missing_object_error_name, is_unknown_method_error_name, read_account_with, read_with,
    write_account_with, write_with,
};
use crate::credentials::{Credential, CredentialError};
use crate::platform::portal::timeout;

const DEST: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
/// One D-Bus round trip.
const RPC: Duration = Duration::from_secs(25);
/// A prompt the person answers (an unlock password).
const ANSWER: Duration = Duration::from_secs(300);

/// `(session, parameters, value, content type)`, the Secret Service's `Secret` struct.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn map_dbus(e: zbus::Error) -> CredentialError {
    if crate::platform::portal::is_unavailable(&e) {
        return CredentialError::Unsupported;
    }
    CredentialError::Failed(e.to_string())
}

pub(in super::super) fn is_missing_object(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::FDO(fdo) => matches!(**fdo, fdo::Error::UnknownObject(_)),
        zbus::Error::MethodError(name, _, _) => is_missing_object_error_name(name.as_str()),
        _ => false,
    }
}

pub(in super::super) fn is_unknown_method(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::FDO(fdo) => matches!(**fdo, fdo::Error::UnknownMethod(_)),
        zbus::Error::MethodError(name, _, _) => is_unknown_method_error_name(name.as_str()),
        _ => false,
    }
}

enum Existing<T> {
    Present(T),
    Missing,
    MaybeMissing(CredentialError),
}

async fn rpc<T>(future: impl Future<Output = zbus::Result<T>>) -> Result<T, CredentialError> {
    timeout(RPC, future)
        .await
        .ok_or_else(|| CredentialError::Failed("the Secret Service didn't answer".into()))?
        .map_err(map_dbus)
}

async fn rpc_existing<T>(
    future: impl Future<Output = zbus::Result<T>>,
) -> Result<Existing<T>, CredentialError> {
    match timeout(RPC, future).await {
        Some(Ok(value)) => Ok(Existing::Present(value)),
        Some(Err(e)) if is_missing_object(&e) => Ok(Existing::Missing),
        Some(Err(e)) if is_unknown_method(&e) => Ok(Existing::MaybeMissing(map_dbus(e))),
        Some(Err(e)) => Err(map_dbus(e)),
        None => Err(CredentialError::Failed("the Secret Service didn't answer".into())),
    }
}

struct Session<'a> {
    conn: &'a Connection,
    service: Proxy<'a>,
    path: OwnedObjectPath,
}

impl<'a> Session<'a> {
    async fn open(conn: &'a Connection) -> Result<Session<'a>, CredentialError> {
        let service = rpc(Box::pin(Proxy::new(conn, DEST, SERVICE_PATH, SERVICE))).await?;
        let (_, path): (OwnedValue, OwnedObjectPath) =
            rpc(service.call("OpenSession", &("plain", Value::from("")))).await?;
        Ok(Session { conn, service, path })
    }

    async fn proxy<'b>(
        &'b self,
        path: &'b str,
        interface: &'static str,
    ) -> Result<Proxy<'b>, CredentialError> {
        rpc(Box::pin(Proxy::new(self.conn, DEST, path, interface))).await
    }

    /// Shows the prompt at `path` unless it is `/`, and waits for the person's answer: the
    /// prompt's result, or `None` when no prompt was needed.
    async fn prompt(&self, path: &str) -> Result<Option<OwnedValue>, CredentialError> {
        if path == "/" {
            return Ok(None);
        }
        Box::pin(self.prompt_inner(path)).await
    }

    async fn prompt_inner(&self, path: &str) -> Result<Option<OwnedValue>, CredentialError> {
        let prompt = self.proxy(path, PROMPT).await?;
        let mut completed = rpc(prompt.receive_signal("Completed")).await?;
        rpc(prompt.call::<_, _, ()>("Prompt", &("",))).await?;
        let message = timeout(ANSWER, completed.next()).await.flatten().ok_or(CredentialError::Denied)?;
        let (dismissed, result): (bool, OwnedValue) = message.body().deserialize().map_err(map_dbus)?;
        if dismissed { Err(CredentialError::Denied) } else { Ok(Some(result)) }
    }

    async fn close(self) {
        if let Ok(session) = Box::pin(Proxy::new(
            self.conn,
            DEST,
            self.path,
            "org.freedesktop.Secret.Session",
        ))
        .await
        {
            let _ = timeout(RPC, session.call::<_, _, ()>("Close", &())).await;
        }
    }
}

impl SecretOps for Session<'_> {
    async fn search_items(
        &self,
        service: &str,
        account: Option<&str>,
    ) -> Result<(Vec<String>, Vec<String>), CredentialError> {
        let mut attributes = HashMap::with_capacity(2 + usize::from(account.is_some()));
        attributes.insert("xdg:schema", SCHEMA);
        attributes.insert("service", service);
        if let Some(account) = account {
            attributes.insert("account", account);
        }
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            rpc(self.service.call("SearchItems", &(attributes,))).await?;
        Ok((
            unlocked.into_iter().map(|p| p.to_string()).collect(),
            locked.into_iter().map(|p| p.to_string()).collect(),
        ))
    }

    async fn unlock(&self, objects: &[String]) -> Result<(Vec<String>, String), CredentialError> {
        let mut paths = Vec::with_capacity(objects.len());
        for p in objects {
            paths.push(
                OwnedObjectPath::try_from(p.as_str())
                    .map_err(|e| CredentialError::Failed(e.to_string()))?,
            );
        }
        let (unlocked, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
            rpc(self.service.call("Unlock", &(paths,))).await?;
        Ok((unlocked.into_iter().map(|p| p.to_string()).collect(), prompt.to_string()))
    }

    async fn prompt_unlock(&self, prompt: &str) -> Result<Vec<String>, CredentialError> {
        let Some(result) = self.prompt(prompt).await? else { return Ok(Vec::new()) };
        Vec::<OwnedObjectPath>::try_from(result)
            .map(|paths| paths.into_iter().map(|p| p.to_string()).collect())
            .map_err(|e| CredentialError::Failed(format!("Secret Service unlock prompt returned unexpected result: {e}")))
    }

    async fn read_alias(&self, alias: &str) -> Result<String, CredentialError> {
        let path: OwnedObjectPath = rpc(self.service.call("ReadAlias", &(alias,))).await?;
        Ok(path.to_string())
    }

    async fn create_collection(&self, label: &str, alias: &str) -> Result<(String, String), CredentialError> {
        let props = HashMap::from([("org.freedesktop.Secret.Collection.Label", Value::from(label))]);
        let (made, prompt): (OwnedObjectPath, OwnedObjectPath) =
            rpc(self.service.call("CreateCollection", &(props, alias))).await?;
        Ok((made.to_string(), prompt.to_string()))
    }

    async fn prompt_object_path(&self, prompt: &str) -> Result<String, CredentialError> {
        let Some(result) = self.prompt(prompt).await? else { return Ok("/".into()) };
        OwnedObjectPath::try_from(result)
            .map(|p| p.to_string())
            .map_err(|e| CredentialError::Failed(format!("Secret Service prompt returned unexpected result: {e}")))
    }

    async fn create_item(
        &self,
        collection: &str,
        service: &str,
        account: &str,
        label: &str,
        secret: &SecretPayload,
    ) -> Result<(String, String), CredentialError> {
        let collection = self.proxy(collection, COLLECTION).await?;
        let attributes = HashMap::from([("xdg:schema", SCHEMA), ("service", service), ("account", account)]);
        let properties = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Value::from(label)),
            ("org.freedesktop.Secret.Item.Attributes", Value::from(attributes)),
        ]);
        let empty: &[u8] = &[];
        let value = (&self.path, empty, secret.as_slice(), "application/octet-stream");
        // `replace`: an item with the same attributes in this collection is updated in place.
        let (made, prompt): (OwnedObjectPath, OwnedObjectPath) =
            rpc(collection.call("CreateItem", &(properties, &value, true))).await?;
        Ok((made.to_string(), prompt.to_string()))
    }

    async fn item_modified(&self, item: &str) -> Result<u64, CredentialError> {
        let item = self.proxy(item, ITEM).await?;
        rpc(item.get_property("Modified")).await
    }

    async fn item_account(&self, item: &str) -> Result<String, CredentialError> {
        let item = self.proxy(item, ITEM).await?;
        let mut attributes: HashMap<String, String> = rpc(item.get_property("Attributes")).await?;
        Ok(attributes.remove("account").unwrap_or_default())
    }

    async fn get_secret(&self, item: &str) -> Result<SecretPayload, CredentialError> {
        let item = self.proxy(item, ITEM).await?;
        let (_, _, secret, _): Secret = rpc(item.call("GetSecret", &(&self.path,))).await?;
        Ok(SecretPayload::new(secret))
    }

    async fn delete_item(&self, item: &str) -> Result<DeleteItemOutcome, CredentialError> {
        let proxy = match rpc_existing(Box::pin(Proxy::new(self.conn, DEST, item, ITEM))).await? {
            Existing::Present(proxy) => proxy,
            Existing::Missing => return Ok(DeleteItemOutcome::Missing),
            Existing::MaybeMissing(err) => return Ok(DeleteItemOutcome::MaybeMissing(err)),
        };
        match rpc_existing(proxy.call::<_, _, OwnedObjectPath>("Delete", &())).await? {
            Existing::Present(prompt) => Ok(DeleteItemOutcome::Deleted(prompt.to_string())),
            Existing::Missing => Ok(DeleteItemOutcome::Missing),
            Existing::MaybeMissing(err) => Ok(DeleteItemOutcome::MaybeMissing(err)),
        }
    }

    async fn prompt_unit(&self, prompt: &str) -> Result<(), CredentialError> {
        self.prompt(prompt).await.map(drop)
    }
}

/// Runs `work` on a session of its own, on this (worker) thread.
fn run<T>(work: impl AsyncFnOnce(&Session<'_>) -> Result<T, CredentialError>) -> Result<T, CredentialError> {
    async_io::block_on(async {
        // No session bus means no Secret Service to ask.
        let conn = match timeout(RPC, Box::pin(Connection::session())).await {
            Some(Ok(conn)) => conn,
            Some(Err(_)) => return Err(CredentialError::Unsupported),
            None => return Err(CredentialError::Failed("the session bus didn't answer".into())),
        };
        let session = Box::pin(Session::open(&conn)).await?;
        let result = Box::pin(work(&session)).await;
        Box::pin(session.close()).await;
        conn.close().await.ok();
        result
    })
}

/// Unlocks (or makes) the default collection and stores the new item, so a dismissed prompt or
/// a failed `CreateItem` leaves the old one. Once `CreateItem` succeeds the write is done:
/// removing other unlocked items for the service afterwards is a tidy-up whose failure is
/// ignored, and [`read`] picks the newest item if one is left.
pub(in super::super) fn write(service: &str, account: &str, secret: &[u8]) -> Result<(), CredentialError> {
    run(async |s| write_with(s, service, account, secret).await)
}

pub(in super::super) fn read(service: &str) -> Result<Option<Credential>, CredentialError> {
    run(async |s| read_with(s, service).await)
}

pub(in super::super) fn delete(service: &str) -> Result<bool, CredentialError> {
    run(async |s| delete_all_with(s, service).await)
}

pub(in super::super) fn write_account(
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    run(async |s| write_account_with(s, service, account, secret).await)
}

pub(in super::super) fn read_account(
    service: &str,
    account: &str,
) -> Result<Option<Credential>, CredentialError> {
    run(async |s| read_account_with(s, service, account).await)
}

pub(in super::super) fn delete_account(
    service: &str,
    account: &str,
) -> Result<bool, CredentialError> {
    run(async |s| delete_account_with(s, service, account).await)
}
