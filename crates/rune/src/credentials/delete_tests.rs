use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Barrier;
use std::task::{Context, Poll, Waker};

use super::secret_service::{
    DeleteItemOutcome, SecretOps, SecretPayload, delete_all_with, is_missing_object_error_name,
    is_unknown_method_error_name,
};
use super::{CredentialError, Credentials};

#[test]
fn memory_delete_reports_absent_removed_and_idempotent_second_delete() {
    let store = Credentials::memory();
    assert_eq!(store.delete("com.example.absent"), Ok(false));

    assert_eq!(store.write("com.example.api", "me", b"token"), Ok(()));
    assert_eq!(store.delete("com.example.api"), Ok(true));
    assert_eq!(store.delete("com.example.api"), Ok(false));
    assert_eq!(store.read("com.example.api"), Ok(None));

    assert_eq!(store.delete(""), Err(CredentialError::Empty));
    assert_eq!(store.delete("bad\0service"), Err(CredentialError::Invalid));
}

#[test]
fn memory_concurrent_deletes_report_true_exactly_once() {
    const THREADS: usize = 8;
    let store = Credentials::memory();
    assert_eq!(store.write("com.example.race", "me", b"secret"), Ok(()));
    let barrier = Barrier::new(THREADS);

    let (removed_count, absent_count) = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let s = store.clone();
                let b = &barrier;
                scope.spawn(move || {
                    b.wait();
                    s.delete("com.example.race")
                })
            })
            .collect();
        let mut removed = 0;
        let mut absent = 0;
        for handle in handles {
            match handle.join() {
                Ok(Ok(true)) => removed += 1,
                Ok(Ok(false)) => absent += 1,
                other => panic!("unexpected concurrent delete outcome: {other:?}"),
            }
        }
        (removed, absent)
    });

    assert_eq!((removed_count, absent_count), (1, THREADS - 1));
    assert_eq!(store.read("com.example.race"), Ok(None));
    assert_eq!(store.delete("com.example.race"), Ok(false));
}

#[cfg(target_os = "windows")]
#[test]
fn windows_delete_result_maps_not_found_and_errors() {
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_NOT_FOUND,
    };

    use super::windows::delete_result_from_error;

    assert_eq!(delete_result_from_error(ERROR_NOT_FOUND), Ok(false));
    assert_eq!(
        delete_result_from_error(ERROR_ACCESS_DENIED),
        Err(CredentialError::Denied)
    );
    assert_eq!(
        delete_result_from_error(ERROR_INVALID_PARAMETER),
        Err(CredentialError::Failed(format!(
            "CredDeleteW failed ({ERROR_INVALID_PARAMETER})"
        ))),
    );
}

#[test]
fn secret_service_error_names_distinguish_missing_and_unknown_method() {
    assert!(is_missing_object_error_name(
        "org.freedesktop.Secret.Error.NoSuchObject"
    ));
    assert!(is_missing_object_error_name(
        "org.freedesktop.DBus.Error.UnknownObject"
    ));
    assert!(!is_missing_object_error_name(
        "org.freedesktop.DBus.Error.UnknownMethod"
    ));
    assert!(!is_missing_object_error_name(
        "org.freedesktop.DBus.Error.ServiceUnknown"
    ));
    assert!(!is_missing_object_error_name(
        "org.freedesktop.DBus.Error.AccessDenied"
    ));
    assert!(!is_missing_object_error_name(
        "org.freedesktop.Secret.Error.IsLocked"
    ));

    assert!(is_unknown_method_error_name(
        "org.freedesktop.DBus.Error.UnknownMethod"
    ));
    assert!(!is_unknown_method_error_name(
        "org.freedesktop.DBus.Error.UnknownObject"
    ));
    assert!(!is_unknown_method_error_name(
        "org.freedesktop.Secret.Error.NoSuchObject"
    ));
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn secret_service_dbus_error_classifiers_match_method_errors() {
    use rune_dbus::Error;

    use super::secret_service::{is_missing_object, is_unknown_method};

    let err = |name: &str, msg: &str| Error::MethodError {
        name: name.to_owned(),
        message: Some(msg.to_owned()),
    };
    let unknown_obj = err("org.freedesktop.DBus.Error.UnknownObject", "gone");
    let no_such_obj = err("org.freedesktop.Secret.Error.NoSuchObject", "gone");
    let unknown_method = err("org.freedesktop.DBus.Error.UnknownMethod", "no object");
    let unavailable = err("org.freedesktop.DBus.Error.ServiceUnknown", "absent");
    let denied = err("org.freedesktop.DBus.Error.AccessDenied", "no");
    assert!(is_missing_object(&unknown_obj));
    assert!(is_missing_object(&no_such_obj));
    assert!(!is_missing_object(&unknown_method));
    assert!(!is_missing_object(&unavailable));
    assert!(!is_missing_object(&denied));

    assert!(is_unknown_method(&unknown_method));
    assert!(!is_unknown_method(&unknown_obj));
    assert!(!is_unknown_method(&unavailable));
    assert!(!is_unknown_method(&denied));
}

struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[derive(Clone)]
enum DeleteScript {
    /// Remove the item immediately (if present) and return `Deleted("/")`.
    Immediate,
    /// Require a prompt; remove the item only when `prompt_unit` succeeds.
    Prompt(String, Result<(), CredentialError>),
    /// Simulate GDBus `gnome-keyring` returning `UnknownMethod` (optionally unexporting first).
    UnknownMethod {
        remove_item: bool,
        relock: bool,
        err: CredentialError,
    },
    /// Fail `Item.Delete` with `err` without removing the item.
    Fail(CredentialError),
}

struct RaceSecretOps {
    items: RefCell<BTreeSet<String>>,
    locked_items: RefCell<BTreeSet<String>>,
    yield_after_search: bool,
    scripts: RefCell<BTreeMap<String, DeleteScript>>,
    pending_prompt_deletes: RefCell<BTreeMap<String, (String, Result<(), CredentialError>)>>,
    secret_reads: Cell<usize>,
    search_calls: Cell<usize>,
    unlock_calls: Cell<usize>,
    delete_calls: Cell<usize>,
}

impl RaceSecretOps {
    fn with_items(items: &[&str], yield_after_search: bool) -> Self {
        Self {
            items: RefCell::new(items.iter().map(|&s| s.to_owned()).collect()),
            locked_items: RefCell::new(BTreeSet::new()),
            yield_after_search,
            scripts: RefCell::new(BTreeMap::new()),
            pending_prompt_deletes: RefCell::new(BTreeMap::new()),
            secret_reads: Cell::new(0),
            search_calls: Cell::new(0),
            unlock_calls: Cell::new(0),
            delete_calls: Cell::new(0),
        }
    }

    fn set_script(&self, item: &str, script: DeleteScript) {
        self.scripts.borrow_mut().insert(item.to_owned(), script);
    }
}

impl SecretOps for RaceSecretOps {
    async fn search_items(
        &self,
        _service: &str,
        _account: Option<&str>,
    ) -> Result<(Vec<String>, Vec<String>), CredentialError> {
        self.search_calls.set(self.search_calls.get() + 1);
        let unlocked: Vec<String> = self.items.borrow().iter().cloned().collect();
        let locked: Vec<String> = self.locked_items.borrow().iter().cloned().collect();
        if self.yield_after_search {
            YieldOnce(false).await;
        }
        Ok((unlocked, locked))
    }

    async fn unlock(&self, _objects: &[String]) -> Result<(Vec<String>, String), CredentialError> {
        self.unlock_calls.set(self.unlock_calls.get() + 1);
        Ok((Vec::new(), "/".into()))
    }

    async fn prompt_unlock(&self, _prompt: &str) -> Result<Vec<String>, CredentialError> {
        Ok(Vec::new())
    }

    async fn read_alias(&self, _alias: &str) -> Result<String, CredentialError> {
        Ok("/".into())
    }

    async fn create_collection(
        &self,
        _label: &str,
        _alias: &str,
    ) -> Result<(String, String), CredentialError> {
        Ok(("/".into(), "/".into()))
    }

    async fn prompt_object_path(&self, _prompt: &str) -> Result<String, CredentialError> {
        Ok("/".into())
    }

    async fn create_item(
        &self,
        _collection: &str,
        _service: &str,
        _account: &str,
        _label: &str,
        _secret: &SecretPayload,
    ) -> Result<(String, String), CredentialError> {
        Ok(("/".into(), "/".into()))
    }

    async fn item_modified(&self, _item: &str) -> Result<u64, CredentialError> {
        self.secret_reads.set(self.secret_reads.get() + 1);
        Ok(0)
    }

    async fn item_account(&self, _item: &str) -> Result<String, CredentialError> {
        self.secret_reads.set(self.secret_reads.get() + 1);
        Ok(String::new())
    }

    async fn get_secret(&self, _item: &str) -> Result<SecretPayload, CredentialError> {
        self.secret_reads.set(self.secret_reads.get() + 1);
        Ok(SecretPayload::new(Vec::new()))
    }

    async fn delete_item(&self, item: &str) -> Result<DeleteItemOutcome, CredentialError> {
        self.delete_calls.set(self.delete_calls.get() + 1);
        let script = self
            .scripts
            .borrow()
            .get(item)
            .cloned()
            .unwrap_or(DeleteScript::Immediate);
        match script {
            DeleteScript::Immediate => {
                if self.items.borrow_mut().remove(item) {
                    Ok(DeleteItemOutcome::Deleted("/".into()))
                } else {
                    Ok(DeleteItemOutcome::Missing)
                }
            }
            DeleteScript::Prompt(prompt, result) => {
                if !self.items.borrow().contains(item) {
                    return Ok(DeleteItemOutcome::Missing);
                }
                // Keep the item intact until `prompt_unit` confirms deletion.
                self.pending_prompt_deletes
                    .borrow_mut()
                    .insert(prompt.clone(), (item.to_owned(), result));
                Ok(DeleteItemOutcome::Deleted(prompt))
            }
            DeleteScript::UnknownMethod {
                remove_item,
                relock,
                err,
            } => {
                if remove_item {
                    self.items.borrow_mut().remove(item);
                } else if relock && self.items.borrow_mut().remove(item) {
                    self.locked_items.borrow_mut().insert(item.to_owned());
                }
                Ok(DeleteItemOutcome::MaybeMissing(err))
            }
            DeleteScript::Fail(err) => Err(err),
        }
    }

    async fn prompt_unit(&self, prompt: &str) -> Result<(), CredentialError> {
        let Some((item, result)) = self.pending_prompt_deletes.borrow_mut().remove(prompt) else {
            return Ok(());
        };
        if result.is_ok() {
            self.items.borrow_mut().remove(&item);
        }
        result
    }
}

#[test]
fn secret_service_concurrent_deletes_after_shared_lookup_report_true_once() {
    let ops = RaceSecretOps::with_items(&["/org/freedesktop/secrets/collection/login/1"], true);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let mut first = pin!(delete_all_with(&ops, "svc"));
    let mut second = pin!(delete_all_with(&ops, "svc"));

    // Both lookups observe the stored item before either issues `Item.Delete`.
    assert_eq!(first.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(second.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(ops.delete_calls.get(), 0);

    // First delete removes the item (`Ok(true)`); second sees `NoSuchObject` (`Ok(false)`).
    assert_eq!(first.as_mut().poll(&mut cx), Poll::Ready(Ok(true)));
    assert_eq!(second.as_mut().poll(&mut cx), Poll::Ready(Ok(false)));
    assert_eq!(ops.delete_calls.get(), 2);
    assert_eq!(ops.secret_reads.get(), 0);
    assert_eq!(ops.unlock_calls.get(), 0);
}

#[test]
fn secret_service_unknown_method_rechecks_presence_for_gnome_keyring() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let path = "/org/freedesktop/secrets/collection/login/10";
    let err = CredentialError::Failed(
        "org.freedesktop.DBus.Error.UnknownMethod: Object does not exist at path".into(),
    );

    // Concurrently unexported before `Item.Delete`: re-search shows it gone -> `Ok(false)`.
    let gone = RaceSecretOps::with_items(&[path], false);
    gone.set_script(
        path,
        DeleteScript::UnknownMethod {
            remove_item: true,
            relock: false,
            err: err.clone(),
        },
    );
    assert_eq!(
        pin!(delete_all_with(&gone, "svc")).poll(&mut cx),
        Poll::Ready(Ok(false))
    );
    assert_eq!(gone.search_calls.get(), 2);
    assert_eq!(gone.secret_reads.get(), 0);

    // Item still present (unlocked): propagate the original `UnknownMethod` error.
    let still_unlocked = RaceSecretOps::with_items(&[path], false);
    still_unlocked.set_script(
        path,
        DeleteScript::UnknownMethod {
            remove_item: false,
            relock: false,
            err: err.clone(),
        },
    );
    assert_eq!(
        pin!(delete_all_with(&still_unlocked, "svc")).poll(&mut cx),
        Poll::Ready(Err(err.clone()))
    );
    assert_eq!(still_unlocked.search_calls.get(), 2);

    // Item moved to locked set (not deleted): also propagate the original error.
    let still_locked = RaceSecretOps::with_items(&[path], false);
    still_locked.set_script(
        path,
        DeleteScript::UnknownMethod {
            remove_item: false,
            relock: true,
            err: err.clone(),
        },
    );
    assert_eq!(
        pin!(delete_all_with(&still_locked, "svc")).poll(&mut cx),
        Poll::Ready(Err(err))
    );
    assert_eq!(still_locked.search_calls.get(), 2);
}

#[test]
fn secret_service_delete_absent_and_prompt_outcomes_preserve_item_on_cancel() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let empty = RaceSecretOps::with_items(&[], false);
    assert_eq!(
        pin!(delete_all_with(&empty, "svc")).poll(&mut cx),
        Poll::Ready(Ok(false))
    );
    assert_eq!(empty.delete_calls.get(), 0);
    assert_eq!(empty.secret_reads.get(), 0);

    let p2 = "/org/freedesktop/secrets/collection/login/2";
    let denied = RaceSecretOps::with_items(&[p2], false);
    denied.set_script(
        p2,
        DeleteScript::Prompt(
            "/org/freedesktop/secrets/prompt/del".into(),
            Err(CredentialError::Denied),
        ),
    );
    assert_eq!(
        pin!(delete_all_with(&denied, "svc")).poll(&mut cx),
        Poll::Ready(Err(CredentialError::Denied))
    );
    assert!(
        denied.items.borrow().contains(p2),
        "dismissed prompt must leave item intact"
    );

    let p3 = "/org/freedesktop/secrets/collection/login/3";
    let approved = RaceSecretOps::with_items(&[p3], false);
    approved.set_script(
        p3,
        DeleteScript::Prompt("/org/freedesktop/secrets/prompt/del".into(), Ok(())),
    );
    assert_eq!(
        pin!(delete_all_with(&approved, "svc")).poll(&mut cx),
        Poll::Ready(Ok(true))
    );
    assert!(approved.items.borrow().is_empty());
    assert_eq!(approved.secret_reads.get(), 0);
}

#[test]
fn secret_service_multi_item_mixed_missing_and_partial_failure() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let p1 = "/org/freedesktop/secrets/collection/login/1";
    let p2 = "/org/freedesktop/secrets/collection/login/2";

    // First item disappears concurrently via `UnknownMethod`, second deletes -> `Ok(true)`.
    let mixed = RaceSecretOps::with_items(&[p1, p2], false);
    mixed.set_script(
        p1,
        DeleteScript::UnknownMethod {
            remove_item: true,
            relock: false,
            err: CredentialError::Failed("UnknownMethod".into()),
        },
    );
    assert_eq!(
        pin!(delete_all_with(&mixed, "svc")).poll(&mut cx),
        Poll::Ready(Ok(true))
    );
    assert!(mixed.items.borrow().is_empty());

    // First item deletes, second fails -> fail-closed `Err` (never masked as `Ok(true)`).
    let partial_err = RaceSecretOps::with_items(&[p1, p2], false);
    partial_err.set_script(
        p2,
        DeleteScript::Fail(CredentialError::Failed("bus error".into())),
    );
    assert_eq!(
        pin!(delete_all_with(&partial_err, "svc")).poll(&mut cx),
        Poll::Ready(Err(CredentialError::Failed("bus error".into())))
    );
    assert!(!partial_err.items.borrow().contains(p1));
    assert!(partial_err.items.borrow().contains(p2));

    // First item deletes, second prompt dismissed -> fail-closed `Err(Denied)` and item 2 kept.
    let partial_deny = RaceSecretOps::with_items(&[p1, p2], false);
    partial_deny.set_script(
        p2,
        DeleteScript::Prompt(
            "/org/freedesktop/secrets/prompt/del2".into(),
            Err(CredentialError::Denied),
        ),
    );
    assert_eq!(
        pin!(delete_all_with(&partial_deny, "svc")).poll(&mut cx),
        Poll::Ready(Err(CredentialError::Denied))
    );
    assert!(!partial_deny.items.borrow().contains(p1));
    assert!(partial_deny.items.borrow().contains(p2));
}
