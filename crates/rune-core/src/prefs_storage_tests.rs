use super::*;
use super::tests::MemStore;

#[test]
fn js_storage_errors_classify_quota_blocked_and_other() {
    use std::error::Error as _;

    assert!(matches!(
        store::classify_js_storage_error(Some("QuotaExceededError"), Some(22), "quota full"),
        PrefsError::QuotaExceeded(ref msg) if msg == "quota full"
    ));
    assert!(matches!(
        store::classify_js_storage_error(Some("NS_ERROR_DOM_QUOTA_REACHED"), Some(1014), "ff quota"),
        PrefsError::QuotaExceeded(ref msg) if msg == "ff quota"
    ));
    assert!(matches!(
        store::classify_js_storage_error(None, Some(22), "DOM Exception 22"),
        PrefsError::QuotaExceeded(_)
    ));
    assert!(matches!(
        store::classify_js_storage_error(None, Some(1014), "legacy ff"),
        PrefsError::QuotaExceeded(_)
    ));
    assert!(matches!(
        store::classify_storage_message("DOMException: QuotaExceededError: exceeded"),
        PrefsError::QuotaExceeded(_)
    ));

    assert!(matches!(
        store::classify_js_storage_error(Some("SecurityError"), Some(18), "operation insecure"),
        PrefsError::StorageBlocked(ref msg) if msg == "operation insecure"
    ));
    assert!(matches!(
        store::classify_js_storage_error(None, Some(18), "DOM Exception 18"),
        PrefsError::StorageBlocked(_)
    ));
    for blocked in [
        "SecurityError",
        "no window",
        "no localStorage",
        "Storage is disabled in private browsing",
        "Failed to read 'localStorage': Access is denied for this document.",
    ] {
        assert!(
            matches!(store::classify_storage_message(blocked), PrefsError::StorageBlocked(_)),
            "expected StorageBlocked for {blocked:?}",
        );
    }

    let other = store::classify_js_storage_error(Some("TypeError"), None, "bad argument");
    assert!(matches!(other, PrefsError::Io(_)));
    assert!(other.source().is_some());

    let quota = PrefsError::QuotaExceeded("full".into());
    assert!(quota.to_string().contains("quota"));
    assert!(quota.source().is_none());
    let blocked = PrefsError::StorageBlocked("denied".into());
    assert!(blocked.to_string().contains("blocked"));
    assert!(blocked.source().is_none());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn native_disk_full_io_errors_classify_as_quota_exceeded() {
    assert!(matches!(
        classify_io_error(io::Error::from(io::ErrorKind::StorageFull)),
        PrefsError::QuotaExceeded(_)
    ));
    #[cfg(unix)]
    assert!(matches!(
        classify_io_error(io::Error::from_raw_os_error(libc::EDQUOT)),
        PrefsError::QuotaExceeded(_)
    ));
    assert!(matches!(
        classify_io_error(io::Error::from(io::ErrorKind::PermissionDenied)),
        PrefsError::Io(_)
    ));
    assert!(matches!(classify_io_error(io::Error::other("boom")), PrefsError::Io(_)));
}

#[test]
fn is_persistent_flips_on_blocked_storage_but_not_on_quota_failure() {
    let store = MemStore::default();
    let mut prefs = store.open("com.example.live");
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());

    prefs.set("theme", &"dark").unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());

    // Quota exhaustion keeps is_persistent() true (freeing space lets future saves succeed)
    // while flipping last_save_ok() to false.
    store.set_write_failure(Some("QuotaExceededError"));
    assert!(matches!(prefs.set("blob", &"large"), Err(PrefsError::QuotaExceeded(_))));
    assert!(prefs.is_persistent(), "quota failure must not mark storage permanently blocked");
    assert!(!prefs.last_save_ok());
    assert_eq!(prefs.get::<String>("blob").as_deref(), Some("large"));

    store.set_write_failure(Some("NS_ERROR_DOM_QUOTA_REACHED"));
    assert!(matches!(prefs.set("blob2", &"large"), Err(PrefsError::QuotaExceeded(_))));
    assert!(prefs.is_persistent());
    assert!(!prefs.last_save_ok());

    store.set_write_failure(None);
    prefs.set("small", &1u8).unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());

    // Blocked storage dynamically flips is_persistent() to false and recovers once unblocked.
    store.set_write_failure(Some("SecurityError"));
    assert!(matches!(prefs.set("next", &2u8), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent(), "SecurityError must flip is_persistent() to false");
    assert!(!prefs.last_save_ok());
    assert_eq!(prefs.get::<u8>("next"), Some(2));

    store.set_write_failure(None);
    prefs.set("next", &3u8).unwrap();
    assert!(prefs.is_persistent(), "a subsequent successful save restores is_persistent()");
    assert!(prefs.last_save_ok());

    // Blocked reload also flips is_persistent() dynamically.
    store.set_read_failure(Some("SecurityError"));
    assert!(!prefs.reload());
    assert!(!prefs.is_persistent());
    store.set_read_failure(None);
    assert!(!prefs.reload());
    assert!(prefs.is_persistent());

    // Unclassified I/O errors flip last_save_ok() without marking storage permanently blocked.
    store.set_write_failure(Some("transient backend error"));
    assert!(matches!(prefs.set("io", &4u8), Err(PrefsError::Io(_))));
    assert!(prefs.is_persistent());
    assert!(!prefs.last_save_ok());
}

#[test]
fn open_time_storage_blocked_retains_store_surfaces_errors_and_recovers() {
    let store = MemStore::default();
    store.set_read_failure(Some("SecurityError"));
    store.set_write_failure(Some("SecurityError"));

    // Initial storage denial must retain the keyed store backend rather than falling back to
    // Memory, starting with is_persistent() == false and last_save_ok() == false.
    let mut prefs = store.open("com.example.denied");
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert!(prefs.path().is_none());

    // Subsequent writes still hit the store and surface StorageBlocked honestly while preserving
    // in-memory values for the current run.
    assert!(matches!(prefs.set("theme", &"dark"), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert_eq!(prefs.get::<String>("theme").as_deref(), Some("dark"));

    assert!(matches!(prefs.remove("theme"), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert!(!prefs.contains("theme"));

    assert!(matches!(prefs.clear(), Err(PrefsError::StorageBlocked(_))));
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());

    // Once storage becomes available, writes persist and restore is_persistent() and last_save_ok().
    store.set_read_failure(None);
    store.set_write_failure(None);
    prefs.set("theme", &"light").unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());
    assert_eq!(store.open("com.example.denied").get::<String>("theme").as_deref(), Some("light"));

    // Open-time denial with "no localStorage" also retains the store and recovers via reload().
    let disabled = MemStore::default();
    disabled.set_read_failure(Some("no localStorage"));
    disabled.set_write_failure(Some("no localStorage"));
    let mut prefs = disabled.open("com.example.disabled");
    assert!(!prefs.is_persistent());
    assert!(!prefs.last_save_ok());
    assert!(matches!(prefs.set("k", &1u8), Err(PrefsError::StorageBlocked(_))));

    disabled.put(&store::key("com.example.disabled"), r#"{"k":9}"#);
    disabled.set_read_failure(None);
    disabled.set_write_failure(None);
    assert!(prefs.reload());
    assert!(prefs.is_persistent());
    assert_eq!(prefs.get::<u8>("k"), Some(9));
    prefs.set("k", &10u8).unwrap();
    assert!(prefs.is_persistent());
    assert!(prefs.last_save_ok());
    assert_eq!(disabled.open("com.example.disabled").get::<u8>("k"), Some(10));
}

#[test]
fn storage_estimate_parses_valid_and_rejects_malformed_counts() {
    let full = storage::parse_storage_estimate(Some(1_024.0), Some(10_485_760.0)).unwrap();
    assert_eq!(full, StorageEstimate { usage: Some(1_024), quota: Some(10_485_760) });
    assert_eq!(full.remaining(), Some(10_484_736));

    let over = storage::parse_storage_estimate(Some(500.0), Some(200.0)).unwrap();
    assert_eq!(over.remaining(), Some(0));

    let usage_only = storage::parse_storage_estimate(Some(128.9), None).unwrap();
    assert_eq!(usage_only, StorageEstimate { usage: Some(128), quota: None });
    assert_eq!(usage_only.remaining(), None);

    let quota_only = storage::parse_storage_estimate(Some(-5.0), Some(4_096.0)).unwrap();
    assert_eq!(quota_only, StorageEstimate { usage: None, quota: Some(4_096) });
    assert_eq!(quota_only.remaining(), None);

    let zero = storage::parse_storage_estimate(Some(-0.0), Some(0.0)).unwrap();
    assert_eq!(zero, StorageEstimate { usage: Some(0), quota: Some(0) });
    assert_eq!(zero.remaining(), Some(0));

    assert_eq!(storage::parse_storage_estimate(None, None), None);
    assert_eq!(storage::parse_storage_estimate(Some(f64::NAN), Some(f64::INFINITY)), None);
    assert_eq!(storage::parse_storage_estimate(Some(-1.0), Some(f64::NEG_INFINITY)), None);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn durable_storage_helpers_return_none_on_non_browser_targets() {
    fn poll_ready<F: std::future::Future>(fut: F) -> F::Output {
        let mut fut = std::pin::pin!(fut);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match std::future::Future::poll(fut.as_mut(), &mut cx) {
            std::task::Poll::Ready(out) => out,
            std::task::Poll::Pending => panic!("expected immediately-ready future"),
        }
    }

    assert_eq!(poll_ready(storage_persist()), None);
    assert_eq!(poll_ready(storage_persisted()), None);
    assert_eq!(poll_ready(storage_estimate()), None);
}
