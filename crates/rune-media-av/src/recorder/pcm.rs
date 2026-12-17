//! Shared PCM capture-and-encode recorder driver for desktop backends (Windows WASAPI and Linux
//! PipeWire/PulseAudio/ALSA). Runs on a dedicated `"rune-recorder"` worker thread, metering
//! incoming PCM with [`Meter`], supporting pause/resume/cancel/device-loss, and finalizing the
//! output container cleanly on `stop` or last-handle `Drop`.

use super::container::AudioSink;
use super::control::StoppedDevice;
use super::meter::Meter;
use super::{Recorder, Shared};
use crate::audio::{AudioInputError, AudioInputState, AudioInputStream};
use rune_core::machine::Attempt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// `stop` and `cancel` give up waiting on the recorder worker thread after this long.
const REPLY_PATIENCE: Duration = Duration::from_secs(5);
/// Scratch buffer length in interleaved `f32` samples per ring read.
const DRAIN_SCRATCH_SAMPLES: usize = 4_096;

thread_local! {
    static ON_RECORDER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) struct Session {
    commands: Sender<Command>,
}

pub(super) enum Command {
    Pause,
    Resume,
    Stop(Sender<Result<StoppedDevice, String>>),
    Cancel(Sender<()>),
    #[cfg(test)]
    Sync(Sender<()>),
}

/// Maps an [`AudioInputError`] to a lowercase message matching [`RecorderState`](super::RecorderState)
/// conventions.
pub(super) fn map_input_error(err: AudioInputError, device_id: Option<&str>) -> String {
    match err {
        AudioInputError::DeviceNotFound(msg) => match device_id {
            Some(id) => format!("input device '{id}' was not found"),
            None if msg.contains("no default") => "no microphone is connected".into(),
            None => format!("no microphone is connected: {msg}"),
        },
        AudioInputError::PermissionDenied(msg) => {
            let detail = msg.trim();
            if detail.is_empty() {
                "microphone access is denied".into()
            } else {
                format!("microphone access is denied: {detail}")
            }
        }
        AudioInputError::InvalidConfig(msg) => format!("invalid recording settings: {msg}"),
        AudioInputError::Unsupported => "recording isn't supported on this platform".into(),
        AudioInputError::OpenFailed(msg) => format!("couldn't start recording from the microphone: {msg}"),
    }
}

/// Spawns the `"rune-recorder"` thread, runs `open` on that thread to acquire the live capture
/// stream and output sink, and drives recording until stopped, cancelled, interrupted, or dropped.
pub(super) fn start_with<F>(
    shared: &Arc<Shared>,
    attempt: Attempt,
    path: PathBuf,
    open: F,
) -> Result<Session, String>
where
    F: FnOnce() -> Result<(AudioInputStream, Box<dyn AudioSink>), String> + Send + 'static,
{
    let (commands, rx) = mpsc::channel();
    let weak = Arc::downgrade(shared);
    std::thread::Builder::new()
        .name("rune-recorder".into())
        .spawn(move || run(weak, attempt, path, open, rx))
        .map_err(|e| format!("couldn't start the recorder thread: {e}"))?;
    Ok(Session { commands })
}

pub(super) fn pause(session: &Session) {
    session.commands.send(Command::Pause).ok();
}

pub(super) fn resume(session: &Session) {
    session.commands.send(Command::Resume).ok();
}

pub(super) fn stop(session: Session) -> Result<StoppedDevice, String> {
    let (reply, done) = mpsc::channel();
    session
        .commands
        .send(Command::Stop(reply))
        .map_err(|_| "the recording already ended".to_string())?;
    done.recv_timeout(REPLY_PATIENCE)
        .unwrap_or_else(|_| Err("the recorder didn't stop".into()))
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

fn drain_stream(
    stream: &AudioInputStream,
    sink: &mut dyn AudioSink,
    meter: &mut Meter,
    scratch: &mut [f32],
    paused: bool,
    recorded_frames: &mut u64,
) -> Result<(), String> {
    let channels = usize::from(stream.channels().max(1));
    let effective_rate = stream.sample_rate().saturating_mul(u32::from(stream.channels().max(1))).max(1);
    loop {
        let count = stream.try_read_samples(scratch);
        if count == 0 {
            return Ok(());
        }
        if !paused {
            let aligned = count - (count % channels);
            if aligned > 0 {
                let slice = &scratch[..aligned];
                meter.push_samples(slice.iter().copied(), effective_rate);
                sink.write_pcm(slice)?;
                *recorded_frames += (aligned / channels) as u64;
            }
        }
    }
}

fn run<F>(
    weak: Weak<Shared>,
    attempt: Attempt,
    path: PathBuf,
    open: F,
    commands: Receiver<Command>,
) where
    F: FnOnce() -> Result<(AudioInputStream, Box<dyn AudioSink>), String>,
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
    let mut meter = Meter::default();
    let mut scratch = vec![0.0f32; DRAIN_SCRATCH_SAMPLES];
    let mut paused = false;
    let mut recorded_frames = 0u64;

    loop {
        match commands.recv_timeout(Recorder::METER_INTERVAL) {
            Ok(Command::Pause) => {
                if !paused {
                    if let Err(err) = drain_stream(&stream, sink.as_mut(), &mut meter, &mut scratch, false, &mut recorded_frames) {
                        stream.stop();
                        drop(sink);
                        if let Some(shared) = weak.upgrade() {
                            shared.interrupted(attempt, err, recorded_frames as f64 / f64::from(sample_rate));
                        }
                        break;
                    }
                    meter = Meter::default();
                    paused = true;
                }
            }
            Ok(Command::Resume) => {
                stream.clear();
                paused = false;
            }
            Ok(Command::Stop(reply)) => {
                stream.stop();
                let mut err_out = if !paused {
                    drain_stream(&stream, sink.as_mut(), &mut meter, &mut scratch, false, &mut recorded_frames).err()
                } else {
                    None
                };
                if let Err(fin_err) = sink.finish()
                    && err_out.is_none()
                {
                    err_out = Some(fin_err);
                }
                let result = match err_out {
                    Some(e) => Err(e),
                    None => Ok(StoppedDevice::from_duration(recorded_frames as f64 / f64::from(sample_rate))),
                };
                reply.send(result).ok();
                break;
            }
            Ok(Command::Cancel(reply)) => {
                stream.stop();
                // Close the file handle before unlinking (required on Windows).
                drop(sink);
                std::fs::remove_file(&path).ok();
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
                        drain_stream(&stream, sink.as_mut(), &mut meter, &mut scratch, false, &mut recorded_frames).ok();
                    }
                    sink.finish().ok();
                    break;
                };
                if let Err(err) = drain_stream(&stream, sink.as_mut(), &mut meter, &mut scratch, paused, &mut recorded_frames) {
                    stream.stop();
                    sink.finish().ok();
                    shared.interrupted(attempt, err, recorded_frames as f64 / f64::from(sample_rate));
                    break;
                }
                if !paused {
                    shared.metered(attempt, meter.level());
                }
                if let AudioInputState::DeviceLost(reason) = stream.state() {
                    stream.stop();
                    if !paused {
                        drain_stream(&stream, sink.as_mut(), &mut meter, &mut scratch, false, &mut recorded_frames).ok();
                    }
                    sink.finish().ok();
                    let duration = recorded_frames as f64 / f64::from(sample_rate);
                    let msg = if reason.trim().is_empty() {
                        "recording stopped: the input device went away".into()
                    } else {
                        format!("recording stopped: {reason}")
                    };
                    shared.interrupted(attempt, msg, duration);
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                stream.stop();
                if !paused {
                    drain_stream(&stream, sink.as_mut(), &mut meter, &mut scratch, false, &mut recorded_frames).ok();
                }
                sink.finish().ok();
                break;
            }
        }
    }
}