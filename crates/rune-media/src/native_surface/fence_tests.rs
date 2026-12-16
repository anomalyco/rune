use super::fence::{WaitStrategy, resolve_wait_strategy};
use super::*;

const fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn producer_fence_and_wait_mode_are_send_sync_and_default() {
    assert_send_sync::<ProducerFence>();
    assert_send_sync::<FenceWaitMode>();
    assert_eq!(FenceWaitMode::default(), FenceWaitMode::GpuOrDefer);
    assert_ne!(FenceWaitMode::GpuOrDefer, FenceWaitMode::DeferUntilSignaled);
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "linux",
    target_os = "android",
    target_os = "windows"
)))]
#[test]
fn unsupported_targets_have_zero_sized_option_producer_fence() {
    assert_eq!(std::mem::size_of::<Option<ProducerFence>>(), 0);
}

#[test]
fn resolve_wait_strategy_covers_all_combinations() {
    let modes = [FenceWaitMode::GpuOrDefer, FenceWaitMode::DeferUntilSignaled];
    for has_fence in [false, true] {
        for signaled in [false, true] {
            for mode in modes {
                for gpu_ok in [false, true] {
                    let got = resolve_wait_strategy(has_fence, signaled, mode, gpu_ok);
                    let want = if !has_fence || signaled {
                        WaitStrategy::ReadyNow
                    } else if mode == FenceWaitMode::GpuOrDefer && gpu_ok {
                        WaitStrategy::GpuWait
                    } else {
                        WaitStrategy::DeferOffThread
                    };
                    assert_eq!(
                        got, want,
                        "has_fence={has_fence} signaled={signaled} mode={mode:?} gpu_ok={gpu_ok}"
                    );
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod waiter_tests {
    use super::super::fence::{DeferredWaiter, PollStatus};
    use super::super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn deferred_waiter_is_lazy_and_stop_without_watch_spawns_no_thread() {
        let mut waiter = DeferredWaiter::default();
        assert!(!waiter.is_spawned());
        waiter.cancel(1);
        waiter.retain_surfaces(|_| false);
        waiter.clear();
        waiter.stop();
        assert!(!waiter.is_spawned());
    }

    #[test]
    fn deferred_waiter_bumps_revision_and_wakes_outside_surface_lock() {
        let surface = NativeSurface::new();
        let (tx, rx) = mpsc::channel();
        let probe = surface.clone();
        surface.set_waker(Arc::new(move || {
            let lock_free = probe.0.try_lock().is_ok();
            let rev = probe.revision();
            tx.send((lock_free, rev)).ok();
        }));

        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        let (push_free, push_rev) = rx.recv_timeout(WAIT).expect("push wake");
        assert!(push_free);
        let frame = surface.latest().unwrap();

        let ready = Arc::new(AtomicBool::new(false));
        let ready_worker = ready.clone();
        let mut waiter = DeferredWaiter::default();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &frame,
            Box::new(move |ms| {
                if ready_worker.load(Ordering::Acquire) {
                    PollStatus::Ready
                } else {
                    std::thread::sleep(Duration::from_millis(u64::from(ms.min(2))));
                    PollStatus::Pending
                }
            }),
        );
        assert!(waiter.is_spawned());
        assert!(rx.recv_timeout(Duration::from_millis(20)).is_err(), "must not wake before signal");
        assert_eq!(surface.revision(), push_rev);

        ready.store(true, Ordering::Release);
        let (wake_free, ready_rev) = rx.recv_timeout(WAIT).expect("fence-ready wake");
        assert!(wake_free, "waker must run outside NativeSurface lock");
        assert!(ready_rev > push_rev, "ready signal must bump SurfaceStamp revision");
        assert!(rx.recv_timeout(Duration::from_millis(25)).is_err(), "must wake only once");
        waiter.stop();
    }

    #[test]
    fn deferred_waiter_coalesces_duplicate_watch_for_same_frame() {
        let surface = NativeSurface::new();
        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        let frame = surface.latest().unwrap();

        let first_polls = Arc::new(AtomicUsize::new(0));
        let second_polls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel();
        surface.set_waker(Arc::new(move || {
            done_tx.send(()).ok();
        }));

        let mut waiter = DeferredWaiter::default();
        let p1 = first_polls.clone();
        let g1 = gate.clone();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &frame,
            Box::new(move |ms| {
                p1.fetch_add(1, Ordering::SeqCst);
                if g1.load(Ordering::Acquire) {
                    PollStatus::Ready
                } else {
                    std::thread::sleep(Duration::from_millis(u64::from(ms.min(2))));
                    PollStatus::Pending
                }
            }),
        );
        let p2 = second_polls.clone();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &frame,
            Box::new(move |_| {
                p2.fetch_add(1, Ordering::SeqCst);
                PollStatus::Ready
            }),
        );
        assert!(done_rx.recv_timeout(Duration::from_millis(20)).is_err());
        assert_eq!(second_polls.load(Ordering::SeqCst), 0, "duplicate watch must be ignored");
        assert!(first_polls.load(Ordering::SeqCst) >= 1);
        gate.store(true, Ordering::Release);
        done_rx.recv_timeout(WAIT).expect("first watcher signals");
        waiter.stop();
    }

    #[test]
    fn deferred_waiter_releases_superseded_frame_immediately_and_skips_stale_wake() {
        let surface = NativeSurface::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = wakes.clone();
        surface.set_waker(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }));

        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        let frame1 = surface.latest().unwrap();
        let weak1 = Arc::downgrade(&frame1);

        let allow_signal = Arc::new(AtomicBool::new(false));
        let allow_worker = allow_signal.clone();
        let mut waiter = DeferredWaiter::default();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &frame1,
            Box::new(move |ms| {
                if allow_worker.load(Ordering::Acquire) {
                    PollStatus::Ready
                } else {
                    std::thread::sleep(Duration::from_millis(u64::from(ms.min(2))));
                    PollStatus::Pending
                }
            }),
        );
        drop(frame1);

        // Supersede with frame 2 while frame 1's fence is still unsignaled.
        surface.push_bytes(synthetic(8, 8, 2), 2).unwrap();
        assert!(
            weak1.upgrade().is_none(),
            "DeferredWaiter must hold only Weak<Frame> so superseded frames drop immediately"
        );
        let rev_after_f2 = surface.revision();
        let wakes_after_f2 = wakes.load(Ordering::SeqCst);

        allow_signal.store(true, Ordering::Release);
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(surface.revision(), rev_after_f2, "stale fence must not bump revision");
        assert_eq!(wakes.load(Ordering::SeqCst), wakes_after_f2, "stale fence must not wake");
        waiter.stop();
    }

    #[test]
    fn deferred_waiter_records_error_and_catches_panics() {
        let surface = NativeSurface::new();
        let (tx, rx) = mpsc::channel();
        let probe = surface.clone();
        surface.set_waker(Arc::new(move || {
            tx.send(probe.last_error()).ok();
        }));

        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), None);
        let f1 = surface.latest().unwrap();
        let mut waiter = DeferredWaiter::default();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &f1,
            Box::new(|_| PollStatus::Failed("fence error".into())),
        );
        assert_eq!(rx.recv_timeout(WAIT).unwrap().as_deref(), Some("fence error"));

        surface.set_error(None);
        surface.push_bytes(synthetic(8, 8, 2), 2).unwrap();
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), None);
        let f2 = surface.latest().unwrap();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &f2,
            Box::new(|_| panic!("boom in poll")),
        );
        let err = rx.recv_timeout(WAIT).unwrap().expect("panic converted to error");
        assert!(err.contains("panicked"), "unexpected error: {err}");
        waiter.stop();
    }

    #[test]
    fn deferred_waiter_stop_exits_promptly_on_never_signaled_fence() {
        let surface = NativeSurface::new();
        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        let frame = surface.latest().unwrap();
        let mut waiter = DeferredWaiter::default();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &frame,
            Box::new(|ms| {
                std::thread::sleep(Duration::from_millis(u64::from(ms)));
                PollStatus::Pending
            }),
        );
        let started = rune_core::time::now();
        waiter.stop();
        assert!(!waiter.is_spawned());
        assert!(started.elapsed() < Duration::from_secs(2), "stop() hung on unsignaled fence");
    }

    #[test]
    fn deferred_waiter_is_idle_and_stop_retires_thread() {
        let mut waiter = DeferredWaiter::default();
        assert!(waiter.is_idle());
        assert!(!waiter.is_spawned());

        let surface = NativeSurface::new();
        let (woke_tx, woke_rx) = mpsc::channel();
        surface.set_waker(std::sync::Arc::new(move || {
            woke_tx.send(()).ok();
        }));
        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        // Drain the wake fired by `push_bytes` so `woke_rx` below observes only `note_fence_ready`.
        woke_rx.recv_timeout(WAIT).expect("push_bytes wake");
        assert!(woke_rx.try_recv().is_err());
        let frame = surface.latest().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &frame,
            Box::new(move |_| {
                entered_tx.send(()).ok();
                release_rx.recv().ok();
                PollStatus::Ready
            }),
        );
        entered_rx.recv_timeout(WAIT).expect("entered wait step");
        assert!(waiter.is_spawned());
        assert!(!waiter.is_idle());

        release_tx.send(()).ok();
        woke_rx.recv_timeout(WAIT).expect("surface woken after Ready");
        let deadline = rune_core::time::now() + WAIT;
        while !waiter.is_idle() && rune_core::time::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(waiter.is_idle());
        waiter.stop();
        assert!(!waiter.is_spawned());
        assert!(waiter.is_idle());
    }

    #[test]
    fn deferred_waiter_retain_surfaces_cancels_in_flight_wait_without_requeueing() {
        let mut waiter = DeferredWaiter::default();
        // 1. In-flight Pending poll cancelled by retain_surfaces is discarded, not re-queued.
        let s_pending = NativeSurface::new();
        s_pending.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        let f_pending = s_pending.latest().unwrap();
        let polls = std::sync::Arc::new(AtomicUsize::new(0));
        let polls_c = polls.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        waiter.watch(
            s_pending.key(),
            s_pending.clone(),
            &f_pending,
            Box::new(move |_| {
                polls_c.fetch_add(1, Ordering::SeqCst);
                entered_tx.send(()).ok();
                release_rx.recv().ok();
                PollStatus::Pending
            }),
        );
        entered_rx.recv_timeout(WAIT).expect("entered pending wait");
        waiter.retain_surfaces(|_| false);
        release_tx.send(()).ok();
        let deadline = rune_core::time::now() + WAIT;
        while !waiter.is_idle() && rune_core::time::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(waiter.is_idle(), "cancelled in-flight Pending wait must not re-queue");
        assert_eq!(polls.load(Ordering::SeqCst), 1);

        // 2. In-flight Ready poll cancelled by retain_surfaces discards note_fence_ready.
        let s_ready = NativeSurface::new();
        let (woke_tx, woke_rx) = mpsc::channel();
        s_ready.set_waker(std::sync::Arc::new(move || {
            woke_tx.send(()).ok();
        }));
        s_ready.push_bytes(synthetic(8, 8, 2), 2).unwrap();
        woke_rx.recv_timeout(WAIT).expect("push_bytes wake");
        let rev_before = s_ready.revision();
        let f_ready = s_ready.latest().unwrap();
        let (entered2_tx, entered2_rx) = mpsc::channel();
        let (release2_tx, release2_rx) = mpsc::channel();
        waiter.watch(
            s_ready.key(),
            s_ready.clone(),
            &f_ready,
            Box::new(move |_| {
                entered2_tx.send(()).ok();
                release2_rx.recv().ok();
                PollStatus::Ready
            }),
        );
        entered2_rx.recv_timeout(WAIT).expect("entered ready wait");
        waiter.retain_surfaces(|_| false);
        release2_tx.send(()).ok();
        let deadline2 = rune_core::time::now() + WAIT;
        while !waiter.is_idle() && rune_core::time::now() < deadline2 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(waiter.is_idle());
        assert_eq!(s_ready.revision(), rev_before, "cancelled Ready wait must not bump revision");
        assert!(woke_rx.try_recv().is_err(), "cancelled Ready wait must not wake surface");
    }

    #[test]
    fn deferred_waiter_retire_when_idle_detaches_in_flight_and_exits_after_drain() {
        let mut waiter = DeferredWaiter::default();
        let surface = NativeSurface::new();
        let (woke_tx, woke_rx) = mpsc::channel();
        surface.set_waker(std::sync::Arc::new(move || {
            woke_tx.send(()).ok();
        }));
        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        woke_rx.recv_timeout(WAIT).expect("push_bytes wake");
        let frame = surface.latest().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &frame,
            Box::new(move |_| {
                entered_tx.send(()).ok();
                release_rx.recv().ok();
                PollStatus::Ready
            }),
        );
        entered_rx.recv_timeout(WAIT).expect("entered wait");
        assert!(!waiter.retire_when_idle(), "in-flight waiter must defer retirement");
        assert!(!waiter.has_join_handle(), "in-flight retire_when_idle must detach handle");
        assert!(waiter.is_spawned());

        release_tx.send(()).ok();
        woke_rx.recv_timeout(WAIT).expect("fence ready wake");
        let deadline = rune_core::time::now() + WAIT;
        while waiter.is_spawned() && rune_core::time::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!waiter.is_spawned(), "detached waiter must exit once queue drains");

        // A later watch cleanly respawns a fresh waiter thread.
        surface.push_bytes(synthetic(8, 8, 2), 2).unwrap();
        woke_rx.recv_timeout(WAIT).expect("second push_bytes wake");
        let frame2 = surface.latest().unwrap();
        waiter.watch(surface.key(), surface.clone(), &frame2, Box::new(|_| PollStatus::Ready));
        woke_rx.recv_timeout(WAIT).expect("respawned waiter fires ready wake");
        waiter.stop();
        assert!(!waiter.is_spawned());
    }
}

#[cfg(target_os = "windows")]
mod windows_fence_tests {
    #![allow(unsafe_code)]

    use super::super::windows::SharedTexture;
    use super::super::*;
    use rune_win32::Win32::System::Threading::CreateEventW;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn windows_producer_fence_validation_and_gpu_frame_transfer() {
        assert!(ProducerFence::from_d3d12_named_fence("", 1).is_err());
        // SAFETY: null and INVALID_HANDLE_VALUE are explicitly validated and rejected.
        assert!(unsafe { ProducerFence::from_d3d12_raw_handle(std::ptr::null_mut(), 1) }.is_err());
        assert!(
            // SAFETY: null and INVALID_HANDLE_VALUE are explicitly validated and rejected.
            unsafe {
                ProducerFence::from_d3d12_raw_handle((-1_isize) as *mut std::ffi::c_void, 1)
            }
            .is_err()
        );

        let named = ProducerFence::from_d3d12_named_fence("Local\\rune-fence-test", 42)
            .unwrap()
            .with_wait_mode(FenceWaitMode::DeferUntilSignaled);
        assert_eq!(named.value(), Some(42));
        assert_eq!(named.wait_mode(), FenceWaitMode::DeferUntilSignaled);
        assert_eq!(named.try_is_signaled(), None);

        // SAFETY: creates an unnamed Win32 event handle immediately wrapped into `OwnedHandle`.
        let raw_ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!raw_ev.is_null(), "CreateEventW returned null");
        // SAFETY: `raw_ev` is a uniquely owned valid Win32 handle returned by `CreateEventW`.
        let owned = unsafe { OwnedHandle::from_raw_handle(raw_ev) };
        let by_handle = ProducerFence::from_d3d12_handle(owned, 99).unwrap();
        assert_eq!(by_handle.value(), Some(99));
        assert_eq!(by_handle.wait_mode(), FenceWaitMode::GpuOrDefer);
        drop(by_handle);

        let released = Arc::new(AtomicUsize::new(0));
        let rel = released.clone();
        let tex = SharedTexture::named("Local\\rune-tex-test", 16, 8);
        assert!(!tex.has_producer_fence());
        let frame = GpuFrame::from_shared_texture(tex)
            .with_producer_fence(named)
            .on_release(move || {
                rel.fetch_add(1, Ordering::SeqCst);
            });
        assert!(frame.has_producer_fence());
        assert_eq!(frame.producer_fence().and_then(ProducerFence::value), Some(42));
        let GpuFrameHandle::SharedTexture(extracted) = frame.into_handle();
        assert!(extracted.has_producer_fence());
        assert_eq!(released.load(Ordering::SeqCst), 0, "into_handle must keep on_release armed");
        drop(extracted);
        assert_eq!(released.load(Ordering::SeqCst), 1);

        let direct = SharedTexture::named("Local\\rune-tex-2", 16, 8)
            .acquire_fence("Local\\rune-acq", 7)
            .release_fence("Local\\rune-rel", 7);
        assert!(direct.has_producer_fence());
        let wrapped = GpuFrame::from(direct);
        assert!(wrapped.has_producer_fence());
        assert!(wrapped.producer_fence().is_none());
    }
}

#[cfg(target_os = "linux")]
mod linux_fence_tests {
    #![allow(unsafe_code)]

    use super::super::fence::{DeferredWaiter, PollStatus, poll_sync_fd};
    use super::super::linux::{
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, Dmabuf, DmabufBuffer, DmabufPlane,
    };
    use super::super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    fn make_pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element out-array for `libc::pipe`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe failed");
        // SAFETY: `pipe` succeeded and returned two newly opened owned file descriptors.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn linux_sync_file_fence_poll_and_gpu_frame_transfer() {
        let (read_fd, write_fd) = make_pipe();
        let fence = ProducerFence::from_sync_file(read_fd)
            .with_wait_mode(FenceWaitMode::DeferUntilSignaled);
        assert_eq!(fence.value(), None);
        assert_eq!(fence.wait_mode(), FenceWaitMode::DeferUntilSignaled);
        assert_eq!(fence.try_is_signaled(), Some(false));

        let byte = [1u8];
        // SAFETY: `write_fd` is a live owned pipe write end.
        assert_eq!(unsafe { libc::write(write_fd.as_raw_fd(), byte.as_ptr().cast(), 1) }, 1);
        assert_eq!(fence.try_is_signaled(), Some(true));
        drop(write_fd);

        let path = std::env::temp_dir()
            .join(format!("rune-fence-linux-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.set_len(16 * 4 * 8).unwrap();
        std::fs::remove_file(&path).unwrap();
        let plane = DmabufPlane {
            fd: OwnedFd::from(file),
            offset: 0,
            stride: 64,
            modifier: DRM_FORMAT_MOD_LINEAR,
        };
        let buf = Arc::new(DmabufBuffer::new(plane, [16, 8], DRM_FORMAT_ARGB8888).unwrap());
        let released = Arc::new(AtomicUsize::new(0));
        let rel = released.clone();
        let frame = GpuFrame::from_dmabuf(Dmabuf::new(buf))
            .with_producer_fence(fence)
            .on_release(move || {
                rel.fetch_add(1, Ordering::SeqCst);
            });
        assert!(frame.has_producer_fence());
        let GpuFrameHandle::Dmabuf(extracted) = frame.into_handle();
        assert!(extracted.has_producer_fence());
        assert_eq!(released.load(Ordering::SeqCst), 0);
        drop(extracted);
        assert_eq!(released.load(Ordering::SeqCst), 1);

        // Exercise off-thread poll readiness wake using DeferredWaiter + pipe.
        let (r2, w2) = make_pipe();
        let surface = NativeSurface::new();
        let (tx, rx) = mpsc::channel();
        surface.set_waker(Arc::new(move || {
            tx.send(()).ok();
        }));
        surface.push_bytes(synthetic(8, 8, 1), 1).unwrap();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let pushed = surface.latest().unwrap();
        let mut waiter = DeferredWaiter::default();
        waiter.watch(
            surface.key(),
            surface.clone(),
            &pushed,
            Box::new(move |ms| poll_sync_fd(r2.as_raw_fd(), ms as i32)),
        );
        assert!(rx.recv_timeout(Duration::from_millis(20)).is_err());
        // SAFETY: `w2` is a live owned pipe write end.
        assert_eq!(unsafe { libc::write(w2.as_raw_fd(), byte.as_ptr().cast(), 1) }, 1);
        rx.recv_timeout(Duration::from_secs(2)).expect("poll woke surface");
        assert_eq!(poll_sync_fd(-1, 0), PollStatus::Failed("invalid sync_file fence descriptor".into()));
        waiter.stop();
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod macos_fence_tests {
    #![allow(unsafe_code)]

    #[cfg(all(feature = "wgpu-metal-fallback", feature = "metal-backend"))]
    use super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw};
    #[cfg(all(feature = "wgpu-metal-fallback", feature = "metal-backend"))]
    use super::super::macos::PixelBuffer;
    use super::super::*;
    use objc2::rc::Retained;
    use objc2_foundation::NSObject;
    #[cfg(all(feature = "wgpu-metal-fallback", feature = "metal-backend"))]
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    #[cfg(all(feature = "wgpu-metal-fallback", feature = "metal-backend"))]
    use std::sync::mpsc;
    #[cfg(all(feature = "wgpu-metal-fallback", feature = "metal-backend"))]
    use std::time::Duration;

    #[cfg(all(feature = "wgpu-metal-fallback", feature = "metal-backend"))]
    fn solid_bgra(bgra: [u8; 4]) -> PixelBuffer {
        PixelBuffer::from_bytes(&ByteFrame {
            width: 8,
            height: 8,
            format: Format::Bgra,
            color: ColorInfo::default(),
            planes: [bgra.repeat(64), Vec::new()],
        })
        .unwrap()
    }

    #[test]
    fn macos_metal_shared_event_rejects_null_and_wrong_class() {
        // SAFETY: null pointer is explicitly checked and rejected.
        assert!(unsafe { ProducerFence::from_metal_shared_event(std::ptr::null_mut(), 1) }.is_err());
        let wrong = NSObject::new();
        let raw = Retained::as_ptr(&wrong).cast_mut().cast::<std::ffi::c_void>();
        // SAFETY: `wrong` is a live Objective-C `NSObject` safe to message `conformsToProtocol:`.
        let err = unsafe { ProducerFence::from_metal_shared_event(raw, 1) }.unwrap_err();
        assert!(err.contains("MTLSharedEvent"), "unexpected error: {err}");
    }

    #[cfg(all(feature = "wgpu-metal-fallback", feature = "metal-backend"))]
    #[test]
    fn macos_metal_shared_event_defer_and_gpu_wait() {
        let Some(gpu) = Gpu::headless_wgpu() else { return };
        let event = gpu
            .device
            .try_raw_metal_device()
            .and_then(|d| d.new_shared_event())
            .expect("MTLSharedEvent");
        let raw = event.as_ptr().cast::<std::ffi::c_void>();

        // 1. DeferUntilSignaled keeps frame 1 rendered until producer signals value 1.
        // SAFETY: `raw` is a live `MTLSharedEvent`.
        let defer_fence = unsafe { ProducerFence::from_metal_shared_event(raw, 1) }
            .unwrap()
            .with_wait_mode(FenceWaitMode::DeferUntilSignaled);
        assert_eq!(defer_fence.value(), Some(1));
        assert_eq!(defer_fence.try_is_signaled(), Some(false));

        let surface = NativeSurface::new();
        let (wake_tx, wake_rx) = mpsc::channel();
        surface.set_waker(Arc::new(move || {
            wake_tx.send(()).ok();
        }));
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, 8, 8);

        // Frame 1: solid red (BGRA = [0, 0, 255, 255]).
        surface.push(solid_bgra([0, 0, 255, 255]), 1).unwrap();
        wake_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let d = [draw(&surface, [0.0, 0.0, 8.0, 8.0])];
        renderer.prepare(&gpu.device, &gpu.queue, &d, (8, 8));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_waits(&mut enc);
        {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            renderer.draw(&mut pass, 0);
        }
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        let px1 = target.read(&gpu.device);
        assert!(px1[0] > 200 && px1[1] < 20, "expected red frame 1, got {:?}", &px1[..4]);

        // Frame 2: solid green behind unsignaled DeferUntilSignaled fence.
        let rel = Arc::new(AtomicUsize::new(0));
        let rel_c = rel.clone();
        let f2 = GpuFrame::from(solid_bgra([0, 255, 0, 255]))
            .with_producer_fence(defer_fence)
            .on_release(move || {
                rel_c.fetch_add(1, Ordering::SeqCst);
            });
        surface.push_gpu_frame(f2, 2).unwrap();
        wake_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let rev_before = surface.revision();
        renderer.prepare(&gpu.device, &gpu.queue, &d, (8, 8));
        let mut enc2 = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_waits(&mut enc2);
        {
            let mut pass = enc2.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            renderer.draw(&mut pass, 0);
        }
        target.copy(&mut enc2);
        renderer.submit(&gpu.queue, enc2);
        let px_held = target.read(&gpu.device);
        assert!(px_held[0] > 200 && px_held[1] < 20, "must keep drawing frame 1 while unsignaled, got {:?}", &px_held[..4]);

        // Signal event -> value 1; waiter bumps revision and wakes surface.
        event.set_signaled_value(1);
        wake_rx.recv_timeout(Duration::from_secs(5)).expect("defer wake after signal");
        assert!(surface.revision() > rev_before);
        renderer.prepare(&gpu.device, &gpu.queue, &d, (8, 8));
        let mut enc3 = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_waits(&mut enc3);
        {
            let mut pass = enc3.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            renderer.draw(&mut pass, 0);
        }
        target.copy(&mut enc3);
        renderer.submit(&gpu.queue, enc3);
        let px2 = target.read(&gpu.device);
        assert!(px2[1] > 200 && px2[0] < 20, "expected green frame 2 after signal, got {:?}", &px2[..4]);

        // 2. GpuOrDefer holds submission on GPU until background thread signals value 2.
        // SAFETY: `raw` is a live `MTLSharedEvent`; this test signals value 2 shortly after submit.
        let pb3 = unsafe { solid_bgra([255, 0, 0, 255]).ready_after(raw, 2) }.unwrap();
        assert!(pb3.has_producer_fence());
        let completed = Arc::new(AtomicBool::new(false));
        let comp_c = completed.clone();
        surface.set_observer(Arc::new(move |t| {
            if t.frame_id == 3 && t.completed_at.is_some() {
                comp_c.store(true, Ordering::SeqCst);
            }
        }));
        surface.push(pb3, 3).unwrap();
        renderer.prepare(&gpu.device, &gpu.queue, &d, (8, 8));
        let mut enc4 = gpu.device.create_command_encoder(&Default::default());
        renderer.encode_waits(&mut enc4);
        {
            let mut pass = enc4.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            renderer.draw(&mut pass, 0);
        }
        target.copy(&mut enc4);
        renderer.submit(&gpu.queue, enc4);
        std::thread::sleep(Duration::from_millis(25));
        assert!(!completed.load(Ordering::SeqCst), "frame 3 must not finish before GPU fence signals");
        event.set_signaled_value(2);
        let px3 = target.read(&gpu.device);
        assert!(px3[2] > 200 && px3[0] < 20, "expected blue frame 3 after GPU signal, got {:?}", &px3[..4]);
        surface.clear();
        renderer.prepare(&gpu.device, &gpu.queue, &[], (8, 8));
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
        assert_eq!(rel.load(Ordering::SeqCst), 1);
    }
}