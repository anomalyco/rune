//! Shared PCM capture-and-encode recorder driver for desktop backends (Windows WASAPI and Linux
//! PipeWire/PulseAudio/ALSA). Runs on a dedicated `"rune-recorder"` worker thread, metering
//! incoming PCM with [`Meter`], supporting pause/resume/cancel/device-loss, and finalizing the
//! output container cleanly on `stop` or last-handle `Drop`.

use super::container::AudioSink;
use super::control::StoppedDevice;
use super::meter::Meter;
use super::{Recorder, RecorderError, Shared};
#[cfg(test)]
use crate::audio::AudioInputError;
use crate::audio::{AudioInputState, AudioInputStream};
use crate::lock::lock;
use rune_core::machine::Attempt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::Duration;

/// `stop` and `cancel` give up waiting on the recorder worker thread after this long.
const REPLY_PATIENCE: Duration = Duration::from_secs(5);
/// Scratch buffer length in interleaved `f32` samples per ring read.
const DRAIN_SCRATCH_SAMPLES: usize = 4_096;

rune_core::tls::thread_local! {
    static ON_RECORDER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Wakeup gate shared by [`Session`] (commands and channel close) and the paused `DeviceLost`
/// waker so the worker blocks without polling while paused. Producers update their observable
/// state before calling [`Self::notify`], and [`recv_paused`] checks both sources while holding
/// `gate` before waiting on `cv`, preventing lost wakeups.
struct PauseGate {
    gate: Mutex<u64>,
    cv: Condvar,
}

impl PauseGate {
    const fn new() -> Self {
        Self { gate: Mutex::new(0), cv: Condvar::new() }
    }

    fn notify(&self) {
        let mut epoch = lock(&self.gate);
        *epoch = epoch.wrapping_add(1);
        self.cv.notify_all();
    }
}

pub(crate) struct Session {
    commands: Option<Sender<Command>>,
    wake: Option<Arc<PauseGate>>,
}

impl Session {
    fn send(&self, command: Command) -> bool {
        let sent = self.commands.as_ref().is_some_and(|tx| tx.send(command).is_ok());
        if sent {
            self.notify();
        }
        sent
    }

    fn notify(&self) {
        if let Some(gate) = &self.wake {
            gate.notify();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Drop `Sender` before notifying so `recv_paused` observes `Disconnected`.
        drop(self.commands.take());
        self.notify();
    }
}

pub(super) enum Command {
    Pause,
    Resume,
    Stop(Sender<Result<StoppedDevice, RecorderError>>),
    Cancel(Sender<()>),
    #[cfg(test)]
    Sync(Sender<()>),
}

/// Maps an [`AudioInputError`] to a lowercase message matching [`RecorderState`](super::RecorderState)
/// conventions.
#[cfg(test)]
pub(super) fn map_input_error(err: AudioInputError, device_id: Option<&str>) -> String {
    RecorderError::from_input(err, device_id).to_string()
}

/// Spawns the `"rune-recorder"` thread, runs `open` on that thread to acquire the live capture
/// stream and output sink, and drives recording until stopped, cancelled, interrupted, capped at
/// `max_duration`, or dropped.
pub(super) fn start_with<F>(
    shared: &Arc<Shared>,
    attempt: Attempt,
    path: Option<PathBuf>,
    max_duration: Option<Duration>,
    open: F,
) -> Result<Session, RecorderError>
where
    F: FnOnce() -> Result<(AudioInputStream, Box<dyn AudioSink>), RecorderError> + Send + 'static,
{
    let (commands, rx) = mpsc::channel();
    let gate = Arc::new(PauseGate::new());
    let worker_gate = Arc::clone(&gate);
    let weak = Arc::downgrade(shared);
    std::thread::Builder::new()
        .name("rune-recorder".into())
        .spawn(move || run(weak, attempt, path, max_duration, open, rx, worker_gate))
        .map_err(|e| RecorderError::Backend(format!("couldn't start the recorder thread: {e}")))?;
    Ok(Session { commands: Some(commands), wake: Some(gate) })
}

pub(super) fn pause(session: &Session) {
    session.send(Command::Pause);
}

pub(super) fn resume(session: &Session) {
    session.send(Command::Resume);
}

pub(super) fn stop(session: Session) -> Result<StoppedDevice, RecorderError> {
    let (reply, done) = mpsc::channel();
    if !session.send(Command::Stop(reply)) {
        return Err(RecorderError::Backend("the recording already ended".to_string()));
    }
    done.recv_timeout(REPLY_PATIENCE)
        .unwrap_or_else(|_| Err(RecorderError::Backend("the recorder didn't stop".into())))
}

/// Stops and finalizes when the last handle drops, without deadlocking if dropped from inside
/// the recorder thread itself.
pub(super) fn finish(session: Session) {
    if !ON_RECORDER_THREAD.try_with(|on| on.get()).unwrap_or(true) {
        stop(session).ok();
    }
}

pub(super) fn cancel(session: Session) {
    let (reply, done) = mpsc::channel();
    if session.send(Command::Cancel(reply)) {
        done.recv_timeout(REPLY_PATIENCE).ok();
    }
}

#[cfg(test)]
pub(super) fn mark_recorder_thread() {
    ON_RECORDER_THREAD.set(true);
}

#[cfg(test)]
pub(super) fn sync(session: &Session) {
    let (reply, done) = mpsc::channel();
    if session.send(Command::Sync(reply)) {
        done.recv_timeout(REPLY_PATIENCE).ok();
    }
}

#[cfg(test)]
pub(super) fn idle_session() -> (Session, Receiver<Command>) {
    let (commands, rx) = mpsc::channel();
    (Session { commands: Some(commands), wake: None }, rx)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainStatus {
    Continue,
    ReachedLimit,
}

fn drain_stream(
    stream: &AudioInputStream,
    sink: &mut dyn AudioSink,
    meter: &mut Meter,
    scratch: &mut [f32],
    paused: bool,
    recorded_frames: &mut u64,
    max_frames: Option<u64>,
) -> Result<DrainStatus, RecorderError> {
    let channels = usize::from(stream.channels().max(1));
    let effective_rate = stream.sample_rate().saturating_mul(u32::from(stream.channels().max(1))).max(1);
    loop {
        if !paused && let Some(limit) = max_frames && *recorded_frames >= limit {
            return Ok(DrainStatus::ReachedLimit);
        }
        let count = stream.try_read_samples(scratch);
        if count == 0 {
            return Ok(DrainStatus::Continue);
        }
        if !paused {
            let mut frames = (count / channels) as u64;
            let mut hit_limit = false;
            if let Some(limit) = max_frames {
                let remaining = limit.saturating_sub(*recorded_frames);
                if frames >= remaining {
                    frames = remaining;
                    hit_limit = true;
                }
            }
            if frames > 0 {
                let aligned = (frames as usize) * channels;
                let slice = &scratch[..aligned];
                meter.push_samples(slice.iter().copied(), effective_rate);
                sink.write_pcm(slice)?;
                *recorded_frames += frames;
            }
            if hit_limit {
                return Ok(DrainStatus::ReachedLimit);
            }
        }
    }
}

/// Installs a `DeviceLost`-only waker on `stream` strictly while paused and restores a no-op
/// waker on resume or drop (after stopping `stream`) so the waker never holds a reference cycle
/// back to `stream` past [`run`].
struct PauseWaker<'a> {
    stream: &'a AudioInputStream,
    gate: &'a Arc<PauseGate>,
    wake: Option<rune_core::Waker>,
    noop: Option<rune_core::Waker>,
    armed: bool,
}

impl PauseWaker<'_> {
    fn arm(&mut self) {
        if self.armed {
            return;
        }
        if self.noop.is_none() {
            self.noop = Some(Arc::new(|| {}));
        }
        let wake = self.wake.get_or_insert_with(|| {
            let gate = Arc::clone(self.gate);
            let stream = self.stream.clone();
            Arc::new(move || {
                if matches!(stream.state(), AudioInputState::DeviceLost(_)) {
                    gate.notify();
                }
            })
        });
        self.stream.set_waker(Arc::clone(wake));
        self.armed = true;
    }

    fn disarm(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(noop) = &self.noop {
            self.stream.set_waker(Arc::clone(noop));
        }
        self.armed = false;
    }
}

impl Drop for PauseWaker<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.stream.stop();
            self.disarm();
        }
    }
}

fn recv_paused(
    commands: &Receiver<Command>,
    stream: &AudioInputStream,
    gate: &PauseGate,
) -> Result<Command, RecvTimeoutError> {
    let mut epoch = lock(&gate.gate);
    loop {
        match commands.try_recv() {
            Ok(cmd) => return Ok(cmd),
            Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
            Err(TryRecvError::Empty) => {}
        }
        if matches!(stream.state(), AudioInputState::DeviceLost(_)) {
            return Err(RecvTimeoutError::Timeout);
        }
        epoch = gate.cv.wait(epoch).unwrap_or_else(PoisonError::into_inner);
    }
}

fn wait_timeout(recorded_frames: u64, max_frames: Option<u64>, sample_rate: u32) -> Duration {
    let Some(limit) = max_frames else {
        return Recorder::METER_INTERVAL;
    };
    let remaining_frames = limit.saturating_sub(recorded_frames);
    let remaining_ns = (u128::from(remaining_frames) * 1_000_000_000 / u128::from(sample_rate.max(1)))
        .min(u128::from(u64::MAX)) as u64;
    Duration::from_nanos(remaining_ns).clamp(Duration::from_millis(1), Recorder::METER_INTERVAL)
}

fn finish_at_limit(
    weak: &Weak<Shared>,
    attempt: Attempt,
    stream: &AudioInputStream,
    sink: Box<dyn AudioSink>,
    recorded_frames: u64,
    sample_rate: u32,
) {
    stream.stop();
    let duration = recorded_frames as f64 / f64::from(sample_rate);
    let result = sink.finish().map(|bytes| StoppedDevice { duration, path: None, bytes });
    if let Some(shared) = weak.upgrade() {
        shared.stopped(attempt, result);
    }
}

fn run<F>(
    weak: Weak<Shared>,
    attempt: Attempt,
    path: Option<PathBuf>,
    max_duration: Option<Duration>,
    open: F,
    commands: Receiver<Command>,
    gate: Arc<PauseGate>,
) where
    F: FnOnce() -> Result<(AudioInputStream, Box<dyn AudioSink>), RecorderError>,
{
    ON_RECORDER_THREAD.set(true);
    let (stream, mut sink) = match open() {
        Ok(opened) => opened,
        Err(err) => {
            if let Some(shared) = weak.upgrade() {
                shared.failed(attempt, err);
            }
            return;
        }
    };
    if let Some(shared) = weak.upgrade() {
        shared.began(attempt);
    }

    let sample_rate = stream.sample_rate().max(1);
    let max_frames = max_duration.map(|d| super::format::max_frames_for(d, sample_rate));
    if max_frames == Some(0) {
        finish_at_limit(&weak, attempt, &stream, sink, 0, sample_rate);
        return;
    }

    let mut meter = Meter::default();
    let mut scratch = vec![0.0f32; DRAIN_SCRATCH_SAMPLES];
    let mut paused = false;
    let mut recorded_frames = 0u64;
    let mut pause_waker = PauseWaker { stream: &stream, gate: &gate, wake: None, noop: None, armed: false };

    loop {
        let command = if paused {
            // The input stream's ring buffer is bounded and drop-oldest, and `Resume` calls
            // `stream.clear()`, so block until a command, disconnect, or `DeviceLost` arrives.
            recv_paused(&commands, &stream, &gate)
        } else {
            commands.recv_timeout(wait_timeout(recorded_frames, max_frames, sample_rate))
        };
        match command {
            Ok(Command::Pause) => {
                if !paused {
                    match drain_stream(
                        &stream,
                        sink.as_mut(),
                        &mut meter,
                        &mut scratch,
                        false,
                        &mut recorded_frames,
                        max_frames,
                    ) {
                        Ok(DrainStatus::Continue) => {
                            meter = Meter::default();
                            pause_waker.arm();
                            paused = true;
                        }
                        Ok(DrainStatus::ReachedLimit) => {
                            finish_at_limit(&weak, attempt, &stream, sink, recorded_frames, sample_rate);
                            break;
                        }
                        Err(err) => {
                            stream.stop();
                            let bytes = sink.finish().ok().flatten();
                            if let Some(shared) = weak.upgrade() {
                                shared.interrupted_with_output(
                                    attempt,
                                    err,
                                    recorded_frames as f64 / f64::from(sample_rate),
                                    bytes,
                                );
                            }
                            break;
                        }
                    }
                }
            }
            Ok(Command::Resume) => {
                pause_waker.disarm();
                stream.clear();
                paused = false;
            }
            Ok(Command::Stop(reply)) => {
                stream.stop();
                let mut err_out = if !paused {
                    drain_stream(
                        &stream,
                        sink.as_mut(),
                        &mut meter,
                        &mut scratch,
                        false,
                        &mut recorded_frames,
                        max_frames,
                    )
                    .err()
                } else {
                    None
                };
                let bytes = match sink.finish() {
                    Ok(bytes) => bytes,
                    Err(fin_err) => {
                        if err_out.is_none() {
                            err_out = Some(fin_err);
                        }
                        None
                    }
                };
                let result = match err_out {
                    Some(e) => Err(e),
                    None => Ok(StoppedDevice {
                        duration: recorded_frames as f64 / f64::from(sample_rate),
                        path: None,
                        bytes,
                    }),
                };
                reply.send(result).ok();
                break;
            }
            Ok(Command::Cancel(reply)) => {
                stream.stop();
                let staged = sink.is_staged();
                // Close the file handle before unlinking (required on Windows). For staged private
                // outputs, dropping `sink` unlinks only its temporary sibling file so any existing
                // file at `path` remains untouched.
                drop(sink);
                if !staged && let Some(ref file_path) = path {
                    std::fs::remove_file(file_path).ok();
                }
                reply.send(()).ok();
                break;
            }
            #[cfg(test)]
            Ok(Command::Sync(reply)) => {
                reply.send(()).ok();
            }
            Err(RecvTimeoutError::Timeout) => {
                let Some(shared) = weak.upgrade() else {
                    stream.stop();
                    if !paused {
                        drain_stream(
                            &stream,
                            sink.as_mut(),
                            &mut meter,
                            &mut scratch,
                            false,
                            &mut recorded_frames,
                            max_frames,
                        )
                        .ok();
                    }
                    sink.finish().ok();
                    break;
                };
                match drain_stream(
                    &stream,
                    sink.as_mut(),
                    &mut meter,
                    &mut scratch,
                    paused,
                    &mut recorded_frames,
                    max_frames,
                ) {
                    Ok(DrainStatus::Continue) => {}
                    Ok(DrainStatus::ReachedLimit) => {
                        finish_at_limit(&weak, attempt, &stream, sink, recorded_frames, sample_rate);
                        break;
                    }
                    Err(err) => {
                        stream.stop();
                        let bytes = sink.finish().ok().flatten();
                        shared.interrupted_with_output(
                            attempt,
                            err,
                            recorded_frames as f64 / f64::from(sample_rate),
                            bytes,
                        );
                        break;
                    }
                }
                if !paused {
                    shared.metered(attempt, meter.level(), meter.raw_level());
                }
                if let AudioInputState::DeviceLost(reason) = stream.state() {
                    stream.stop();
                    let reached = if !paused {
                        matches!(
                            drain_stream(
                                &stream,
                                sink.as_mut(),
                                &mut meter,
                                &mut scratch,
                                false,
                                &mut recorded_frames,
                                max_frames,
                            ),
                            Ok(DrainStatus::ReachedLimit)
                        )
                    } else {
                        false
                    };
                    if reached {
                        let duration = recorded_frames as f64 / f64::from(sample_rate);
                        let result = sink.finish().map(|bytes| StoppedDevice { duration, path: None, bytes });
                        shared.stopped(attempt, result);
                    } else {
                        let bytes = sink.finish().ok().flatten();
                        let duration = recorded_frames as f64 / f64::from(sample_rate);
                        let msg = if reason.trim().is_empty() {
                            "recording stopped: the input device went away".into()
                        } else {
                            format!("recording stopped: {reason}")
                        };
                        shared.interrupted_with_output(attempt, RecorderError::DeviceLost(msg), duration, bytes);
                    }
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                stream.stop();
                if !paused {
                    drain_stream(
                        &stream,
                        sink.as_mut(),
                        &mut meter,
                        &mut scratch,
                        false,
                        &mut recorded_frames,
                        max_frames,
                    )
                    .ok();
                }
                sink.finish().ok();
                break;
            }
        }
    }
}