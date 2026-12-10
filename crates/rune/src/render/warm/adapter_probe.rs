//! Hardware-only adapter-probe classification for background GPU warm-up (`render::warm`).
//!
//! Keeps speculative idle warm-up from calling `adapter.request_device`, compiling shaders, or
//! submitting an offscreen clear pass when only software adapters qualify, while preserving
//! clean-slot semantics for other windows and later explicit software requests.

use crate::render::device::DisplayDeviceError;

/// Whether `make_owned` should enforce a hardware-only adapter probe before `request_device`.
///
/// True for Linux idle handover (`requested_hardware_only`) and for Linux pre-display warm-up
/// before `EventLoop::run_app` registers a windowing display handle (`linux_pre_display_gl_deferred`),
/// so `lavapipe` is rejected before `request_device` instead of creating and dropping a device.
pub(super) const fn effective_hardware_only(
    requested_hardware_only: bool,
    linux_pre_display_gl_deferred: bool,
) -> bool {
    requested_hardware_only || linux_pre_display_gl_deferred
}

/// Classification of [`crate::render::Gpu::try_for_display_with_requirement`] for `render::warm`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DisplayDeviceDecision<G> {
    /// A qualifying GPU device was created.
    Ready(G),
    /// Caller explicitly requested `hardware_only` and only software adapters qualified (rejected
    /// before `request_device`, shader compilation, and the 8x8 clear pass).
    NoHardwareAdapter,
    /// Linux pre-display warm-up deferred software/missing Vulkan until `EventLoop::run_app`
    /// registers the display handle (does not latch a `Terminal` owner).
    DeferredPreDisplay,
    /// Genuine initialization failure.
    Failed(String),
}

/// Maps the typed display-device result into a warm-up build decision.
pub(super) fn classify_display_device<G>(
    result: Result<G, DisplayDeviceError>,
    requested_hardware_only: bool,
    linux_pre_display_gl_deferred: bool,
) -> DisplayDeviceDecision<G> {
    match result {
        Ok(gpu) => DisplayDeviceDecision::Ready(gpu),
        Err(DisplayDeviceError::NoHardwareAdapter(_)) => {
            if requested_hardware_only {
                DisplayDeviceDecision::NoHardwareAdapter
            } else {
                DisplayDeviceDecision::DeferredPreDisplay
            }
        }
        Err(DisplayDeviceError::Failed(err)) => {
            if linux_pre_display_gl_deferred {
                DisplayDeviceDecision::DeferredPreDisplay
            } else {
                DisplayDeviceDecision::Failed(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    use super::*;
    use crate::gpu::pick::{PickError, WARP_DEVICE_ID, WARP_VENDOR_ID, is_software_info};
    use crate::render::warm_machine::{
        BuildOutcome, Clock, ShutdownOutcome, State, WarmOutcome, WarmSlot,
    };
    use crate::time::Instant;

    struct FakeClock(Mutex<Instant>);

    impl FakeClock {
        fn new(t0: Instant) -> Self {
            Self(Mutex::new(t0))
        }
    }

    impl Clock for Arc<FakeClock> {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    struct Gate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }

    impl Gate {
        fn new() -> Arc<Self> {
            Arc::new(Self { state: Mutex::new((false, false)), cv: Condvar::new() })
        }

        fn enter_and_wait(&self) {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.0 = true;
            self.cv.notify_all();
            while !g.1 {
                g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }

        fn wait_entered(&self) {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            while !g.0 {
                g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }

        fn release(&self) {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.1 = true;
            self.cv.notify_all();
        }
    }

    struct Signal {
        done: Mutex<Option<WarmOutcome>>,
        cv: Condvar,
    }

    impl Signal {
        fn new() -> Arc<Self> {
            Arc::new(Self { done: Mutex::new(None), cv: Condvar::new() })
        }

        fn fire(&self, outcome: WarmOutcome) {
            let mut g = self.done.lock().unwrap_or_else(|e| e.into_inner());
            *g = Some(outcome);
            self.cv.notify_all();
        }

        fn wait(&self) -> WarmOutcome {
            let mut g = self.done.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(outcome) = *g {
                    return outcome;
                }
                g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// Mirrors `Gpu::try_for_display_with_requirement`: checks adapter eligibility BEFORE calling
    /// `make_device` so software adapters never reach `request_device` when `hardware_only == true`.
    fn probe_before_device<A, G>(
        hardware_only: bool,
        pinned: bool,
        adapter: Result<(A, wgpu::AdapterInfo), String>,
        make_device: impl FnOnce(A) -> Result<G, String>,
    ) -> Result<G, DisplayDeviceError> {
        let (adapter, info) = match adapter {
            Ok(pair) => pair,
            Err(err) => return Err(DisplayDeviceError::Failed(err)),
        };
        if hardware_only && !pinned && is_software_info(&info) {
            return Err(DisplayDeviceError::NoHardwareAdapter(format!(
                "only software GPU adapter available ({})",
                info.name
            )));
        }
        make_device(adapter).map_err(DisplayDeviceError::Failed)
    }

    fn mk_info(name: &str, backend: wgpu::Backend, kind: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo { name: name.into(), ..wgpu::AdapterInfo::new(kind, backend) }
    }

    #[test]
    fn hardware_only_rejects_software_before_device_creation_without_poisoning_explicit_requests() {
        use wgpu::Backend::{Dx12, Gl, Vulkan};
        use wgpu::DeviceType::{Cpu, DiscreteGpu, Other, VirtualGpu};

        let software_cases = [
            mk_info("llvmpipe (LLVM 19.1.0, 256 bits)", Vulkan, Cpu),
            mk_info("llvmpipe (LLVM 19.1.0, 256 bits)", Gl, Cpu),
            mk_info("softpipe", Gl, Other),
            mk_info("Microsoft Basic Render Driver", Dx12, Cpu),
            wgpu::AdapterInfo {
                vendor: WARP_VENDOR_ID,
                device: WARP_DEVICE_ID,
                ..mk_info("Headless Basic Render", Dx12, Other)
            },
            wgpu::AdapterInfo { driver: "lavapipe".into(), ..mk_info("Mesa CPU", Vulkan, Other) },
        ];

        let mut device_calls = 0usize;
        for sw in &software_cases {
            let res = probe_before_device(true, false, Ok((sw.name.as_str(), sw.clone())), |_| {
                device_calls += 1;
                Ok::<_, String>("device")
            });
            assert!(
                matches!(res, Err(DisplayDeviceError::NoHardwareAdapter(_))),
                "hardware_only must reject software adapter {:?} before device creation, got {res:?}",
                sw.name
            );
        }
        assert_eq!(device_calls, 0, "request_device must never run for rejected software adapters");

        // Hardware & accelerated virtual GPUs still succeed under hardware_only == true.
        for hw in [
            mk_info("AMD Radeon RX 7900", Vulkan, DiscreteGpu),
            mk_info("Virtio-GPU Venus", Vulkan, VirtualGpu),
            mk_info("virgl", Gl, Other),
        ] {
            let dev = probe_before_device(true, false, Ok((hw.name.as_str(), hw.clone())), |n| {
                device_calls += 1;
                Ok(n)
            })
            .expect("hardware adapter must succeed");
            assert_eq!(dev, hw.name);
        }
        assert_eq!(device_calls, 3);

        // Explicit WGPU_ADAPTER_NAME (pinned) and hardware_only == false still allow software.
        let lava = &software_cases[0];
        let pinned_dev =
            probe_before_device(true, true, Ok((lava.name.as_str(), lava.clone())), |n| {
                device_calls += 1;
                Ok(n)
            })
            .expect("pinned software adapter must succeed");
        assert_eq!(pinned_dev, lava.name);
        let explicit_sw =
            probe_before_device(false, false, Ok((lava.name.as_str(), lava.clone())), |n| {
                device_calls += 1;
                Ok(n)
            })
            .expect("hardware_only == false must allow software");
        assert_eq!(explicit_sw, lava.name);
        assert_eq!(device_calls, 5);
    }

    #[test]
    fn classify_display_device_separates_no_hardware_pre_display_and_transient_failures() {
        assert!(effective_hardware_only(true, false));
        assert!(effective_hardware_only(false, true));
        assert!(!effective_hardware_only(false, false));

        assert_eq!(
            classify_display_device::<u32>(Ok(7), true, false),
            DisplayDeviceDecision::Ready(7)
        );
        assert_eq!(
            classify_display_device::<u32>(
                Err(DisplayDeviceError::NoHardwareAdapter("lavapipe".into())),
                true,
                false,
            ),
            DisplayDeviceDecision::NoHardwareAdapter
        );
        assert_eq!(
            classify_display_device::<u32>(
                Err(DisplayDeviceError::NoHardwareAdapter("lavapipe".into())),
                false,
                true,
            ),
            DisplayDeviceDecision::DeferredPreDisplay
        );
        assert_eq!(
            classify_display_device::<u32>(
                Err(DisplayDeviceError::Failed("no vulkan".into())),
                true,
                false,
            ),
            DisplayDeviceDecision::Failed("no vulkan".into())
        );
        assert_eq!(
            classify_display_device::<u32>(
                Err(DisplayDeviceError::Failed("no vulkan".into())),
                false,
                true,
            ),
            DisplayDeviceDecision::DeferredPreDisplay
        );
        assert_eq!(
            PickError::NoHardwareAdapter("sw".into()).into_message(),
            "sw"
        );
    }

    #[test]
    fn warm_slot_no_hardware_never_poisons_subsequent_or_concurrent_software_requests() {
        let linger = Duration::from_secs(30);
        let slot = Arc::new(WarmSlot::<u32, _>::new(Arc::new(FakeClock::new(crate::time::now()))));

        // 1. Sequential: idle hardware_only returns NoHardwareAdapter without parking or poisoning;
        //    a later explicit software request (hardware_only == false) builds and parks cleanly.
        let sig_idle = Signal::new();
        let s = Arc::clone(&sig_idle);
        WarmSlot::warm_then_checked(
            Arc::clone(&slot),
            linger,
            true,
            || BuildOutcome::NoHardwareAdapter,
            |_| panic!("frame must not run when no hardware adapter exists"),
            move |outcome| s.fire(outcome),
        )
        .expect("spawn idle probe");
        assert_eq!(sig_idle.wait(), WarmOutcome::NoHardwareAdapter);
        assert!(!slot.has_ready());
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
        assert_eq!(slot.state(), State::NotStarted { draining: 0 });

        let sig_sw = Signal::new();
        let s = Arc::clone(&sig_sw);
        WarmSlot::warm_then_checked(
            Arc::clone(&slot),
            linger,
            false,
            || BuildOutcome::Ready(42),
            Some,
            move |outcome| s.fire(outcome),
        )
        .expect("spawn explicit software build");
        assert_eq!(sig_sw.wait(), WarmOutcome::Ready);
        assert_eq!(slot.take(), Some(42));
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);

        // 2. Concurrent race: Window A (hardware_only == true) is in-flight when Window B
        //    (hardware_only == false, e.g. NeedsGpu) arrives. Window A finishes with
        //    NoHardwareAdapter; Window B automatically runs its own software build and succeeds!
        let gate = Gate::new();
        let (sig_a, sig_b) = (Signal::new(), Signal::new());
        let (g_a, s_a, s_b) = (Arc::clone(&gate), Arc::clone(&sig_a), Arc::clone(&sig_b));
        WarmSlot::warm_then_checked(
            Arc::clone(&slot),
            linger,
            true,
            move || {
                g_a.enter_and_wait();
                BuildOutcome::NoHardwareAdapter
            },
            Some,
            move |outcome| s_a.fire(outcome),
        )
        .expect("spawn window A");
        gate.wait_entered();

        let sw_builds = Arc::new(AtomicUsize::new(0));
        let sw_builds_bg = Arc::clone(&sw_builds);
        WarmSlot::warm_then_checked(
            Arc::clone(&slot),
            linger,
            false,
            move || {
                sw_builds_bg.fetch_add(1, Ordering::SeqCst);
                BuildOutcome::Ready(99)
            },
            Some,
            move |outcome| s_b.fire(outcome),
        )
        .expect("spawn window B");

        gate.release();
        assert_eq!(sig_b.wait(), WarmOutcome::Ready);
        assert_eq!(sw_builds.load(Ordering::SeqCst), 1);
        let outcome_a = sig_a.wait();
        assert!(
            matches!(outcome_a, WarmOutcome::NoHardwareAdapter | WarmOutcome::Ready),
            "window A must either see NoHardwareAdapter or defer parked device, got {outcome_a:?}"
        );
        assert_eq!(slot.take(), Some(99), "window B's software GPU must be intact in the slot");
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);

        // 3. Already-parked software GPU from another window is NOT poisoned by an idle probe.
        slot.park(Arc::clone(&slot), 77, linger);
        let sig_parked = Signal::new();
        let s = Arc::clone(&sig_parked);
        WarmSlot::warm_then_checked(
            Arc::clone(&slot),
            linger,
            true,
            || panic!("must not rebuild over an already-parked device"),
            Some,
            move |outcome| s.fire(outcome),
        )
        .expect("spawn idle probe over parked device");
        assert_eq!(sig_parked.wait(), WarmOutcome::Ready);
        assert_eq!(slot.take(), Some(77), "parked device must remain intact for other windows");
        assert_eq!(slot.shutdown(Duration::from_secs(10)), ShutdownOutcome::Drained);
    }

    #[test]
    fn warm_gpu_with_waits_for_concurrent_hardware_only_build_and_runs_prepare() {
        let linger = Duration::from_secs(30);
        let slot = Arc::new(WarmSlot::<u32, _>::new(Arc::new(FakeClock::new(crate::time::now()))));

        // 1. An idle hardware_only build is in flight when an explicit warm_gpu_with caller
        //    (`start_warm_checked` with a `prepare` callback) arrives. Once the hardware_only
        //    probe finishes with NoHardwareAdapter, warm_gpu_with retries its own build with
        //    its `prepare` callback intact and parks the device cleanly.
        let gate = Gate::new();
        let sig_hw = Signal::new();
        let (g_hw, s_hw) = (Arc::clone(&gate), Arc::clone(&sig_hw));
        WarmSlot::warm_then_checked(
            Arc::clone(&slot),
            linger,
            true,
            move || {
                g_hw.enter_and_wait();
                BuildOutcome::NoHardwareAdapter
            },
            Some,
            move |outcome| s_hw.fire(outcome),
        )
        .expect("spawn hardware_only build");
        gate.wait_entered();

        let builds = Arc::new(AtomicUsize::new(0));
        let prepared_value = Arc::new(AtomicUsize::new(0));
        let prep_sig = Signal::new();
        let (b_bg, pv_bg, ps_bg) = (
            Arc::clone(&builds),
            Arc::clone(&prepared_value),
            Arc::clone(&prep_sig),
        );
        WarmSlot::start_warm_checked(
            Arc::clone(&slot),
            linger,
            move || {
                b_bg.fetch_add(1, Ordering::SeqCst);
                Some(99u32)
            },
            Some(Box::new(move |val: &u32| {
                pv_bg.store(*val as usize, Ordering::SeqCst);
                ps_bg.fire(WarmOutcome::Ready);
                true
            })),
        );

        gate.release();
        assert_eq!(prep_sig.wait(), WarmOutcome::Ready);
        let hw_outcome = sig_hw.wait();
        assert!(
            matches!(hw_outcome, WarmOutcome::NoHardwareAdapter | WarmOutcome::Ready),
            "hardware_only caller must finish cleanly, got {hw_outcome:?}"
        );
        assert_eq!(builds.load(Ordering::SeqCst), 1, "warm_gpu_with must retry and build once");
        assert_eq!(
            prepared_value.load(Ordering::SeqCst),
            99,
            "warm_gpu_with must invoke its prepare callback intact on the built value"
        );
        assert_eq!(slot.take(), Some(99), "warm_gpu_with's built device must be parked in the slot");
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);

        // 2. Cancelling while warm_gpu_with is waiting on a hardware_only build skips make and
        //    prepare and drains with zero live workers.
        let cancel_gate = Gate::new();
        let cg = Arc::clone(&cancel_gate);
        WarmSlot::warm_then_checked(
            Arc::clone(&slot),
            linger,
            true,
            move || {
                cg.enter_and_wait();
                BuildOutcome::NoHardwareAdapter
            },
            Some,
            |_| {},
        )
        .expect("spawn hardware_only build for cancel");
        cancel_gate.wait_entered();

        let cancelled_builds = Arc::new(AtomicUsize::new(0));
        let cancelled_prep = Arc::new(AtomicUsize::new(0));
        let (cb, cp) = (Arc::clone(&cancelled_builds), Arc::clone(&cancelled_prep));
        WarmSlot::start_warm_checked(
            Arc::clone(&slot),
            linger,
            move || {
                cb.fetch_add(1, Ordering::SeqCst);
                Some(123u32)
            },
            Some(Box::new(move |_: &u32| {
                cp.fetch_add(1, Ordering::SeqCst);
                true
            })),
        );

        slot.cancel();
        cancel_gate.release();
        assert_eq!(slot.shutdown(Duration::from_secs(10)), ShutdownOutcome::Drained);
        assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
        assert_eq!(cancelled_builds.load(Ordering::SeqCst), 0);
        assert_eq!(cancelled_prep.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn warm_gpu_with_bails_when_discarded_while_waiting_on_hardware_only_build() {
        let linger = Duration::from_secs(30);
        let slot = Arc::new(WarmSlot::<u32, _>::new(Arc::new(FakeClock::new(crate::time::now()))));

        // Exercise discard() racing with warm_gpu_with (`start_warm_checked`) while waiting on an
        // in-flight hardware_only build across scheduling interleavings, including the case where
        // the old build completes and resets state to NotStarted before the waiter reacquires the
        // lock. The discarded work must never re-launch.
        for round in 0..16usize {
            let gate = Gate::new();
            let sig_hw = Signal::new();
            let (g_hw, s_hw) = (Arc::clone(&gate), Arc::clone(&sig_hw));
            let return_ready = round % 2 == 1;
            WarmSlot::warm_then_checked(
                Arc::clone(&slot),
                linger,
                true,
                move || {
                    g_hw.enter_and_wait();
                    if return_ready {
                        BuildOutcome::Ready(7)
                    } else {
                        BuildOutcome::NoHardwareAdapter
                    }
                },
                Some,
                move |outcome| s_hw.fire(outcome),
            )
            .expect("spawn hardware_only build");
            gate.wait_entered();

            let builds = Arc::new(AtomicUsize::new(0));
            let preps = Arc::new(AtomicUsize::new(0));
            let (b_bg, p_bg) = (Arc::clone(&builds), Arc::clone(&preps));
            WarmSlot::start_warm_checked(
                Arc::clone(&slot),
                linger,
                move || {
                    b_bg.fetch_add(1, Ordering::SeqCst);
                    Some(99u32)
                },
                Some(Box::new(move |_: &u32| {
                    p_bg.fetch_add(1, Ordering::SeqCst);
                    true
                })),
            );
            if round % 4 >= 2 {
                std::thread::yield_now();
            }

            slot.discard();
            gate.release();

            assert_eq!(
                sig_hw.wait(),
                WarmOutcome::Failed,
                "round {round}: discarded hardware_only build must finish as Failed"
            );
            assert_eq!(slot.wait_until_zero_workers(Duration::from_secs(10)), 0);
            assert_eq!(
                slot.state(),
                State::NotStarted { draining: 0 },
                "round {round}: slot must return cleanly to NotStarted after discard"
            );
            assert_eq!(
                builds.load(Ordering::SeqCst),
                0,
                "round {round}: discarded warm_gpu_with must never re-launch make"
            );
            assert_eq!(
                preps.load(Ordering::SeqCst),
                0,
                "round {round}: discarded warm_gpu_with must never run prepare"
            );
            assert_eq!(
                slot.take(),
                None,
                "round {round}: discarded work must not park a payload"
            );
        }

        // Subsequent warm_gpu_with after the discard drains still succeeds cleanly.
        let post_sig = Signal::new();
        let ps = Arc::clone(&post_sig);
        WarmSlot::start_warm_checked(
            Arc::clone(&slot),
            linger,
            || Some(55u32),
            Some(Box::new(move |val: &u32| {
                if *val == 55 {
                    ps.fire(WarmOutcome::Ready);
                }
                true
            })),
        );
        assert_eq!(post_sig.wait(), WarmOutcome::Ready);
        assert_eq!(slot.take(), Some(55));
        assert_eq!(slot.shutdown(Duration::from_secs(10)), ShutdownOutcome::Drained);
    }
}
