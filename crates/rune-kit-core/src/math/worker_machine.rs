//! The web worker's lifecycle as a state machine: starting it, its init deadline, one render in
//! flight with its own deadline, and restarts after a crash that back off when crashes repeat.
//! Plain data in and out, so it runs and is tested on every target; `web_worker` carries the
//! effects out in the browser.

use std::collections::VecDeque;

use rune::machine::{Attempt, Effects, Seq};

/// Renders waiting for the worker; past it a send is refused and waits in the math cache.
pub(super) const MAX_QUEUED: usize = 64;
/// How long one render may take before the worker is stopped.
pub(super) const DEADLINE_MS: f64 = 250.0;
/// How long the worker may take to compile the module and say it is ready.
pub(super) const INIT_MS: f64 = 5000.0;
/// The longest wait before starting a worker again after crashes in a row.
pub(super) const MAX_BACKOFF_MS: f64 = 8000.0;

/// The wait before restarting after `failures` crashes since a worker last came up: none after
/// one, then 250 ms doubling up to [`MAX_BACKOFF_MS`].
pub(super) fn backoff_ms(failures: u32) -> f64 {
    if failures <= 1 {
        return 0.0;
    }
    (250.0 * f64::from(1u32 << (failures - 2).min(10))).min(MAX_BACKOFF_MS)
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum State<J> {
    /// No worker and no restart planned.
    Idle,
    /// No worker; one starts at `due` if renders are waiting.
    Backoff { attempt: Attempt, due: f64 },
    /// `worker` was made and sent the module; it has until `due` to say it's ready.
    Starting { worker: Attempt, due: f64 },
    /// `worker` is up with nothing to render.
    Ready { worker: Attempt },
    /// `worker` renders `job` (sent as `attempt`) and has until `due` to answer.
    Busy { worker: Attempt, job: J, attempt: Attempt, due: f64 },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Event<J> {
    Enqueue { job: J, now: f64 },
    /// Making `worker` or sending it the module failed.
    SpawnFailed { worker: Attempt, now: f64 },
    /// `worker` compiled the module.
    Ready { worker: Attempt, now: f64 },
    /// `worker` couldn't compile the module.
    InitFailed { worker: Attempt, now: f64 },
    /// `worker` raised an error (`onerror`).
    Crashed { worker: Attempt, now: f64 },
    /// Sending render `attempt` to the worker failed.
    PostFailed { attempt: Attempt, now: f64 },
    /// The worker answered render `attempt` (`None` when it couldn't render it).
    Answer { attempt: Attempt, bytes: Option<Vec<u8>>, now: f64 },
    /// The timer armed as `attempt` came due.
    Due { attempt: Attempt, now: f64 },
}

/// Outcome reported by [`Effect::Finish`].
#[derive(Clone, Debug, PartialEq)]
pub(super) enum FinishOutcome {
    /// Worker returned raw `RM01` wire bytes.
    Bytes(Vec<u8>),
    /// Deterministic failure (invalid TeX, worker crash, init failure, or post failure).
    Failed,
    /// In-flight render exceeded [`DEADLINE_MS`]; worth retrying up to a bounded cap.
    TimedOut,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Effect<J> {
    /// Make `worker` and send it the module; on failure answer [`Event::SpawnFailed`].
    Spawn { worker: Attempt },
    /// Stop `worker` and drop its handlers.
    Kill { worker: Attempt },
    /// Send `job` to `worker` as render `attempt`; on failure answer [`Event::PostFailed`].
    Post { worker: Attempt, attempt: Attempt, job: J },
    /// Answer [`Event::Due`] with `attempt` once the clock reaches `due`.
    Timer { attempt: Attempt, due: f64 },
    /// The render of `job` is over.
    Finish { job: J, outcome: FinishOutcome },
}

#[derive(Clone, Debug)]
pub(super) struct Machine<J> {
    state: State<J>,
    queue: VecDeque<J>,
    seq: Seq,
    /// Crashes since a worker last came up.
    failures: u32,
}

impl<J> Default for Machine<J> {
    fn default() -> Self {
        Machine { state: State::Idle, queue: VecDeque::new(), seq: Seq::default(), failures: 0 }
    }
}

impl<J: Clone> Machine<J> {
    #[cfg(test)]
    pub(super) fn state(&self) -> &State<J> {
        &self.state
    }

    #[cfg(test)]
    pub(super) fn queue(&self) -> &VecDeque<J> {
        &self.queue
    }

    pub(super) fn full(&self) -> bool {
        self.queue.len() >= MAX_QUEUED
    }

    /// Resets the worker machine back to `Idle` without rewinding `seq` (so outstanding timers
    /// and worker messages from before the reset remain stale). Returns any live worker attempt
    /// to terminate and all in-flight/queued jobs in FIFO order.
    pub(super) fn reset(&mut self) -> (Option<Attempt>, Vec<J>) {
        let mut jobs = Vec::new();
        let worker = match std::mem::replace(&mut self.state, State::Idle) {
            State::Starting { worker, .. } | State::Ready { worker } => Some(worker),
            State::Busy { worker, job, .. } => {
                jobs.push(job);
                Some(worker)
            }
            State::Idle | State::Backoff { .. } => None,
        };
        jobs.extend(self.queue.drain(..));
        self.failures = 0;
        (worker, jobs)
    }

    pub(super) fn step(&mut self, event: Event<J>) -> Effects<Effect<J>> {
        let mut fx = Effects::none();
        match (std::mem::replace(&mut self.state, State::Idle), event) {
            (state, Event::Enqueue { job, now }) => {
                self.queue.push_back(job);
                self.state = state;
                match self.state {
                    State::Idle => self.spawn(now, &mut fx),
                    State::Ready { worker } => self.dispatch(worker, now, &mut fx),
                    _ => {}
                }
            }
            (State::Starting { worker, .. }, Event::Ready { worker: w, now }) if w == worker => {
                self.failures = 0;
                self.dispatch(worker, now, &mut fx);
            }
            (State::Starting { worker, .. }, Event::SpawnFailed { worker: w, now })
            | (State::Starting { worker, .. }, Event::InitFailed { worker: w, now })
            | (State::Starting { worker, .. }, Event::Crashed { worker: w, now })
                if w == worker =>
            {
                fx.push(Effect::Kill { worker });
                self.fail_queue(&mut fx);
                self.restart(now, &mut fx);
            }
            (State::Starting { worker, due }, Event::Due { attempt, now }) if attempt == worker => {
                if now < due {
                    self.state = State::Starting { worker, due };
                    fx.push(Effect::Timer { attempt, due });
                } else {
                    fx.push(Effect::Kill { worker });
                    self.fail_queue(&mut fx);
                    self.restart(now, &mut fx);
                }
            }
            (State::Ready { worker }, Event::Crashed { worker: w, now }) if w == worker => {
                fx.push(Effect::Kill { worker });
                self.restart(now, &mut fx);
            }
            (State::Busy { worker, job, attempt, .. }, Event::Answer { attempt: a, bytes, now }) if a == attempt => {
                let outcome = bytes.map_or(FinishOutcome::Failed, FinishOutcome::Bytes);
                fx.push(Effect::Finish { job, outcome });
                self.dispatch(worker, now, &mut fx);
            }
            (State::Busy { worker, job, attempt, due }, Event::Due { attempt: a, now }) if a == attempt => {
                if now < due {
                    self.state = State::Busy { worker, job, attempt, due };
                    fx.push(Effect::Timer { attempt, due });
                } else {
                    self.crash_busy(worker, job, FinishOutcome::TimedOut, now, &mut fx);
                }
            }
            (State::Busy { worker, job, .. }, Event::Crashed { worker: w, now }) if w == worker => {
                self.crash_busy(worker, job, FinishOutcome::Failed, now, &mut fx);
            }
            (State::Busy { worker, job, attempt, .. }, Event::PostFailed { attempt: a, now }) if a == attempt => {
                self.crash_busy(worker, job, FinishOutcome::Failed, now, &mut fx);
            }
            (State::Backoff { attempt, due }, Event::Due { attempt: a, now }) if a == attempt => {
                if now < due {
                    self.state = State::Backoff { attempt, due };
                    fx.push(Effect::Timer { attempt, due });
                } else if !self.queue.is_empty() {
                    self.spawn(now, &mut fx);
                }
            }
            // A worker, render or timer the state no longer holds: stale.
            (state, _) => self.state = state,
        }
        fx
    }

    fn spawn(&mut self, now: f64, fx: &mut Effects<Effect<J>>) {
        let worker = self.seq.next();
        let due = now + INIT_MS;
        self.state = State::Starting { worker, due };
        fx.push(Effect::Spawn { worker });
        fx.push(Effect::Timer { attempt: worker, due });
    }

    /// The next waiting render goes to `worker`, or it waits ready.
    fn dispatch(&mut self, worker: Attempt, now: f64, fx: &mut Effects<Effect<J>>) {
        let Some(job) = self.queue.pop_front() else {
            self.state = State::Ready { worker };
            return;
        };
        let attempt = self.seq.next();
        let due = now + DEADLINE_MS;
        fx.push(Effect::Post { worker, attempt, job: job.clone() });
        fx.push(Effect::Timer { attempt, due });
        self.state = State::Busy { worker, job, attempt, due };
    }

    fn crash_busy(&mut self, worker: Attempt, job: J, outcome: FinishOutcome, now: f64, fx: &mut Effects<Effect<J>>) {
        fx.push(Effect::Kill { worker });
        fx.push(Effect::Finish { job, outcome });
        self.restart(now, fx);
    }

    fn fail_queue(&mut self, fx: &mut Effects<Effect<J>>) {
        for job in self.queue.drain(..) {
            fx.push(Effect::Finish { job, outcome: FinishOutcome::Failed });
        }
    }

    /// After a crash: start again at once the first time, later after a growing wait.
    fn restart(&mut self, now: f64, fx: &mut Effects<Effect<J>>) {
        self.failures = self.failures.saturating_add(1);
        let wait = backoff_ms(self.failures);
        if wait > 0.0 {
            let (attempt, due) = (self.seq.next(), now + wait);
            self.state = State::Backoff { attempt, due };
            fx.push(Effect::Timer { attempt, due });
        } else if self.queue.is_empty() {
            self.state = State::Idle;
        } else {
            self.spawn(now, fx);
        }
    }
}

#[cfg(test)]
#[path = "worker_machine_tests.rs"]
mod tests;
