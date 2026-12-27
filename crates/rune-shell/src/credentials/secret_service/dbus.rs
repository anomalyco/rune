use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rune_dbus::{Connection, Error, MatchRule, ObjectPath, Signature, Value};

use super::{
    DeleteItemOutcome, SCHEMA, SecretOps, SecretPayload, delete_account_with, delete_all_with,
    is_missing_object_error_name, is_unknown_method_error_name, read_account_with, read_with,
    write_account_with, write_with,
};
use crate::credentials::{Credential, CredentialError};

const DEST: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const SESSION: &str = "org.freedesktop.Secret.Session";
/// One D-Bus round trip.
const RPC: Duration = Duration::from_secs(25);
/// A prompt the person answers (an unlock password).
const ANSWER: Duration = Duration::from_secs(300);

/// `(session, parameters, value, content type)`, the Secret Service's `Secret` struct (`(oayays)`).
type Secret = (ObjectPath, Vec<u8>, Vec<u8>, String);

fn map_dbus(e: Error) -> CredentialError {
    if matches!(e, Error::TimedOut) {
        return CredentialError::Failed("the Secret Service didn't answer".into());
    }
    if crate::platform::portal::is_unavailable(&e) {
        return CredentialError::Unsupported;
    }
    CredentialError::Failed(e.to_string())
}

#[doc(hidden)] pub fn is_missing_object(e: &Error) -> bool {
    e.error_name().is_some_and(is_missing_object_error_name)
}

#[doc(hidden)] pub fn is_unknown_method(e: &Error) -> bool {
    e.error_name().is_some_and(is_unknown_method_error_name)
}

enum Existing<T> {
    Present(T),
    Missing,
    MaybeMissing(CredentialError),
}

fn map_existing<T>(res: rune_dbus::Result<T>) -> Result<Existing<T>, CredentialError> {
    match res {
        Ok(value) => Ok(Existing::Present(value)),
        Err(e) if is_missing_object(&e) => Ok(Existing::Missing),
        Err(e) if is_unknown_method(&e) => Ok(Existing::MaybeMissing(map_dbus(e))),
        Err(e) => Err(map_dbus(e)),
    }
}

struct Session<'a> {
    conn: &'a Connection,
    path: ObjectPath,
}

impl<'a> Session<'a> {
    fn open(conn: &'a Connection) -> Result<Session<'a>, CredentialError> {
        let (_, path): (Value, ObjectPath) = conn
            .call(
                Some(DEST),
                SERVICE_PATH,
                Some(SERVICE),
                "OpenSession",
                &("plain", Value::Str(String::new())),
                RPC,
            )
            .map_err(map_dbus)?;
        Ok(Session { conn, path })
    }

    /// Shows the prompt at `path` unless it is `/`, and waits for the person's answer: the
    /// prompt's result, or `None` when no prompt was needed.
    fn prompt(&self, path: &str) -> Result<Option<Value>, CredentialError> {
        if path == "/" {
            return Ok(None);
        }
        let rule = MatchRule::signal()
            .sender(DEST)
            .path(path)
            .interface(PROMPT)
            .member("Completed");
        let sub = self.conn.subscribe(rule, RPC).map_err(map_dbus)?;
        let call_res = self
            .conn
            .call::<_, ()>(Some(DEST), path, Some(PROMPT), "Prompt", &("",), RPC);
        if let Err(err) = call_res {
            self.conn.unsubscribe(sub);
            return Err(map_dbus(err));
        }
        let wait_res = self.conn.wait_signal(sub, Some(ANSWER), None);
        self.conn.unsubscribe(sub);
        let message = wait_res.map_err(|_| CredentialError::Denied)?;
        let (dismissed, result): (bool, Value) = message.decode_body().map_err(map_dbus)?;
        if dismissed { Err(CredentialError::Denied) } else { Ok(Some(result)) }
    }

    fn close(self) {
        self.conn
            .call::<_, ()>(Some(DEST), self.path.as_str(), Some(SESSION), "Close", &(), RPC)
            .ok();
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
        let (unlocked, locked): (Vec<ObjectPath>, Vec<ObjectPath>) = self
            .conn
            .call(Some(DEST), SERVICE_PATH, Some(SERVICE), "SearchItems", &(attributes,), RPC)
            .map_err(map_dbus)?;
        Ok((
            unlocked.into_iter().map(ObjectPath::into_inner).collect(),
            locked.into_iter().map(ObjectPath::into_inner).collect(),
        ))
    }

    async fn unlock(&self, objects: &[String]) -> Result<(Vec<String>, String), CredentialError> {
        let mut paths = Vec::with_capacity(objects.len());
        for p in objects {
            paths.push(
                ObjectPath::try_from(p.as_str())
                    .map_err(|e| CredentialError::Failed(e.to_string()))?,
            );
        }
        let (unlocked, prompt): (Vec<ObjectPath>, ObjectPath) = self
            .conn
            .call(Some(DEST), SERVICE_PATH, Some(SERVICE), "Unlock", &(paths,), RPC)
            .map_err(map_dbus)?;
        Ok((unlocked.into_iter().map(ObjectPath::into_inner).collect(), prompt.into_inner()))
    }

    async fn prompt_unlock(&self, prompt: &str) -> Result<Vec<String>, CredentialError> {
        let Some(result) = self.prompt(prompt)? else { return Ok(Vec::new()) };
        let mut unwrapped = result.into_unwrapped();
        match &mut unwrapped {
            Value::Array(sig, items) if sig.as_str() == "o" => std::mem::take(items)
                .into_iter()
                .map(|item| {
                    ObjectPath::try_from(item).map(ObjectPath::into_inner).map_err(|e| {
                        CredentialError::Failed(format!(
                            "Secret Service unlock prompt returned unexpected result: {e}"
                        ))
                    })
                })
                .collect(),
            other => Err(CredentialError::Failed(format!(
                "Secret Service unlock prompt returned unexpected result: {other:?}"
            ))),
        }
    }

    async fn read_alias(&self, alias: &str) -> Result<String, CredentialError> {
        let path: ObjectPath = self
            .conn
            .call(Some(DEST), SERVICE_PATH, Some(SERVICE), "ReadAlias", &(alias,), RPC)
            .map_err(map_dbus)?;
        Ok(path.into_inner())
    }

    async fn create_collection(&self, label: &str, alias: &str) -> Result<(String, String), CredentialError> {
        let props = HashMap::from([("org.freedesktop.Secret.Collection.Label", Value::from(label))]);
        let (made, prompt): (ObjectPath, ObjectPath) = self
            .conn
            .call(
                Some(DEST),
                SERVICE_PATH,
                Some(SERVICE),
                "CreateCollection",
                &(props, alias),
                RPC,
            )
            .map_err(map_dbus)?;
        Ok((made.into_inner(), prompt.into_inner()))
    }

    async fn prompt_object_path(&self, prompt: &str) -> Result<String, CredentialError> {
        let Some(result) = self.prompt(prompt)? else { return Ok("/".into()) };
        ObjectPath::try_from(result)
            .map(ObjectPath::into_inner)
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
        let attributes = Value::Dict(
            Signature::from_static("s"),
            Signature::from_static("s"),
            vec![
                (Value::from("xdg:schema"), Value::from(SCHEMA)),
                (Value::from("service"), Value::from(service)),
                (Value::from("account"), Value::from(account)),
            ],
        );
        let properties = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Value::from(label)),
            ("org.freedesktop.Secret.Item.Attributes", attributes),
        ]);
        let empty: &[u8] = &[];
        let value = (&self.path, empty, secret.as_slice(), "application/octet-stream");
        // `replace`: an item with the same attributes in this collection is updated in place.
        // Zeroize the marshaled request/reply buffers on drop so plaintext secrets do not linger.
        let (made, prompt): (ObjectPath, ObjectPath) = self
            .conn
            .call_with_options(
                Some(DEST),
                collection,
                Some(COLLECTION),
                "CreateItem",
                &(properties, &value, true),
                RPC,
                None,
                true,
            )
            .map_err(map_dbus)?;
        Ok((made.into_inner(), prompt.into_inner()))
    }

    async fn item_modified(&self, item: &str) -> Result<u64, CredentialError> {
        self.conn
            .get_property(DEST, item, ITEM, "Modified", RPC)
            .map_err(map_dbus)
    }

    async fn item_account(&self, item: &str) -> Result<String, CredentialError> {
        let raw: Value = self
            .conn
            .get_property(DEST, item, ITEM, "Attributes", RPC)
            .map_err(map_dbus)?;
        match raw.unwrap_variants() {
            Value::Dict(k, v, entries) if k.as_str() == "s" && v.as_str() == "s" => {
                for (key, val) in entries {
                    if key.as_str() == Some("account") {
                        return Ok(val.as_str().unwrap_or_default().to_owned());
                    }
                }
                Ok(String::new())
            }
            _ => Err(CredentialError::Failed(
                "Secret Service Attributes property had unexpected type".into(),
            )),
        }
    }

    async fn get_secret(&self, item: &str) -> Result<SecretPayload, CredentialError> {
        // `GetSecret` returns a single D-Bus struct `(oayays)`, decoded as a 1-tuple `(Secret,)`.
        // Zeroize wire buffers on drop so plaintext secret bytes do not linger in heap memory.
        let ((_, _, secret, _),): (Secret,) = self
            .conn
            .call_with_options(
                Some(DEST),
                item,
                Some(ITEM),
                "GetSecret",
                &(&self.path,),
                RPC,
                None,
                true,
            )
            .map_err(map_dbus)?;
        Ok(SecretPayload::new(secret))
    }

    async fn delete_item(&self, item: &str) -> Result<DeleteItemOutcome, CredentialError> {
        match map_existing(self.conn.call::<_, ObjectPath>(
            Some(DEST),
            item,
            Some(ITEM),
            "Delete",
            &(),
            RPC,
        ))? {
            Existing::Present(prompt) => Ok(DeleteItemOutcome::Deleted(prompt.into_inner())),
            Existing::Missing => Ok(DeleteItemOutcome::Missing),
            Existing::MaybeMissing(err) => Ok(DeleteItemOutcome::MaybeMissing(err)),
        }
    }

    async fn prompt_unit(&self, prompt: &str) -> Result<(), CredentialError> {
        self.prompt(prompt).map(drop)
    }
}

/// Polls a synchronous `SecretOps` future (whose methods never yield `Poll::Pending`) to completion
/// without pulling in any async runtime.
fn poll_ready<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(val) => val,
        Poll::Pending => unreachable!("synchronous SecretOps future must resolve immediately"),
    }
}

/// Runs `work` on a session of its own, on this (worker) thread.
fn run<T>(work: impl AsyncFnOnce(&Session<'_>) -> Result<T, CredentialError>) -> Result<T, CredentialError> {
    // No session bus means no Secret Service to ask.
    let conn = match Connection::session_timeout(RPC) {
        Ok(conn) => conn,
        Err(Error::TimedOut) => {
            return Err(CredentialError::Failed("the session bus didn't answer".into()));
        }
        Err(_) => return Err(CredentialError::Unsupported),
    };
    let session = match Session::open(&conn) {
        Ok(session) => session,
        Err(err) => {
            conn.close();
            return Err(err);
        }
    };
    let result = poll_ready(work(&session));
    session.close();
    conn.close();
    result
}

/// Unlocks (or makes) the default collection and stores the new item, so a dismissed prompt or
/// a failed `CreateItem` leaves the old one. Once `CreateItem` succeeds the write is done:
/// removing other unlocked items for the service afterwards is a tidy-up whose failure is
/// ignored, and [`read`] picks the newest item if one is left.
#[doc(hidden)] pub fn write(service: &str, account: &str, secret: &[u8]) -> Result<(), CredentialError> {
    run(async |s| write_with(s, service, account, secret).await)
}

#[doc(hidden)] pub fn read(service: &str) -> Result<Option<Credential>, CredentialError> {
    run(async |s| read_with(s, service).await)
}

#[doc(hidden)] pub fn delete(service: &str) -> Result<bool, CredentialError> {
    run(async |s| delete_all_with(s, service).await)
}

#[doc(hidden)] pub fn write_account(
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    run(async |s| write_account_with(s, service, account, secret).await)
}

#[doc(hidden)] pub fn read_account(
    service: &str,
    account: &str,
) -> Result<Option<Credential>, CredentialError> {
    run(async |s| read_account_with(s, service, account).await)
}

#[doc(hidden)] pub fn delete_account(
    service: &str,
    account: &str,
) -> Result<bool, CredentialError> {
    run(async |s| delete_account_with(s, service, account).await)
}
