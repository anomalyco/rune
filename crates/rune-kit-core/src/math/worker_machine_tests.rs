use super::*;

#[derive(Clone, Debug, PartialEq)]
enum Out {
    Spawn,
    Post(u32),
    Finish(u32, bool),
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    Enqueue,
    Ready,
    InitErr,
    Answer,
    Error,
    Tick(f64),
    SpawnFails,
    PostFails,
}

const ALPHABET: [Ev; 9] =
    [Ev::Enqueue, Ev::Ready, Ev::InitErr, Ev::Answer, Ev::Error, Ev::Tick(300.0), Ev::Tick(10_000.0), Ev::SpawnFails, Ev::PostFails];

/// The web worker's logic before the state machine, transcribed: `ensure_worker`, `pump`,
/// `handle_message` and `handle_failure` over a model worker.
#[derive(Clone, Default)]
struct Dev {
    worker: bool,
    ready: bool,
    in_flight: Option<(u32, f64)>,
    queue: VecDeque<u32>,
    now: f64,
    spawn_fails: bool,
    post_fails: bool,
    out: Vec<Out>,
    // differs from dev: the init deadline, crashes in a row and the restart they wait for.
    init_due: Option<f64>,
    failures: u32,
    blocked_until: Option<f64>,
}

impl Dev {
    fn kill(&mut self) {
        self.worker = false;
        self.ready = false;
        self.init_due = None;
    }

    // differs from dev: every crash counts, and a second in a row waits before restarting.
    fn crashed(&mut self) {
        self.failures += 1;
        let wait = backoff_ms(self.failures);
        if wait > 0.0 {
            self.blocked_until = Some(self.now + wait);
        }
    }

    fn fail_queue(&mut self) {
        while let Some(job) = self.queue.pop_front() {
            self.out.push(Out::Finish(job, false));
        }
    }

    fn ensure_worker(&mut self) -> Option<bool> {
        if self.worker {
            return Some(true);
        }
        // differs from dev: no restart while backing off.
        if self.blocked_until.is_some() {
            return None;
        }
        self.out.push(Out::Spawn);
        if std::mem::take(&mut self.spawn_fails) {
            return Some(false);
        }
        self.worker = true;
        self.ready = false;
        // differs from dev: the init deadline.
        self.init_due = Some(self.now + INIT_MS);
        Some(true)
    }

    fn pump(&mut self) {
        if self.in_flight.is_some() || self.queue.is_empty() {
            return;
        }
        match self.ensure_worker() {
            None => return,
            Some(false) => {
                self.fail_queue();
                // differs from dev: a failed start counts as a crash.
                self.crashed();
                return;
            }
            Some(true) => {}
        }
        if !self.ready || self.in_flight.is_some() {
            return;
        }
        let job = self.queue.pop_front().unwrap();
        if std::mem::take(&mut self.post_fails) {
            self.kill();
            self.out.push(Out::Finish(job, false));
            // differs from dev: a failed post restarts the worker for the rest of the queue.
            self.crashed();
            self.pump();
            return;
        }
        self.out.push(Out::Post(job));
        self.in_flight = Some((job, self.now + DEADLINE_MS));
    }

    fn handle_failure(&mut self) {
        let starting = self.worker && !self.ready;
        self.kill();
        if let Some((job, _)) = self.in_flight.take() {
            self.out.push(Out::Finish(job, false));
        }
        // differs from dev: an error while starting fails the queue, as init_err does.
        if starting {
            self.fail_queue();
        }
        self.crashed();
        self.pump();
    }

    fn apply(&mut self, ev: Ev, job: u32) {
        match ev {
            Ev::Enqueue => {
                self.queue.push_back(job);
                self.pump();
            }
            Ev::Ready => {
                self.ready = true;
                // differs from dev: a worker that came up clears the crash count.
                self.init_due = None;
                self.failures = 0;
                self.pump();
            }
            Ev::InitErr => {
                self.kill();
                self.fail_queue();
                // differs from dev: counts as a crash.
                self.crashed();
            }
            Ev::Answer => {
                let (job, _) = self.in_flight.take().unwrap();
                self.out.push(Out::Finish(job, true));
                self.pump();
            }
            Ev::Error => self.handle_failure(),
            Ev::Tick(dt) => {
                self.now += dt;
                loop {
                    if self.in_flight.is_some_and(|(_, due)| due <= self.now) {
                        self.handle_failure();
                    } else if self.worker && !self.ready && self.init_due.is_some_and(|d| d <= self.now) {
                        // differs from dev: the init deadline.
                        self.kill();
                        self.fail_queue();
                        self.crashed();
                    } else if self.blocked_until.is_some_and(|t| t <= self.now) {
                        // differs from dev: a restart waits out its backoff.
                        self.blocked_until = None;
                        self.pump();
                    } else {
                        break;
                    }
                }
            }
            Ev::SpawnFails => self.spawn_fails = true,
            Ev::PostFails => self.post_fails = true,
        }
    }

    fn allows(&self, ev: Ev) -> bool {
        match ev {
            Ev::Ready | Ev::InitErr => self.worker && !self.ready,
            Ev::Answer => self.in_flight.is_some(),
            Ev::Error => self.worker,
            Ev::SpawnFails => !self.spawn_fails,
            Ev::PostFails => !self.post_fails,
            Ev::Enqueue | Ev::Tick(_) => true,
        }
    }
}

/// The machine with a model worker and clock around it, carrying its effects out.
#[derive(Clone, Default)]
struct Sim {
    m: Machine<u32>,
    now: f64,
    timers: Vec<(Attempt, f64)>,
    spawn_fails: bool,
    post_fails: bool,
    out: Vec<Out>,
}

impl Sim {
    fn feed(&mut self, first: Event<u32>) {
        let mut events = VecDeque::from([first]);
        while let Some(e) = events.pop_front() {
            for fx in self.m.step(e) {
                match fx {
                    Effect::Spawn { worker } => {
                        self.out.push(Out::Spawn);
                        if std::mem::take(&mut self.spawn_fails) {
                            events.push_back(Event::SpawnFailed { worker, now: self.now });
                        }
                    }
                    Effect::Kill { .. } => {}
                    Effect::Post { attempt, job, .. } => {
                        if std::mem::take(&mut self.post_fails) {
                            events.push_back(Event::PostFailed { attempt, now: self.now });
                        } else {
                            self.out.push(Out::Post(job));
                        }
                    }
                    Effect::Timer { attempt, due } => self.timers.push((attempt, due)),
                    Effect::Finish { job, outcome } => {
                        self.out.push(Out::Finish(job, matches!(outcome, FinishOutcome::Bytes(_))));
                    }
                }
            }
        }
    }

    fn worker(&self) -> Attempt {
        match self.m.state() {
            State::Starting { worker, .. } | State::Ready { worker } | State::Busy { worker, .. } => *worker,
            State::Idle | State::Backoff { .. } => Attempt(0),
        }
    }

    fn apply(&mut self, ev: Ev, job: u32) {
        let now = self.now;
        match ev {
            Ev::Enqueue => self.feed(Event::Enqueue { job, now }),
            Ev::Ready => self.feed(Event::Ready { worker: self.worker(), now }),
            Ev::InitErr => self.feed(Event::InitFailed { worker: self.worker(), now }),
            Ev::Answer => {
                let State::Busy { attempt, .. } = self.m.state() else { panic!("no render in flight") };
                self.feed(Event::Answer { attempt: *attempt, bytes: Some(Vec::new()), now });
            }
            Ev::Error => self.feed(Event::Crashed { worker: self.worker(), now }),
            Ev::Tick(dt) => {
                self.now += dt;
                while let Some(i) = self.timers.iter().position(|&(_, due)| due <= self.now) {
                    let (attempt, _) = self.timers.remove(i);
                    self.feed(Event::Due { attempt, now: self.now });
                }
            }
            Ev::SpawnFails => self.spawn_fails = true,
            Ev::PostFails => self.post_fails = true,
        }
    }

    fn matches(&self, dev: &Dev) -> Result<(), String> {
        let (worker, ready, job, backing_off) = match self.m.state() {
            State::Idle => (false, false, None, false),
            State::Backoff { .. } => (false, false, None, true),
            State::Starting { .. } => (true, false, None, false),
            State::Ready { .. } => (true, true, None, false),
            State::Busy { job, .. } => (true, true, Some(*job), false),
        };
        let want = (dev.worker, dev.ready, dev.in_flight.map(|(j, _)| j), dev.blocked_until.is_some());
        if (worker, ready, job, backing_off) != want {
            return Err(format!("state {:?} vs dev {want:?}", self.m.state()));
        }
        if *self.m.queue() != dev.queue {
            return Err(format!("queue {:?} vs dev {:?}", self.m.queue(), dev.queue));
        }
        if self.out != dev.out {
            return Err(format!("out {:?} vs dev {:?}", self.out, dev.out));
        }
        Ok(())
    }
}

fn walk(sim: &Sim, dev: &Dev, path: &mut Vec<Ev>, depth: usize, next_job: u32, visited: &mut usize) {
    if depth == 0 {
        return;
    }
    for ev in ALPHABET {
        if !dev.allows(ev) {
            continue;
        }
        let (mut s, mut d) = (sim.clone(), dev.clone());
        s.apply(ev, next_job);
        d.apply(ev, next_job);
        path.push(ev);
        *visited += 1;
        if let Err(e) = s.matches(&d) {
            panic!("after {path:?}: {e}");
        }
        let next = if matches!(ev, Ev::Enqueue) { next_job + 1 } else { next_job };
        walk(&s, &d, path, depth - 1, next, visited);
        path.pop();
    }
}

#[test]
fn every_event_sequence_up_to_six_matches_the_transcribed_dev_logic() {
    let mut visited = 0;
    walk(&Sim::default(), &Dev::default(), &mut Vec::new(), 6, 1, &mut visited);
    assert!(visited > 10_000, "walked {visited} sequences");
}

#[test]
fn restarts_back_off_from_the_second_crash_in_a_row_and_cap() {
    assert_eq!([1, 2, 3, 4, 7, 8, 40, u32::MAX].map(backoff_ms), [0.0, 250.0, 500.0, 1000.0, 8000.0, 8000.0, 8000.0, 8000.0]);
}

#[test]
fn a_worker_that_crashes_while_starting_is_restarted_ever_more_slowly_not_in_a_loop() {
    let mut sim = Sim::default();
    let mut spawned_at = Vec::new();
    for job in 1..=6 {
        sim.apply(Ev::Enqueue, job);
        // Wait out any backoff so the job starts a worker, which crashes before it's ready.
        while !matches!(sim.m.state(), State::Starting { .. }) {
            sim.apply(Ev::Tick(50.0), 0);
        }
        spawned_at.push(sim.now);
        sim.apply(Ev::Error, 0);
        assert!(!matches!(sim.m.state(), State::Starting { .. }), "a crash never respawns at once after the first");
    }
    let gaps: Vec<f64> = spawned_at.windows(2).map(|w| w[1] - w[0]).collect();
    assert_eq!(gaps, [0.0, 250.0, 500.0, 1000.0, 2000.0]);
    assert_eq!(sim.out.iter().filter(|o| matches!(o, Out::Finish(_, false))).count(), 6, "each crash fails what was waiting");
}

#[test]
fn a_worker_that_never_says_ready_fails_its_queue_at_the_init_deadline() {
    let mut sim = Sim::default();
    sim.apply(Ev::Enqueue, 1);
    sim.apply(Ev::Enqueue, 2);
    sim.apply(Ev::Tick(INIT_MS - 1.0), 0);
    assert!(matches!(sim.m.state(), State::Starting { .. }));
    assert_eq!(sim.out, [Out::Spawn]);
    sim.apply(Ev::Tick(1.0), 0);
    assert_eq!(sim.out, [Out::Spawn, Out::Finish(1, false), Out::Finish(2, false)]);
    assert_eq!(*sim.m.state(), State::Idle, "the first crash restarts at once when work arrives");
    sim.apply(Ev::Enqueue, 3);
    assert!(matches!(sim.m.state(), State::Starting { .. }));
}

#[test]
fn stale_answers_and_timers_change_nothing() {
    let mut sim = Sim::default();
    sim.apply(Ev::Enqueue, 1);
    let State::Starting { worker: first, .. } = *sim.m.state() else { panic!() };
    sim.apply(Ev::Ready, 0);
    let State::Busy { attempt, .. } = *sim.m.state() else { panic!() };
    sim.apply(Ev::Answer, 0);
    let before = sim.m.state().clone();
    for e in [
        Event::Answer { attempt, bytes: None, now: 0.0 },
        Event::Due { attempt, now: 1e9 },
        Event::Due { attempt: first, now: 1e9 },
        Event::Ready { worker: Attempt(99), now: 0.0 },
        Event::Crashed { worker: Attempt(99), now: 0.0 },
        Event::PostFailed { attempt, now: 0.0 },
    ] {
        assert!(sim.m.step(e).is_empty());
        assert_eq!(*sim.m.state(), before);
    }
}

#[test]
fn an_early_timer_rearms_for_the_time_left() {
    let mut m = Machine::<u32>::default();
    let fx: Vec<_> = m.step(Event::Enqueue { job: 1, now: 0.0 }).into_iter().collect();
    let Some(&Effect::Timer { attempt, due }) = fx.last() else { panic!("{fx:?}") };
    let again: Vec<_> = m.step(Event::Due { attempt, now: due - 10.0 }).into_iter().collect();
    assert_eq!(again, [Effect::Timer { attempt, due }]);
    assert!(matches!(m.state(), State::Starting { .. }));
}

#[test]
fn a_full_queue_refuses_more() {
    let mut m = Machine::<u32>::default();
    for job in 0..MAX_QUEUED as u32 {
        assert!(!m.full());
        let _ = m.step(Event::Enqueue { job, now: 0.0 });
    }
    assert!(m.full());
}

#[test]
fn reset_returns_live_worker_and_fifo_jobs_and_fences_prior_attempts() {
    let mut m = Machine::<u32>::default();
    assert_eq!(m.reset(), (None, Vec::new()));

    let _ = m.step(Event::Enqueue { job: 1, now: 0.0 });
    let _ = m.step(Event::Enqueue { job: 2, now: 0.0 });
    let _ = m.step(Event::Enqueue { job: 3, now: 0.0 });
    let State::Starting { worker: old_worker, .. } = *m.state() else { panic!() };
    let _ = m.step(Event::Ready { worker: old_worker, now: 1.0 });
    let State::Busy { worker, attempt: old_attempt, .. } = *m.state() else { panic!() };
    assert_eq!(worker, old_worker);

    let (killed, jobs) = m.reset();
    assert_eq!(killed, Some(old_worker));
    assert_eq!(jobs, [1, 2, 3]);
    assert_eq!(*m.state(), State::Idle);
    assert!(m.queue().is_empty());

    // Outstanding messages/timers from before reset are ignored.
    for stale in [
        Event::Answer { attempt: old_attempt, bytes: Some(Vec::new()), now: 2.0 },
        Event::Due { attempt: old_attempt, now: 1e9 },
        Event::Due { attempt: old_worker, now: 1e9 },
        Event::Crashed { worker: old_worker, now: 2.0 },
        Event::InitFailed { worker: old_worker, now: 2.0 },
    ] {
        assert!(m.step(stale).is_empty());
        assert_eq!(*m.state(), State::Idle);
    }

    // Subsequent spawn gets a strictly newer Attempt (seq never rewinds).
    let _ = m.step(Event::Enqueue { job: 4, now: 3.0 });
    let State::Starting { worker: new_worker, .. } = *m.state() else { panic!() };
    assert!(new_worker > old_attempt);
}

#[test]
fn render_deadline_emits_timed_out_while_null_answer_and_crash_emit_failed() {
    let mut m = Machine::<u32>::default();
    let _ = m.step(Event::Enqueue { job: 1, now: 0.0 });
    let State::Starting { worker, .. } = *m.state() else { panic!() };
    let _ = m.step(Event::Ready { worker, now: 1.0 });
    let State::Busy { attempt, due, .. } = *m.state() else { panic!() };

    // Busy render deadline emits FinishOutcome::TimedOut (distinct from deterministic Failed).
    let fx: Vec<_> = m.step(Event::Due { attempt, now: due }).into_iter().collect();
    assert!(
        fx.contains(&Effect::Finish { job: 1, outcome: FinishOutcome::TimedOut }),
        "expected TimedOut finish on Busy Due, got {fx:?}",
    );

    // Null Answer (invalid TeX) emits FinishOutcome::Failed.
    let _ = m.step(Event::Enqueue { job: 2, now: due + 1.0 });
    let State::Starting { worker: w2, .. } = *m.state() else { panic!() };
    let _ = m.step(Event::Ready { worker: w2, now: due + 2.0 });
    let State::Busy { attempt: a2, .. } = *m.state() else { panic!() };
    let fx: Vec<_> = m.step(Event::Answer { attempt: a2, bytes: None, now: due + 3.0 }).into_iter().collect();
    assert!(
        fx.contains(&Effect::Finish { job: 2, outcome: FinishOutcome::Failed }),
        "expected Failed finish on null Answer, got {fx:?}",
    );

    // Worker crash while busy emits FinishOutcome::Failed.
    let _ = m.step(Event::Enqueue { job: 3, now: due + 4.0 });
    let State::Busy { worker: w3, .. } = *m.state() else { panic!() };
    let fx: Vec<_> = m.step(Event::Crashed { worker: w3, now: due + 5.0 }).into_iter().collect();
    assert!(
        fx.contains(&Effect::Finish { job: 3, outcome: FinishOutcome::Failed }),
        "expected Failed finish on Crash, got {fx:?}",
    );
}
