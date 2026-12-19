//! Lifecycle state machine, backoff, and effect driver for `rune::web::WasmWorker`.

use std::collections::VecDeque;

use crate::machine::{Attempt, Effects, Seq};

use super::{
    WasmWorkerConfig, WasmWorkerError, WasmWorkerStatus, WireError, WireKind, decode_reply_frame,
    parse_header,
};

/// Wait before restarting after `failures` crashes/timeouts since a Worker last became ready:
/// immediate (`0.0`) after the first failure, then 250 ms doubling up to `max_backoff_ms`.
pub(crate) fn backoff_ms(failures: u32, max_backoff_ms: u32) -> f64 {
    if failures <= 1 || max_backoff_ms == 0 {
        return 0.0;
    }
    (250.0 * f64::from(1u32 << (failures - 2).min(10))).min(f64::from(max_backoff_ms))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerState<J> {
    Unloaded,
    Fetching { attempt: Attempt },
    ModuleFailed(WasmWorkerError),
    Idle,
    Backoff { attempt: Attempt, due: f64 },
    Starting { worker: Attempt, due: f64 },
    Ready { worker: Attempt },
    Busy { worker: Attempt, job: J, request_id: Attempt, due: f64 },
    Disposed,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerEvent<J> {
    Enqueue { job: J, input_len: usize, now: f64 },
    ModuleFetched { attempt: Attempt, result: Result<(), WasmWorkerError>, now: f64 },
    SpawnFailed { worker: Attempt, now: f64 },
    Ready { worker: Attempt, now: f64 },
    InitFailed { worker: Attempt, now: f64 },
    InvalidModule { worker: Attempt, reason: &'static str },
    Crashed { worker: Attempt, now: f64 },
    PostFailed { request_id: Attempt, now: f64 },
    ReplyFrame { worker: Attempt, frame: Vec<u8>, fatal: bool, now: f64 },
    Due { attempt: Attempt, now: f64 },
    Dispose,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WorkerEffect<J> {
    FetchModule { attempt: Attempt },
    AbortFetch { attempt: Attempt },
    Spawn { worker: Attempt },
    Kill { worker: Attempt },
    Post { worker: Attempt, request_id: Attempt, job: J },
    Timer { attempt: Attempt, due: f64 },
    Complete { job: J, result: Result<Vec<u8>, WasmWorkerError> },
}

/// Explicit pure-Rust state machine for a single terminable WebAssembly Worker host.
#[derive(Clone, Debug)]
pub(crate) struct WorkerMachine<J> {
    config: WasmWorkerConfig,
    state: WorkerState<J>,
    queue: VecDeque<J>,
    seq: Seq,
    failures: u32,
}

impl<J: Clone> WorkerMachine<J> {
    pub(crate) fn new_ready(config: WasmWorkerConfig) -> Self {
        Self { config, state: WorkerState::Idle, queue: VecDeque::new(), seq: Seq::default(), failures: 0 }
    }

    pub(crate) fn new_lazy(config: WasmWorkerConfig) -> Self {
        Self { config, state: WorkerState::Unloaded, queue: VecDeque::new(), seq: Seq::default(), failures: 0 }
    }

    pub(crate) fn config(&self) -> &WasmWorkerConfig {
        &self.config
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> &WorkerState<J> {
        &self.state
    }

    pub(crate) fn status(&self) -> WasmWorkerStatus {
        match &self.state {
            WorkerState::Unloaded => WasmWorkerStatus::Unloaded,
            WorkerState::Fetching { .. } => WasmWorkerStatus::Loading,
            WorkerState::ModuleFailed(_) => WasmWorkerStatus::Failed,
            WorkerState::Idle => WasmWorkerStatus::Idle,
            WorkerState::Backoff { .. } => WasmWorkerStatus::Backoff,
            WorkerState::Starting { .. } => WasmWorkerStatus::Starting,
            WorkerState::Ready { .. } => WasmWorkerStatus::Ready,
            WorkerState::Busy { .. } => WasmWorkerStatus::Busy,
            WorkerState::Disposed => WasmWorkerStatus::Disposed,
        }
    }

    pub(crate) fn is_disposed(&self) -> bool {
        matches!(self.state, WorkerState::Disposed)
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.queue.len() + usize::from(matches!(self.state, WorkerState::Busy { .. }))
    }

    pub(crate) fn check_admit(&self, input_len: usize) -> Result<(), WasmWorkerError> {
        if matches!(self.state, WorkerState::Disposed) {
            return Err(WasmWorkerError::Disposed);
        }
        if let WorkerState::ModuleFailed(err) = &self.state {
            return Err(*err);
        }
        if input_len > self.config.max_input_bytes {
            return Err(WasmWorkerError::InputTooLarge { len: input_len, max: self.config.max_input_bytes });
        }
        if self.queue.len() >= self.config.max_queued {
            return Err(WasmWorkerError::QueueFull { capacity: self.config.max_queued });
        }
        Ok(())
    }

    pub(crate) fn step(&mut self, event: WorkerEvent<J>) -> Effects<WorkerEffect<J>> {
        let mut fx = Effects::none();
        match (std::mem::replace(&mut self.state, WorkerState::Idle), event) {
            (WorkerState::Disposed, _) => {
                self.state = WorkerState::Disposed;
            }
            (state, WorkerEvent::Dispose) => {
                self.state = WorkerState::Disposed;
                self.failures = 0;
                match state {
                    WorkerState::Fetching { attempt } => fx.push(WorkerEffect::AbortFetch { attempt }),
                    WorkerState::Starting { worker, .. } | WorkerState::Ready { worker } => {
                        fx.push(WorkerEffect::Kill { worker });
                    }
                    WorkerState::Busy { worker, job, .. } => {
                        fx.push(WorkerEffect::Kill { worker });
                        fx.push(WorkerEffect::Complete { job, result: Err(WasmWorkerError::Disposed) });
                    }
                    WorkerState::Unloaded
                    | WorkerState::ModuleFailed(_)
                    | WorkerState::Idle
                    | WorkerState::Backoff { .. }
                    | WorkerState::Disposed => {}
                }
                self.fail_queue(WasmWorkerError::Disposed, &mut fx);
            }
            (state, WorkerEvent::Enqueue { job, input_len, now }) => {
                self.state = state;
                if let Err(err) = self.check_admit(input_len) {
                    fx.push(WorkerEffect::Complete { job, result: Err(err) });
                    return fx;
                }
                self.queue.push_back(job);
                match self.state {
                    WorkerState::Unloaded => {
                        let attempt = self.next_nonzero_attempt();
                        self.state = WorkerState::Fetching { attempt };
                        fx.push(WorkerEffect::FetchModule { attempt });
                    }
                    WorkerState::Idle => self.spawn(now, &mut fx),
                    WorkerState::Ready { worker } => self.dispatch(worker, now, &mut fx),
                    WorkerState::Fetching { .. }
                    | WorkerState::Starting { .. }
                    | WorkerState::Busy { .. }
                    | WorkerState::Backoff { .. }
                    | WorkerState::ModuleFailed(_)
                    | WorkerState::Disposed => {}
                }
            }
            (WorkerState::Fetching { attempt }, WorkerEvent::ModuleFetched { attempt: a, result, now })
                if a == attempt =>
            {
                match result {
                    Ok(()) => {
                        if self.queue.is_empty() {
                            self.state = WorkerState::Idle;
                        } else {
                            self.spawn(now, &mut fx);
                        }
                    }
                    Err(err) => {
                        self.state = WorkerState::ModuleFailed(err);
                        self.fail_queue(err, &mut fx);
                    }
                }
            }
            (WorkerState::Starting { worker, .. }, WorkerEvent::Ready { worker: w, now })
                if w == worker =>
            {
                self.failures = 0;
                self.dispatch(worker, now, &mut fx);
            }
            (WorkerState::Starting { worker, .. }, WorkerEvent::SpawnFailed { worker: w, now })
            | (WorkerState::Starting { worker, .. }, WorkerEvent::InitFailed { worker: w, now })
                if w == worker =>
            {
                fx.push(WorkerEffect::Kill { worker });
                self.fail_queue(WasmWorkerError::InitFailed, &mut fx);
                self.restart(now, &mut fx);
            }
            (WorkerState::Starting { worker, .. }, WorkerEvent::InvalidModule { worker: w, reason })
                if w == worker =>
            {
                let err = WasmWorkerError::InvalidModule(reason);
                self.state = WorkerState::ModuleFailed(err);
                fx.push(WorkerEffect::Kill { worker });
                self.fail_queue(err, &mut fx);
            }
            (WorkerState::Starting { worker, .. }, WorkerEvent::Crashed { worker: w, now })
                if w == worker =>
            {
                fx.push(WorkerEffect::Kill { worker });
                self.fail_queue(WasmWorkerError::WorkerCrashed, &mut fx);
                self.restart(now, &mut fx);
            }
            (WorkerState::Starting { worker, due }, WorkerEvent::Due { attempt, now })
                if attempt == worker =>
            {
                if now < due {
                    self.state = WorkerState::Starting { worker, due };
                    fx.push(WorkerEffect::Timer { attempt, due });
                } else {
                    fx.push(WorkerEffect::Kill { worker });
                    self.fail_queue(WasmWorkerError::InitTimedOut, &mut fx);
                    self.restart(now, &mut fx);
                }
            }
            (WorkerState::Ready { worker }, WorkerEvent::Crashed { worker: w, now })
            | (WorkerState::Ready { worker }, WorkerEvent::ReplyFrame { worker: w, fatal: true, now, .. })
                if w == worker =>
            {
                fx.push(WorkerEffect::Kill { worker });
                self.restart(now, &mut fx);
            }
            (
                WorkerState::Busy { worker, job, request_id, due },
                WorkerEvent::ReplyFrame { worker: w, frame, fatal, now },
            ) if w == worker => {
                match parse_header(&frame) {
                    Ok(header) if header.request_id != request_id.0 => {
                        if fatal {
                            self.crash_busy(worker, job, WasmWorkerError::WorkerCrashed, now, &mut fx);
                        } else {
                            self.state = WorkerState::Busy { worker, job, request_id, due };
                        }
                    }
                    Ok(_) => match decode_reply_frame(&frame, self.config.max_output_bytes) {
                        Ok(decoded) => {
                            let result = match decoded.kind {
                                WireKind::ReplyOk => Ok(decoded.payload),
                                WireKind::ReplyErr | WireKind::Request => Err(WasmWorkerError::GuestFailed),
                            };
                            if fatal {
                                fx.push(WorkerEffect::Kill { worker });
                                fx.push(WorkerEffect::Complete { job, result });
                                self.restart(now, &mut fx);
                            } else {
                                fx.push(WorkerEffect::Complete { job, result });
                                self.dispatch(worker, now, &mut fx);
                            }
                        }
                        Err(WireError::OutputTooLarge { len, max }) => {
                            let err = WasmWorkerError::OutputTooLarge { len, max };
                            if fatal {
                                self.crash_busy(worker, job, err, now, &mut fx);
                            } else {
                                fx.push(WorkerEffect::Complete { job, result: Err(err) });
                                self.dispatch(worker, now, &mut fx);
                            }
                        }
                        Err(wire_err) => {
                            self.crash_busy(worker, job, WasmWorkerError::Wire(wire_err), now, &mut fx);
                        }
                    },
                    Err(wire_err) => {
                        self.crash_busy(worker, job, WasmWorkerError::Wire(wire_err), now, &mut fx);
                    }
                }
            }
            (WorkerState::Busy { worker, job, request_id, due }, WorkerEvent::Due { attempt, now })
                if attempt == request_id =>
            {
                if now < due {
                    self.state = WorkerState::Busy { worker, job, request_id, due };
                    fx.push(WorkerEffect::Timer { attempt, due });
                } else {
                    self.crash_busy(worker, job, WasmWorkerError::RequestTimedOut, now, &mut fx);
                }
            }
            (WorkerState::Busy { worker, job, .. }, WorkerEvent::Crashed { worker: w, now })
                if w == worker =>
            {
                self.crash_busy(worker, job, WasmWorkerError::WorkerCrashed, now, &mut fx);
            }
            (
                WorkerState::Busy { worker, job, request_id, .. },
                WorkerEvent::PostFailed { request_id: a, now },
            ) if a == request_id => {
                self.crash_busy(worker, job, WasmWorkerError::WorkerCrashed, now, &mut fx);
            }
            (WorkerState::Backoff { attempt, due }, WorkerEvent::Due { attempt: a, now })
                if a == attempt =>
            {
                if now < due {
                    self.state = WorkerState::Backoff { attempt, due };
                    fx.push(WorkerEffect::Timer { attempt, due });
                } else if !self.queue.is_empty() {
                    self.spawn(now, &mut fx);
                } else {
                    self.state = WorkerState::Idle;
                }
            }
            (state, _) => {
                self.state = state;
            }
        }
        fx
    }

    fn next_nonzero_attempt(&mut self) -> Attempt {
        let next = self.seq.next();
        if next.0 == 0 { self.seq.next() } else { next }
    }

    fn spawn(&mut self, now: f64, fx: &mut Effects<WorkerEffect<J>>) {
        let worker = self.next_nonzero_attempt();
        let due = now + f64::from(self.config.init_deadline_ms);
        self.state = WorkerState::Starting { worker, due };
        fx.push(WorkerEffect::Spawn { worker });
        fx.push(WorkerEffect::Timer { attempt: worker, due });
    }

    fn dispatch(&mut self, worker: Attempt, now: f64, fx: &mut Effects<WorkerEffect<J>>) {
        let Some(job) = self.queue.pop_front() else {
            self.state = WorkerState::Ready { worker };
            return;
        };
        let request_id = self.next_nonzero_attempt();
        let due = now + f64::from(self.config.request_deadline_ms);
        fx.push(WorkerEffect::Post { worker, request_id, job: job.clone() });
        fx.push(WorkerEffect::Timer { attempt: request_id, due });
        self.state = WorkerState::Busy { worker, job, request_id, due };
    }

    fn crash_busy(
        &mut self,
        worker: Attempt,
        job: J,
        err: WasmWorkerError,
        now: f64,
        fx: &mut Effects<WorkerEffect<J>>,
    ) {
        fx.push(WorkerEffect::Kill { worker });
        fx.push(WorkerEffect::Complete { job, result: Err(err) });
        self.restart(now, fx);
    }

    fn fail_queue(&mut self, err: WasmWorkerError, fx: &mut Effects<WorkerEffect<J>>) {
        for job in self.queue.drain(..) {
            fx.push(WorkerEffect::Complete { job, result: Err(err) });
        }
    }

    fn restart(&mut self, now: f64, fx: &mut Effects<WorkerEffect<J>>) {
        self.failures = self.failures.saturating_add(1);
        let wait = backoff_ms(self.failures, self.config.max_backoff_ms);
        if wait > 0.0 {
            let attempt = self.next_nonzero_attempt();
            let due = now + wait;
            self.state = WorkerState::Backoff { attempt, due };
            fx.push(WorkerEffect::Timer { attempt, due });
        } else if self.queue.is_empty() {
            self.state = WorkerState::Idle;
        } else {
            self.spawn(now, fx);
        }
    }
}

/// Runs `first` and any synchronous follow-up events, skipping remaining non-completion
/// effects if a reentrant callback disposes the machine mid-loop.
pub(crate) fn drive_machine<J: Clone>(
    first: WorkerEvent<J>,
    mut step: impl FnMut(WorkerEvent<J>) -> Effects<WorkerEffect<J>>,
    mut is_disposed: impl FnMut() -> bool,
    mut on_dispose: impl FnMut(),
    mut run: impl FnMut(WorkerEffect<J>, &mut VecDeque<WorkerEvent<J>>),
) {
    let mut events = VecDeque::from([first]);
    while let Some(event) = events.pop_front() {
        let is_dispose = matches!(event, WorkerEvent::Dispose);
        let effects = step(event);
        if is_dispose {
            on_dispose();
        }
        for effect in effects {
            if !is_dispose && is_disposed() {
                events.clear();
                if let WorkerEffect::Complete { job, .. } = effect {
                    run(
                        WorkerEffect::Complete { job, result: Err(WasmWorkerError::Disposed) },
                        &mut events,
                    );
                }
                continue;
            }
            run(effect, &mut events);
        }
    }
}
