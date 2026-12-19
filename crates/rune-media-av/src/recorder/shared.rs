//! Carrying out the recorder's effects: [`Shared`] steps the state machine, runs the work that
//! must happen with the control unlocked, and settles the app's waker.

use super::control::{
    self, Control, Effect, Event, FakeOutput, FakeSession, InterruptedDevice, Phase, Source,
    StopOutcome, StoppedDevice,
};
use super::{FakeMicrophone, Level, MicPermission, RecorderError, Recording, Shared, backend, fake};
use crate::lock::lock;
use crate::video::headless_clock;
use rune_core::machine::Attempt;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

const DENIED: &str = "microphone access is denied: allow it in System Settings > Privacy & Security > Microphone";
const RESTRICTED: &str = "microphone access is restricted on this device";

fn granted(answer: MicPermission) -> Result<(), RecorderError> {
    match answer {
        MicPermission::Granted => Ok(()),
        MicPermission::Restricted => Err(RecorderError::PermissionDenied(RESTRICTED.into())),
        MicPermission::Denied | MicPermission::Undetermined => Err(RecorderError::PermissionDenied(DENIED.into())),
    }
}

impl Control {
    /// The clock elapsed time follows.
    fn now(&self) -> Option<f64> {
        if self.virtual_clock { headless_clock() } else { Some(super::wall_now()) }
    }
}

pub(super) type StopCallback = Box<dyn FnOnce(Result<Recording, String>) + Send>;

/// Owns an in-flight asynchronous stop session (such as Web `MediaRecorder` waiting for its
/// final `dataavailable` + `onstop`) and any `stop_async` callbacks waiting on it. Keeping the
/// session here ensures `onstop` captures only a `Weak` reference (zero `Rc` cycle) and drops
/// the session cleanly if the last `Recorder` handle is dropped before `onstop` fires.
pub(super) struct PendingStop {
    attempt: Attempt,
    session: Option<backend::Session>,
    callbacks: Vec<StopCallback>,
}

/// An effect that runs with the control unlocked, as it blocks, re-enters or does I/O.
enum Unlocked {
    Ask(Attempt),
    OpenFake {
        attempt: Attempt,
        mic: FakeMicrophone,
        path: Option<PathBuf>,
        private_file: bool,
        max_duration: Option<Duration>,
    },
    StopDevice { attempt: Attempt, session: backend::Session },
    CancelDevice(backend::Session),
    RemoveFile(PathBuf),
}

impl Shared {
    /// The fake microphone a start would use: the recorder's own, or (when headless and
    /// `require_device` is `false`) the thread's installed fake microphone.
    pub(super) fn fake_mic(&self) -> Option<FakeMicrophone> {
        let (own, require_device) = {
            let opts = lock(&self.opts);
            (opts.fake.clone(), opts.require_device)
        };
        own.or_else(|| (!require_device && !super::devices()).then(FakeMicrophone::installed))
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
                            Effect::Silence => self.publish(Level::SILENT, Level::SILENT),
                            Effect::Publish { level, raw } => self.publish(level, raw),
                            Effect::Ask { attempt } => unlocked.push(Unlocked::Ask(attempt)),
                            Effect::Open { attempt } => match self.fake_mic() {
                                Some(mic) => {
                                    let (private_file, max_duration) = {
                                        let opts = lock(&self.opts);
                                        (opts.private_file, opts.max_duration)
                                    };
                                    unlocked.push(Unlocked::OpenFake {
                                        attempt,
                                        mic,
                                        path: c.path.clone(),
                                        private_file,
                                        max_duration,
                                    });
                                }
                                None => {
                                    let opts = lock(&self.opts).clone();
                                    events.push_back(Event::DeviceOpened {
                                        attempt,
                                        opened: backend::start(self, attempt, c.path.as_deref(), &opts).map_err(Box::new),
                                    });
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
            Unlocked::OpenFake { attempt, mic, path, private_file, max_duration } => {
                let opened = mic.open().and_then(|input| {
                    let max_frames = max_duration.map(|d| super::format::max_frames_for(d, input.rate));
                    let output = match path {
                        Some(file_path) if private_file => {
                            // Stage into a unique sibling file and defer atomic replacement of
                            // `file_path` until finalization so cancelling leaves it untouched.
                            let file = fake::stage_wav(&file_path)?;
                            FakeOutput::Staged { path: file_path, file }
                        }
                        Some(file_path) => {
                            // The file exists from the start, as a device recording's does.
                            fake::write_wav(&file_path, &input, 0, false)?;
                            FakeOutput::Direct(file_path)
                        }
                        None => FakeOutput::Memory,
                    };
                    Ok(FakeSession::new(input, output, max_frames, mic.unplug))
                });
                Some(Event::FakeOpened { attempt, opened: opened.map_err(Box::new) })
            }
            Unlocked::StopDevice { attempt, session } => match backend::stop(self, attempt, session) {
                StopOutcome::Ready(result) => Some(Event::Stopped {
                    attempt,
                    result: result.map(Box::new).map_err(Box::new),
                }),
                StopOutcome::Pending(session) => {
                    let orphan = {
                        let c = lock(&self.ctl);
                        if c.is_stopping(attempt) {
                            let mut pending = lock(&self.pending_stop);
                            match pending.as_mut() {
                                Some(p) if p.attempt == attempt => p.session.replace(session),
                                _ => pending
                                    .replace(PendingStop {
                                        attempt,
                                        session: Some(session),
                                        callbacks: Vec::new(),
                                    })
                                    .and_then(|old| old.session),
                            }
                        } else {
                            Some(session)
                        }
                    };
                    if let Some(session) = orphan {
                        backend::cancel(session);
                    }
                    None
                }
            },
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
            return Some(Event::Permission { attempt, granted: Err(Box::new(e)) });
        }
        let answer = match (fake.as_ref().map_or_else(backend::permission, |mic| mic.permission), fake) {
            (MicPermission::Undetermined, Some(_)) => self.resolve_fake_permission(),
            (MicPermission::Undetermined, None) => {
                let weak = Arc::downgrade(self);
                backend::request_permission(Box::new(move |answer| {
                    let Some(shared) = weak.upgrade() else { return };
                    shared.apply(Event::Permission { attempt, granted: granted(answer).map_err(Box::new) });
                    shared.settle();
                }));
                return None;
            }
            (answer, _) => answer,
        };
        Some(Event::Permission { attempt, granted: granted(answer).map_err(Box::new) })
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

    fn publish(&self, level: Level, raw: Level) {
        self.level.store(super::pack(level), Ordering::Release);
        self.raw_level.store(super::pack(raw), Ordering::Release);
        self.live.set(level.meter());
        self.live_raw.set(raw.meter());
    }

    /// Stops synchronously on blocking backends, or starts async finalization on web.
    pub(super) fn stop_sync(self: &Arc<Self>) -> Result<Recording, String> {
        if let Some(result) = self.apply(Event::Stop) {
            return result;
        }
        let c = lock(&self.ctl);
        if matches!(c.phase, Phase::Stopping { .. }) {
            Err(control::FINALIZING_ASYNC.into())
        } else if let Some(rec) = &c.last_recording
            && matches!(c.phase, Phase::Stopped)
        {
            Ok(rec.clone())
        } else {
            Err(control::NOT_RECORDING.into())
        }
    }

    /// Stops and invokes `callback` immediately when finalization is synchronous or once the
    /// backend reports [`stopped`](Self::stopped) asynchronously (web `MediaRecorder::onstop`).
    pub(super) fn stop_async(self: &Arc<Self>, callback: StopCallback) {
        if let Some(result) = self.apply(Event::Stop) {
            callback(result);
            return;
        }
        let immediate = {
            let c = lock(&self.ctl);
            match &c.phase {
                Phase::Stopping { attempt, .. } => {
                    let attempt = *attempt;
                    let mut pending = lock(&self.pending_stop);
                    match pending.as_mut() {
                        Some(p) if p.attempt == attempt => p.callbacks.push(callback),
                        _ => {
                            *pending = Some(PendingStop {
                                attempt,
                                session: None,
                                callbacks: vec![callback],
                            });
                        }
                    }
                    return;
                }
                Phase::Stopped => c
                    .last_recording
                    .clone()
                    .ok_or_else(|| control::NOT_RECORDING.to_owned()),
                Phase::Failed(e) => Err(e.to_string()),
                _ => Err(control::NOT_RECORDING.to_owned()),
            }
        };
        callback(immediate);
    }

    #[cfg(test)]
    pub(super) fn register_pending_callback_for_test(&self, attempt: Attempt, callback: StopCallback) {
        let mut pending = lock(&self.pending_stop);
        match pending.as_mut() {
            Some(p) if p.attempt == attempt => p.callbacks.push(callback),
            _ => {
                *pending = Some(PendingStop {
                    attempt,
                    session: None,
                    callbacks: vec![callback],
                });
            }
        }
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
            all(target_os = "windows", feature = "windows-media"),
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
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn failed(self: &Arc<Self>, attempt: Attempt, error: RecorderError) {
        self.apply(Event::Failed { attempt, error: Box::new(error) });
        self.settle();
    }

    #[cfg_attr(not(all(target_os = "macos", feature = "macos-media")), allow(dead_code))]
    pub(crate) fn interrupted(self: &Arc<Self>, attempt: Attempt, error: RecorderError, duration: f64) {
        self.interrupted_with_output(attempt, error, duration, None);
    }

    /// Reports an interruption along with any finalized in-memory bytes captured before the fault.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn interrupted_with_output(
        self: &Arc<Self>,
        attempt: Attempt,
        error: RecorderError,
        duration: f64,
        bytes: Option<Vec<u8>>,
    ) {
        self.apply(Event::Interrupted {
            attempt,
            info: Box::new(InterruptedDevice { error, duration, path: None, bytes }),
        });
        self.settle();
    }

    /// Reports an interruption whose backend produced a finalized path (such as a browser `blob:`
    /// URL assembled inside `MediaRecorder::onstop` after a track ended).
    #[cfg_attr(
        not(any(
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn interrupted_with_path(
        self: &Arc<Self>,
        attempt: Attempt,
        error: RecorderError,
        duration: f64,
        path: Option<PathBuf>,
    ) {
        self.apply(Event::Interrupted {
            attempt,
            info: Box::new(InterruptedDevice { error, duration, path, bytes: None }),
        });
        self.settle();
    }

    /// Reports stop finalization (used by Web `MediaRecorder` on `onstop` and by native backends
    /// when stopping automatically at `max_duration`).
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn stopped(self: &Arc<Self>, attempt: Attempt, result: Result<StoppedDevice, RecorderError>) {
        let reply = self.apply(Event::Stopped {
            attempt,
            result: result.map(Box::new).map_err(Box::new),
        });
        let pending = {
            let mut slot = lock(&self.pending_stop);
            if slot.as_ref().is_some_and(|p| p.attempt == attempt) {
                slot.take()
            } else {
                None
            }
        };
        self.settle();
        if let Some(pending) = pending {
            if let Some(reply) = reply {
                for cb in pending.callbacks {
                    cb(reply.clone());
                }
            }
            drop(pending.session);
        }
    }

    /// A level from the device, published unless the recording moved on.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
            test,
        )),
        allow(dead_code)
    )]
    pub(crate) fn metered(self: &Arc<Self>, attempt: Attempt, level: Level, raw: Level) {
        self.apply(Event::Metered { attempt, level, raw });
    }
}

/// The last handle is gone: a recording in progress stops and keeps its file. This never
/// locks (it has the only reference), so it can't deadlock wherever the last handle drops.
impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(pending) = self.pending_stop.get_mut().unwrap_or_else(PoisonError::into_inner).take()
            && let Some(session) = pending.session
        {
            backend::cancel(session);
        }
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
                if fake.is_file() {
                    fake.write(c.elapsed).ok();
                }
            }
            Source::Device(session) => backend::finish(session),
        }
    }
}
