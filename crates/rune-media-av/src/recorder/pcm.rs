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
use rune_core::machine::Attempt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// `stop` and `cancel` give up waiting on the recorder worker thread after this long.
const REPLY_PATIENCE: Duration = Duration::from_secs(5);
/// Scratch buffer length in interleaved `f32` samples per ring read.
const DRAIN_SCRATCH_SAMPLES: usize = 4_096;

rune_core::tls::thread_local! {
    static ON_RECORDER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) struct Session {
    commands: Sender<Command>,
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
    let weak = Arc::downgrade(shared);
    std::thread::Builder::new()
        .name("rune-recorder".into())
        .spawn(move || run(weak, attempt, path, max_duration, open, rx))
        .map_err(|e| RecorderError::Backend(format!("couldn't start the recorder thread: {e}")))?;
    Ok(Session { commands })
}

pub(super) fn pause(session: &Session) {
    session.commands.send(Command::Pause).ok();
}

pub(super) fn resume(session: &Session) {
    session.commands.send(Command::Resume).ok();
}

pub(super) fn stop(session: Session) -> Result<StoppedDevice, RecorderError> {
    let (reply, done) = mpsc::channel();
    session
        .commands
        .send(Command::Stop(reply))
        .map_err(|_| RecorderError::Backend("the recording already ended".to_string()))?;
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
    if session.commands.send(Command::Cancel(reply)).is_ok() {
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
    if session.commands.send(Command::Sync(reply)).is_ok() {
        done.recv_timeout(REPLY_PATIENCE).ok();
    }
}

#[cfg(test)]
pub(super) fn idle_session() -> (Session, Receiver<Command>) {
    let (commands, rx) = mpsc::channel();
    (Session { commands }, rx)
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

fn wait_timeout(paused: bool, recorded_frames: u64, max_frames: Option<u64>, sample_rate: u32) -> Duration {
    if paused {
        return Recorder::METER_INTERVAL;
    }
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

    loop {
        let timeout = wait_timeout(paused, recorded_frames, max_frames, sample_rate);
        match commands.recv_timeout(timeout) {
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