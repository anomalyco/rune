//! The recorder's state machine. Each phase holds exactly what is valid in it (the device
//! session, the fake input and its clock anchor, what an interruption saved), and `step` turns
//! an event into the next phase and the effects for [`Shared`](super::Shared) to carry out.
//! An answer from the device or a permission prompt carries the [`Attempt`] that asked for it,
//! so one for an attempt the phase no longer holds changes nothing.

use super::container::OutputFile;
use super::fake::{self, Input};
use super::meter::{Level, Meter};
use super::{RecorderError, RecorderState, Recording, backend};
use rune_core::machine::{Attempt, Effects, Seq};
use std::path::PathBuf;

/// Destination for a [`FakeSession`]: in memory, written directly to a path created at start, or
/// staged in a private sibling file that only replaces `path` on finalization (and unlinks only
/// the sibling file on drop).
pub(super) enum FakeOutput {
    Memory,
    Direct(PathBuf),
    Staged { path: PathBuf, file: OutputFile },
}

/// A recording from a [`FakeMicrophone`](super::FakeMicrophone), boxed so [`Event`] and
/// [`Phase`] stay compact on the common `Tick` / `Metered` / `Pause` / `Resume` / `Stop` path.
pub(super) struct FakeSession(Box<FakeSessionInner>);

struct FakeSessionInner {
    input: Input,
    output: FakeOutput,
    max_frames: Option<u64>,
    meter: Meter,
    /// Samples folded into the meter.
    metered: u64,
    unplug: Option<f64>,
}

pub(super) enum Source {
    Device(backend::Session),
    Fake(FakeSession),
}

pub(super) enum Phase {
    Idle,
    /// Checking or asking for microphone access: nothing is open yet.
    Asking { attempt: Attempt },
    /// The device is opening its input.
    Opening { attempt: Attempt, session: backend::Session },
    Recording {
        attempt: Attempt,
        source: Source,
        /// (clock, elapsed) when recording last (re)started; set by the first clock reading.
        anchor: Option<(f64, f64)>,
    },
    Paused { attempt: Attempt, source: Source },
    /// `stop` is waiting for the device to finish its file. Reads as the phase it left.
    Stopping { attempt: Attempt, paused: bool },
    /// The input went away (or a write failed); `saved` is what it captured.
    Interrupted { attempt: Attempt, error: RecorderError, saved: Recording },
    Stopped,
    Failed(RecorderError),
}

pub(super) struct Control {
    pub phase: Phase,
    pub seq: Seq,
    /// Bumped whenever the public state changes, for the app's waker.
    pub generation: u64,
    /// Seconds recorded, pauses excluded: held while paused and after stopping.
    pub elapsed: f64,
    /// Elapsed follows the headless clock of the starting thread, not the wall clock.
    pub virtual_clock: bool,
    /// The file the current attempt writes, or `None` for in-memory recordings.
    pub path: Option<PathBuf>,
    /// The most recently finalized recording, cleared on the next start.
    pub last_recording: Option<Recording>,
    /// The attempt that last transitioned into `Stopped` or `Failed`, so a concurrent `stop()`
    /// racing with an automatic `max_duration` completion receives its finalized outcome.
    pub last_completed_attempt: Option<Attempt>,
}

/// Output reported by a device backend when it finishes recording.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct StoppedDevice {
    pub duration: f64,
    /// Optional override path (for example a browser `blob:` object URL).
    pub path: Option<PathBuf>,
    /// Encoded audio bytes when recording in memory.
    pub bytes: Option<Vec<u8>>,
}

/// Output reported by a device backend when recording is interrupted.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct InterruptedDevice {
    pub error: RecorderError,
    pub duration: f64,
    pub path: Option<PathBuf>,
    pub bytes: Option<Vec<u8>>,
}

/// Result of asking a device backend to stop.
pub(super) enum StopOutcome {
    /// Finalized immediately (blocking native backends and already-inactive web recorders).
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"),
        )),
        allow(dead_code)
    )]
    Ready(Result<StoppedDevice, RecorderError>),
    /// Finalizing asynchronously (web `MediaRecorder` awaiting its final `dataavailable` and
    /// `onstop` events); holding the session in `Shared` avoids any `Rc` cycle and tears it
    /// down cleanly if the recorder drops first.
    #[cfg_attr(
        not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")),
        allow(dead_code)
    )]
    Pending(backend::Session),
}

impl StoppedDevice {
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn from_duration(duration: f64) -> Self {
        Self { duration, path: None, bytes: None }
    }
}

pub(super) enum Event {
    Start { path: Option<PathBuf>, virtual_clock: bool },
    /// Microphone access for `attempt`: granted, or why not.
    Permission { attempt: Attempt, granted: Result<(), Box<RecorderError>> },
    FakeOpened { attempt: Attempt, opened: Result<FakeSession, Box<RecorderError>> },
    DeviceOpened { attempt: Attempt, opened: Result<backend::Session, Box<RecorderError>> },
    /// The device started capturing.
    Began { attempt: Attempt },
    /// The device couldn't open.
    Failed { attempt: Attempt, error: Box<RecorderError> },
    /// The device went away (or hit a write error) after saving partial audio.
    Interrupted { attempt: Attempt, info: Box<InterruptedDevice> },
    Metered { attempt: Attempt, level: Level, raw: Level },
    /// Catch up to the clock: elapsed time, and a fake input's levels, cap, and unplugging.
    Tick,
    Pause,
    Resume,
    Stop,
    /// The device finished after `Effect::StopDevice` or reaching `max_duration`.
    Stopped { attempt: Attempt, result: Result<Box<StoppedDevice>, Box<RecorderError>> },
    Cancel,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<FakeSession>() == 8);
    assert!(std::mem::size_of::<Event>() <= 48);
};

pub(super) enum Effect {
    /// Publish a silent level.
    Silence,
    Publish { level: Level, raw: Level },
    /// Check (or ask for) microphone access, then answer with `Event::Permission`.
    Ask { attempt: Attempt },
    /// Open the input: a fake one, answering with `Event::FakeOpened`, or the device,
    /// answering with `Event::DeviceOpened` before anything else steps.
    Open { attempt: Attempt },
    /// Catch this recorder up on every headless frame of the current thread.
    FollowHeadless,
    PauseDevice,
    ResumeDevice,
    /// Finish the device's file (blocking), answering with `Event::Stopped`.
    StopDevice { attempt: Attempt, session: backend::Session },
    /// Stop the device and delete its file.
    CancelDevice(backend::Session),
    RemoveFile(PathBuf),
    /// What `stop` returns.
    Reply(Result<Recording, String>),
}

/// Clock sums drift by a few ulps (60 steps of 1/60 s fall just short of 1 s): treat elapsed
/// time this close to a boundary as on it, so frame rate never moves a sample or an unplug.
const CLOCK_SLACK: f64 = 1e-9;

/// Whole samples recorded after `seconds` at `rate`.
pub(super) fn frames_at(seconds: f64, rate: u32) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 || rate == 0 {
        return 0;
    }
    ((seconds + CLOCK_SLACK) * rate as f64).floor().max(0.0) as u64
}

impl FakeSession {
    pub(super) fn new(
        input: Input,
        output: FakeOutput,
        max_frames: Option<u64>,
        unplug: Option<f64>,
    ) -> Self {
        Self(Box::new(FakeSessionInner {
            input,
            output,
            max_frames,
            meter: Meter::default(),
            metered: 0,
            unplug,
        }))
    }

    pub(super) fn is_file(&self) -> bool {
        !matches!(self.0.output, FakeOutput::Memory)
    }

    /// When the input goes away, if `elapsed` has reached it.
    fn unplugged(&self, elapsed: f64) -> Option<f64> {
        self.0.unplug.filter(|t| elapsed + CLOCK_SLACK >= *t)
    }

    /// Writes or encodes the first `frames` samples of the input.
    pub(super) fn write_frames(self, frames: u64) -> Result<Recording, RecorderError> {
        let inner = *self.0;
        let duration = frames as f64 / f64::from(inner.input.rate.max(1));
        match inner.output {
            FakeOutput::Direct(path) => {
                fake::write_wav(&path, &inner.input, frames, false)?;
                Ok(Recording { path, duration, bytes: None })
            }
            FakeOutput::Staged { path, file } => {
                fake::write_wav_file(&path, file, &inner.input, frames)?;
                Ok(Recording { path, duration, bytes: None })
            }
            FakeOutput::Memory => {
                let bytes = fake::write_wav_bytes(&inner.input, frames)?;
                Ok(Recording { path: PathBuf::new(), duration, bytes: Some(bytes) })
            }
        }
    }

    /// Writes or encodes the first `seconds` of the input, stopping at `unplug` or `max_frames`.
    pub(super) fn write(self, seconds: f64) -> Result<Recording, RecorderError> {
        let seconds = self.0.unplug.map_or(seconds, |t| seconds.min(t));
        let mut frames = frames_at(seconds, self.0.input.rate);
        if let Some(limit) = self.0.max_frames {
            frames = frames.min(limit);
        }
        self.write_frames(frames)
    }

    /// Folds the samples up to `elapsed` into the meter, in 10 ms blocks.
    fn meter_to(&mut self, elapsed: f64) -> Level {
        let inner = &mut *self.0;
        let rate = inner.input.rate;
        let target = frames_at(elapsed, rate);
        let block = (rate / 100).max(1) as u64;
        // Only the last few seconds still show in the meter, keeping the loop O(1) bounded.
        inner.metered = inner.metered.max(target.saturating_sub(10 * rate as u64) / block * block);
        while target.saturating_sub(inner.metered) >= block {
            let input = &inner.input;
            inner.meter.push_samples((inner.metered..inner.metered + block).map(|i| input.sample(i)), rate);
            inner.metered += block;
        }
        inner.meter.level()
    }
}

/// Elapsed follows the clock from `anchor`. A clock behind the anchor (a new runtime on this
/// thread) restarts from here.
pub(super) fn advance(elapsed: &mut f64, anchor: &mut Option<(f64, f64)>, now: Option<f64>) {
    let Some(now) = now.filter(|n| n.is_finite()) else { return };
    match *anchor {
        Some((clock, at)) if clock.is_finite() && at.is_finite() && clock <= now => {
            let next = at + (now - clock);
            if next.is_finite() {
                *elapsed = next;
            }
        }
        _ if elapsed.is_finite() => *anchor = Some((now, *elapsed)),
        _ => {}
    }
}

pub(super) const NOT_RECORDING: &str = "not recording";
pub(super) const FINALIZING_ASYNC: &str =
    "recording is finalizing asynchronously; wait for RecorderState::Stopped and read recording() or use stop_async";

impl Control {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        Self {
            phase: Phase::Idle,
            seq: Seq::default(),
            generation: 0,
            elapsed: 0.0,
            virtual_clock: false,
            path,
            last_recording: None,
            last_completed_attempt: None,
        }
    }

    pub(super) fn is_stopping(&self, attempt: Attempt) -> bool {
        matches!(self.phase, Phase::Stopping { attempt: a, .. } if a == attempt)
    }

    pub(super) fn status(&self) -> RecorderState {
        match &self.phase {
            Phase::Idle => RecorderState::Idle,
            Phase::Asking { .. } | Phase::Opening { .. } => RecorderState::Starting,
            Phase::Recording { .. } | Phase::Stopping { paused: false, .. } => RecorderState::Recording,
            Phase::Paused { .. } | Phase::Stopping { paused: true, .. } => RecorderState::Paused,
            Phase::Interrupted { error, .. } => RecorderState::Interrupted(error.to_string()),
            Phase::Stopped => RecorderState::Stopped,
            Phase::Failed(e) => RecorderState::Failed(e.to_string()),
        }
    }

    /// Cloned typed error while failed or interrupted.
    ///
    /// Returns an owned `RecorderError` because `Control` is accessed through a `MutexGuard` in
    /// `Shared`; `Recorder::error` cannot return a reference that outlives the lock.
    pub(super) fn error(&self) -> Option<RecorderError> {
        match &self.phase {
            Phase::Failed(e) | Phase::Interrupted { error: e, .. } => Some(e.clone()),
            _ => None,
        }
    }

    /// Recording or paused from a fake microphone.
    pub(super) fn is_fake(&self) -> bool {
        matches!(&self.phase, Phase::Recording { source: Source::Fake(_), .. } | Phase::Paused { source: Source::Fake(_), .. })
    }

    /// The device recording or paused now.
    pub(super) fn device(&self) -> Option<&backend::Session> {
        match &self.phase {
            Phase::Recording { source: Source::Device(s), .. } | Phase::Paused { source: Source::Device(s), .. } => Some(s),
            _ => None,
        }
    }

    /// A new runtime on this thread starts its clock at 0: a recording goes on from there.
    pub(super) fn restart_clock(&mut self) {
        if let Phase::Recording { anchor: anchor @ Some(_), .. } = &mut self.phase {
            *anchor = self.elapsed.is_finite().then_some((0.0, self.elapsed));
        }
    }

    /// One transition, at clock reading `now` (`None` when this thread's headless clock isn't
    /// running).
    pub(super) fn step(&mut self, event: Event, now: Option<f64>) -> Effects<Effect> {
        let before = self.status();
        let effects = self.transition(event, now);
        if self.status() != before {
            self.generation += 1;
        }
        effects
    }

    fn transition(&mut self, event: Event, now: Option<f64>) -> Effects<Effect> {
        use Effect::*;
        let now = now.filter(|n| n.is_finite());
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        let (phase, effects) = match (phase, event) {
            (
                phase @ (Phase::Asking { .. } | Phase::Opening { .. } | Phase::Recording { .. } | Phase::Paused { .. } | Phase::Stopping { .. }),
                Event::Start { .. },
            ) => (phase, Effects::none()),
            (_, Event::Start { path, virtual_clock }) => {
                let attempt = self.seq.next();
                self.elapsed = 0.0;
                self.path = path;
                self.virtual_clock = virtual_clock;
                self.last_recording = None;
                self.last_completed_attempt = None;
                (Phase::Asking { attempt }, Effects::two(Silence, Ask { attempt }))
            }

            (Phase::Asking { attempt }, Event::Permission { attempt: a, granted }) if a == attempt => match granted {
                Ok(()) => (Phase::Asking { attempt }, Effects::one(Open { attempt })),
                Err(e) => (Phase::Failed(*e), Effects::none()),
            },
            (Phase::Asking { attempt }, Event::FakeOpened { attempt: a, opened }) if a == attempt => match opened {
                Ok(fake) if fake.0.max_frames == Some(0) => {
                    let phase = match fake.write_frames(0) {
                        Ok(rec) => {
                            self.last_recording = Some(rec);
                            self.last_completed_attempt = Some(attempt);
                            Phase::Stopped
                        }
                        Err(e) => {
                            self.last_completed_attempt = Some(attempt);
                            Phase::Failed(e)
                        }
                    };
                    (phase, Effects::one(Silence))
                }
                Ok(fake) => {
                    let anchor = now.map(|now| (now, 0.0));
                    let effects = if self.virtual_clock { Effects::one(FollowHeadless) } else { Effects::none() };
                    (Phase::Recording { attempt, source: Source::Fake(fake), anchor }, effects)
                }
                Err(e) => (Phase::Failed(*e), Effects::none()),
            },
            (Phase::Asking { attempt }, Event::DeviceOpened { attempt: a, opened }) if a == attempt => match opened {
                Ok(session) => (Phase::Opening { attempt, session }, Effects::none()),
                Err(e) => (Phase::Failed(*e), Effects::none()),
            },
            // An input opened for an attempt that's gone records for nobody.
            (phase, Event::DeviceOpened { opened: Ok(session), .. }) => (phase, Effects::one(CancelDevice(session))),
            (Phase::Opening { attempt, session }, Event::Began { attempt: a }) if a == attempt => {
                (Phase::Recording { attempt, source: Source::Device(session), anchor: now.map(|now| (now, 0.0)) }, Effects::none())
            }
            (Phase::Asking { attempt } | Phase::Opening { attempt, .. }, Event::Failed { attempt: a, error }) if a == attempt => {
                (Phase::Failed(*error), Effects::none())
            }

            (Phase::Recording { attempt, source, mut anchor }, Event::Interrupted { attempt: a, info }) if a == attempt => {
                advance(&mut self.elapsed, &mut anchor, now);
                drop(source);
                let info = *info;
                let path = info.path.unwrap_or_else(|| self.path.clone().unwrap_or_default());
                let saved = Recording { path, duration: info.duration, bytes: info.bytes };
                (Phase::Interrupted { attempt, error: info.error, saved }, Effects::one(Silence))
            }
            (Phase::Paused { attempt, .. } | Phase::Stopping { attempt, .. }, Event::Interrupted { attempt: a, info }) if a == attempt => {
                let info = *info;
                let path = info.path.unwrap_or_else(|| self.path.clone().unwrap_or_default());
                let saved = Recording { path, duration: info.duration, bytes: info.bytes };
                (Phase::Interrupted { attempt, error: info.error, saved }, Effects::one(Silence))
            }
            (phase @ Phase::Recording { attempt, source: Source::Device(_), .. }, Event::Metered { attempt: a, level, raw }) if a == attempt => {
                (phase, Effects::one(Publish { level, raw }))
            }

            (Phase::Recording { attempt, source, mut anchor }, Event::Tick) => {
                advance(&mut self.elapsed, &mut anchor, now);
                self.catch_up(attempt, source, anchor)
            }
            (Phase::Recording { attempt, source, mut anchor }, Event::Pause) => {
                advance(&mut self.elapsed, &mut anchor, now);
                match self.catch_up(attempt, source, anchor) {
                    (Phase::Recording { attempt, source, .. }, mut effects) => {
                        effects.push(Silence);
                        if matches!(source, Source::Device(_)) {
                            effects.push(PauseDevice);
                        }
                        (Phase::Paused { attempt, source }, effects)
                    }
                    other => other,
                }
            }
            (Phase::Paused { attempt, source }, Event::Resume) => {
                let effects = if matches!(source, Source::Device(_)) { Effects::one(ResumeDevice) } else { Effects::none() };
                let anchor = now.filter(|_| self.elapsed.is_finite()).map(|now| (now, self.elapsed));
                (Phase::Recording { attempt, source, anchor }, effects)
            }

            (Phase::Recording { attempt, source, mut anchor }, Event::Stop) => {
                advance(&mut self.elapsed, &mut anchor, now);
                let (phase, mut effects) = self.catch_up(attempt, source, anchor);
                if matches!(phase, Phase::Stopped)
                    && let Some(rec) = self.last_recording.clone()
                {
                    effects.push(Reply(Ok(rec)));
                    (phase, effects)
                } else {
                    let (phase, more) = self.stop(phase);
                    effects.extend(more);
                    (phase, effects)
                }
            }
            (phase, Event::Stop) => self.stop(phase),

            (Phase::Stopping { attempt, .. }, Event::Stopped { attempt: a, result }) if a == attempt => {
                self.finish_stopped(attempt, result, false)
            }
            (Phase::Recording { attempt, source, .. } | Phase::Paused { attempt, source }, Event::Stopped { attempt: a, result }) if a == attempt => {
                drop(source);
                self.finish_stopped(attempt, result, true)
            }
            // The device went away while it finished: what it saved is the recording.
            (Phase::Interrupted { attempt, saved, .. }, Event::Stopped { attempt: a, .. }) if a == attempt => {
                self.last_completed_attempt = Some(attempt);
                self.last_recording = Some(saved.clone());
                (Phase::Stopped, Effects::two(Silence, Reply(Ok(saved))))
            }
            // A concurrent `stop()` finished sending after the worker already completed via `max_duration`.
            (Phase::Stopped, Event::Stopped { attempt: a, .. }) if self.last_completed_attempt == Some(a) => {
                let effects = match self.last_recording.clone() {
                    Some(rec) => Effects::one(Reply(Ok(rec))),
                    None => Effects::none(),
                };
                (Phase::Stopped, effects)
            }
            (Phase::Failed(e), Event::Stopped { attempt: a, .. }) if self.last_completed_attempt == Some(a) => {
                let msg = e.to_string();
                (Phase::Failed(e), Effects::one(Reply(Err(msg))))
            }

            (Phase::Asking { .. }, Event::Cancel) => (Phase::Idle, Effects::one(Silence)),
            (Phase::Opening { session, .. }, Event::Cancel)
            | (Phase::Recording { source: Source::Device(session), .. } | Phase::Paused { source: Source::Device(session), .. }, Event::Cancel) => {
                (Phase::Idle, Effects::two(Silence, CancelDevice(session)))
            }
            (Phase::Recording { source: Source::Fake(fake), .. } | Phase::Paused { source: Source::Fake(fake), .. }, Event::Cancel) => {
                let effects = match fake.0.output {
                    FakeOutput::Direct(path) => Effects::two(Silence, RemoveFile(path)),
                    // Dropping `FakeOutput::Staged` closes and unlinks only the temporary sibling
                    // file, leaving any pre-existing file at `path` untouched.
                    FakeOutput::Staged { .. } | FakeOutput::Memory => Effects::one(Silence),
                };
                (Phase::Idle, effects)
            }
            (Phase::Interrupted { saved, .. }, Event::Cancel) => {
                let effects = if saved.bytes.is_none() && !saved.path.as_os_str().is_empty() {
                    Effects::two(Silence, RemoveFile(saved.path))
                } else {
                    Effects::one(Silence)
                };
                (Phase::Idle, effects)
            }

            (phase, _) => (phase, Effects::none()),
        };
        self.phase = phase;
        effects
    }

    /// `stop` from `phase`, already caught up to the clock.
    fn stop(&mut self, phase: Phase) -> (Phase, Effects<Effect>) {
        use Effect::*;
        let (attempt, source, paused) = match phase {
            Phase::Recording { attempt, source, .. } => (attempt, source, false),
            Phase::Paused { attempt, source } => (attempt, source, true),
            Phase::Interrupted { saved, .. } => {
                self.last_recording = Some(saved.clone());
                return (Phase::Stopped, Effects::one(Reply(Ok(saved))));
            }
            Phase::Asking { .. } => return (Phase::Idle, Effects::one(Reply(Err(STOPPED_EARLY.into())))),
            Phase::Opening { session, .. } => return (Phase::Idle, Effects::two(CancelDevice(session), Reply(Err(STOPPED_EARLY.into())))),
            Phase::Failed(e) => {
                let msg = e.to_string();
                return (Phase::Failed(e), Effects::one(Reply(Err(msg))));
            }
            phase @ (Phase::Idle | Phase::Stopped | Phase::Stopping { .. }) => return (phase, Effects::one(Reply(Err(NOT_RECORDING.into())))),
        };
        match source {
            Source::Fake(fake) => match fake.write(self.elapsed) {
                Ok(rec) => {
                    self.last_recording = Some(rec.clone());
                    self.last_completed_attempt = Some(attempt);
                    (Phase::Stopped, Effects::two(Silence, Reply(Ok(rec))))
                }
                Err(e) => {
                    self.last_completed_attempt = Some(attempt);
                    let msg = e.to_string();
                    (Phase::Failed(e), Effects::two(Silence, Reply(Err(msg))))
                }
            },
            Source::Device(session) => (Phase::Stopping { attempt, paused }, Effects::one(StopDevice { attempt, session })),
        }
    }

    fn finish_stopped(
        &mut self,
        attempt: Attempt,
        result: Result<Box<StoppedDevice>, Box<RecorderError>>,
        update_elapsed: bool,
    ) -> (Phase, Effects<Effect>) {
        self.last_completed_attempt = Some(attempt);
        match result {
            Ok(stopped) => {
                let stopped = *stopped;
                if update_elapsed {
                    self.elapsed = stopped.duration;
                }
                let rec = Recording {
                    path: stopped.path.unwrap_or_else(|| self.path.clone().unwrap_or_default()),
                    duration: stopped.duration,
                    bytes: stopped.bytes,
                };
                self.last_recording = Some(rec.clone());
                (Phase::Stopped, Effects::two(Effect::Silence, Effect::Reply(Ok(rec))))
            }
            Err(err) => {
                let err = *err;
                let msg = err.to_string();
                (Phase::Failed(err), Effects::two(Effect::Silence, Effect::Reply(Err(msg))))
            }
        }
    }

    /// A recording caught up to `self.elapsed`: a fake input meters its samples, stops cleanly
    /// at its exact `max_frames` limit, or goes away once it reaches its unplug time.
    fn catch_up(&mut self, attempt: Attempt, source: Source, anchor: Option<(f64, f64)>) -> (Phase, Effects<Effect>) {
        let mut fake = match source {
            Source::Fake(fake) => fake,
            Source::Device(session) => return (Phase::Recording { attempt, source: Source::Device(session), anchor }, Effects::none()),
        };
        let rate = fake.0.input.rate;
        let unplug = fake.unplugged(self.elapsed);
        let limit = fake.0.max_frames.filter(|&cap| frames_at(self.elapsed, rate) >= cap);
        let unplug_first = match (unplug, limit) {
            (Some(t), Some(cap)) => frames_at(t, rate) < cap,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if unplug_first && let Some(unplug) = unplug {
            self.elapsed = unplug;
            let phase = match fake.write(unplug) {
                Ok(saved) => Phase::Interrupted {
                    attempt,
                    error: RecorderError::DeviceLost("the microphone went away".into()),
                    saved,
                },
                Err(e) => Phase::Failed(e),
            };
            return (phase, Effects::one(Effect::Silence));
        }
        if let Some(cap) = limit {
            self.elapsed = cap as f64 / f64::from(rate.max(1));
            let phase = match fake.write_frames(cap) {
                Ok(rec) => {
                    self.last_recording = Some(rec);
                    self.last_completed_attempt = Some(attempt);
                    Phase::Stopped
                }
                Err(e) => {
                    self.last_completed_attempt = Some(attempt);
                    Phase::Failed(e)
                }
            };
            return (phase, Effects::one(Effect::Silence));
        }
        let level = fake.meter_to(self.elapsed);
        let raw = fake.0.meter.raw_level();
        (Phase::Recording { attempt, source: Source::Fake(fake), anchor }, Effects::one(Effect::Publish { level, raw }))
    }
}

const STOPPED_EARLY: &str = "stopped before recording started";

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
