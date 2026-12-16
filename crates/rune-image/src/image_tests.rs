use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
use super::{Image, Input};

#[test]
fn decode_caught_panic_emits_image_decode_panic_diagnostic() {
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            rune_core::sync::lock_unpoisoned(&sink).push(diag.clone());
        }
    });

    let result = Input::Panic.decode_caught(&|| true);
    assert!(matches!(result, Some(Err(_))));

    let list = rune_core::sync::lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Image);
    assert_eq!(list[0].severity(), DiagnosticSeverity::Error);
    assert_eq!(list[0].code(), DiagnosticCode::ImageDecodePanic);
    assert_eq!(list[0].window(), None);
    assert!(list[0].message().contains("decoder bug"));
}

#[test]
fn finish_from_worker_drops_state_before_invoking_waker() {
    let state = Arc::new(crate::State::new([0xAA; 32], crate::Pixels::new()));
    let weak = Arc::downgrade(&state);
    let caller_img = Image::new(Arc::clone(&state));
    let worker_img = Image::new(state);

    let (woke_tx, woke_rx) = mpsc::channel();
    let (proceed_tx, proceed_rx) = mpsc::channel();
    let waker: rune_core::Waker = Arc::new(move || {
        woke_tx.send(()).ok();
        proceed_rx.recv_timeout(Duration::from_secs(5)).ok();
    });

    let worker = std::thread::spawn(move || {
        worker_img.finish_from_worker(Err(crate::ImageError("boom".into())), &waker);
    });
    woke_rx.recv_timeout(Duration::from_secs(5)).expect("worker waker must fire");
    drop(caller_img);
    assert!(
        weak.upgrade().is_none(),
        "worker must release strong State before invoking completion waker",
    );
    proceed_tx.send(()).ok();
    worker.join().unwrap();
}

#[test]
fn finish_from_worker_drops_canonical_and_follower_state_before_follower_waker() {
    let canonical_state = Arc::new(crate::State::new([0xAB; 32], crate::Pixels::new()));
    let follower_state = Arc::new(crate::State::new([0xAC; 32], crate::Pixels::new()));
    let canonical_weak = Arc::downgrade(&canonical_state);
    let follower_weak = Arc::downgrade(&follower_state);

    let (woke_tx, woke_rx) = mpsc::channel();
    let (proceed_tx, proceed_rx) = mpsc::channel();
    let follower_waker: rune_core::Waker = Arc::new(move || {
        woke_tx.send(()).ok();
        proceed_rx.recv_timeout(Duration::from_secs(5)).ok();
    });
    if let crate::Followers::Decoding(list) = &mut *canonical_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(&follower_state), follower_waker));
    } else {
        panic!("expected Followers::Decoding");
    }

    let caller_canonical = Image::new(Arc::clone(&canonical_state));
    let caller_follower = Image::new(follower_state);
    let worker_canonical = Image::new(canonical_state);
    let canonical_waker: rune_core::Waker = Arc::new(|| {});

    let worker = std::thread::spawn(move || {
        worker_canonical.finish_from_worker(Err(crate::ImageError("boom".into())), &canonical_waker);
    });
    woke_rx.recv_timeout(Duration::from_secs(5)).expect("follower waker must fire");
    drop(caller_follower);
    drop(caller_canonical);
    assert!(
        follower_weak.upgrade().is_none(),
        "worker must release follower strong State before invoking follower waker",
    );
    assert!(
        canonical_weak.upgrade().is_none(),
        "worker must release canonical strong State before invoking follower waker",
    );
    proceed_tx.send(()).ok();
    worker.join().unwrap();
}
