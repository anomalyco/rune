use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{INITIAL_RETRY, MAX_RETRY, Retire, RetireEffect, RetireEvent};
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
    compute: wgpu::ComputePipeline,
    chunk: wgpu::BindGroup,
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
        let shader = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("busy workload"),
            source: wgpu::ShaderSource::Wgsl(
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
        let compute = gpu.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("busy workload"),
            layout: None,
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: u64::from(Self::INVOCATIONS) * 4,
            usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false,
        });
        let bind_for = |iterations: u32| {
            let work = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("busy iterations"), size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
            });
            gpu.queue.write_buffer(&work, 0, bytemuck::cast_slice(&[iterations, 0, 0, 0]));
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &compute.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: work.as_entire_binding() },
                ],
            })
        };
        let binds = [Self::CHUNK / 64, Self::CHUNK / 16, Self::CHUNK / 4, Self::CHUNK].map(bind_for);
        let submit = |bind: &wgpu::BindGroup| {
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_pipeline(&compute);
                pass.set_bind_group(0, bind, &[]);
                pass.dispatch_workgroups(Self::INVOCATIONS / 64, 1, 1);
            }
            gpu.queue.submit([enc.finish()])
        };
        let time = |bind: &wgpu::BindGroup| {
            let started = crate::time::now();
            let index = submit(bind);
            gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(Duration::from_secs(5)) })
                .expect("calibration submission completed");
            assert!(!gpu.is_lost(), "GPU lost during calibration");
            started.elapsed()
        };
        time(&binds[0]);
        let floor = time(&binds[0]);
        let software = gpu.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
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
        rune_gpu::health::poll(&self.gpu.device, wgpu::PollType::Poll).ok();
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
        rune_gpu::health::poll(&self.gpu.device, wgpu::PollType::wait_indefinitely()).ok();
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
        retire.give_back(&busy.gpu, &mut renderer, rt.core_mut(), true, crate::time::now());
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
