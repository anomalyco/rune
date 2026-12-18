use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{
    INITIAL_RETRY, MAX_RETRY, Retire, RetireEffect, RetireEvent, RetireSet, VisibleRestPoll,
    dedup_shared_arcs, drain_host_gpus_for_drop, gpu_resources_dropped, plan_visible_rest_poll,
    should_poll_dropped_gpu, should_poll_trim_unused,
};
use crate::render::loss_latch::{GpuLossLatch, GpuLossPolicy, TerminalLoss};
use crate::render::residency::ResidencyDetail;
use crate::render::{Gpu, OFFSCREEN_FORMAT, Renderer};
use crate::runtime::{Env, Runtime};
use crate::{Cx, El};

#[test]
fn retire_state_machine_backs_off_and_clears_on_external_completion() {
    let start = crate::time::now();
    let mut retire: Retire<()> = Retire::default();
    assert_eq!(retire.deadline(), None);

    let done = Arc::new(AtomicBool::new(false));
    assert!(retire.step(RetireEvent::Busy { gpu: (), done: done.clone(), now: start }).is_empty());
    let mut due = start + INITIAL_RETRY;
    assert_eq!(retire.deadline(), Some(due));

    // Before due, nothing polls.
    assert!(retire.step(RetireEvent::Due { now: start + Duration::from_millis(8) }).is_empty());

    // At each due time while still busy, polls once and doubles the delay up to MAX_RETRY.
    let mut expected_delay = INITIAL_RETRY;
    for _ in 0..6 {
        let effects: Vec<_> = retire.step(RetireEvent::Due { now: due }).into_iter().collect();
        assert_eq!(effects, vec![RetireEffect::PollNow]);
        assert!(retire.step(RetireEvent::StillBusy { now: due }).is_empty());
        expected_delay = (expected_delay * 2).min(MAX_RETRY);
        due += expected_delay;
        assert_eq!(retire.deadline(), Some(due));
    }
    assert_eq!(expected_delay, MAX_RETRY);

    // Another surface's submit retiring the submission flips `done`: deadline clears immediately
    // and the next Due skips polling.
    done.store(true, Ordering::Release);
    assert_eq!(retire.deadline(), None);
    assert!(retire.step(RetireEvent::Due { now: due }).is_empty());
    assert!(matches!(retire, Retire::Idle));
}

#[test]
fn retire_state_machine_clears_on_finished() {
    let start = crate::time::now();
    let mut retire: Retire<()> = Retire::default();
    let done = Arc::new(AtomicBool::new(false));
    retire.step(RetireEvent::Busy { gpu: (), done, now: start });
    assert!(retire.deadline().is_some());
    retire.clear();
    assert_eq!(retire.deadline(), None);
    assert!(matches!(retire, Retire::Idle));
}

/// Whether a software adapter probe showed a genuine asynchronous busy window: work remained
/// in flight after an immediate non-blocking poll, at least half of `planned` stayed pending
/// after `queue.submit` returned, and `queue.submit` itself did not consume more time than the
/// remaining in-flight work.
fn has_async_window(
    in_flight: bool,
    submit_elapsed: Duration,
    remaining: Duration,
    planned: Duration,
) -> bool {
    in_flight && remaining >= planned / 2 && submit_elapsed < remaining
}

#[test]
fn has_async_window_separates_async_software_queues_from_inline_cpu_vulkan() {
    let planned = Duration::from_millis(100);
    // Async software queue (e.g. DX12 WARP): submit returns quickly, ~100 ms remains in flight.
    assert!(has_async_window(true, Duration::from_millis(3), Duration::from_millis(95), planned));
    // Synchronous CPU Vulkan (e.g. llvmpipe): submit ran inline and Poll saw work done.
    assert!(!has_async_window(false, Duration::from_millis(120), Duration::from_millis(1), planned));
    // Shallow CPU queue (e.g. llvmpipe draining chunks during submit): submit took ~120 ms and
    // only one chunk (~15 ms) remained.
    assert!(!has_async_window(true, Duration::from_millis(120), Duration::from_millis(15), planned));
    // Slow CPU VM where submit blocked for half the work: submit_elapsed >= remaining.
    assert!(!has_async_window(true, Duration::from_millis(60), Duration::from_millis(60), planned));
}

/// A GPU kept busy on demand, to see whether a give-back or drop waits for work in flight.
pub(crate) struct BusyGpu {
    pub(crate) gpu: Arc<Gpu>,
    compute: rune_gpu::ComputePipeline,
    chunk: rune_gpu::BindGroup,
    pub(crate) per_chunk: Duration,
    chunks_most: u32,
    pub(crate) async_window: bool,
}

impl BusyGpu {
    const INVOCATIONS: u32 = 1024 * 64;
    const CHUNK: u32 = 16_384;
    const PLANNED_MOST: Duration = Duration::from_millis(100);
    const CHUNKS_MOST: u32 = 512;
    const QUEUED_MOST: Duration = Duration::from_secs(2);

    pub(crate) fn try_new() -> Option<Self> {
        let gpu = Arc::new(Gpu::test_headless()?);
        crate::gpu::register_wgsl_compiler();
        let shader = gpu.device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("busy workload"),
            source: rune_gpu::ShaderSource::Wgsl(
                r#"
                @group(0) @binding(0) var<storage, read_write> result: array<u32>;
                @group(0) @binding(1) var<uniform> iterations: vec4<u32>;
                @compute @workgroup_size(64)
                fn main(@builtin(global_invocation_id) id: vec3<u32>) {
                    var x = id.x;
                    for (var i = 0u; i < iterations.x; i++) {
                        x = (x ^ (x >> 13u)) * 1664525u + 1013904223u;
                    }
                    result[id.x] = x;
                }
                "#.into(),
            ),
        });
        let bgl = gpu.device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("busy workload"),
            entries: &[
                rune_gpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: rune_gpu::ShaderStages::COMPUTE,
                    ty: rune_gpu::BindingType::Buffer {
                        ty: rune_gpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                rune_gpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: rune_gpu::ShaderStages::COMPUTE,
                    ty: rune_gpu::BindingType::Buffer {
                        ty: rune_gpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let layout = gpu.device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("busy workload"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let compute = gpu.device.create_compute_pipeline(&rune_gpu::ComputePipelineDescriptor {
            label: Some("busy workload"),
            layout: Some(&layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let buffer = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
            label: None, size: u64::from(Self::INVOCATIONS) * 4,
            usage: rune_gpu::BufferUsages::STORAGE, mapped_at_creation: false,
        });
        let bind_for = |iterations: u32| {
            let work = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("busy iterations"), size: 16,
                usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST, mapped_at_creation: false,
            });
            gpu.queue.write_buffer(&work, 0, bytemuck::cast_slice(&[iterations, 0, 0, 0]));
            gpu.device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: None,
                layout: &compute.get_bind_group_layout(0),
                entries: &[
                    rune_gpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() },
                    rune_gpu::BindGroupEntry { binding: 1, resource: work.as_entire_binding() },
                ],
            })
        };
        let binds = [Self::CHUNK / 64, Self::CHUNK / 16, Self::CHUNK / 4, Self::CHUNK].map(bind_for);
        let submit = |bind: &rune_gpu::BindGroup| {
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&compute);
                pass.set_bind_group(0, bind, &[]);
                pass.dispatch_workgroups(Self::INVOCATIONS / 64, 1, 1);
            }
            gpu.queue.submit([enc.finish()])
        };
        let time = |bind: &rune_gpu::BindGroup| {
            let started = crate::time::now();
            let index = submit(bind);
            gpu.device.poll(rune_gpu::PollType::Wait { submission_index: Some(index), timeout: Some(Duration::from_secs(5)) })
                .expect("calibration submission completed");
            assert!(!gpu.is_lost(), "GPU lost during calibration");
            started.elapsed()
        };
        time(&binds[0]);
        let floor = time(&binds[0]);
        let software = gpu.adapter.get_info().device_type == rune_gpu::DeviceType::Cpu;
        let mut step = (0, floor);
        while !software && step.0 + 1 < binds.len() && step.1 * 4 <= Self::PLANNED_MOST {
            step = (step.0 + 1, time(&binds[step.0 + 1]));
        }
        let (index, chunk_alone) = step;
        let per_chunk = if index == 0 { chunk_alone } else { chunk_alone.saturating_sub(floor).max(chunk_alone / 64) };
        let chunks_most = ((Self::QUEUED_MOST.as_secs_f64() / chunk_alone.as_secs_f64().max(1e-6)) as u32).clamp(1, Self::CHUNKS_MOST);
        let mut busy = BusyGpu {
            gpu,
            compute,
            chunk: binds.into_iter().nth(index).unwrap(),
            per_chunk,
            chunks_most,
            async_window: true,
        };
        if software {
            busy.async_window = busy.probe_async_window();
        }
        Some(busy)
    }

    /// Probes a software adapter (`DeviceType::Cpu`) to see whether `submit_busy` leaves a
    /// controlled in-flight window past an immediate non-blocking `PollType::Poll` (true on
    /// async software queues such as DX12 WARP; false on synchronous or shallow-queue CPU
    /// Vulkan drivers such as Mesa llvmpipe).
    fn probe_async_window(&self) -> bool {
        let submit_start = crate::time::now();
        let (_, done) = self.submit_busy(Self::PLANNED_MOST);
        let submit_elapsed = submit_start.elapsed();
        let after_submit = crate::time::now();
        rune_gpu::health::poll(&self.gpu.device, rune_gpu::PollType::Poll).ok();
        let in_flight = !done.load(Ordering::Acquire);
        self.drain();
        let remaining = after_submit.elapsed();
        has_async_window(in_flight, submit_elapsed, remaining, Self::PLANNED_MOST)
    }

    pub(crate) fn attempts(&self) -> &'static [Duration] {
        const RETRIES: [Duration; 5] = [
            Duration::from_millis(25),
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(100),
            Duration::from_millis(100),
        ];
        if self.async_window { &RETRIES } else { &RETRIES[..1] }
    }

    pub(crate) fn submit_busy(&self, planned: Duration) -> (u32, Arc<AtomicBool>) {
        let planned = planned.min(Self::PLANNED_MOST);
        let chunks = (planned.as_secs_f64() / self.per_chunk.as_secs_f64().max(1e-6))
            .ceil().clamp(1.0, f64::from(self.chunks_most)) as u32;
        for _ in 0..chunks {
            let mut enc = self.gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.compute);
                pass.set_bind_group(0, &self.chunk, &[]);
                pass.dispatch_workgroups(Self::INVOCATIONS / 64, 1, 1);
            }
            self.gpu.queue.submit([enc.finish()]);
        }
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        self.gpu.queue.on_submitted_work_done(move || flag.store(true, Ordering::Release));
        (chunks, done)
    }

    pub(crate) fn drain(&self) {
        rune_gpu::health::poll(&self.gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
        assert!(!self.gpu.is_lost(), "GPU lost during test");
    }
}

#[test]
fn give_back_all_returns_while_gpu_work_is_in_flight_and_retires_it_on_later_turns() {
    fn view(_: &(), _: &mut Cx<()>) -> El { crate::el().size(16.0, 16.0) }
    let Some(mut busy) = BusyGpu::try_new() else { return };
    let mut rt = Runtime::new((), view, (16.0, 16.0), Env::new(true, 1.0));
    let mut overlapped = false;
    for &planned in busy.attempts() {
        busy.drain();
        let mut renderer = Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT);
        let mut retire = Retire::default();
        let started = crate::time::now();
        let (chunks, done) = busy.submit_busy(planned);
        retire.give_back(&busy.gpu, &mut renderer, rt.core_mut(), true, crate::time::now(), ResidencyDetail::Owners);
        assert!(!busy.gpu.is_lost());
        if !done.load(Ordering::Acquire) {
            // Back with the work still in flight: the give-back did not wait on the GPU.
            assert!(retire.deadline().is_some(), "work still in flight retires on a later turn");
            let wait = crate::time::now();
            while let Some(due) = retire.deadline() {
                assert!(wait.elapsed() < Duration::from_secs(5), "deferred retirement did not finish");
                std::thread::sleep(Duration::from_millis(2));
                retire.poll_due(due);
            }
            assert!(done.load(Ordering::Acquire), "in-flight work retired via poll_due");
            overlapped = true;
            break;
        }
        if !busy.async_window {
            busy.drain();
            assert_eq!(retire.deadline(), None, "drained queue leaves no pending retirement");
            break;
        }
        busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
    }
    if !overlapped {
        assert!(!busy.async_window, "give_back(all) must not wait for in-flight work");
        eprintln!(
            "note: software adapter ({}) could not keep queued work in flight; skipping give-back overlap assertion",
            busy.gpu.adapter.get_info().name,
        );
    }
}

#[test]
fn should_poll_dropped_gpu_only_for_live_shared_devices() {
    assert!(should_poll_dropped_gpu(2, false));
    assert!(should_poll_dropped_gpu(3, false));
    assert!(!should_poll_dropped_gpu(1, false), "sole owner destroys device on drop");
    assert!(!should_poll_dropped_gpu(0, false));
    assert!(!should_poll_dropped_gpu(2, true), "lost shared device must not be polled");
    assert!(!should_poll_dropped_gpu(1, true));
}

#[test]
fn dedup_shared_arcs_drops_duplicates_before_checking_external_owners() {
    // 1. Sole-owned Arc duplicated across internal slots must not look externally shared.
    let sole = Arc::new((1u32, false));
    let out: Vec<_> = dedup_shared_arcs([Some(Arc::clone(&sole)), Some(sole), None], |x| x.1).collect();
    assert!(out.is_empty(), "internal duplicate must not trigger shared poll");

    // 2. Externally shared Arc in all three slots yields exactly one entry.
    let shared = Arc::new((2u32, false));
    let out: Vec<_> = dedup_shared_arcs(
        [Some(Arc::clone(&shared)), Some(Arc::clone(&shared)), Some(Arc::clone(&shared))],
        |x| x.1,
    )
    .collect();
    assert_eq!(out.len(), 1);
    assert!(Arc::ptr_eq(&out[0], &shared));

    // 3. Externally shared lost Arc is skipped.
    let lost = Arc::new((3u32, true));
    let out: Vec<_> = dedup_shared_arcs([Some(Arc::clone(&lost)), None, None], |x| x.1).collect();
    assert!(out.is_empty(), "lost shared device must be skipped");

    // 4. Two distinct externally shared live Arcs both appear once, in order.
    let first = Arc::new((4u32, false));
    let second = Arc::new((5u32, false));
    let out: Vec<_> = dedup_shared_arcs(
        [Some(Arc::clone(&first)), Some(Arc::clone(&second)), Some(Arc::clone(&first))],
        |x| x.1,
    )
    .collect();
    assert_eq!(out.len(), 2);
    assert!(Arc::ptr_eq(&out[0], &first));
    assert!(Arc::ptr_eq(&out[1], &second));
}

#[test]
fn retire_set_tracks_earliest_deadline_and_ignores_completed_or_dropped_entries() {
    let start = crate::time::now();
    let mut set: RetireSet<u32> = RetireSet::default();
    assert!(set.is_empty());
    assert_eq!(set.deadline(), None);

    let dev_a = Arc::new(1u32);
    let dev_b = Arc::new(2u32);
    let done_a = Arc::new(AtomicBool::new(false));
    let done_b = Arc::new(AtomicBool::new(false));

    let mut r_a = Retire::default();
    r_a.step(RetireEvent::Busy { gpu: Arc::downgrade(&dev_a), done: Arc::clone(&done_a), now: start });
    let mut r_b = Retire::default();
    r_b.step(RetireEvent::Busy {
        gpu: Arc::downgrade(&dev_b),
        done: Arc::clone(&done_b),
        now: start + Duration::from_millis(5),
    });
    set.entries.push(r_b);
    set.entries.push(r_a);
    assert!(!set.is_empty());
    assert_eq!(set.deadline(), Some(start + INITIAL_RETRY));

    // External completion of dev_a immediately advances deadline to dev_b without polling.
    done_a.store(true, Ordering::Release);
    assert_eq!(set.deadline(), Some(start + Duration::from_millis(5) + INITIAL_RETRY));

    // Dropping the last strong Arc for dev_b clears the deadline immediately (never pins device).
    drop(dev_b);
    assert_eq!(set.deadline(), None);

    set.prune_inactive();
    assert!(set.is_empty(), "prune_inactive must reap completed and dropped entries");

    let mut r_c = Retire::default();
    r_c.step(RetireEvent::Busy {
        gpu: Arc::downgrade(&dev_a),
        done: Arc::new(AtomicBool::new(false)),
        now: start,
    });
    set.entries.push(r_c);
    assert!(set.deadline().is_some());
    set.clear();
    assert!(set.is_empty());
    assert_eq!(set.deadline(), None);
}

#[test]
fn drain_host_gpus_for_drop_polls_shared_device_and_preserves_sibling_terminal_latch() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
            .expect("display wgpu device"),
    );
    let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    // Flush any mapped_at_creation uploads from Renderer::new so the queue is idle.
    gpu.queue.submit(std::iter::empty());
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();

    let shared_latch = GpuLossLatch::new();
    let closing_tl = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&shared_latch)));
    let sibling_tl = TerminalLoss::new(GpuLossPolicy::Terminal, None);
    closing_tl.attach_gpu(&gpu);
    sibling_tl.attach_gpu(&gpu);

    let polled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&polled);
    gpu.queue.on_submitted_work_done(move || flag.store(true, Ordering::Release));
    assert!(!polled.load(Ordering::Acquire), "callback waits for a device poll");

    let mut gpu_dropped = false;
    let mut initial_gpu = None;
    let mut parked_gpu = None;
    let mut active_gpu = Some((Arc::clone(&gpu), renderer));
    let mut retire = Retire::default();
    let mut retired_set = RetireSet::default();
    let mut shared_calls = 0usize;

    // Simulates Windows::cleanup draining a permanently closed secondary window before Drop.
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial_gpu,
        &mut parked_gpu,
        &mut active_gpu,
        &mut retire,
        &closing_tl,
        |shared| {
            shared_calls += 1;
            retired_set.retire_now(&shared, crate::time::now());
        },
    );
    assert_eq!(shared_calls, 1);
    assert!(active_gpu.is_none());
    assert!(gpu_dropped);
    assert_eq!(Arc::strong_count(&gpu), 1, "drain must release the closed window's Arc<Gpu>");
    assert!(polled.load(Ordering::Acquire), "closing drain must poll shared device once");
    assert!(retired_set.is_empty(), "drained queue leaves no pending retry timer");

    // Second call simulates Drop for Host immediately afterwards: must be a strict no-op (no
    // double poll and must NOT call latch.detach() on a sibling's shared terminal latch).
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial_gpu,
        &mut parked_gpu,
        &mut active_gpu,
        &mut retire,
        &closing_tl,
        |_| shared_calls += 1,
    );
    assert_eq!(shared_calls, 1, "subsequent Drop must not re-poll");

    // Shared latch must remain Armed (not Detached by the second drain) and the sibling window's
    // terminal latch must still detect an unexpected device destroy without re-attaching.
    assert!(
        shared_latch.record_device_lost(true, "unexpected shared destroy"),
        "idempotent second drain must not detach a shared terminal latch",
    );
    gpu.device.destroy();
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
    assert!(sibling_tl.is_failed(), "closing one shared window must keep sibling latch armed");
}

#[test]
fn drain_host_gpus_for_drop_skips_lost_and_sole_owner_gpu_with_pending_retire() {
    if !Gpu::test_adapter_available() {
        return;
    }

    // 1. Lost shared device is never passed to on_shared.
    let lost_gpu = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
            .expect("lost display wgpu device"),
    );
    let lost_renderer = Renderer::new(&lost_gpu.device, OFFSCREEN_FORMAT);
    lost_gpu.device.destroy();
    rune_gpu::health::poll(&lost_gpu.device, rune_gpu::PollType::Poll).ok();
    assert!(lost_gpu.is_lost());
    let mut gpu_dropped = false;
    let mut initial = None;
    let mut parked = None;
    let mut active = Some((Arc::clone(&lost_gpu), lost_renderer));
    let mut retire = Retire::default();
    let tl = TerminalLoss::new(GpuLossPolicy::Recover, None);
    let mut polls = 0usize;
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial,
        &mut parked,
        &mut active,
        &mut retire,
        &tl,
        |_| polls += 1,
    );
    assert_eq!(polls, 0, "lost shared GPU must never be polled on close/drop");

    // 2. Sole-owner Terminal GPU with a pending Retire::Pending pointing at the *same* GPU:
    //    prepare_clean_gpu_drop must run before upgrading the weak ref so is_last == true and
    //    dropping the sole Arc<Gpu> does not falsely latch Destroyed.
    let sole_gpu = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
            .expect("sole display wgpu device"),
    );
    let sole_renderer = Renderer::new(&sole_gpu.device, OFFSCREEN_FORMAT);
    let sole_tl = TerminalLoss::new(GpuLossPolicy::Terminal, None);
    sole_tl.attach_gpu(&sole_gpu);
    let mut sole_retire = Retire::default();
    sole_retire.step(RetireEvent::Busy {
        gpu: Arc::downgrade(&sole_gpu),
        done: Arc::new(AtomicBool::new(false)),
        now: crate::time::now(),
    });
    let mut gpu_dropped = false;
    let mut initial = None;
    let mut parked = None;
    let mut active = Some((sole_gpu, sole_renderer));
    let mut sole_polls = 0usize;
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial,
        &mut parked,
        &mut active,
        &mut sole_retire,
        &sole_tl,
        |_| sole_polls += 1,
    );
    assert_eq!(sole_polls, 0, "sole-owner GPU drops directly without polling");
    assert!(!sole_tl.is_failed(), "pending weak retire must not inflate is_last on clean drop");
}

#[test]
fn drain_host_gpus_for_drop_defers_in_flight_work_on_busy_shared_gpu_via_retire_set() {
    let Some(mut busy) = BusyGpu::try_new() else { return };
    let tl = TerminalLoss::new(GpuLossPolicy::Recover, None);
    let mut overlapped = false;
    for &planned in busy.attempts() {
        busy.drain();
        let renderer = Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT);
        let mut gpu_dropped = false;
        let mut initial = None;
        let mut parked = None;
        let mut active = Some((Arc::clone(&busy.gpu), renderer));
        let mut retire = Retire::default();
        let mut retired_set = RetireSet::default();

        let started = crate::time::now();
        let (chunks, done) = busy.submit_busy(planned);
        drain_host_gpus_for_drop(
            &mut gpu_dropped,
            &mut initial,
            &mut parked,
            &mut active,
            &mut retire,
            &tl,
            |shared| retired_set.retire_now(&shared, crate::time::now()),
        );
        assert!(!busy.gpu.is_lost());
        assert_eq!(Arc::strong_count(&busy.gpu), 1, "RetireSet must not pin shared Arc<Gpu>");
        if !done.load(Ordering::Acquire) {
            assert!(
                retired_set.deadline().is_some(),
                "closed window with in-flight work must schedule deferred loop retry",
            );
            let wait = crate::time::now();
            while let Some(due) = retired_set.deadline() {
                assert!(wait.elapsed() < Duration::from_secs(5), "closed-window retirement stalled");
                std::thread::sleep(Duration::from_millis(2));
                retired_set.poll_due(due);
            }
            assert!(done.load(Ordering::Acquire), "in-flight closed-window submission retired");
            assert!(retired_set.is_empty(), "RetireSet clears once submission retires");
            overlapped = true;
            break;
        }
        if !busy.async_window {
            busy.drain();
            assert_eq!(retired_set.deadline(), None);
            assert!(retired_set.is_empty());
            break;
        }
        busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
    }
    if !overlapped {
        assert!(!busy.async_window, "closed-window drain must not block on busy shared GPU");
        eprintln!(
            "note: software adapter ({}) could not keep queued work in flight; skipping closed-window overlap assertion",
            busy.gpu.adapter.get_info().name,
        );
    }
}

#[test]
fn retire_set_poll_due_prunes_dropped_and_completed_entries_before_deadline() {
    let Some(gpu_a) = Gpu::test_headless_or_noop().map(Arc::new) else { return };
    let Some(gpu_b) = Gpu::test_headless_or_noop().map(Arc::new) else { return };
    let Some(gpu_c) = Gpu::test_headless_or_noop().map(Arc::new) else { return };
    let start = crate::time::now();
    let done_a = Arc::new(AtomicBool::new(false));
    let done_b = Arc::new(AtomicBool::new(false));
    let done_c = Arc::new(AtomicBool::new(false));

    let mut set = RetireSet::default();
    let mut r_a = Retire::default();
    r_a.step(RetireEvent::Busy { gpu: Arc::downgrade(&gpu_a), done: Arc::clone(&done_a), now: start });
    let mut r_b = Retire::default();
    r_b.step(RetireEvent::Busy {
        gpu: Arc::downgrade(&gpu_b),
        done: Arc::clone(&done_b),
        now: start + Duration::from_millis(4),
    });
    let mut r_c = Retire::default();
    r_c.step(RetireEvent::Busy {
        gpu: Arc::downgrade(&gpu_c),
        done: Arc::clone(&done_c),
        now: start + Duration::from_millis(8),
    });
    set.entries.push(r_a);
    set.entries.push(r_b);
    set.entries.push(r_c);

    let mut standalone = Retire::default();
    standalone.step(RetireEvent::Busy {
        gpu: Arc::downgrade(&gpu_a),
        done: Arc::clone(&done_a),
        now: start,
    });

    assert_eq!(set.entries.len(), 3);
    assert_eq!(set.deadline(), Some(start + INITIAL_RETRY));
    assert_eq!(Arc::strong_count(&done_a), 3);

    // Drop `gpu_a` and externally complete `gpu_b` strictly before any retry is due.
    drop(gpu_a);
    done_b.store(true, Ordering::Release);
    assert_eq!(set.deadline(), Some(start + Duration::from_millis(8) + INITIAL_RETRY));

    // Poll strictly before every entry's due time: dead and completed entries drop immediately
    // while live `gpu_c` retains its untouched retry deadline.
    set.poll_due(start);
    assert_eq!(set.entries.len(), 1, "poll_due must prune dropped and completed entries before due");
    assert_eq!(set.deadline(), Some(start + Duration::from_millis(8) + INITIAL_RETRY));
    assert_eq!(Arc::strong_count(&done_b), 1, "completed entry must release its done flag");

    assert!(standalone.poll_due(start), "standalone Retire::poll_due must clear dropped device before due");
    assert!(matches!(standalone, Retire::Idle));
    assert_eq!(Arc::strong_count(&done_a), 1, "dropped device entries must release their done flag");

    // Dropping the last live device and polling before due leaves `is_empty()` and `deadline()`
    // in agreement with zero retained entries.
    drop(gpu_c);
    assert_eq!(set.deadline(), None);
    set.poll_due(start);
    assert!(set.is_empty(), "poll_due must clear the last dropped device before due");
    assert_eq!(set.deadline(), None);
    assert_eq!(Arc::strong_count(&done_c), 1);
    drop(gpu_b);
}

#[test]
fn retire_set_poll_due_prunes_dropped_busy_gpu_before_deadline() {
    let Some(mut busy) = BusyGpu::try_new() else { return };
    let adapter_name = busy.gpu.adapter.get_info().name;
    let async_window = busy.async_window;
    let attempts = busy.attempts();
    let mut retired_set = RetireSet::default();
    for &planned in attempts {
        busy.drain();
        let started = crate::time::now();
        let (chunks, done) = busy.submit_busy(planned);
        let retire_at = crate::time::now();
        retired_set.retire_now(&busy.gpu, retire_at);
        assert!(!busy.gpu.is_lost());
        if !done.load(Ordering::Acquire) {
            assert!(!retired_set.is_empty());
            assert_eq!(retired_set.deadline(), Some(retire_at + INITIAL_RETRY));
            assert_eq!(Arc::weak_count(&busy.gpu), 1, "RetireSet holds one Weak<Gpu>");
            let weak = Arc::downgrade(&busy.gpu);
            drop(busy);
            assert_eq!(weak.strong_count(), 0, "all strong Arc<Gpu> handles dropped");
            assert_eq!(retired_set.deadline(), None);
            // Poll strictly before `retire_at + INITIAL_RETRY`.
            retired_set.poll_due(retire_at);
            assert!(
                retired_set.is_empty(),
                "poll_due must remove a dropped device entry before its retry deadline",
            );
            assert_eq!(retired_set.deadline(), None);
            return;
        }
        if !async_window {
            busy.drain();
            assert!(retired_set.is_empty());
            assert_eq!(retired_set.deadline(), None);
            return;
        }
        busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
    }
    assert!(!async_window, "retire_now must defer in-flight work on busy GPU");
    eprintln!(
        "note: software adapter ({adapter_name}) could not keep queued work in flight; skipping dropped-busy-gpu prune assertion",
    );
}

#[test]
fn give_back_false_retires_dropped_retained_damage_non_blockingly_and_skips_empty_rest() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::el()
            .w_full()
            .h_full()
            .fill(crate::Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(
                crate::el()
                    .absolute(4.0, 4.0)
                    .size(16.0, 16.0)
                    .fill(crate::Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }),
            )
    }
    let Some(mut busy) = BusyGpu::try_new() else { return };
    let size = (32u32, 32u32);
    let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Empty visible idle rest (no retained damage allocated): must NOT arm deferred retirement
    //    even while unrelated GPU work is in flight.
    {
        busy.drain();
        let mut renderer = Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT);
        let mut retire = Retire::default();
        let (_, _done) = busy.submit_busy(busy.attempts()[0]);
        retire.give_back(&busy.gpu, &mut renderer, rt.core_mut(), false, crate::time::now(), ResidencyDetail::Owners);
        assert_eq!(
            retire.deadline(),
            None,
            "give_back(false) with no retained damage must not arm Retire::Pending",
        );
        busy.drain();
    }

    // 2. Visible idle rest that drops an allocated retained damage texture MUST schedule
    //    non-blocking retirement (`retire_now`) so DX12/Vulkan/iOS actually free the texture
    //    while idle without blocking on in-flight work.
    let target = busy.gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("retire-idle-damage-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let mut overlapped = false;
    for &planned in busy.attempts() {
        busy.drain();
        let mut renderer = Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT);
        let clear = rt.clear_color();
        for _ in 0..2 {
            let core = rt.core_mut();
            renderer.prepare_ui(&busy.gpu.device, &busy.gpu.queue, &mut core.text.atlas, &core.instances, size);
            renderer.arm_damage(&busy.gpu.device, &busy.gpu.queue, &[[0, 0, 16, 16]], clear, size, OFFSCREEN_FORMAT, true);
            let mut enc = busy.gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut enc, &target_view, clear);
            assert_eq!(renderer.damage_drawn(), Ok(crate::render::KeptDraw::Whole));
            renderer.submit(&busy.gpu.queue, enc);
        }
        assert!(renderer.has_retained_damage());

        let mut retire = Retire::default();
        let started = crate::time::now();
        let (chunks, done) = busy.submit_busy(planned);
        retire.give_back(&busy.gpu, &mut renderer, rt.core_mut(), false, crate::time::now(), ResidencyDetail::Owners);
        assert!(!busy.gpu.is_lost());
        assert!(!renderer.has_retained_damage(), "give_back(false) must release retained damage");
        if !done.load(Ordering::Acquire) {
            assert!(
                retire.deadline().is_some(),
                "give_back(false) dropping retained damage while GPU is busy must arm deferred Retire",
            );
            let wait = crate::time::now();
            while let Some(due) = retire.deadline() {
                assert!(wait.elapsed() < Duration::from_secs(5), "deferred idle damage retirement did not finish");
                std::thread::sleep(Duration::from_millis(2));
                retire.poll_due(due);
            }
            assert!(done.load(Ordering::Acquire), "in-flight idle damage work retired via poll_due");
            overlapped = true;
            break;
        }
        if !busy.async_window {
            busy.drain();
            assert_eq!(retire.deadline(), None);
            break;
        }
        busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
    }
    if !overlapped {
        assert!(!busy.async_window, "give_back(false) with dropped damage must retire without blocking");
    }
}

#[test]
fn gpu_resources_dropped_detects_shrunk_bytes_or_counts_and_ignores_steady_snapshots() {
    use crate::render::{GpuResourceKind, GpuResourceUsage};

    let mut base = GpuResourceUsage::new(1, 7);
    base.kind_mut(GpuResourceKind::LayerTargetsSpare).add(1024 * 1024, 2);
    base.kind_mut(GpuResourceKind::StagingBuffers).add(512 * 1024, 1);

    // Identical or grown snapshots report false (no unnecessary poll on empty rests/trims).
    assert!(!gpu_resources_dropped(&base, &base));
    let mut grown = base;
    grown.kind_mut(GpuResourceKind::LayerTargetsSpare).add(256 * 1024, 1);
    assert!(!gpu_resources_dropped(&base, &grown));

    // Dropping a spare target or shrinking a texture/buffer reports true.
    let mut dropped_spare = base;
    dropped_spare.kinds[GpuResourceKind::LayerTargetsSpare.index()].bytes = 512 * 1024;
    dropped_spare.kinds[GpuResourceKind::LayerTargetsSpare.index()].count = 1;
    assert!(gpu_resources_dropped(&base, &dropped_spare));

    let mut shrunk_buffer = base;
    shrunk_buffer.kinds[GpuResourceKind::StagingBuffers.index()].bytes = 256 * 1024;
    assert!(gpu_resources_dropped(&base, &shrunk_buffer));
}

#[test]
fn give_back_false_retires_dropped_backdrop_blur_textures_without_retained_damage() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::el()
            .w_full()
            .h_full()
            .fill(crate::Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(
                crate::el()
                    .absolute(8.0, 8.0)
                    .size(48.0, 48.0)
                    .backdrop_blur(8.0)
                    .fill(crate::Color { r: 0.2, g: 0.4, b: 0.8, a: 0.4 }),
            )
    }
    let Some(mut busy) = BusyGpu::try_new() else { return };
    let size = (64u32, 64u32);
    let mut rt = Runtime::new((), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);

    let target = busy.gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("retire-idle-backdrop-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());
    let mut overlapped = false;
    for &planned in busy.attempts() {
        busy.drain();
        let mut renderer = Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT);
        let clear = rt.clear_color();
        {
            let core = rt.core_mut();
            renderer.prepare_ui(&busy.gpu.device, &busy.gpu.queue, &mut core.text.atlas, &core.instances, size);
        }
        let mut enc = busy.gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target_view, clear);
        renderer.submit(&busy.gpu.queue, enc);
        assert!(!renderer.has_retained_damage(), "test exercises resource-drop retirement without retained damage");
        assert!(!renderer.core.backdrops.is_empty());
        assert!(renderer.backdrop_blur_fx().is_some_and(|b| b.pyramid.is_some()));

        let mut retire = Retire::default();
        let started = crate::time::now();
        let (chunks, done) = busy.submit_busy(planned);
        retire.give_back(&busy.gpu, &mut renderer, rt.core_mut(), false, crate::time::now(), ResidencyDetail::Owners);
        assert!(!busy.gpu.is_lost());
        assert!(renderer.core.backdrops.is_empty(), "give_back(false) must release backdrop copies");
        assert!(
            renderer.backdrop_blur_fx().is_some_and(|b| b.pyramid.is_none()),
            "give_back(false) must release blur pyramid textures",
        );
        if !done.load(Ordering::Acquire) {
            assert!(
                retire.deadline().is_some(),
                "give_back(false) dropping backdrop/pyramid textures while GPU is busy must arm deferred Retire",
            );
            let wait = crate::time::now();
            while let Some(due) = retire.deadline() {
                assert!(wait.elapsed() < Duration::from_secs(5), "deferred backdrop retirement did not finish");
                std::thread::sleep(Duration::from_millis(2));
                retire.poll_due(due);
            }
            assert!(done.load(Ordering::Acquire), "in-flight backdrop work retired via poll_due");
            overlapped = true;
            break;
        }
        if !busy.async_window {
            busy.drain();
            assert_eq!(retire.deadline(), None);
            break;
        }
        busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
    }
    if !overlapped {
        assert!(!busy.async_window, "give_back(false) with dropped backdrop textures must retire without blocking");
    }
}

#[test]
fn visible_rest_poll_plan_coalesces_to_at_most_one_poll() {
    // Empty rest on macOS or with oversized uploads polls once without arming deferred retry.
    assert_eq!(plan_visible_rest_poll(false, true, false, false, false), VisibleRestPoll::PollOnce);
    assert_eq!(plan_visible_rest_poll(false, false, true, false, false), VisibleRestPoll::PollOnce);
    // Empty rest on non-macOS without oversized uploads skips polling.
    assert_eq!(plan_visible_rest_poll(false, false, false, false, false), VisibleRestPoll::None);
    // Drops coalesce with macOS / oversized idle poll into one RetireNow (never two polls).
    assert_eq!(plan_visible_rest_poll(false, true, false, false, true), VisibleRestPoll::RetireNow);
    assert_eq!(plan_visible_rest_poll(false, true, true, true, true), VisibleRestPoll::RetireNow);
    assert_eq!(plan_visible_rest_poll(false, false, true, false, true), VisibleRestPoll::RetireNow);
    assert_eq!(plan_visible_rest_poll(false, false, false, true, false), VisibleRestPoll::RetireNow);
    // Lost devices never poll; drops still clear stale Retire state.
    assert_eq!(plan_visible_rest_poll(true, true, true, false, false), VisibleRestPoll::None);
    assert_eq!(plan_visible_rest_poll(true, true, true, false, true), VisibleRestPoll::ClearLost);
    use rune_gpu::{PollStatus, PollType};
    let now = crate::time::now();
    let busy_retire = || {
        let mut r: Retire<()> = Retire::default();
        r.step(RetireEvent::Busy { gpu: (), done: Arc::new(AtomicBool::new(false)), now });
        r
    };
    // Execute every combination across all poll outcomes (including GPU-busy PollStatus::Poll in
    // retire_now_with, async and sync callback completion) and count actual poll calls.
    for bits in 0u8..32 {
        let oversized = bits & 4 != 0;
        let plan = plan_visible_rest_poll(bits & 1 != 0, bits & 2 != 0, oversized, bits & 8 != 0, bits & 16 != 0);
        for case in 0u8..4 {
            let (mut retire, mut polls, mut armed) = (busy_retire(), 0u8, 0u8);
            let trim = retire.run_visible_rest_poll(
                plan, || (), now,
                |k| { assert!(matches!(k, PollType::Poll)); polls += 1; match case { 0 => Some(PollStatus::QueueEmpty), 1 | 2 => Some(PollStatus::Poll), _ => None } },
                |flag| { armed += 1; if case == 2 { flag.store(true, Ordering::Release); } },
            );
            let expected = u8::from(matches!(plan, VisibleRestPoll::PollOnce | VisibleRestPoll::RetireNow));
            assert_eq!((polls, trim), (expected, expected == 1), "bits={bits:#07b} case={case}");
            assert!(polls <= 1);
            assert_eq!(armed, u8::from(plan == VisibleRestPoll::RetireNow && matches!(case, 1 | 2)));
            assert_eq!(retire.deadline().is_some(), matches!(plan, VisibleRestPoll::None | VisibleRestPoll::PollOnce) || (plan == VisibleRestPoll::RetireNow && case == 1));
        }
    }
    let (mut lost, mut lost_polls) = (busy_retire(), 0u8);
    lost.retire_now_with(true, || (), now, |_| { lost_polls += 1; Some(PollStatus::Poll) }, |_| panic!("must not arm when lost"));
    assert_eq!((lost_polls, lost.deadline()), (0, None));
}

#[test]
fn trim_unused_poll_triggers_on_gl_compositor_drop_and_coalesces() {
    use rune_gpu::Backend;
    // GL skips renderer-only active drop polls, but always polls when compositor dropped caches.
    assert!(!should_poll_trim_unused(false, false, false, false, Backend::Gl, 0, true, false));
    assert!(should_poll_trim_unused(false, false, false, false, Backend::Gl, 0, false, true));
    // Oversized upload + DX12/Vulkan renderer drop + compositor drop collapse into one poll.
    for backend in [Backend::Dx12, Backend::Vulkan, Backend::Metal, Backend::Gl] {
        assert!(should_poll_trim_unused(false, false, false, false, backend, 0, false, true));
        assert!(should_poll_trim_unused(false, true, true, true, backend, 0, true, true));
        assert!(!should_poll_trim_unused(true, true, true, true, backend, 0, true, true));
    }
    assert!(should_poll_trim_unused(false, false, true, false, Backend::Vulkan, 0, true, false));
    assert!(!should_poll_trim_unused(false, false, false, false, Backend::Dx12, 0, false, false));
}
