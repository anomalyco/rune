//! Carrying out the recorder's effects: [`Shared`] steps the state machine, runs the work that
//! must happen with the control unlocked, and settles the app's waker.

use super::control::{self, Control, Effect, Event, FakeSession, Phase, Source};
use super::{FakeMicrophone, Level, MicPermission, Recording, Shared, backend, fake};
use crate::lock::lock;
use crate::video::headless_clock;
use rune_core::machine::Attempt;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

const DENIED: &str = "microphone access is denied: allow it in System Settings > Privacy & Security > Microphone";
const RESTRICTED: &str = "microphone access is restricted on this device";

fn granted(answer: MicPermission) -> Result<(), String> {
    match answer {
        MicPermission::Granted => Ok(()),
        MicPermission::Restricted => Err(RESTRICTED.into()),
        MicPermission::Denied | MicPermission::Undetermined => Err(DENIED.into()),
    }
}

impl Control {
    /// The clock elapsed time follows.
    fn now(&self) -> Option<f64> {
        if self.virtual_clock { headless_clock() } else { Some(super::wall_now()) }
    }
}

/// An effect that runs with the control unlocked, as it blocks, re-enters or does I/O.
enum Unlocked {
    Ask(Attempt),
    OpenFake { attempt: Attempt, mic: FakeMicrophone, path: PathBuf },
    StopDevice { attempt: Attempt, session: backend::Session },
    CancelDevice(backend::Session),
    RemoveFile(PathBuf),
}

impl Shared {
    /// The fake microphone a start would use: the recorder's own, or, headless, the thread's.
    pub(super) fn fake_mic(&self) -> Option<FakeMicrophone> {
        let own = lock(&self.opts).fake.clone();
        own.or_else(|| (!super::devices()).then(FakeMicrophone::installed))
    }

    fn resolve_fake_permission(&self) -> MicPermission {
        let mut opts = lock(&self.opts);
        match &mut opts.fake {
            Some(mic) => mic.resolve(),
            None => FakeMicrophone::request_installed(),
        }
    }

    /// Steps the machine with `event` and carries out what it asks, feeding the answers back
    /// in, until nothing is left. Returns what `stop` replies, if it was asked. Opening a
    /// device and its answer happen under one lock, so no other event lands between them.
    /// Call with no locks held; the caller settles.
    pub(super) fn apply(self: &Arc<Self>, event: Event) -> Option<Result<Recording, String>> {
        let mut events = VecDeque::from([event]);
        let mut reply = None;
        while !events.is_empty() {
            let mut unlocked = Vec::new();
            {
                let mut c = lock(&self.ctl);
                while let Some(event) = events.pop_front() {
                    let now = c.now();
                    for effect in c.step(event, now) {
                        match effect {
                            Effect::Silence => self.publish(Level::SILENT),
                            Effect::Publish(level) => self.publish(level),
                            Effect::Ask { attempt } => unlocked.push(Unlocked::Ask(attempt)),
                            Effect::Open { attempt } => match self.fake_mic() {
                                Some(mic) => unlocked.push(Unlocked::OpenFake { attempt, mic, path: c.path.clone() }),
                                None => {
                                    let opts = lock(&self.opts).clone();
                                    events.push_back(Event::DeviceOpened { attempt, opened: backend::start(self, attempt, &c.path, &opts) });
                                }
                            },
                            Effect::FollowHeadless => self.follow_headless(),
                            Effect::PauseDevice => c.device().into_iter().for_each(backend::pause),
                            Effect::ResumeDevice => c.device().into_iter().for_each(backend::resume),
                            Effect::StopDevice { attempt, session } => unlocked.push(Unlocked::StopDevice { attempt, session }),
                            Effect::CancelDevice(session) => unlocked.push(Unlocked::CancelDevice(session)),
                            Effect::RemoveFile(path) => unlocked.push(Unlocked::RemoveFile(path)),
                            Effect::Reply(result) => reply = Some(result),
                        }
                    }
                }
                self.faked.store(c.is_fake(), Ordering::Relaxed);
            }
            events.extend(unlocked.into_iter().filter_map(|job| self.run(job)));
        }
        reply
    }

    fn run(self: &Arc<Self>, job: Unlocked) -> Option<Event> {
        match job {
            Unlocked::Ask(attempt) => self.ask(attempt),
            Unlocked::OpenFake { attempt, mic, path } => {
                let opened = mic.open().and_then(|input| {
                    // The file exists from the start, as a device recording's does.
                    fake::write_wav(&path, &input, 0)?;
                    Ok(FakeSession::new(input, path, mic.unplug))
                });
                Some(Event::FakeOpened { attempt, opened })
            }
            Unlocked::StopDevice { attempt, session } => Some(Event::Stopped { attempt, result: backend::stop(session).map(Box::new) }),
            Unlocked::CancelDevice(session) => {
                backend::cancel(session);
                None
            }
            Unlocked::RemoveFile(path) => {
                std::fs::remove_file(path).ok();
                None
            }
        }
    }

    /// Microphone access for `attempt`: the answer now, or later from the system's prompt.
    fn ask(self: &Arc<Self>, attempt: Attempt) -> Option<Event> {
        let fake = self.fake_mic();
        if fake.is_none()
            && let Err(e) = backend::preflight()
        {
            return Some(Event::Permission { attempt, granted: Err(e) });
        }
        let answer = match (fake.as_ref().map_or_else(backend::permission, |mic| mic.permission), fake) {
            (MicPermission::Undetermined, Some(_)) => self.resolve_fake_permission(),
            (MicPermission::Undetermined, None) => {
                let weak = Arc::downgrade(self);
                backend::request_permission(Box::new(move |answer| {
                    let Some(shared) = weak.upgrade() else { return };
                    shared.apply(Event::Permission { attempt, granted: granted(answer) });
                    shared.settle();
                }));
                return None;
            }
            (answer, _) => answer,
        };
        Some(Event::Permission { attempt, granted: granted(answer) })
    }

    /// Follow this recorder on every headless frame of this thread, once.
    fn follow_headless(self: &Arc<Self>) {
        super::HEADLESS.with_borrow_mut(|h| {
            h.retain(|w| w.strong_count() > 0);
            if !h.iter().any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(self))) {
                h.push(Arc::downgrade(self));
            }
        });
    }

    /// The control, caught up to the clock.
    pub(super) fn lock_following(self: &Arc<Self>) -> std::sync::MutexGuard<'_, Control> {
        self.follow();
        lock(&self.ctl)
    }

    /// A recording catches up to the clock: elapsed, a fake's levels, and an unplugged input.
    pub(super) fn follow(self: &Arc<Self>) {
        self.apply(Event::Tick);
        self.settle();
    }

    fn publish(&self, level: Level) {
        self.level.store(super::pack(level), Ordering::Release);
        self.live.set(level.meter());
    }

    /// Tells the app's waker that the state changed. Call with no locks held.
    pub(super) fn settle(&self) {
        let generation = lock(&self.ctl).generation;
        self.waker.tell(generation);
    }

    // Reports from a device backend's thread.

    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            target_os = "windows",
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn began(self: &Arc<Self>, attempt: Attempt) {
        self.apply(Event::Began { attempt });
        self.settle();
    }

    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            target_os = "windows",
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn failed(self: &Arc<Self>, attempt: Attempt, error: String) {
        self.apply(Event::Failed { attempt, error });
        self.settle();
    }

    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            target_os = "windows",
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn interrupted(self: &Arc<Self>, attempt: Attempt, reason: String, duration: f64) {
        self.apply(Event::Interrupted { attempt, reason, duration });
        self.settle();
    }

    /// A level from the device, published unless the recording moved on.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            target_os = "windows",
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn metered(self: &Arc<Self>, attempt: Attempt, level: Level) {
        self.apply(Event::Metered { attempt, level });
    }
}

/// The last handle is gone: a recording in progress stops and keeps its file. This never
/// locks (it has the only reference), so it can't deadlock wherever the last handle drops.
impl Drop for Shared {
    fn drop(&mut self) {
        let c = self.ctl.get_mut().unwrap_or_else(PoisonError::into_inner);
        let now = c.now();
        let source = match std::mem::replace(&mut c.phase, Phase::Idle) {
            Phase::Recording { source, mut anchor, .. } => {
                control::advance(&mut c.elapsed, &mut anchor, now);
                source
            }
            Phase::Paused { source, .. } => source,
            Phase::Opening { session, .. } => Source::Device(session),
            _ => return,
        };
        match source {
            Source::Fake(fake) => {
                fake.write(c.elapsed).ok();
            }
            Source::Device(session) => backend::finish(session),
        }
    }
}
