use std::sync::{Arc, Condvar, Mutex};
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
