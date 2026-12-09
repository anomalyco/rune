use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Barrier;
use std::task::{Context, Poll, Waker};

use super::secret_service::{
    SecretOps, SecretPayload, delete_all_with, is_missing_object_error_name,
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
fn secret_service_missing_object_error_names_match_spec_and_dbus() {
    assert!(is_missing_object_error_name(
        "org.freedesktop.Secret.Error.NoSuchObject"
    ));
    assert!(is_missing_object_error_name(
        "org.freedesktop.DBus.Error.UnknownObject"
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
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn secret_service_dbus_is_missing_object_matches_unknown_object_only() {
    use zbus::fdo;

    use super::secret_service::is_missing_object;

    let unknown = zbus::Error::FDO(Box::new(fdo::Error::UnknownObject("gone".into())));
    let unavailable = zbus::Error::FDO(Box::new(fdo::Error::ServiceUnknown("absent".into())));
    let denied = zbus::Error::FDO(Box::new(fdo::Error::AccessDenied("no".into())));
    assert!(is_missing_object(&unknown));
    assert!(!is_missing_object(&unavailable));
    assert!(!is_missing_object(&denied));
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

struct RaceSecretOps {
    items: RefCell<BTreeSet<String>>,
    yield_after_search: bool,
    delete_prompt: String,
    prompt_result: Result<(), CredentialError>,
    secret_reads: Cell<usize>,
    unlock_calls: Cell<usize>,
    delete_calls: Cell<usize>,
}

impl RaceSecretOps {
    fn with_items(items: &[&str], yield_after_search: bool) -> Self {
        Self {
            items: RefCell::new(items.iter().map(|&s| s.to_owned()).collect()),
            yield_after_search,
            delete_prompt: "/".into(),
            prompt_result: Ok(()),
            secret_reads: Cell::new(0),
            unlock_calls: Cell::new(0),
            delete_calls: Cell::new(0),
        }
    }
}

impl SecretOps for RaceSecretOps {
    async fn search_items(
        &self,
        _service: &str,
    ) -> Result<(Vec<String>, Vec<String>), CredentialError> {
        let found: Vec<String> = self.items.borrow().iter().cloned().collect();
        if self.yield_after_search {
            YieldOnce(false).await;
        }
        Ok((found, Vec::new()))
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

    async fn delete_item(&self, item: &str) -> Result<Option<String>, CredentialError> {
        self.delete_calls.set(self.delete_calls.get() + 1);
        let removed = self.items.borrow_mut().remove(item);
        Ok(removed.then(|| self.delete_prompt.clone()))
    }

    async fn prompt_unit(&self, _prompt: &str) -> Result<(), CredentialError> {
        self.prompt_result.clone()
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
fn secret_service_delete_absent_and_prompt_outcomes() {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);

    let empty = RaceSecretOps::with_items(&[], false);
    assert_eq!(
        pin!(delete_all_with(&empty, "svc")).poll(&mut cx),
        Poll::Ready(Ok(false))
    );
    assert_eq!(empty.delete_calls.get(), 0);
    assert_eq!(empty.secret_reads.get(), 0);

    let mut denied =
        RaceSecretOps::with_items(&["/org/freedesktop/secrets/collection/login/2"], false);
    denied.delete_prompt = "/org/freedesktop/secrets/prompt/del".into();
    denied.prompt_result = Err(CredentialError::Denied);
    assert_eq!(
        pin!(delete_all_with(&denied, "svc")).poll(&mut cx),
        Poll::Ready(Err(CredentialError::Denied))
    );

    let mut approved =
        RaceSecretOps::with_items(&["/org/freedesktop/secrets/collection/login/3"], false);
    approved.delete_prompt = "/org/freedesktop/secrets/prompt/del".into();
    assert_eq!(
        pin!(delete_all_with(&approved, "svc")).poll(&mut cx),
        Poll::Ready(Ok(true))
    );
    assert_eq!(approved.secret_reads.get(), 0);
}
