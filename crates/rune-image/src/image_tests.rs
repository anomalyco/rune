use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};
use std::time::Duration;
use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
use super::{Image, Input};

struct Signal(Mutex<bool>, Condvar);

impl Signal {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(false), Condvar::new()))
    }

    fn set(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.1.notify_all();
    }

    fn wait_timeout(&self) -> bool {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = self
            .1
            .wait_timeout_while(guard, Duration::from_secs(5), |ready| !*ready)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

fn gating_waker() -> (rune_core::Waker, Arc<Signal>, Arc<Signal>) {
    let woke = Signal::new();
    let proceed = Signal::new();
    let (woke_w, proceed_w) = (Arc::clone(&woke), Arc::clone(&proceed));
    let waker: rune_core::Waker = Arc::new(move || {
        woke_w.set();
        proceed_w.wait_timeout();
    });
    (waker, woke, proceed)
}

struct BudgetResetGuard {
    device: Option<u64>,
    _scope: crate::gpu_upload::test_scope::ScopeGuard,
}

impl BudgetResetGuard {
    fn enter(allowed: &[u64]) -> (Self, u64) {
        let scope = crate::gpu_upload::test_scope::enter();
        let epoch = crate::gpu_upload::test_scope::active_epoch();
        crate::ImageCache::set_gpu_budget(None);
        crate::gpu_upload::set_allowed_gpu_uploaders_for_test(Some(allowed));
        (Self { device: None, _scope: scope }, epoch)
    }

    fn set_device(&mut self, key: u64) {
        self.device = Some(key);
    }
}

impl Drop for BudgetResetGuard {
    fn drop(&mut self) {
        crate::gpu_upload::set_allowed_gpu_uploaders_for_test(None);
        if let Some(key) = self.device.take() {
            crate::gpu_upload::unregister_gpu_uploader(key);
        }
        crate::ImageCache::set_gpu_budget(None);
    }
}

struct ClearBudgetOnTail(u64);

impl crate::gpu_upload::GpuImageUploader for ClearBudgetOnTail {
    fn device_key(&self) -> u64 {
        self.0
    }

    fn max_texture_dim(&self) -> u32 {
        4096
    }

    fn is_live(&self) -> bool {
        true
    }

    fn enqueue(&self, _payload: crate::gpu_upload::GpuUploadPayload) -> bool {
        false
    }

    fn publish_tail_sync(&self, _payload: &crate::gpu_upload::GpuUploadPayload) -> bool {
        crate::ImageCache::set_gpu_budget(None);
        false
    }
}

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

    let result = Input::Panic.decode_caught(&crate::cache::SvgFontSnapshot::empty(), &|| true);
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
    let (waker, woke, proceed) = gating_waker();

    let worker = std::thread::spawn(move || {
        worker_img.finish_from_worker(Err(crate::ImageError("boom".into())), &waker);
    });
    assert!(woke.wait_timeout(), "worker waker must fire");
    drop(caller_img);
    assert!(
        weak.upgrade().is_none(),
        "worker must release strong State before invoking completion waker",
    );
    proceed.set();
    worker.join().unwrap();
}

#[test]
fn finish_from_worker_drops_canonical_and_follower_state_before_follower_waker() {
    let canonical_state = Arc::new(crate::State::new([0xAB; 32], crate::Pixels::new()));
    let follower_state = Arc::new(crate::State::new([0xAC; 32], crate::Pixels::new()));
    let canonical_weak = Arc::downgrade(&canonical_state);
    let follower_weak = Arc::downgrade(&follower_state);
    let (follower_waker, woke, proceed) = gating_waker();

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
    assert!(woke.wait_timeout(), "follower waker must fire");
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
    proceed.set();
    worker.join().unwrap();
}

#[test]
fn finish_from_worker_populates_followers_before_pixel_subscribers() {
    let canonical_state = Arc::new(crate::State::new([0xAD; 32], crate::Pixels::new()));
    let follower_1_state = Arc::new(crate::State::new([0xAE; 32], crate::Pixels::new()));
    let follower_2_state = Arc::new(crate::State::new([0xAF; 32], crate::Pixels::new()));
    if let crate::Followers::Decoding(list) = &mut *canonical_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(&follower_1_state), Arc::new(|| {})));
        list.push((Arc::downgrade(&follower_2_state), Arc::new(|| {})));
    } else {
        panic!("expected Followers::Decoding");
    }

    let canonical = Image::new(Arc::clone(&canonical_state));
    let follower_1 = Image::new(follower_1_state);
    let follower_2 = Image::new(follower_2_state);

    let can_seen = Arc::new(Mutex::new(None));
    let (can_seen_s, f1_c, f2_c) = (Arc::clone(&can_seen), follower_1.clone(), follower_2.clone());
    let can_wake = rune_core::live::Wake::new(Arc::new(move || {
        *can_seen_s.lock().unwrap() = Some((
            f1_c.is_ready(),
            f1_c.wait().map_err(|e| e.to_string()),
            f2_c.is_ready(),
            f2_c.wait().map_err(|e| e.to_string()),
        ));
    }));
    let _can_sub = canonical.pixels().source.subscribe(&can_wake);

    let f1_seen = Arc::new(Mutex::new(None));
    let (f1_seen_s, can_f, f2_f) = (Arc::clone(&f1_seen), canonical.clone(), follower_2.clone());
    let f1_wake = rune_core::live::Wake::new(Arc::new(move || {
        *f1_seen_s.lock().unwrap() = Some((
            can_f.is_ready(),
            can_f.wait().map_err(|e| e.to_string()),
            f2_f.is_ready(),
            f2_f.wait().map_err(|e| e.to_string()),
        ));
    }));
    let _f1_sub = follower_1.pixels().source.subscribe(&f1_wake);

    let done = Signal::new();
    let done_w = Arc::clone(&done);
    let worker_canonical = Image::new(canonical_state);
    let waker: rune_core::Waker = Arc::new(|| {});
    let decoded = crate::mips::mip_chain_with_options(
        2,
        1,
        &[255; 8],
        None,
        crate::ColorGamut::Srgb,
        true,
    );
    let worker = std::thread::spawn(move || {
        worker_canonical.finish_from_worker(decoded, &waker);
        done_w.set();
    });
    assert!(done.wait_timeout(), "pixel subscribers waiting on followers must not deadlock");
    worker.join().unwrap();
    assert_eq!(*can_seen.lock().unwrap(), Some((true, Ok([2, 1]), true, Ok([2, 1]))));
    assert_eq!(*f1_seen.lock().unwrap(), Some((true, Ok([2, 1]), true, Ok([2, 1]))));
}

#[test]
fn finish_from_worker_drops_state_before_pixel_subscriber() {
    let state = Arc::new(crate::State::new([0xB0; 32], crate::Pixels::new()));
    let weak = Arc::downgrade(&state);
    let (sub_waker, woke, proceed) = gating_waker();
    let wake = rune_core::live::Wake::new(sub_waker);
    let _sub = state.pixels.source.subscribe(&wake);

    let caller_img = Image::new(Arc::clone(&state));
    let worker_img = Image::new(state);
    let noop_waker: rune_core::Waker = Arc::new(|| {});
    let decoded = crate::mips::mip_chain_with_options(
        2,
        1,
        &[255; 8],
        None,
        crate::ColorGamut::Srgb,
        true,
    );
    let worker = std::thread::spawn(move || {
        worker_img.finish_from_worker(decoded, &noop_waker);
    });
    assert!(woke.wait_timeout(), "pixel subscriber must fire");
    drop(caller_img);
    assert!(
        weak.upgrade().is_none(),
        "worker must release strong State before invoking pixel subscriber",
    );
    proceed.set();
    worker.join().unwrap();
}

#[test]
fn deferred_tail_sync_flush_drops_state_before_invoking_waker() {
    // 1. run_publish_tail_job: uploader clears budget and rejects tail publication, triggering a
    //    synchronous flush inside defer_rejected_tail.
    const DEV_KEY: u64 = 0x8312_0001;
    let (mut guard, epoch) = BudgetResetGuard::enter(&[DEV_KEY]);
    let uploader = Arc::new(ClearBudgetOnTail(DEV_KEY));
    guard.set_device(DEV_KEY);
    crate::gpu_upload::register_gpu_uploader(
        Arc::downgrade(&uploader) as std::sync::Weak<dyn crate::gpu_upload::GpuImageUploader>,
    );
    crate::ImageCache::set_gpu_budget(Some(crate::GpuBudget {
        resident: 1024 * 1024,
        volatile: 0,
    }));

    let (waker, woke, proceed) = gating_waker();
    let state = Arc::new(
        crate::State::new_with_reload_and_waker([0xB1; 32], crate::Pixels::new(), None, Some(waker))
            .with_test_gpu_epoch(epoch),
    );
    let decoded = crate::mips::mip_chain_with_options(
        2,
        2,
        &[255; 16],
        None,
        crate::ColorGamut::Srgb,
        true,
    )
    .unwrap();
    assert!(state.decoded.set(Ok(crate::DecodedSlot::Retained(Arc::new(decoded)))).is_ok());
    let weak = Arc::downgrade(&state);
    let caller_img = Image::new(Arc::clone(&state));
    let worker = std::thread::spawn(move || {
        crate::gpu_upload::run_publish_tail_job(state);
    });
    assert!(woke.wait_timeout(), "deferred rejected-tail sync flush must fire waker");
    drop(caller_img);
    assert!(
        weak.upgrade().is_none(),
        "run_publish_tail_job must release strong State before deferred sync flush invokes waker",
    );
    proceed.set();
    worker.join().unwrap();
    drop(uploader);
    drop(guard);

    // 2. finish_from_worker: budget clears before defer_pre_device_tail parks and flushes.
    let (_guard, epoch) = BudgetResetGuard::enter(&[]);
    crate::ImageCache::set_gpu_budget(Some(crate::GpuBudget {
        resident: 1024 * 1024,
        volatile: 0,
    }));
    let (waker, woke, proceed) = gating_waker();
    let canonical_state = Arc::new(
        crate::State::new_with_reload_and_waker([0xB2; 32], crate::Pixels::new(), None, Some(waker))
            .with_test_gpu_epoch(epoch),
    );
    let follower_state = Arc::new(
        crate::State::new([0xB3; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    let clear_wake = rune_core::live::Wake::new(Arc::new(|| {
        crate::ImageCache::set_gpu_budget(None);
    }));
    let _clear_sub = follower_state.pixels.source.subscribe(&clear_wake);
    if let crate::Followers::Decoding(list) = &mut *canonical_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(&follower_state), Arc::new(|| {})));
    } else {
        panic!("expected Followers::Decoding");
    }
    let canonical_weak = Arc::downgrade(&canonical_state);
    let caller_canonical = Image::new(Arc::clone(&canonical_state));
    let caller_follower = Image::new(follower_state);
    let worker_canonical = Image::new(canonical_state);
    let noop_waker: rune_core::Waker = Arc::new(|| {});
    let decoded = crate::mips::mip_chain_with_options(
        2,
        2,
        &[255; 16],
        None,
        crate::ColorGamut::Srgb,
        true,
    );
    let worker = std::thread::spawn(move || {
        worker_canonical.finish_from_worker(decoded, &noop_waker);
    });
    assert!(woke.wait_timeout(), "finish_from_worker deferred sync flush must fire waker");
    drop(caller_follower);
    drop(caller_canonical);
    assert!(
        canonical_weak.upgrade().is_none(),
        "finish_from_worker must release strong State before deferred sync flush invokes waker",
    );
    proceed.set();
    worker.join().unwrap();
}

#[test]
fn deferred_follower_guards_survive_uploader_registration_between_subscribers() {
    const DEV_KEY: u64 = 0x8312_0002;
    let (mut guard, epoch) = BudgetResetGuard::enter(&[DEV_KEY]);
    let uploader = Arc::new(ClearBudgetOnTail(DEV_KEY));
    guard.set_device(DEV_KEY);
    crate::ImageCache::set_gpu_budget(Some(crate::GpuBudget {
        resident: 1024 * 1024,
        volatile: 0,
    }));

    let ready = Signal::new();
    let ready_w = Arc::clone(&ready);
    let ready_waker: rune_core::Waker = Arc::new(move || ready_w.set());
    let canonical_state = Arc::new(
        crate::State::new_with_reload_and_waker(
            [0xB4; 32],
            crate::Pixels::new(),
            None,
            Some(ready_waker),
        )
        .with_test_gpu_epoch(epoch),
    );
    let f1_state = Arc::new(
        crate::State::new([0xB5; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    let f2_state = Arc::new(
        crate::State::new([0xB6; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    if let crate::Followers::Decoding(list) = &mut *canonical_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(&f1_state), Arc::new(|| {})));
        list.push((Arc::downgrade(&f2_state), Arc::new(|| {})));
    } else {
        panic!("expected Followers::Decoding");
    }

    let canonical = Image::new(Arc::clone(&canonical_state));
    let f1 = Image::new(Arc::clone(&f1_state));
    let f2 = Image::new(f2_state);

    let uploader_weak =
        Arc::downgrade(&uploader) as std::sync::Weak<dyn crate::gpu_upload::GpuImageUploader>;
    let f1_wake = rune_core::live::Wake::new(Arc::new(move || {
        crate::gpu_upload::register_gpu_uploader(uploader_weak.clone());
    }));
    let _f1_sub = f1.pixels().source.subscribe(&f1_wake);

    let f2_seen = Arc::new(Mutex::new(None));
    let (f2_seen_s, f1_state_c, f1_c, canonical_c) =
        (Arc::clone(&f2_seen), Arc::clone(&f1_state), f1.clone(), canonical.clone());
    let f2_wake = rune_core::live::Wake::new(Arc::new(move || {
        *f2_seen_s.lock().unwrap() = Some((
            f1_state_c.has_any_live_uploader(),
            f1_c.wait().map_err(|e| e.to_string()),
            canonical_c.wait().map_err(|e| e.to_string()),
        ));
    }));
    let _f2_sub = f2.pixels().source.subscribe(&f2_wake);

    let done = Signal::new();
    let done_w = Arc::clone(&done);
    let worker_canonical = Image::new(canonical_state);
    let noop_waker: rune_core::Waker = Arc::new(|| {});
    let decoded = crate::mips::mip_chain_with_options(
        2,
        2,
        &[255; 16],
        None,
        crate::ColorGamut::Srgb,
        true,
    );
    let worker = std::thread::spawn(move || {
        worker_canonical.finish_from_worker(decoded, &noop_waker);
        done_w.set();
    });
    assert!(
        done.wait_timeout(),
        "later deferred subscriber waiting on earlier follower must not deadlock after uploader registration",
    );
    worker.join().unwrap();
    assert_eq!(*f2_seen.lock().unwrap(), Some((true, Ok([2, 2]), Ok([2, 2]))));
    assert!(ready.wait_timeout(), "deferred tail publication must finish after uploader registration");
    assert!(canonical.is_ready() && f1.is_ready() && f2.is_ready());
    drop(uploader);
    drop(guard);
}

#[test]
fn deferred_followers_populate_transitively_before_pixel_subscribers() {
    let (_guard, epoch) = BudgetResetGuard::enter(&[]);
    crate::ImageCache::set_gpu_budget(Some(crate::GpuBudget {
        resident: 1024 * 1024,
        volatile: 0,
    }));

    // 1. finish_from_worker deferred chain: A -> B -> C.
    let a_state = Arc::new(
        crate::State::new([0xB7; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    let b_state = Arc::new(
        crate::State::new([0xB8; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    let c_state = Arc::new(
        crate::State::new([0xB9; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    if let crate::Followers::Decoding(list) = &mut *a_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(&b_state), Arc::new(|| {})));
    } else {
        panic!("expected Followers::Decoding");
    }
    if let crate::Followers::Decoding(list) = &mut *b_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(&c_state), Arc::new(|| {})));
    } else {
        panic!("expected Followers::Decoding");
    }

    let _a = Image::new(Arc::clone(&a_state));
    let b = Image::new(Arc::clone(&b_state));
    let c = Image::new(c_state);

    let b_seen = Arc::new(Mutex::new(None));
    let (b_seen_s, b_state_c, c_for_b) = (Arc::clone(&b_seen), Arc::clone(&b_state), c.clone());
    let b_wake = rune_core::live::Wake::new(Arc::new(move || {
        let awaiting = matches!(
            &*b_state_c.followers.lock().unwrap(),
            crate::Followers::AwaitingTail(_)
        );
        *b_seen_s.lock().unwrap() = Some((
            c_for_b.decoded().is_some(),
            c_for_b.wait().map_err(|e| e.to_string()),
            awaiting,
        ));
    }));
    let _b_sub = b.pixels().source.subscribe(&b_wake);

    let c_notified = Signal::new();
    let c_notified_s = Arc::clone(&c_notified);
    let c_wake = rune_core::live::Wake::new(Arc::new(move || c_notified_s.set()));
    let _c_sub = c.pixels().source.subscribe(&c_wake);

    let done = Signal::new();
    let done_w = Arc::clone(&done);
    let worker_a = Image::new(a_state);
    let noop_waker: rune_core::Waker = Arc::new(|| {});
    let decoded = crate::mips::mip_chain_with_options(
        2,
        2,
        &[255; 16],
        None,
        crate::ColorGamut::Srgb,
        true,
    );
    let worker = std::thread::spawn(move || {
        worker_a.finish_from_worker(decoded, &noop_waker);
        done_w.set();
    });
    assert!(done.wait_timeout(), "transitive deferred followers must not deadlock");
    worker.join().unwrap();
    assert_eq!(*b_seen.lock().unwrap(), Some((true, Ok([2, 2]), true)));
    assert!(c_notified.wait_timeout(), "transitive deferred follower must notify pixel subscriber");
    assert!(!b.is_ready() && !c.is_ready());

    // 2. Late attach to AwaitingTail via populate_decoded_from_canonical_deferred: X -> Y -> Z.
    let x_state = Arc::new(
        crate::State::new([0xBA; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    let decoded_x = crate::mips::mip_chain_with_options(
        2,
        2,
        &[255; 16],
        None,
        crate::ColorGamut::Srgb,
        true,
    )
    .unwrap();
    assert!(x_state.decoded.set(Ok(crate::DecodedSlot::Retained(Arc::new(decoded_x)))).is_ok());
    let y_state = Arc::new(
        crate::State::new([0xBB; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    let z_state = Arc::new(
        crate::State::new([0xBC; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    if let crate::Followers::Decoding(list) = &mut *y_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(&z_state), Arc::new(|| {})));
    } else {
        panic!("expected Followers::Decoding");
    }

    let y = Image::new(Arc::clone(&y_state));
    let z = Image::new(z_state);

    let y_seen = Arc::new(Mutex::new(None));
    let (y_seen_s, z_for_y) = (Arc::clone(&y_seen), z.clone());
    let y_wake = rune_core::live::Wake::new(Arc::new(move || {
        *y_seen_s.lock().unwrap() = Some((
            z_for_y.decoded().is_some(),
            z_for_y.wait().map_err(|e| e.to_string()),
        ));
    }));
    let _y_sub = y.pixels().source.subscribe(&y_wake);

    let z_notified = Signal::new();
    let z_notified_s = Arc::clone(&z_notified);
    let z_wake = rune_core::live::Wake::new(Arc::new(move || z_notified_s.set()));
    let _z_sub = z.pixels().source.subscribe(&z_wake);

    let pending = y.populate_decoded_from_canonical_deferred(&x_state);
    drop(x_state);
    pending.complete();
    assert_eq!(*y_seen.lock().unwrap(), Some((true, Ok([2, 2]))));
    assert!(z_notified.wait_timeout(), "late-attached transitive deferred follower must notify");
    assert!(matches!(&*y_state.followers.lock().unwrap(), crate::Followers::AwaitingTail(_)));
    assert!(!y.is_ready() && !z.is_ready());
}

#[test]
fn wait_ready_fast_path_skips_lock_once_ready_for_ok_and_err() {
    let ok_state = Arc::new(crate::State::new([0xC0; 32], crate::Pixels::new()));
    let ok_img = Image::new(Arc::clone(&ok_state));
    ok_img.finish(crate::mips::mip_chain_with_options(
        2,
        2,
        &[255; 16],
        None,
        crate::ColorGamut::Srgb,
        true,
    ));
    let held_ok = ok_state.ready_wait.lock.lock().unwrap();
    assert_eq!(ok_img.wait(), Ok([2, 2]));
    drop(held_ok);

    let err_state = Arc::new(crate::State::new([0xC1; 32], crate::Pixels::new()));
    let err_img = Image::new(Arc::clone(&err_state));
    err_img.finish(Err(crate::ImageError("already failed".into())));
    let held_err = err_state.ready_wait.lock.lock().unwrap();
    assert_eq!(err_img.wait(), Err(&crate::ImageError("already failed".into())));
    drop(held_err);
}

#[test]
fn wait_parks_during_wait_pending_ignores_spurious_notify_and_wakes_all() {
    let state = Arc::new(crate::State::new([0xC2; 32], crate::Pixels::new()));
    let img = Image::new(Arc::clone(&state));
    let worker_img = Image::new(Arc::clone(&state));
    let (waker, woke, proceed) = gating_waker();
    let decoded = crate::mips::mip_chain_with_options(
        2,
        2,
        &[255; 16],
        None,
        crate::ColorGamut::Srgb,
        true,
    );
    let worker = std::thread::spawn(move || {
        worker_img.finish_from_worker(decoded, &waker);
    });
    assert!(woke.wait_timeout(), "worker waker must fire");
    assert_eq!(state.ready_wait.state.load(Ordering::Acquire), crate::WAIT_PENDING);

    let barrier = Arc::new(Barrier::new(4));
    let (done_tx, done_rx) = mpsc::channel();
    let mut waiters = Vec::with_capacity(3);
    for _ in 0..3 {
        let img_c = img.clone();
        let b = Arc::clone(&barrier);
        let tx = done_tx.clone();
        waiters.push(std::thread::spawn(move || {
            b.wait();
            let got = img_c.wait().map_err(|e| e.to_string());
            tx.send((got, rune_core::time::now())).ok();
        }));
    }
    drop(done_tx);
    barrier.wait();

    for _ in 0..2 {
        std::thread::sleep(Duration::from_millis(15));
        state.ready_wait.cv.notify_all();
    }
    assert!(
        matches!(done_rx.recv_timeout(Duration::from_millis(40)), Err(mpsc::RecvTimeoutError::Timeout)),
        "waiters must stay parked while ReadyNotifyGuard keeps state in WAIT_PENDING",
    );

    let released_at = rune_core::time::now();
    proceed.set();
    for _ in 0..3 {
        let (got, finished_at) = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("every concurrent waiter must wake once ReadyNotifyGuard drops");
        assert_eq!(got, Ok([2, 2]));
        assert!(finished_at.saturating_duration_since(released_at) < Duration::from_secs(2));
    }
    for waiter in waiters {
        waiter.join().unwrap();
    }
    worker.join().unwrap();
}

#[test]
fn wait_wakes_on_error_and_deferred_drop_without_downgrading_ready() {
    let err_state = Arc::new(crate::State::new([0xC3; 32], crate::Pixels::new()));
    let err_img = Image::new(Arc::clone(&err_state));
    let worker_img = Image::new(err_state);
    let (waker, woke, proceed) = gating_waker();
    let worker = std::thread::spawn(move || {
        worker_img.finish_from_worker(Err(crate::ImageError("decode failed".into())), &waker);
    });
    assert!(woke.wait_timeout(), "error waker must fire");

    let (done_tx, done_rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        done_tx.send(err_img.wait().map_err(|e| e.to_string())).ok();
    });
    assert!(matches!(done_rx.recv_timeout(Duration::from_millis(20)), Err(mpsc::RecvTimeoutError::Timeout)));
    proceed.set();
    assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)), Ok(Err("decode failed".into())));
    waiter.join().unwrap();
    worker.join().unwrap();

    // `test_gpu_epoch == 0` has no active live uploader under `#[cfg(test)]`, so dropping the
    // deferred guard unblocks an external waiter immediately and `WAIT_READY` never downgrades.
    let def_state = Arc::new(crate::State::new([0xC4; 32], crate::Pixels::new()));
    let deferred_guard = def_state.begin_deferred_notify();
    let barrier = Arc::new(Barrier::new(2));
    let (def_tx, def_rx) = mpsc::channel();
    let def_state_w = Arc::clone(&def_state);
    let b = Arc::clone(&barrier);
    let def_waiter = std::thread::spawn(move || {
        b.wait();
        def_state_w.wait_ready();
        def_tx.send(()).ok();
    });
    barrier.wait();
    assert!(matches!(def_rx.recv_timeout(Duration::from_millis(25)), Err(mpsc::RecvTimeoutError::Timeout)));
    drop(deferred_guard);
    assert_eq!(def_rx.recv_timeout(Duration::from_secs(5)), Ok(()));
    def_waiter.join().unwrap();
    assert_eq!(def_state.ready_wait.state.load(Ordering::Acquire), crate::WAIT_DEFERRED);

    drop(def_state.begin_ready_notify().expect("first ready transition must win"));
    assert_eq!(def_state.ready_wait.state.load(Ordering::Acquire), crate::WAIT_READY);
    def_state.notify_wait_deferred();
    drop(def_state.begin_deferred_notify());
    assert_eq!(def_state.ready_wait.state.load(Ordering::Acquire), crate::WAIT_READY);
}

#[test]
fn wait_ready_racing_guard_drop_never_loses_wakeup() {
    for _ in 0..64 {
        let state = Arc::new(crate::State::new([0xC5; 32], crate::Pixels::new()));
        let guard = state.begin_ready_notify().expect("ready guard");
        let barrier = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();
        let state_w = Arc::clone(&state);
        let b = Arc::clone(&barrier);
        let waiter = std::thread::spawn(move || {
            b.wait();
            state_w.wait_ready();
            tx.send(()).ok();
        });
        barrier.wait();
        drop(guard);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(()),
            "ReadyNotifyGuard::drop racing wait_ready must never lose wakeup",
        );
        waiter.join().unwrap();
    }
}

#[test]
fn wait_deferred_exits_after_uploader_unregisters_and_recovers_from_poison() {
    struct LiveUploader(u64);
    impl crate::gpu_upload::GpuImageUploader for LiveUploader {
        fn device_key(&self) -> u64 { self.0 }
        fn max_texture_dim(&self) -> u32 { 4096 }
        fn is_live(&self) -> bool { true }
        fn enqueue(&self, _payload: crate::gpu_upload::GpuUploadPayload) -> bool { false }
    }

    const DEV_KEY: u64 = 0x8312_0009;
    let (mut guard, epoch) = BudgetResetGuard::enter(&[DEV_KEY]);
    let uploader = Arc::new(LiveUploader(DEV_KEY));
    guard.set_device(DEV_KEY);
    crate::gpu_upload::register_gpu_uploader(
        Arc::downgrade(&uploader) as std::sync::Weak<dyn crate::gpu_upload::GpuImageUploader>,
    );

    let state = Arc::new(
        crate::State::new([0xC6; 32], crate::Pixels::new()).with_test_gpu_epoch(epoch),
    );
    state.notify_wait_deferred();
    let (tx, rx) = mpsc::channel();
    let state_w = Arc::clone(&state);
    let waiter = std::thread::spawn(move || {
        state_w.wait_ready();
        tx.send(()).ok();
    });
    assert!(
        matches!(rx.recv_timeout(Duration::from_millis(20)), Err(mpsc::RecvTimeoutError::Timeout)),
        "WAIT_DEFERRED must stay blocked while a live uploader is registered",
    );
    crate::gpu_upload::unregister_gpu_uploader(DEV_KEY);
    drop(uploader);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(()));
    waiter.join().unwrap();
    drop(guard);

    let poisoned = Arc::new(crate::State::new([0xC7; 32], crate::Pixels::new()));
    let poisoned_c = Arc::clone(&poisoned);
    let poisoner = std::thread::spawn(move || {
        let _held = poisoned_c.ready_wait.lock.lock().unwrap();
        panic!("intentional ready_wait lock poison");
    });
    assert!(poisoner.join().is_err());
    assert!(poisoned.ready_wait.lock.is_poisoned());

    let ready_guard = poisoned.begin_ready_notify().expect("ready guard after poison");
    let barrier = Arc::new(Barrier::new(2));
    let (p_tx, p_rx) = mpsc::channel();
    let poisoned_w = Arc::clone(&poisoned);
    let b = Arc::clone(&barrier);
    let p_waiter = std::thread::spawn(move || {
        b.wait();
        poisoned_w.wait_ready();
        p_tx.send(()).ok();
    });
    barrier.wait();
    drop(ready_guard);
    assert_eq!(p_rx.recv_timeout(Duration::from_secs(5)), Ok(()));
    p_waiter.join().unwrap();
}

#[test]
fn cached_parallelism_returns_at_least_one_and_is_stable() {
    let n = crate::decode::cached_parallelism();
    assert!(n >= 1);
    assert_eq!(crate::decode::cached_parallelism(), n);
    assert!(crate::decode::cached_parallelism_or(4) >= 1);
}

#[test]
fn encoded_bytes_owned_borrows_without_copy_and_converts_lazily() {
    let raw = vec![0x5Au8; 512];
    let ptr = raw.as_ptr();
    let owned = super::EncodedBytes::Owned(raw);
    assert_eq!(owned.as_ptr(), ptr);
    assert_eq!(owned.len(), 512);
    let arc = owned.into_arc();
    assert_eq!(arc.as_ref(), &[0x5Au8; 512][..]);

    let shared_arc: Arc<[u8]> = Arc::from([1u8, 2, 3, 4].as_slice());
    let shared_ptr = shared_arc.as_ptr();
    let shared = super::EncodedBytes::Shared(shared_arc);
    assert_eq!(shared.as_ptr(), shared_ptr);
    assert_eq!(shared.into_arc().as_ptr(), shared_ptr);
}

#[test]
fn read_with_prefix_handles_exact_short_grown_and_oversized_inputs() {
    use super::file_buf::{ReadFileError, read_with_prefix};

    let data = vec![0xA5u8; 1024 * 1024 + 37];
    let prefix = &data[..12];
    let mut exact = std::io::Cursor::new(&data[12..]);
    let got = read_with_prefix(&mut exact, prefix, data.len() as u64, data.len() as u64)
        .expect("exact read");
    assert_eq!(&*got, data.as_slice());
    #[cfg(target_vendor = "apple")]
    assert!(matches!(got, super::EncodedBytes::Mapped(_)));
    assert_eq!(got.into_arc().as_ref(), data.as_slice());

    // File shrank after stat.
    let mut short = std::io::Cursor::new(&data[12..100]);
    let got_short = read_with_prefix(&mut short, prefix, data.len() as u64, data.len() as u64)
        .expect("short read");
    assert_eq!(&*got_short, &data[..100]);

    // File grew within max_file_bytes.
    let mut grown = std::io::Cursor::new(&data[12..]);
    let got_grown = read_with_prefix(&mut grown, prefix, (data.len() - 5) as u64, data.len() as u64)
        .expect("grown read");
    assert_eq!(&*got_grown, data.as_slice());

    // File grew past max_file_bytes.
    let mut over = std::io::Cursor::new(&data[12..]);
    let err = read_with_prefix(
        &mut over,
        prefix,
        (data.len() - 1) as u64,
        (data.len() - 1) as u64,
    );
    assert!(matches!(err, Err(ReadFileError::TooLarge)));
}

#[test]
fn read_regular_file_checked_max_reads_large_file_and_rejects_invalid() {
    let dir = std::env::temp_dir().join(format!("rune-read-reg-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("payload.bin");
    let data: Vec<u8> =
        (0..(300 * 1024usize)).map(|i| (i.wrapping_mul(31) & 0xff) as u8).collect();
    std::fs::write(&path, &data).unwrap();

    let got = crate::decode::read_regular_file_checked_max(&path, 512 * 1024)
        .unwrap_or_else(|e| panic!("unexpected read error: {}", e.error));
    assert_eq!(got, data);
    assert!(got.capacity() >= data.len() && got.capacity() <= data.len() + 64);

    let exact = crate::decode::read_regular_file_checked_max(&path, data.len() as u64)
        .unwrap_or_else(|e| panic!("unexpected exact read error: {}", e.error));
    assert_eq!(exact, data);

    let Err(over) = crate::decode::read_regular_file_checked_max(&path, data.len() as u64 - 1)
    else {
        panic!("expected over-limit error");
    };
    assert!(over.error.0.contains("file is too large"), "unexpected: {}", over.error);

    let Err(dir_err) = crate::decode::read_regular_file_checked_max(&dir, 1024) else {
        panic!("expected directory error");
    };
    assert!(dir_err.error.0.contains("not a regular file"), "unexpected: {}", dir_err.error);

    let Err(missing) = crate::decode::read_regular_file_checked_max(&dir.join("missing"), 1024)
    else {
        panic!("expected missing error");
    };
    assert!(missing.not_found);

    #[cfg(unix)]
    {
        let link = dir.join("link.bin");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let linked = crate::decode::read_regular_file_checked_max(&link, 512 * 1024)
            .unwrap_or_else(|e| panic!("unexpected symlink read error: {}", e.error));
        assert_eq!(linked, data);
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fail_close_guard_unblocks_waiters_and_drains_followers_on_panic() {
    use std::sync::atomic::AtomicBool;

    let root = Image::new(Arc::new(crate::State::new([0xD1; 32], crate::Pixels::new())));
    let child = Image::new(Arc::new(crate::State::new([0xD2; 32], crate::Pixels::new())));
    let grand = Image::new(Arc::new(crate::State::new([0xD3; 32], crate::Pixels::new())));

    let rw = Arc::new(AtomicBool::new(false));
    let cw = Arc::new(AtomicBool::new(false));
    let gw = Arc::new(AtomicBool::new(false));
    let mk_waker = |flag: &Arc<AtomicBool>| -> rune_core::Waker {
        let f = Arc::clone(flag);
        Arc::new(move || f.store(true, Ordering::Release))
    };
    if let crate::Followers::Decoding(list) = &mut *root.state().followers.lock().unwrap() {
        list.push((Arc::downgrade(child.state()), mk_waker(&cw)));
    }
    if let crate::Followers::Decoding(list) = &mut *child.state().followers.lock().unwrap() {
        list.push((Arc::downgrade(grand.state()), mk_waker(&gw)));
    }

    let spawn_waiter = |img: &Image| {
        let img = img.clone();
        let (tx, rx) = mpsc::channel();
        let h = std::thread::spawn(move || {
            tx.send(img.wait().map_err(|e| e.0.clone())).ok();
        });
        (h, rx)
    };
    let (hr, rxr) = spawn_waiter(&root);
    let (hc, rxc) = spawn_waiter(&child);
    let (hg, rxg) = spawn_waiter(&grand);

    let root_weak = Arc::downgrade(root.state());
    let root_waker = mk_waker(&rw);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = super::FailCloseGuard::new(root_weak, Some(root_waker), "simulated panic");
        panic!("boom");
    }));
    assert!(res.is_err());

    for (h, rx) in [(hr, rxr), (hc, rxc), (hg, rxg)] {
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Err("simulated panic".into())));
        h.join().unwrap();
    }
    for img in [&root, &child, &grand] {
        assert!(img.is_ready());
        assert_eq!(img.state().ready_wait.state.load(Ordering::Acquire), crate::WAIT_READY);
    }
    assert!(rw.load(Ordering::Acquire) && cw.load(Ordering::Acquire) && gw.load(Ordering::Acquire));

    let disarmed = Image::new(Arc::new(crate::State::new([0xD4; 32], crate::Pixels::new())));
    super::FailCloseGuard::new(Arc::downgrade(disarmed.state()), None, "unused").disarm();
    assert!(!disarmed.is_ready() && disarmed.error().is_none());

    let ok_state = Arc::new(crate::State::new([0xD5; 32], crate::Pixels::new()));
    let ok_img = Image::new(Arc::clone(&ok_state));
    let ok_f1 = Image::new(Arc::new(crate::State::new([0xD6; 32], crate::Pixels::new())));
    let ok_f2 = Image::new(Arc::new(crate::State::new([0xD7; 32], crate::Pixels::new())));
    let panic_wake = rune_core::live::Wake::new(Arc::new(|| panic!("subscriber panic")));
    let _sub = ok_f1.pixels().source.subscribe(&panic_wake);
    let decoded = crate::mips::mip_chain(1, 1, &[1, 2, 3, 255]).unwrap();
    ok_state.decoded.set(Ok(crate::DecodedSlot::Retained(Arc::new(decoded)))).ok();
    ok_state.notify_wait_deferred();
    if let crate::Followers::Decoding(list) = &mut *ok_state.followers.lock().unwrap() {
        list.push((Arc::downgrade(ok_f1.state()), Arc::new(|| {})));
        list.push((Arc::downgrade(ok_f2.state()), Arc::new(|| {})));
    }
    super::fail_close_state(ok_state, None, "tail panicked");
    assert_eq!(ok_img.wait(), Ok([1, 1]));
    assert_eq!(ok_f1.wait(), Ok([1, 1]));
    assert_eq!(ok_f2.wait(), Ok([1, 1]));
    assert_eq!(ok_img.state().ready_wait.state.load(Ordering::Acquire), crate::WAIT_READY);
    assert_eq!(ok_f2.state().ready_wait.state.load(Ordering::Acquire), crate::WAIT_READY);
}
