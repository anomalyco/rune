//! Native off-UI-thread `wasmi` sandbox worker for `ratex-math.wasm`.
//!
//! - Zero startup cost: the worker thread, deflated `.wasm` inflation, `wasmi::Engine`,
//!   `wasmi::Module`, and KaTeX font pack are initialized lazily on the first closed math fence.
//! - Idle hibernation: after 2 s quiet the guest `Store`/`Instance` (`wasmi::Memory`, up to 8 MiB)
//!   drops while keeping `Engine`/`Module` warm; after 30 s quiet (or on [`super::Client::rest`])
//!   the worker drops `Sandbox`, clears the inflated KaTeX `FontStore`, and exits cleanly,
//!   respawning lazily on the next uncached equation without losing queued jobs.
//! - Hard host-enforced limits: 16 KiB input cap, 40M instruction fuel cap, 16 MiB linear-memory
//!   cap (`StoreLimitsBuilder`), bounded recursion/value stack, 250 ms wall-clock deadline, and
//!   full `RM01` wire validation before host rasterisation.
//! - Any trap, OOM, fuel exhaustion, deadline breach, or wire error drops the guest `Store` and
//!   recovers cleanly on the next formula while caching the failed formula as `Failed`.

use std::sync::{Mutex, mpsc};
use std::time::Duration;

use rune::machine::Effects;
use rune::{Color, Pixels};
use wasmi::{Config, Engine, Instance, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

use super::cache::{self, MATH_GAUGE};
use super::raster::{self, Rasterized};
use super::wire::{self, MAX_WIRE_BYTES};
use super::{MathKey, finish_job};

/// Maximum TeX input bytes accepted by the host before invoking the guest.
pub(super) const MAX_INPUT_BYTES: usize = 16 * 1024;
/// Maximum `wasmi` instruction fuel per formula (~20–35 ms worst-case on worker).
const FUEL_BUDGET: u64 = 40_000_000;
/// Maximum WebAssembly linear memory (16 MiB) enforced outside the guest.
const MAX_LINEAR_MEMORY: usize = 16 * 1024 * 1024;
/// Reset the healthy guest instance if its linear memory grew past 8 MiB to keep worker RSS tight.
const RECYCLE_MEMORY_BYTES: usize = 8 * 1024 * 1024;
/// Maximum wall-clock duration allowed for one formula (parse + layout + decode + raster).
const WALL_DEADLINE: Duration = Duration::from_millis(250);
/// Hard ceiling when inflating `ratex-math.wasm.deflate` (actual `.wasm` is ~810 KiB).
const MAX_WASM_INFLATE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum queued background jobs so rapid scrolling over adversarial messages never backs up RAM.
const MAX_QUEUED_JOBS: usize = 64;
/// Drop guest `Store`/`Instance` linear memory after 2 s quiet while keeping `Engine`/`Module` warm.
const INSTANCE_IDLE_TIMEOUT: Duration = Duration::from_secs(2);
/// Drop `Sandbox` (`Engine`/`Module`), clear cached `FontStore`, and exit worker after 30 s quiet.
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

static RATEX_WASM_DEFLATE: &[u8] = include_bytes!("../../assets/math/ratex-math.wasm.deflate");

struct HostState {
    limits: StoreLimits,
}

struct Job {
    key: MathKey,
    em_pt: f32,
    ink: Color,
    scale: f32,
}

struct ReloadJob {
    key: MathKey,
    target: Pixels,
    retries: u8,
}

pub(super) struct Sandbox {
    engine: Engine,
    module: Module,
    slot: Option<(Store<HostState>, Instance)>,
    /// Estimated heap footprint of the compiled `wasmi` `Engine`/`Module`, approximated from the
    /// inflated `.wasm` byte length (~810 KiB); `wasmi` does not expose exact internal IR bytes.
    module_bytes: usize,
    lease: procwatch::Lease,
}

impl Sandbox {
    pub(super) fn new() -> Option<Self> {
        let wasm = raster::inflate_raw_asset(RATEX_WASM_DEFLATE, MAX_WASM_INFLATE_BYTES)?;
        let module_bytes = wasm.len();
        let mut cfg = Config::default();
        cfg.consume_fuel(true);
        cfg.set_max_recursion_depth(256);
        let _ = cfg.set_max_stack_height(512 * 1024);
        cfg.set_max_cached_stacks(1);
        let engine = Engine::new(&cfg);
        let module = Module::new(&engine, &wasm).ok()?;
        let mut sb = Self {
            engine,
            module,
            slot: None,
            module_bytes,
            lease: procwatch::Lease::empty(&MATH_GAUGE),
        };
        sb.sync_gauge();
        Some(sb)
    }

    fn fresh_instance(&self) -> Option<(Store<HostState>, Instance)> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(MAX_LINEAR_MEMORY)
            .table_elements(1024)
            .instances(1)
            .memories(1)
            .build();
        let mut store = Store::new(&self.engine, HostState { limits });
        store.limiter(|s| &mut s.limits);
        store.set_fuel(FUEL_BUDGET).ok()?;
        let linker = Linker::new(&self.engine);
        let inst = linker.instantiate_and_start(&mut store, &self.module).ok()?;
        Some((store, inst))
    }

    fn memory_bytes(&self) -> usize {
        let Some((store, inst)) = self.slot.as_ref() else {
            return 0;
        };
        inst.get_memory(store, "memory")
            .map_or(0, |mem| mem.data_size(store))
    }

    fn sync_gauge(&mut self) {
        let total = self.module_bytes.saturating_add(self.memory_bytes());
        self.lease.set(total);
    }

    /// Drops the live guest `Store`/`Instance` (releasing its WebAssembly linear memory) while
    /// keeping the compiled `Engine` and `Module` warm for subsequent equations.
    pub(super) fn release_instance(&mut self) {
        self.slot = None;
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(super) fn live_bytes(&self) -> usize {
        self.lease.bytes()
    }

    #[cfg(test)]
    pub(super) fn module_bytes(&self) -> usize {
        self.module_bytes
    }

    /// Runs `tex` inside the `wasmi` sandbox and returns the raw (still untrusted) `RM01` wire bytes.
    pub(super) fn eval_wire(&mut self, tex: &str) -> Option<Vec<u8>> {
        let out = self.eval_wire_inner(tex);
        self.sync_gauge();
        out
    }

    fn eval_wire_inner(&mut self, tex: &str) -> Option<Vec<u8>> {
        if tex.is_empty() || tex.len() > MAX_INPUT_BYTES {
            return None;
        }
        if self.slot.is_none() {
            self.slot = self.fresh_instance();
        }
        let (store, inst) = self.slot.as_mut()?;
        if store.set_fuel(FUEL_BUDGET).is_err() {
            self.slot = None;
            return None;
        }
        let alloc = inst.get_typed_func::<u32, u32>(&*store, "alloc_input").ok()?;
        let render = inst.get_typed_func::<u32, u32>(&*store, "render_tex").ok()?;
        let out_ptr_fn = inst.get_typed_func::<(), u32>(&*store, "out_ptr").ok()?;
        let mem = inst.get_memory(&*store, "memory")?;

        let ptr = match alloc.call(&mut *store, tex.len() as u32) {
            Ok(0) => return None,
            Ok(p) => p,
            Err(_) => {
                self.slot = None;
                return None;
            }
        };
        if mem.write(&mut *store, ptr as usize, tex.as_bytes()).is_err() {
            self.slot = None;
            return None;
        }
        let out_len = match render.call(&mut *store, tex.len() as u32) {
            Ok(0) => {
                if mem.data_size(&*store) > RECYCLE_MEMORY_BYTES {
                    self.slot = None;
                }
                return None;
            }
            Ok(n) if (n as usize) <= MAX_WIRE_BYTES => n as usize,
            Ok(_) | Err(_) => {
                self.slot = None;
                return None;
            }
        };
        let Ok(op) = out_ptr_fn.call(&mut *store, ()) else {
            self.slot = None;
            return None;
        };
        let mut out = vec![0u8; out_len];
        if mem.read(&*store, op as usize, &mut out).is_err() {
            self.slot = None;
            return None;
        }
        if mem.data_size(&*store) > RECYCLE_MEMORY_BYTES {
            self.slot = None;
        }
        Some(out)
    }

    fn eval_and_decode<T>(
        &mut self,
        tex: &str,
        rasterize: impl FnOnce(&wire::DisplayList<'_>) -> Option<T>,
    ) -> Option<T> {
        let started = rune::time::now();
        let bytes = self.eval_wire(tex)?;
        if started.elapsed() > WALL_DEADLINE {
            return None;
        }
        let dl = wire::decode(&bytes)?;
        let before_fonts = rune::time::now();
        if before_fonts.saturating_duration_since(started) > WALL_DEADLINE {
            return None;
        }
        // Exclude one-time cold OS fallback-font discovery (fontconfig / CoreText / DirectWrite)
        // from the per-formula deadline so the first CJK equation is not negatively cached.
        raster::warm_fallback_fonts(&dl);
        let font_wait = before_fonts.elapsed();
        let rast = rasterize(&dl)?;
        if started.elapsed().saturating_sub(font_wait) > WALL_DEADLINE {
            return None;
        }
        Some(rast)
    }

    pub(super) fn render_one(&mut self, key: &MathKey, em_pt: f32, ink: Color, scale: f32) -> Option<Rasterized> {
        self.eval_and_decode(&key.ratex_tex(), |dl| raster::rasterize_with_reload(dl, em_pt, ink, scale, key))
    }

    fn render_reload(&mut self, key: &MathKey) -> Option<(u32, u32, Vec<u8>)> {
        self.eval_and_decode(&key.ratex_tex(), |dl| raster::rasterize_bytes_for_key(dl, key))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IdlePolicy {
    pub(super) instance_idle: Duration,
    pub(super) worker_idle: Duration,
}

impl IdlePolicy {
    pub(super) const DEFAULT: Self = Self {
        instance_idle: INSTANCE_IDLE_TIMEOUT,
        worker_idle: WORKER_IDLE_TIMEOUT,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IdleState {
    /// Guest `Store`/`Instance` may be live; release linear memory after `instance_idle` quiet.
    InstanceWarm,
    /// Guest `Store`/`Instance` has been dropped; `Engine` + `Module` remain warm until
    /// `worker_idle` total quiet elapses.
    ModuleWarm,
    /// Worker has hibernated and should exit its thread loop.
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IdleEvent {
    /// A render job arrived and finished.
    JobHandled,
    /// `recv_timeout` elapsed without a message.
    Timeout,
    /// Explicit rest signal received (`Client::rest`).
    Rest,
    /// Sender side disconnected.
    Disconnected,
    /// `TryHibernate` confirmed the channel was empty and atomically transitioned shared state
    /// to `Stopped` after dropping `Sandbox` and clearing `FontStore`.
    HibernateCommitted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IdleEffect {
    /// Drop `sandbox.slot` (releasing guest `wasmi::Memory`) while keeping `Engine`/`Module`.
    ReleaseInstance,
    /// Wait for the next message up to `Duration`.
    Wait(Duration),
    /// Acquire the worker-state mutex, drain duplicate `Rest` messages, and either execute a
    /// raced `Job` (`JobHandled`) or atomically drop `Sandbox`, clear `FontStore`, transition
    /// shared state to `Stopped`, and emit `HibernateCommitted`.
    TryHibernate,
    /// Cleanup on channel disconnect: drop `Sandbox`, clear `FontStore`, and mark `Stopped`.
    DropAndExit,
}

pub(super) fn step_idle(
    state: &mut IdleState,
    event: IdleEvent,
    policy: IdlePolicy,
) -> Effects<IdleEffect> {
    let first_wait = policy.instance_idle.min(policy.worker_idle);
    match (*state, event) {
        (IdleState::Stopped, _) => Effects::none(),
        (IdleState::InstanceWarm | IdleState::ModuleWarm, IdleEvent::JobHandled) => {
            *state = IdleState::InstanceWarm;
            Effects::one(IdleEffect::Wait(first_wait))
        }
        (IdleState::InstanceWarm, IdleEvent::Timeout) => {
            if policy.instance_idle < policy.worker_idle {
                *state = IdleState::ModuleWarm;
                Effects::two(
                    IdleEffect::ReleaseInstance,
                    IdleEffect::Wait(policy.worker_idle - policy.instance_idle),
                )
            } else {
                Effects::one(IdleEffect::TryHibernate)
            }
        }
        (IdleState::ModuleWarm, IdleEvent::Timeout) => Effects::one(IdleEffect::TryHibernate),
        (IdleState::InstanceWarm | IdleState::ModuleWarm, IdleEvent::Rest) => {
            Effects::one(IdleEffect::TryHibernate)
        }
        (IdleState::InstanceWarm | IdleState::ModuleWarm, IdleEvent::HibernateCommitted) => {
            *state = IdleState::Stopped;
            Effects::none()
        }
        (IdleState::InstanceWarm | IdleState::ModuleWarm, IdleEvent::Disconnected) => {
            *state = IdleState::Stopped;
            Effects::one(IdleEffect::DropAndExit)
        }
    }
}

enum WorkerMsg {
    Job(Job),
    Reload(ReloadJob),
    Rest,
}

enum RacedWork {
    Job(Job),
    Reload(ReloadJob),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestFlag {
    None,
    Pending,
}

enum WorkerState {
    Stopped,
    Running {
        worker_id: u64,
        tx: mpsc::SyncSender<WorkerMsg>,
        rest: RestFlag,
    },
}

pub(super) struct WorkerSlot {
    state: WorkerState,
    next_id: u64,
    policy: IdlePolicy,
    #[cfg(test)]
    sandbox_bytes: usize,
    #[cfg(test)]
    on_finish: Option<fn(MathKey, Option<Rasterized>)>,
}

impl WorkerSlot {
    pub(super) const fn new(policy: IdlePolicy) -> Self {
        Self {
            state: WorkerState::Stopped,
            next_id: 0,
            policy,
            #[cfg(test)]
            sandbox_bytes: 0,
            #[cfg(test)]
            on_finish: None,
        }
    }
}

static WORKER: Mutex<WorkerSlot> = Mutex::new(WorkerSlot::new(IdlePolicy::DEFAULT));

fn spawn_and_send(guard: &mut WorkerSlot, slot: &'static Mutex<WorkerSlot>, msg: WorkerMsg) -> bool {
    let (tx, rx) = mpsc::sync_channel::<WorkerMsg>(MAX_QUEUED_JOBS);
    if tx.try_send(msg).is_err() {
        return false;
    }
    guard.next_id = guard.next_id.wrapping_add(1);
    let worker_id = guard.next_id;
    let policy = guard.policy;
    #[cfg(test)]
    let on_finish = guard.on_finish.unwrap_or(finish_job);
    #[cfg(not(test))]
    let on_finish = finish_job;
    let spawned = std::thread::Builder::new()
        .name("rune-math".into())
        .spawn(move || worker_loop(slot, worker_id, policy, rx, on_finish));
    if spawned.is_err() {
        return false;
    }
    guard.state = WorkerState::Running {
        worker_id,
        tx,
        rest: RestFlag::None,
    };
    true
}

fn enqueue_msg(slot: &'static Mutex<WorkerSlot>, msg: WorkerMsg) -> bool {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    match &mut guard.state {
        WorkerState::Running { tx, rest, .. } => match tx.try_send(msg) {
            Ok(()) => {
                *rest = RestFlag::None;
                true
            }
            Err(mpsc::TrySendError::Full(_)) => false,
            Err(mpsc::TrySendError::Disconnected(WorkerMsg::Rest)) => false,
            Err(mpsc::TrySendError::Disconnected(pending)) => {
                guard.state = WorkerState::Stopped;
                spawn_and_send(&mut guard, slot, pending)
            }
        },
        WorkerState::Stopped => spawn_and_send(&mut guard, slot, msg),
    }
}

fn enqueue_with(slot: &'static Mutex<WorkerSlot>, job: Job) -> bool {
    enqueue_msg(slot, WorkerMsg::Job(job))
}

fn request_rest_with(slot: &'static Mutex<WorkerSlot>) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let WorkerState::Running { tx, rest, .. } = &mut guard.state {
        // Record pending rest even when the bounded job channel is full so hibernation still runs
        // once queued jobs drain.
        *rest = RestFlag::Pending;
        tx.try_send(WorkerMsg::Rest).ok();
    }
}

fn has_pending_rest(slot: &'static Mutex<WorkerSlot>, worker_id: u64) -> bool {
    let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    matches!(
        guard.state,
        WorkerState::Running {
            worker_id: id,
            rest: RestFlag::Pending,
            ..
        } if id == worker_id
    )
}

#[cfg(test)]
fn record_sandbox_bytes(slot: &'static Mutex<WorkerSlot>, worker_id: u64, bytes: usize) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(guard.state, WorkerState::Running { worker_id: id, .. } if id == worker_id) {
        guard.sandbox_bytes = bytes;
    }
}

#[cfg(test)]
fn clear_sandbox_bytes_after_drop(slot: &'static Mutex<WorkerSlot>, worker_id: u64) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.next_id == worker_id && matches!(guard.state, WorkerState::Stopped) {
        guard.sandbox_bytes = 0;
    }
}

fn run_job(
    slot: &'static Mutex<WorkerSlot>,
    worker_id: u64,
    sandbox: &mut Option<Sandbox>,
    job: Job,
    on_finish: fn(MathKey, Option<Rasterized>),
) {
    let Job {
        key,
        em_pt,
        ink,
        scale,
    } = job;
    let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sandbox
            .as_mut()
            .and_then(|sb| sb.render_one(&key, em_pt, ink, scale))
    })) {
        Ok(r) => r,
        Err(_) => {
            if let Some(sb) = sandbox.as_mut() {
                sb.release_instance();
            }
            None
        }
    };
    #[cfg(test)]
    record_sandbox_bytes(slot, worker_id, sandbox.as_ref().map_or(0, Sandbox::live_bytes));
    #[cfg(not(test))]
    let _ = (slot, worker_id);
    on_finish(key, res);
}

fn run_reload(
    slot: &'static Mutex<WorkerSlot>,
    worker_id: u64,
    sandbox: &mut Option<Sandbox>,
    job: ReloadJob,
) {
    let ReloadJob { key, target, retries } = job;
    if !cache::reload_needed(&target) {
        cache::drain_waiting_reloads_native();
        return;
    }
    let Some((key, target)) = cache::defer_reload_if_resting(key, target, retries) else {
        return;
    };
    let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sandbox.as_mut().and_then(|sb| sb.render_reload(&key))
    })) {
        Ok(r) => r,
        Err(_) => {
            if let Some(sb) = sandbox.as_mut() {
                sb.release_instance();
            }
            None
        }
    };
    #[cfg(test)]
    record_sandbox_bytes(slot, worker_id, sandbox.as_ref().map_or(0, Sandbox::live_bytes));
    #[cfg(not(test))]
    let _ = (slot, worker_id);
    cache::finish_reload(key, target, res, retries);
}

fn worker_loop(
    slot: &'static Mutex<WorkerSlot>,
    worker_id: u64,
    policy: IdlePolicy,
    rx: mpsc::Receiver<WorkerMsg>,
    on_finish: fn(MathKey, Option<Rasterized>),
) {
    let mut sandbox = Sandbox::new();
    #[cfg(test)]
    record_sandbox_bytes(slot, worker_id, sandbox.as_ref().map_or(0, Sandbox::live_bytes));
    let mut state = IdleState::InstanceWarm;
    let mut wait = policy.instance_idle.min(policy.worker_idle);

    while state != IdleState::Stopped {
        let event = match rx.recv_timeout(wait) {
            Ok(WorkerMsg::Job(job)) => {
                run_job(slot, worker_id, &mut sandbox, job, on_finish);
                if has_pending_rest(slot, worker_id) { IdleEvent::Rest } else { IdleEvent::JobHandled }
            }
            Ok(WorkerMsg::Reload(job)) => {
                run_reload(slot, worker_id, &mut sandbox, job);
                if has_pending_rest(slot, worker_id) { IdleEvent::Rest } else { IdleEvent::JobHandled }
            }
            Ok(WorkerMsg::Rest) => IdleEvent::Rest,
            Err(mpsc::RecvTimeoutError::Timeout) => IdleEvent::Timeout,
            Err(mpsc::RecvTimeoutError::Disconnected) => IdleEvent::Disconnected,
        };

        let mut pending = Some(event);
        while let Some(ev) = pending.take() {
            for effect in step_idle(&mut state, ev, policy) {
                match effect {
                    IdleEffect::ReleaseInstance => {
                        if let Some(sb) = sandbox.as_mut() {
                            sb.release_instance();
                        }
                        #[cfg(test)]
                        record_sandbox_bytes(
                            slot,
                            worker_id,
                            sandbox.as_ref().map_or(0, Sandbox::live_bytes),
                        );
                    }
                    IdleEffect::Wait(dur) => {
                        wait = dur;
                    }
                    IdleEffect::TryHibernate => {
                        let (raced_job, dropped_sandbox, dropped_fonts) = {
                            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                            let mut found = None;
                            let mut sb_drop = None;
                            let mut font_drop = None;
                            loop {
                                match rx.try_recv() {
                                    Ok(WorkerMsg::Job(job)) => {
                                        found = Some(RacedWork::Job(job));
                                        break;
                                    }
                                    Ok(WorkerMsg::Reload(job)) => {
                                        found = Some(RacedWork::Reload(job));
                                        break;
                                    }
                                    Ok(WorkerMsg::Rest) => continue,
                                    Err(
                                        mpsc::TryRecvError::Empty
                                        | mpsc::TryRecvError::Disconnected,
                                    ) => {
                                        sb_drop = sandbox.take();
                                        if matches!(
                                            guard.state,
                                            WorkerState::Running { worker_id: id, .. } if id == worker_id
                                        ) {
                                            font_drop = raster::take_font_store();
                                            guard.state = WorkerState::Stopped;
                                        }
                                        break;
                                    }
                                }
                            }
                            (found, sb_drop, font_drop)
                        };
                        // Drop `Sandbox` (`wasmi::Engine`/`Module`) and `FontStore` outside the
                        // worker mutex so UI-thread `enqueue` never stalls on teardown.
                        drop(dropped_sandbox);
                        drop(dropped_fonts);
                        match raced_job {
                            Some(work) => {
                                match work {
                                    RacedWork::Job(job) => run_job(slot, worker_id, &mut sandbox, job, on_finish),
                                    RacedWork::Reload(job) => run_reload(slot, worker_id, &mut sandbox, job),
                                }
                                pending = Some(if has_pending_rest(slot, worker_id) {
                                    IdleEvent::Rest
                                } else {
                                    IdleEvent::JobHandled
                                });
                            }
                            None => {
                                #[cfg(test)]
                                clear_sandbox_bytes_after_drop(slot, worker_id);
                                pending = Some(IdleEvent::HibernateCommitted);
                            }
                        }
                    }
                    IdleEffect::DropAndExit => {
                        let (dropped_sandbox, dropped_fonts) = {
                            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                            let sb_drop = sandbox.take();
                            let mut font_drop = None;
                            if matches!(
                                guard.state,
                                WorkerState::Running { worker_id: id, .. } if id == worker_id
                            ) {
                                font_drop = raster::take_font_store();
                                guard.state = WorkerState::Stopped;
                            }
                            (sb_drop, font_drop)
                        };
                        drop(dropped_sandbox);
                        drop(dropped_fonts);
                        #[cfg(test)]
                        clear_sandbox_bytes_after_drop(slot, worker_id);
                    }
                }
            }
        }
    }
}

pub(super) fn enqueue(key: MathKey, em_pt: f32, ink: Color, scale: f32) -> bool {
    enqueue_with(&WORKER, Job { key, em_pt, ink, scale })
}

pub(super) fn enqueue_reload(key: MathKey, target: Pixels, retries: u8) -> bool {
    enqueue_msg(&WORKER, WorkerMsg::Reload(ReloadJob { key, target, retries }))
}

pub(super) fn request_rest() {
    request_rest_with(&WORKER);
}

#[cfg(test)]
pub(super) fn hibernate_for_test() {
    request_rest_with(&WORKER);
    let deadline = rune::time::now() + Duration::from_secs(5);
    while rune::time::now() < deadline {
        let done = {
            let guard = WORKER.lock().unwrap_or_else(|e| e.into_inner());
            matches!(guard.state, WorkerState::Stopped) && guard.sandbox_bytes == 0
        };
        if done {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
