//! Unit tests for [`VoiceCatalog`].

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use crate::model::SpeechVoice;
use crate::voice_catalog::VoiceCatalog;

const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn initial_load_runs_off_calling_thread_and_distinguishes_empty() {
    let preloaded = VoiceCatalog::new(true);
    assert!(preloaded.is_loaded());
    assert!(preloaded.voices().is_empty());

    let catalog = Arc::new(VoiceCatalog::new(false));
    assert!(!catalog.is_loaded());
    assert!(catalog.voices().is_empty());

    let caller_id = thread::current().id();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (updated_tx, updated_rx) = mpsc::channel();

    catalog.request_load(
        move || {
            let _ok = started_tx.send(thread::current().id()).is_ok();
            let _ok = release_rx.recv_timeout(TIMEOUT).is_ok();
            Arc::from([])
        },
        move || {
            let _ok = updated_tx.send(()).is_ok();
        },
    );

    let worker_id = started_rx.recv_timeout(TIMEOUT).expect("worker started");
    assert_ne!(worker_id, caller_id, "voice listing must run off the calling thread");
    assert!(!catalog.is_loaded(), "catalog stays unloaded while initial scan is running");
    assert!(catalog.voices().is_empty());

    release_tx.send(()).expect("release initial scan");
    updated_rx.recv_timeout(TIMEOUT).expect("updated notification");
    assert!(catalog.is_loaded(), "empty result still marks catalog loaded");
    assert!(catalog.voices().is_empty());
}

#[test]
fn concurrent_refreshes_coalesce_and_keep_previous_catalog_loaded() {
    let catalog = Arc::new(VoiceCatalog::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let extra_calls = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (updated_tx, updated_rx) = mpsc::channel();

    let worker_calls = Arc::clone(&calls);
    catalog.request_load(
        move || {
            let pass = worker_calls.fetch_add(1, Ordering::AcqRel) + 1;
            let _ok = started_tx.send(pass).is_ok();
            let _ok = release_rx.recv_timeout(TIMEOUT).is_ok();
            let id = format!("v{pass}");
            Arc::from([SpeechVoice::new(id, "Voice", "en-US")])
        },
        move || {
            let _ok = updated_tx.send(()).is_ok();
        },
    );

    assert_eq!(started_rx.recv_timeout(TIMEOUT).expect("pass 1 started"), 1);

    // Three overlapping refresh requests must coalesce into a single follow-up pass.
    for _ in 0..3 {
        let extra = Arc::clone(&extra_calls);
        catalog.request_load(
            move || {
                extra.fetch_add(1, Ordering::AcqRel);
                Arc::from([])
            },
            || {},
        );
    }

    release_tx.send(()).expect("release pass 1");
    updated_rx.recv_timeout(TIMEOUT).expect("pass 1 updated");
    assert_eq!(started_rx.recv_timeout(TIMEOUT).expect("pass 2 started"), 2);

    // While the follow-up refresh is in flight, the previous snapshot stays loaded and readable.
    assert!(catalog.is_loaded());
    let mid = catalog.voices();
    assert_eq!(mid.len(), 1);
    assert_eq!(mid[0].id, "v1");

    release_tx.send(()).expect("release pass 2");
    updated_rx.recv_timeout(TIMEOUT).expect("pass 2 updated");

    assert!(catalog.is_loaded());
    let final_voices = catalog.voices();
    assert_eq!(final_voices.len(), 1);
    assert_eq!(final_voices[0].id, "v2");
    assert_eq!(calls.load(Ordering::Acquire), 2);
    assert_eq!(extra_calls.load(Ordering::Acquire), 0);
}

#[test]
fn shutdown_suppresses_inflight_and_future_loads() {
    let catalog = Arc::new(VoiceCatalog::new(false));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (updated_tx, updated_rx) = mpsc::channel();

    catalog.request_load(
        move || {
            let _ok = started_tx.send(()).is_ok();
            let _ok = release_rx.recv_timeout(TIMEOUT).is_ok();
            Arc::from([SpeechVoice::new("v1", "Voice", "en-US")])
        },
        move || {
            let _ok = updated_tx.send(()).is_ok();
        },
    );

    started_rx.recv_timeout(TIMEOUT).expect("pass started");
    catalog.shutdown();
    release_tx.send(()).expect("release pass");

    assert_eq!(
        updated_rx.recv_timeout(TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected),
        "shutdown must suppress completion callback"
    );
    assert!(!catalog.is_loaded());
    assert!(catalog.voices().is_empty());

    let late_calls = Arc::new(AtomicUsize::new(0));
    let late = Arc::clone(&late_calls);
    catalog.request_load(
        move || {
            late.fetch_add(1, Ordering::AcqRel);
            Arc::from([])
        },
        || {},
    );
    assert_eq!(late_calls.load(Ordering::Acquire), 0);
}
