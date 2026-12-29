//! One clip's decoder thread: opens the source with Media Foundation, decodes a few pictures
//! ahead into the player's GPU ring, hands audio to the sound output, loops without a gap by
//! seeking back while the last pictures still wait in the queue, and stops when told or when no
//! frame has drawn the clip for a while. The UI thread only takes pictures off the queue.
//!
//! The queue is the decoder's only clock: it decodes while there's room, so a clip nobody
//! draws fills it and sleeps, costing nothing until a frame takes a picture again.

#![allow(unsafe_code)]

mod format;
mod paired;

use self::format::PendingAudio;
use super::audio::{self, Output, Queue};
use super::gpu::{self, Ring};
use super::inbox::{Decoded, Inbox, News, Pic, Pipe};
use super::layer::Layer;
use super::machine::Anchor;
use super::mf::{self, Decode, Picture, Sound};
use super::state::{
    AudioSkip, EosEvent, LAYER_LEAD, Landing, LayerAction, LayerEvent, MUTE_MARGIN, Stream, StreamTrack,
    drain_end, empty_audio_eos, loop_audio_skip, muted_audio_target, muted_audio_want, next_loop_epoch,
    next_read, step_eos,
    step_layer, superseded,
};
#[cfg(test)]
use super::state::{LAYER_STARVED, SOUND_BURST, clip_done};
use super::super::{Kind, MediaSource, Meta};
use rune_core::time::Instant;
use self::format::{PendingAction, earlier_deadline};
use std::collections::VecDeque;
use std::sync::{Arc, MutexGuard};
use std::time::Duration;
use super::still::ComGuard;
use crate::win_com::mf::{
    IMFDXGIBuffer, IMFSample,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED,
};
use rune_gpu::win_com::{ComInterface, D3D11_BIND_DECODER, DxWrapper, ID3D11Texture2D};

/// Pictures decoded ahead of the one on screen.
const AHEAD: usize = 3;
/// A decoder no frame has taken a picture from for this long lets go of its source, decoder and
/// textures; the clip keeps its last picture and reopens when drawn again.
const PARK: Duration = Duration::from_secs(3);
/// How often a decoder with room but no free texture looks at the release fence again.
const RING_POLL: Duration = Duration::from_millis(2);

/// How long a clip that opens before Rune has a GPU waits for it (`rune_device`).
const GPU_WAIT: Duration = Duration::from_secs(3);

/// `decode`'s answer when Rune's device was replaced under the ring: not a failure.
const DEVICE_CHANGED: &str = "Rune's GPU device changed";

/// What opening found.
#[derive(Clone, Copy, Debug)]
pub(super) struct Facts {
    pub meta: Meta,
    pub picture: Option<Picture>,
    pub sound: Option<Sound>,
    /// Pictures come out of a hardware decoder.
    pub hardware: bool,
    /// Pictures reach the screen on the GPU (false: through system memory).
    pub gpu: bool,
}

/// When `pts` is due on the layer for `current`, or `None` if stopped or rate changed.
pub(super) fn layer_due(initial: Anchor, current: Option<Anchor>, pts: f64) -> Option<Instant> {
    let due = current.filter(|c| c.rate == initial.rate)?.when(pts);
    Some(due.checked_sub(LAYER_LEAD).unwrap_or(due))
}

/// What a decoder starts with.
pub(super) struct Job {
    pub source: MediaSource,
    pub audio_source: Option<MediaSource>,
    pub kind: Kind,
    /// Clip seconds to start at, whether that start is exact (vs keyframe-only), and that
    /// start's generation.
    pub start: f64,
    pub exact: bool,
    pub generation: u32,
    pub looping: bool,
    pub sound: Option<f32>,
    /// Requested WASAPI render endpoint ID, or `None` to follow the system default output.
    pub output_device: Option<String>,
    /// Wakes the windows drawing the clip (news, or a picture after a wait).
    pub notify: Box<dyn Fn() + Send>,
    /// The clock audio follows.
    pub clock: Arc<audio::Clock>,
    /// When the UI asked for the clip.
    pub started: Instant,
}

/// Starts a decoder thread; it runs until `stop` or parking.
pub(super) fn start(job: Job) -> Arc<Pipe> {
    let pipe = Pipe::new(Inbox { looping: job.looping, sound: job.sound, output_device: job.output_device.clone(), touched: Some(rune_core::time::now()), ..Inbox::default() });
    let thread_pipe = pipe.clone();
    let spawned = std::thread::Builder::new().name("rune-video-decode".into()).spawn(move || {
        let _com = ComGuard::enter();
        run(&thread_pipe, job);
    });
    if spawned.is_err() {
        pipe.lock().news.push(News::Failed("couldn't start a video decoder thread".into()));
    }
    pipe
}

/// `RUNE_VIDEO_LOG=1` prints each open's steps in microseconds.
pub(super) fn logging() -> bool {
    log_level() > 0
}

/// `RUNE_VIDEO_LOG=frames`: every picture shown and every pull's cost too.
pub(super) fn logging_frames() -> bool {
    log_level() > 1
}

fn log_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| match std::env::var_os("RUNE_VIDEO_LOG") {
        Some(v) if v == "frames" => 2,
        Some(v) if v != "0" => 1,
        _ => 0,
    })
}

fn force_software_decode() -> bool {
    static SOFTWARE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SOFTWARE.get_or_init(|| std::env::var_os("RUNE_VIDEO_DECODE").is_some_and(|v| v == "software"))
}

/// A `RUNE_VIDEO_LOG` line, stamped with microseconds since the first.
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!(
            "rune video {:>10} us: {}",
            $crate::video::windows::decoder::log_clock(),
            format_args!($($arg)*)
        )
    };
}
pub(super) use log;

/// Microseconds since the first `log!` line: one clock for every line, wherever it's written.
pub(super) fn log_clock() -> u128 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(rune_core::time::now).elapsed().as_micros()
}

/// Microseconds from `t0` to now.
pub(super) fn us(t0: Instant) -> u128 {
    t0.elapsed().as_micros()
}

/// The decoders' device on Rune's GPU. A window drawn on the CPU first (`window::cpu_frame`)
/// makes its GPU after its first frame, and a clip that opens before then would decode on the CPU
/// for good: it waits for the GPU as long as one takes to come, while the source resolves.
fn rune_device() -> Option<Arc<gpu::Device>> {
    let deadline = rune_core::time::now() + GPU_WAIT;
    loop {
        match gpu::device() {
            Ok(device) => return Some(device),
            Err(_) => {
                let remaining = deadline.saturating_duration_since(rune_core::time::now());
                if remaining.is_zero()
                    || crate::native_surface::windows::presenting_device().is_some()
                {
                    return None;
                }
                crate::native_surface::windows::wait_presenting_device(remaining)?;
            }
        }
    }
}

fn run(pipe: &Pipe, job: Job) {
    rune_core::marks::mark("video.open");
    let generation = crate::native_surface::windows::device_generation();
    let mut d = match Decoder::open_with_cancel(&job, pipe.cancel.clone()) {
        Ok(d) => d,
        // An open that failed as Rune lost its device opens again on the next one.
        Err(_) if gpu::lost_since(generation) => {
            if logging() {
                log!("Rune's GPU device was lost while the clip opened: it opens again on the next one");
            }
            pipe.lock().news.push(News::Parked);
            (job.notify)();
            return;
        }
        Err(e) => {
            pipe.lock().news.push(News::Failed(e));
            (job.notify)();
            return;
        }
    };
    rune_core::marks::mark("video.opened");
    super::inbox::push_opened(pipe, d.facts, &job.source, d.audio_reader.as_ref().unwrap_or(&d.reader));
    (job.notify)();
    match d.decode(pipe, &job) {
        Err(e) if e == DEVICE_CHANGED || gpu::lost_since(generation) => {
            if logging() {
                log!("Rune's GPU device changed: the clip opens again on the new one");
            }
            pipe.lock().news.push(News::Parked);
            (job.notify)();
        }
        Err(e) => {
            pipe.lock().news.push(News::Failed(e));
            (job.notify)();
        }
        Ok(()) => {}
    }
}

struct Decoder {
    reader: mf::Reader,
    audio_reader: Option<mf::Reader>,
    video_duration: f64,
    facts: Facts,
    ring: Option<Ring>,
    audio_queue: Option<Queue>,
    output: Option<Output>,
    pending_audio: VecDeque<PendingAudio>,
    /// Unwrapped end time of the newest sample pushed into `audio_queue` (survives loop wrap).
    audio_queued_end: Option<f64>,
    /// Whether the UI currently asks for sound output; tracks transitions so a failed device
    /// open isn't retried on every decode step.
    output_on: bool,
    output_device: Option<String>,
    video: StreamTrack,
    audio: StreamTrack,
    /// For `RUNE_VIDEO_LOG`: microseconds to open, and each step's.
    opened_us: u128,
    steps: String,
    layer: Option<Layer>,
    /// When the layer last presented a picture (`superseded`).
    presented_at: Option<Instant>,
    /// Decoding on the CPU only because Rune had no GPU yet when the clip opened: once it has one,
    /// the clip opens again there (`decode`).
    awaiting_gpu: bool,
}

impl Decoder {
    #[cfg(test)]
    fn open(job: &Job) -> Result<Self, String> { Self::open_with_cancel(job, crate::video::ReadCancel::new()) }

    fn open_with_cancel(job: &Job, cancel: crate::video::ReadCancel) -> Result<Self, String> {
        let t0 = job.started;
        let target = mf::Target::from_source(&job.source)?;
        let lib = mf::library()?;
        let t_mf = us(t0);
        rune_core::marks::mark("video.mf");
        let software = force_software_decode();
        let (device, mut opened, t_device, t_source) = if job.kind == Kind::Audio {
            let opened = mf::open_audio_with_cancel(lib, &target, cancel.clone())?;
            (None, opened, 0, us(t0))
        } else {
            // The decoders' D3D11 device (made once per process) comes up on a thread of its own
            // while this one resolves the source: the two don't depend on each other.
            let (device, source, t_device) = std::thread::scope(|s| {
                let device = s.spawn(|| (rune_device(), us(t0)));
                let source = lib.resolve_with_cancel(&target, cancel.clone());
                let (device, t_device) = device.join().ok().unwrap_or((None, 0));
                (device, source, t_device)
            });
            let source = mf::SourceGuard::new(source?);
            let t_source = us(t0);
            rune_core::marks::mark("video.device");
            // Software decoding still uploads its pictures from this thread, not the UI's.
            let manager = device.as_ref().filter(|_| !software).map(|d| d.manager(lib)).transpose()?;
            let decode = manager.as_ref().map_or(Decode::Cpu, Decode::Gpu);
            let opened = mf::open_with_p010(lib, source.take()?, job.kind, decode, job.audio_source.is_none(), || device.as_ref().is_none_or(|d| d.supports_p010()))?;
            (device, opened, t_device, t_source)
        };
        let (audio_reader, video_duration) = paired::open_paired_audio(lib, job.audio_source.as_ref(), &mut opened, cancel)?;
        let (t_reader, duration) = (us(t0), opened.duration);
        let picture = opened.picture;
        let awaiting_gpu = !job.source.is_live() && !software && device.is_none() && picture.is_some() && crate::native_surface::windows::presenting_device().is_none();
        let ring = match (&device, &picture) {
            (Some(device), Some(picture)) => Some(Ring::new(device.clone(), picture)?),
            _ => None,
        };
        let hardware = false;
        let meta = Meta { duration, size: picture.map(|p| p.natural), frame: picture.and_then(|p| p.frame_duration), sound: opened.has_sound };
        let facts = Facts { meta, picture, sound: opened.sound, hardware, gpu: ring.is_some() };
        let opened_us = us(t0);
        let steps = format!("Media Foundation at {t_mf}, D3D11 at {t_device}, source at {t_source}, reader at {t_reader}, ring at {opened_us}");
        let audio_queue = opened.sound.map(Queue::new);
        let video = StreamTrack::from_index(opened.video);
        let audio = StreamTrack::from_index(opened.audio);
        let mut d = Self { reader: opened.reader, audio_reader, video_duration, facts, ring, audio_queue, output: None, pending_audio: VecDeque::new(), audio_queued_end: None, output_on: false, output_device: None, video, audio, opened_us, steps, layer: None, presented_at: None, awaiting_gpu };
        if job.start > 0.0 { d.seek_readers(job.start)?; }
        d.set_output(job.sound, &job.output_device, &job.clock);
        Ok(d)
    }

    /// Opens, switches, or closes the WASAPI sound output while leaving the Media Foundation audio
    /// stream selected, so muted playback holds no OS audio stream and unmuting or re-routing
    /// mid-clip continues at the current playback position instead of restarting from the start.
    fn set_output(
        &mut self,
        sound: Option<f32>,
        device: &Option<String>,
        clock: &Arc<audio::Clock>,
    ) {
        self.output_on = sound.is_some();
        if self.output_device != *device {
            self.output_device = device.clone();
            self.output = None;
        }
        let Some(queue) = &self.audio_queue else { return };
        let Some(gain) = sound else {
            self.output = None;
            return;
        };
        queue.set_gain(gain);
        if self.output.is_none() {
            match Output::open(queue, clock.clone(), self.output_device.clone()) {
                Ok(output) => self.output = Some(output),
                Err(e) => eprintln!("rune: no sound for the clip: {e}"),
            }
        }
    }

    fn decode(&mut self, pipe: &Pipe, job: &Job) -> Result<(), String> {
        let mut generation = job.generation;
        // Pictures before a seek's target are decoded only to reach it; a keyframe seek keeps the
        // first picture returned after seeking.
        let mut landing = Landing::for_seek(job.start, job.exact);
        // Added to stream times: the loops so far times the duration.
        let mut epoch = 0.0;
        // Unwrapped timestamps of audio read/pushed and video kept since open, seek or loop.
        let mut audio_pts: Option<f64> = None;
        let mut audio_start = job.start;
        let mut audio_end: Option<f64> = None;
        let mut last_video_pts: Option<f64> = None;
        // Unwrapped media time before which decoded audio samples are dropped on push.
        let mut audio_skip = AudioSkip::for_seek(job.start, job.exact, self.video.is_present());
        let mut first = true;
        let mut waiting_since = rune_core::time::now();
        // Audio-only or active sound drain: the clip's end, until the clock passes it.
        let mut end_due: Option<f64> = None;
        // Sound samples read since the last picture (`next_read`).
        let mut burst = 0;
        loop {
            let stream;
            // Take the UI's asks, then wait for room in the queue and a free texture.
            {
                let mut s = pipe.lock();
                loop {
                    if s.stop {
                        return Ok(());
                    }
                    if s.audio_track.is_some() { s = self.take_audio_track(pipe, s, job, &mut audio_end); continue; }
                    if s.seek.is_some() {
                        end_due = None;
                        // The source moves with the inbox unlocked: the UI thread never waits
                        // for it.
                        s = pipe.land_seeks(s, |ask| {
                            generation = ask.generation;
                            landing = Landing::for_seek(ask.to, ask.exact);
                            epoch = 0.0;
                            audio_pts = None;
                            audio_start = ask.to;
                            audio_end = None;
                            last_video_pts = None;
                            audio_skip = AudioSkip::for_seek(ask.to, ask.exact, self.video.is_present());
                            self.seek_readers(ask.to)?;
                            self.reopen_streams();
                            self.flush_pending_audio_for_seek(pipe, job, generation, &mut audio_end)?;
                            if let Some(q) = &self.audio_queue {
                                q.flush();
                            }
                            Ok::<(), String>(())
                        })?;
                        // The UI may have asked for a stop meanwhile.
                        continue;
                    }
                    if self.output_on != s.sound.is_some() || self.output_device != s.output_device
                    {
                        let was_off = !self.output_on;
                        let want = s.sound;
                        let want_device = s.output_device.clone();
                        let wake = want.is_none()
                            && !was_off
                            && !step_eos(&mut s.eos, EosEvent::AudioMuted { generation }).is_empty();
                        if wake { end_due = None; }
                        drop(s);
                        if want.is_some()
                            && was_off
                            && let Some(clock) = job.clock.get()
                        {
                            audio_skip.advance_to(clock.position(rune_core::time::now()));
                        }
                        self.apply_output_change(want, &want_device, &job.clock);
                        if wake { (job.notify)(); }
                        s = pipe.lock();
                    }
                    if let Some(gain) = s.sound {
                        if let Some(q) = &self.audio_queue {
                            q.set_gain(gain);
                        }
                        self.set_pending_audio_gain(gain);
                    }
                    let action = self.peek_pending_action(job.clock.get(), rune_core::time::now());
                    if action != PendingAction::Wait {
                        let (want, want_device) = (s.sound, s.output_device.clone());
                        drop(s);
                        self.run_pending_action(action, want, &want_device, &job.clock, &mut audio_end);
                        s = pipe.lock();
                        continue;
                    }
                    self.follow_layer(&mut s);
                    self.reclaim(&mut s);
                    // Rune's GPU came after the clip opened on the CPU: it opens again on the GPU,
                    // at its picture, as for a replaced device.
                    if self.awaiting_gpu && crate::native_surface::windows::presenting_device().is_some() {
                        return Err(DEVICE_CHANGED.into());
                    }
                    let ended = s.eos.is_ended(generation);
                    if !ended && self.video.is_ended() {
                        step_eos(&mut s.eos, EosEvent::VideoEnded { generation });
                    }
                    let audio_drained = self.pending_audio.is_empty() || (self.video.is_present() && self.output.is_none());
                    if !ended && audio_drained && self.is_clip_done() {
                        let active_audio_end = self.output.is_some().then_some(audio_end).flatten();
                        if s.looping && self.facts.meta.duration > 0.0 {
                            epoch = next_loop_epoch(epoch, self.facts.meta.duration, active_audio_end);
                            landing = Landing::at(0.0);
                            (audio_pts, audio_end, last_video_pts, audio_start) = (None, None, None, 0.0);
                            audio_skip = AudioSkip::Before(loop_audio_skip(epoch, active_audio_end));
                            step_eos(&mut s.eos, EosEvent::Reset);
                            drop(s);
                            self.seek_readers(0.0)?;
                            self.reopen_streams();
                            if !self.pending_audio.is_empty() {
                                self.flush_pending_audio_for_seek(pipe, job, generation, &mut audio_end)?;
                            }
                            s = pipe.lock();
                            continue;
                        }
                        let inbox_audio_end = self.output.as_ref().and_then(|o| {
                            o.end(generation);
                            audio_end
                        });
                        step_eos(&mut s.eos, EosEvent::ClipEnded { generation, audio_end: inbox_audio_end });
                        if job.kind == Kind::Audio || self.output.is_some() {
                            let video_end = last_video_pts.map(|pts| pts + self.facts.meta.frame_step());
                            end_due = drain_end(epoch, self.facts.meta.duration, video_end, active_audio_end);
                        }
                        drop(s);
                        (job.notify)();
                        s = pipe.lock();
                        continue;
                    }
                    let room = s.frames.len() < AHEAD;
                    let texture = self.ring.as_ref().is_none_or(Ring::free);
                    let (sound, sound_full, muted_due) = if self.output.is_some() {
                        let full = self.audio_queue.as_ref().is_some_and(Queue::full);
                        let idle = self.pending_audio.is_empty();
                        let want = !ended && self.audio.is_open() && ((idle && !full) || self.wants_pending_prefetch());
                        (want, full && idle, None)
                    } else {
                        let clock_pos = job.clock.get().map(|c| c.position(rune_core::time::now()));
                        let front = s.frames.front().map(|f| f.pts);
                        let layered = s.presented(generation).is_some_and(|p| front == Some(p));
                        let target = muted_audio_target(clock_pos, front, self.facts.meta.frame_step(), layered, self.video.is_present());
                        if let (Some(q), Some(t)) = (&self.audio_queue, target) {
                            q.discard_before(t);
                            if self.audio_queued_end.is_some_and(|e| e <= t) {
                                self.audio_queued_end = None;
                            }
                        }
                        let idle = self.pending_audio.is_empty();
                        let want = !ended && self.audio.is_open() && idle && muted_audio_want(audio_pts, epoch, target);
                        let due = (!ended && self.audio.is_open() && idle && !self.video.is_present())
                            .then(|| job.clock.get().map(|c| c.when(audio_pts.unwrap_or(epoch) + MUTE_MARGIN + 0.05))).flatten();
                        (want, false, due)
                    };
                    let picture = !ended && self.video.is_open() && room && texture;
                    if let Some(next) = next_read(sound, picture, landing.landed(), burst) {
                        stream = next;
                        break;
                    }
                    let touched = s.touched.unwrap_or(waiting_since);
                    let playing_sound = self.output.as_ref().is_some_and(|o| !o.idle());
                    let heard_end = end_due.and_then(|end| job.clock.get().map(|clock| clock.when(end)));
                    if let Some(at) = heard_end.filter(|at| *at <= rune_core::time::now()) {
                        let _ = at;
                        end_due = None;
                        drop(s);
                        (job.notify)();
                        s = pipe.lock();
                        continue;
                    }
                    if !job.source.is_live() && job.kind == Kind::Video && !playing_sound && touched.elapsed() > PARK {
                        s.news.push(News::Parked);
                        drop(s);
                        (job.notify)();
                        return Ok(());
                    }
                    let patience = if (self.video.is_open() && room && !texture) || sound_full { RING_POLL } else { PARK };
                    let swap_due = self.pending_audio_patience(job.clock.get(), rune_core::time::now());
                    let patience = swap_due.map_or(patience, |d| patience.min(d));
                    let patience = heard_end.map_or(patience, |at| patience.min(at.saturating_duration_since(rune_core::time::now()) + Duration::from_millis(1)));
                    let patience = muted_due.map_or(patience, |at| patience.min(at.saturating_duration_since(rune_core::time::now()) + Duration::from_millis(1)));
                    s = pipe.wait(s, patience);
                    waiting_since = waiting_since.max(touched);
                }
            }
            let index = match stream {
                Stream::Sound => { burst += 1; self.audio.index() }
                Stream::Picture => { burst = 0; self.video.index() }
            };
            let (mut read, video) = self.read_stream(stream, index)?;
            if read.flags & MF_SOURCE_READERF_ERROR.0 != 0 {
                return Err("the decoder stopped with an error".into());
            }
            if read.flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                if video { self.video.mark_ended(); } else { self.audio.mark_ended(); }
            }
            let fmt_changed = MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0
                | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0;
            if video && read.flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 != 0 { self.refresh_video_color(pipe, job, read.stream); }
            if !video && self.audio.matches_stream(read.stream) && read.flags & fmt_changed != 0 {
                self.refresh_audio_format(pipe, job, generation, read.stream, read.flags, epoch + read.time, audio_skip.push_threshold(), &mut read.sample, &mut audio_pts, &mut audio_end)?;
            }
            if let Some(sample) = read.sample.take() {
                if video {
                    let pts = epoch + read.time;
                    // A picture the layer would only show late is decoded and no more: not
                    // copied, not queued, not presented.
                    let keep = landing.keeps(read.time, self.facts.meta.frame_step());
                    if keep {
                        audio_skip.on_video_kept(pts);
                        last_video_pts = Some(last_video_pts.map_or(pts, |prev| prev.max(pts)));
                    }
                    if keep && !self.late_on_layer(pipe, job, pts) {
                        let (picture, texture) = self.picture(&sample)?;
                        let blitted = self.blit_on_layer(pipe, job, texture);
                        // The decoder's surface goes back before the wait for the picture's time:
                        // held through it, Media Foundation's decoder ran out of surfaces and spun
                        // in the driver with the device's lock, and the next copy here never got it.
                        drop(sample);
                        let decoded = Decoded { generation, pts, picture };
                        match blitted.and_then(|clock| self.wait_until_due(pipe, job, clock, pts, &mut audio_end)) {
                            // The window takes no pictures while its layer shows them: only this
                            // one stays, and the others' textures are freed before the next
                            // picture (`reclaim`). It is queued, and noted as the one the layer
                            // shows, under the lock that saw the clock still run: a pause stops
                            // the clock and then asks what the layer showed, so it hears of
                            // every picture presented after it stopped.
                            Some(mut s) => {
                                s.push_presented(decoded, rune_core::time::now());
                                drop(s);
                                // A layer that can't present leaves the picture to the window.
                                if !self.present(pipe, generation) {
                                    (job.notify)();
                                }
                            }
                            None => {
                                if pipe.lock().push(decoded) {
                                    (job.notify)();
                                }
                            }
                        }
                        if first {
                            rune_core::marks::mark("video.first_frame");
                            rune_core::marks::note("video.decoder", if self.facts.hardware { "hardware" } else { "software" });
                            rune_core::marks::note("video.pictures", if self.facts.gpu { "gpu" } else { "cpu" });
                            if logging() {
                                let f = &self.facts;
                                log!(
                                    "{:?} opened in {} us ({}), first picture decoded at {} us; {} decoder, {} pictures",
                                    job.source, self.opened_us, self.steps, us(job.started), if f.hardware { "hardware" } else { "software" }, if f.gpu { "GPU" } else { "CPU" }
                                );
                            }
                            first = false;
                        }
                    }
                } else {
                    let pts = epoch + read.time;
                    audio_pts = Some(pts);
                    self.push_audio_sample(&sample, pts, audio_skip.push_threshold(), &mut audio_end);
                }
            }
            if !video && self.audio.is_ended() && empty_audio_eos(job.kind == Kind::Audio, audio_pts.is_some(), audio_start, self.facts.meta.duration) {
                return Err("the audio stream ended before producing any samples".into());
            }
            // A seek past the last picture kept none: back for the last one, so the clip shows
            // it and ends (or holds) there.
            if self.video.is_ended()
                && let Some(last) = landing.ended()
            {
                self.seek_readers(last)?;
                self.reopen_streams();
                (audio_pts, audio_end, last_video_pts) = (None, None, None);
                audio_skip = AudioSkip::Before(last);
                self.flush_pending_audio_for_seek(pipe, job, generation, &mut audio_end)?;
                if let Some(q) = &self.audio_queue {
                    q.flush();
                }
                continue;
            }
        }
    }

    /// Frees the textures of pictures dropped before they reached the surface. Rune never draws
    /// them, so no draw signals their release: left alone, they'd hold their textures until a
    /// later picture is drawn, and when none can be (a burst of seeks drops every picture as an
    /// earlier seek's), the ring runs out and the last seek's picture is never decoded.
    fn reclaim(&mut self, s: &mut Inbox) {
        for dropped in s.unread.drain(..) {
            if let (Some(ring), Pic::Gpu(planes, value)) = (&mut self.ring, &dropped.picture) {
                ring.unread(planes, *value);
            }
        }
    }

    /// After a seek or a loop, every selected stream reads again.
    fn reopen_streams(&mut self) {
        self.video.reopen();
        self.audio.reopen();
    }

    /// Makes, resizes or lets go of the clip's layer as the window asks (`Inbox::layer`).
    fn follow_layer(&mut self, s: &mut Inbox) {
        match s.layer.follow_action(self.layer.is_some()) {
            LayerAction::None => {}
            LayerAction::Destroy => {
                self.layer = None;
                self.presented_at = None;
                step_layer(&mut s.layer, LayerEvent::Detach);
            }
            LayerAction::Create(size) => match self.make_layer(size) {
                Ok(layer) => {
                    step_layer(&mut s.layer, LayerEvent::Attach(layer.surface()));
                    self.layer = Some(layer);
                    self.presented_at = None;
                }
                Err(e) => {
                    if logging() {
                        log!("no layer for the clip: {e}; the window draws its pictures");
                    }
                    self.layer = None;
                    self.presented_at = None;
                    step_layer(&mut s.layer, LayerEvent::Refuse);
                }
            },
            LayerAction::Resize(size) => {
                let res = match &mut self.layer {
                    Some(layer) => layer.resize(size),
                    None => Ok(()),
                };
                if let Err(e) = res {
                    if logging() {
                        log!("no layer for the clip: {e}; the window draws its pictures");
                    }
                    self.layer = None;
                    self.presented_at = None;
                    step_layer(&mut s.layer, LayerEvent::Refuse);
                }
            }
        }
    }

    fn make_layer(&self, size: (u32, u32)) -> Result<Layer, String> {
        let picture = self.facts.picture.ok_or("no video stream")?;
        // The layer scales the decoder's own textures; software pictures have none.
        let device = self.ring.as_ref().filter(|_| self.facts.hardware).map(Ring::device).ok_or("software pictures draw in the UI")?;
        Layer::new(device, picture, size)
    }

    /// Whether the layer shows the pictures now (as `blit_on_layer` would find) and the one at
    /// `pts` is too late for it (`superseded`).
    fn late_on_layer(&self, pipe: &Pipe, job: &Job, pts: f64) -> bool {
        let (Some(_), Some(clock)) = (&self.layer, job.clock.get()) else { return false };
        if !pipe.lock().layer.wants_present() {
            return false;
        }
        let now = rune_core::time::now();
        superseded(clock.position(now), pts, self.facts.meta.frame_step(), self.presented_at.map(|at| now.saturating_duration_since(at)))
    }

    /// Scales a picture into the clip's layer when the window has the layer up and the clock
    /// runs, and returns that clock; None leaves the picture to the window.
    fn blit_on_layer(&mut self, pipe: &Pipe, job: &Job, texture: Option<(ID3D11Texture2D, u32)>) -> Option<Anchor> {
        let (Some(layer), Some((texture, index)), Some(clock)) = (&mut self.layer, texture, job.clock.get()) else { return None };
        if !pipe.lock().layer.wants_present() {
            return None;
        }
        if let Err(e) = layer.blit(&texture, index) {
            if logging() {
                log!("the layer couldn't take a picture: {e}; the window draws them");
            }
            self.layer = None;
            self.presented_at = None;
            step_layer(&mut pipe.lock().layer, LayerEvent::Refuse);
            return None;
        }
        Some(clock)
    }

    /// Waits for the time on the clock of the picture `blit_on_layer` scaled, and returns the
    /// locked inbox when the layer should present it now; None leaves it to the window. Follows
    /// audio-clock nudges at the same rate, and ends early for pause, rate change, seek, stop or
    /// the window taking the pictures back.
    fn wait_until_due<'a>(&mut self, pipe: &'a Pipe, job: &Job, clock: Anchor, pts: f64, audio_end: &mut Option<f64>) -> Option<MutexGuard<'a, Inbox>> {
        self.layer.as_ref()?;
        let mut s = pipe.lock();
        loop {
            if s.stop || s.seek.is_some() || !s.layer.wants_present() {
                return None;
            }
            // Paused, or the rate changed, while it waited: the window decides again.
            let cur = job.clock.get();
            let at = layer_due(clock, cur, pts)?;
            let now = rune_core::time::now();
            let output_stale = !self.pending_audio.is_empty() && (self.output_on != s.sound.is_some() || self.output_device != s.output_device);
            if output_stale || self.peek_pending_action(cur, now) != PendingAction::Wait {
                let (want, want_device) = (s.sound, s.output_device.clone());
                drop(s);
                self.step_pending_or_output(cur, now, want, &want_device, &job.clock, audio_end);
                s = pipe.lock();
                continue;
            }
            if now >= at {
                break;
            }
            let wake = earlier_deadline(at, self.pending_audio_wake_at(cur));
            s = pipe.wait(s, wake.saturating_duration_since(now) + Duration::from_millis(u64::from(wake < at)));
        }
        Some(s)
    }

    /// Presents the picture `blit_on_layer` scaled; false when the layer couldn't.
    fn present(&mut self, pipe: &Pipe, generation: u32) -> bool {
        let Some(layer) = &self.layer else { return false };
        let size = layer.size;
        if let Err(e) = layer.present() {
            if logging() {
                log!("{e}; the window draws the pictures");
            }
            self.layer = None;
            self.presented_at = None;
            step_layer(&mut pipe.lock().layer, LayerEvent::Refuse);
            return false;
        }
        step_layer(&mut pipe.lock().layer, LayerEvent::MarkShown { size, generation });
        self.presented_at = Some(rune_core::time::now());
        true
    }
    fn picture(&mut self, sample: &IMFSample) -> Result<(Pic, Option<(ID3D11Texture2D, u32)>), String> {
        let picture = self.facts.picture.ok_or("no video stream")?;
        // SAFETY: COM reads on a sample this thread owns.
        let texture = unsafe {
            sample.GetBufferByIndex(0).ok().and_then(|b| b.cast::<IMFDXGIBuffer>().ok()).and_then(|b| {
                let mut raw = std::ptr::null_mut();
                b.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
                Some((ID3D11Texture2D::from_raw_opt(raw)?, b.GetSubresourceIndex().ok()?))
            })
        };
        // Rune replaced its device (a lost one, a driver update): the ring's textures and fences
        // were opened on the old one, and the decoders' D3D11 device went with it, so the decoder
        // lets go and the clip opens again at its picture on the new one.
        if self.ring.as_ref().is_some_and(Ring::stale) {
            let device = gpu::device()?;
            if !self.ring.as_mut().is_some_and(|r| r.adopt(&device)) {
                return Err(DEVICE_CHANGED.into());
            }
        }
        let Some(ring) = &mut self.ring else {
            return mf::nv12_bytes(sample, &picture).map(|bytes| (Pic::Cpu(bytes), None));
        };
        let slot = ring.take()?.ok_or("no free video texture")?;
        let (planes, value) = match &texture {
            Some((texture, index)) => {
                // DXVA decoders write into textures bound for decoding.
                let mut desc = Default::default();
                // SAFETY: a plain query on a live texture.
                unsafe { texture.GetDesc(&mut desc) };
                self.facts.hardware = desc.BindFlags & D3D11_BIND_DECODER.0 as u32 != 0;
                if self.facts.hardware {
                    self.reader.confirm_hardware();
                }
                ring.copy(slot, texture, *index)?
            }
            None => ring.upload(slot, &mf::nv12_bytes(sample, &picture)?)?,
        };
        Ok((Pic::Gpu(planes, value), texture))
    }
}

#[cfg(test)]
mod tests;