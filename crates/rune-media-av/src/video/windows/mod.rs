//! Windows: Media Foundation. Each clip that plays gets a decoder thread (`decoder`) that opens
//! it with the source reader, decodes on the GPU where the adapter has a hardware decoder (else
//! on the CPU) and copies each picture into a shared NV12 texture Rune samples in place
//! (`gpu`). Sound goes to the default output through WASAPI (`audio`), following the clock.
//!
//! The UI thread's part, in each frame that draws the clip: fold the handle's intent and the
//! decoder's news into the player's phase (`machine`), and swap in the picture for the refresh
//! the frame presents at (`vsync`). It then asks for its next frame when the next picture is
//! due, not every refresh. A clip nobody draws isn't pulled, so its decoder fills its queue and
//! sleeps; a muted one picks up where it left off when drawn again, and after a few seconds
//! undrawn the decoder lets go of everything but the picture on screen.
//!
//! Nothing here runs until a clip opens: Media Foundation, D3D11 and the audio stack load then.

mod audio;
mod decoder;
mod gpu;
mod headless;
mod inbox;
mod layer;
mod machine;
mod mf;
mod probe;
mod state;
pub(super) mod still;
mod stream;
mod target;
mod vsync;

pub use headless::{LayerStatus, LayerSurface};
pub(crate) use headless::{layer, layer_showing, unlayer};
pub(super) use headless::{
    created, decode, due, enable, is_buffering, is_seeking, live_time, preload, presented_time,
    probe,
};
pub(super) use self::probe::probe_info;

use super::*;
use crate::lock::lock;
use crate::video::phases::sanitize_non_neg;
use decoder::{Facts, Job};
use inbox::{Decoded, News, Pic, Pick, Pipe, SeekAsk};
use machine::{Effect, Event, Phase};
#[cfg(test)]
use state::{LayerEvent, step_layer};
use std::time::Duration;

/// A muted clip undrawn this long picks up at its picture when drawn again, rather than
/// skipping what played while nobody watched.
const RESUME_GAP: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(crate) struct Native {
    phase: Phase,
    pipe: Option<Arc<Pipe>>,
    /// Seeks issued; the decoder's pictures carry the one they belong to.
    seeks: rune_core::machine::Seq,
    clock: Arc<audio::Clock>,
    facts: Option<Facts>,
    /// The picture on screen for the current seek: its unwrapped time.
    shown: Option<f64>,
    /// The last unwrapped picture time shown on screen, kept across in-flight seeks until
    /// replaced by a newer picture.
    last_shown: Option<f64>,
    /// When a frame last drew the clip.
    pulled: Option<Instant>,
    /// The intent last folded into the phase.
    playing: bool,
    rate: f32,
    /// Last `AudioTrackState::request_gen` forwarded to the decoder thread.
    audio_track_gen: u64,
    /// When the frame that draws the clip next should come.
    due: Option<Instant>,
    /// Headless pictures.
    still: Option<still::Still>,
    /// When the decoder was last started, until its first picture reached the surface
    /// (`RUNE_VIDEO_LOG`).
    opened: Option<Instant>,
    screen: Screen,
}

/// What puts the picture at `Native::shown` on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Screen {
    /// The window draws the surface, which holds that picture.
    #[default]
    Surface,
    /// The clip's layer shows the pictures (`layer`): frames don't pull them one by one, and the
    /// surface keeps the picture it had when the layer took over.
    Layer,
    /// The layer showed pictures and let go: the surface is behind, until the frame that draws
    /// the clip next puts that picture on it (`show`).
    Behind,
}

// SAFETY: the reader in `still` stays on the headless thread that made it, under the Shared mutex.
#[allow(unsafe_code)]
unsafe impl Send for Native {}

impl Drop for Native {
    /// The clip's last handle and element went: its decoder stops now, not when it would park.
    fn drop(&mut self) {
        self.clock.set(None);
        if let Some(pipe) = self.pipe.take() {
            pipe.lock().stop = true;
            pipe.cancel.cancel();
            pipe.poke();
        }
    }
}

/// A handle edit: fold it in now, so pausing or muting a clip nobody draws goes quiet at once.
pub(super) fn apply(shared: &Arc<Shared>) {
    if !playback_enabled() {
        return;
    }
    if shared.kind == Kind::Audio {
        return drive(shared);
    }
    // Being pulled further up this stack: that pull folds it in.
    let Ok(mut native) = shared.native.try_lock() else { return };
    let mut c = lock(&shared.ctl);
    let target = vsync::snap(rune_core::time::now());
    // Video opens when a frame draws it.
    native.reconcile(shared, &mut c, target, false);
    let buffering_changed = native.sync_buffering(&mut c);
    drop(c);
    drop(native);
    shared.settle(buffering_changed);
}

/// Audio, from any thread (an edit, or its decoder's news): fold everything in. Sound has no
/// pictures to land, so a clip that opened plays from where it was asked to, and one whose
/// clock passed its end ends.
pub(super) fn drive(shared: &Arc<Shared>) {
    let Ok(mut native) = shared.native.try_lock() else { return };
    let mut c = lock(&shared.ctl);
    let now = rune_core::time::now();
    native.reconcile(shared, &mut c, now, true);
    match native.phase {
        Phase::Buffering { at, .. } => {
            native.event(shared, &c, Event::Shown { pts: at, target: now, lead: 0.0, rate: f64::from(c.rate) });
        }
        Phase::Playing { clock } => {
            let generation = native.seeks.current().0;
            let (ended, audio_end) = native.pipe.as_ref().map_or((false, None), |p| {
                let inbox = p.lock();
                (inbox.eos.is_ended(generation), inbox.eos.audio_end(generation))
            });
            let duration = known_duration(&c);
            let pos = sanitize_non_neg(clock.position(now));
            let duration_end = duration
                .map(|d| (sanitize_non_neg(clock.pos) / d).floor() * d + d)
                .filter(|e| e.is_finite());
            let end = match (duration_end, audio_end.filter(|a| a.is_finite() && native.sounding(&c))) {
                (Some(d), Some(a)) => Some(d.max(a)),
                (a, b) => a.or(b),
            };
            if ended && end.is_none_or(|e| pos >= e) {
                let at = duration.unwrap_or(pos);
                native.end(shared, &mut c, at, pos);
            }
        }
        _ => {}
    }
    let buffering_changed = native.sync_buffering(&mut c);
    drop(c);
    drop(native);
    shared.settle(buffering_changed);
}

pub(super) fn pull(shared: &Arc<Shared>, surface: &NativeSurface, target: Instant) -> bool {
    let now = rune_core::time::now();
    let target = vsync::snap(target.max(now));
    let mut native = lock(&shared.native);
    let mut c = lock(&shared.ctl);
    let gap = native.pulled.map(|p| now.saturating_duration_since(p));
    native.pulled = Some(now);
    if let Some(pipe) = &native.pipe {
        pipe.lock().touched = Some(now);
    }
    native.reconcile(shared, &mut c, target, true);
    if c.failed() {
        native.sync_buffering(&mut c);
        native.due = None;
        return false;
    }
    let lead = vsync::period().as_secs_f64() / 2.0;
    // A clip on its layer played on between pulls, as the window saw it.
    if let (Phase::Playing { .. }, Some(gap), Some(at)) = (native.phase, gap, native.shown)
        && gap > RESUME_GAP
        && !native.sounding(&c)
        && native.screen != Screen::Layer
    {
        native.event(shared, &c, Event::Resumed { target, at, lead });
    }
    let shown = native.shown;
    native.show(shared, &mut c, surface, target, lead);
    native.sync_buffering(&mut c);
    let (active, due) = native.next(&c, now);
    native.due = due;
    let cost = now.elapsed().as_nanos();
    if decoder::logging_frames() {
        struct OptPicture(Option<f64>);
        impl std::fmt::Display for OptPicture {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self.0 {
                    Some(s) => write!(f, " picture {s:.4}"),
                    None => Ok(()),
                }
            }
        }
        let new = OptPicture(native.shown.filter(|s| shown != Some(*s)));
        let at = |t: Instant| t.saturating_duration_since(now).as_micros();
        decoder::log!("pull {cost} ns, target +{} us{new}, due +{:?} us", at(target), due.map(at));
    }
    active
}

impl Native {
    /// Steps the phase and carries out what it asks.
    fn event(&mut self, shared: &Arc<Shared>, c: &Control, event: Event) {
        let before = self.phase;
        let effects = machine::step(&mut self.phase, event);
        if decoder::logging() && std::mem::discriminant(&before) != std::mem::discriminant(&self.phase) {
            decoder::log!("{:?} -> {:?}", before, self.phase);
        }
        if self.phase == Phase::Failed {
            self.shown = None;
            self.last_shown = None;
        }
        for effect in effects {
            match effect {
                Effect::Open { at, exact } => self.open(shared, c, at, exact),
                Effect::Seek { to, exact } => {
                    let generation = self.seeks.next().0;
                    if let Some(pipe) = &self.pipe {
                        pipe.lock().seek = Some(SeekAsk { to, generation, exact });
                        pipe.poke();
                    }
                    if let Some(prev) = self.shown.take() {
                        self.last_shown = Some(prev);
                    }
                }
                Effect::Clock(anchor) => {
                    self.clock.set(anchor);
                    if let Some(pipe) = &self.pipe {
                        // Synchronize with `pipe.lock()` so a concurrent `pipe.wait()` cannot
                        // miss start/resume/pause/rate transitions while a format drain is staged.
                        drop(pipe.lock());
                        pipe.poke();
                    }
                }
            }
        }
    }

    fn open(&mut self, shared: &Arc<Shared>, c: &Control, at: f64, exact: bool) {
        let weak = Arc::downgrade(shared);
        let job = Job {
            source: shared.source.clone(),
            audio_source: shared.audio.as_ref().map(|a| a.source.clone()),
            kind: shared.kind,
            // Picture times count on through loops; the clip starts at its own time.
            start: c.duration.filter(|d| d.is_finite() && *d > 0.0).map_or(at, |d| at.rem_euclid(d)),
            exact,
            generation: self.seeks.current().0,
            looping: c.looping,
            sound: (!c.muted).then_some(c.volume),
            output_device: c.output_device.clone(),
            notify: Box::new(move || {
                let Some(shared) = weak.upgrade() else { return };
                match shared.kind {
                    Kind::Video => shared.wake_windows(),
                    Kind::Audio => drive(&shared),
                }
            }),
            clock: self.clock.clone(),
            started: rune_core::time::now(),
        };
        self.opened = Some(job.started);
        self.pipe = Some(decoder::start(job));
    }

    /// Mirrors the current phase's buffering state into `Control`, bumping `generation` on change.
    fn sync_buffering(&self, c: &mut Control) -> bool {
        c.sync_buffering(self.phase.is_buffering())
    }

    /// Sound is playing: the clip's clock runs on whether or not it's drawn.
    fn sounding(&self, c: &Control) -> bool {
        !c.muted && self.facts.is_some_and(|f| f.sound.is_some())
    }

    /// Folds the decoder's news and the handle's intent into the phase.
    fn reconcile(&mut self, shared: &Arc<Shared>, c: &mut Control, target: Instant, may_open: bool) {
        let news = self.pipe.as_ref().map(|p| std::mem::take(&mut p.lock().news)).unwrap_or_default();
        for news in news {
            match news {
                News::Opened(facts) => {
                    self.facts = Some(facts);
                    if !c.opened() {
                        c.open(Ok(facts.meta));
                    }
                    self.event(shared, c, Event::Opened);
                }
                News::Picture(picture) => {
                    if let Some(facts) = &mut self.facts {
                        facts.picture = Some(picture);
                    }
                }
                News::Chapters(chapters) => {
                    c.chapters_loaded = true;
                    c.set_chapters(chapters);
                }
                News::VideoStreams(streams) => {
                    c.video_streams_loaded = true;
                    c.set_video_streams(streams);
                }
                News::AudioTracks { tracks, active } => {
                    c.set_audio_tracks(tracks, active);
                    if c.audio_tracks.requested.is_some() && c.audio_tracks.requested != active {
                        self.audio_track_gen = c.audio_tracks.request_gen.wrapping_sub(1);
                    }
                }
                News::AudioTrackSelected(active) => {
                    c.set_active_audio_track(active);
                }
                News::AudioLost => {
                    if let Some(facts) = &mut self.facts {
                        facts.sound = None;
                        facts.meta.sound = false;
                    }
                    if let Some(meta) = &mut c.meta {
                        meta.sound = false;
                    }
                }
                News::Failed(e) => {
                    if decoder::logging() {
                        decoder::log!("failed: {e}");
                    }
                    c.fail(e);
                    self.pipe = None;
                    self.event(shared, c, Event::Failed);
                }
                News::Parked => {
                    self.pipe = None;
                    // Let go while it waited for a seek's picture: it opens again at the seek.
                    let at = if shared.kind == Kind::Audio {
                        machine::audio_paused_clip_time(
                            self.held(shared.kind, target),
                            c.duration,
                            c.looping,
                        )
                    } else {
                        self.shown.unwrap_or_else(|| self.at())
                    };
                    self.event(shared, c, Event::Released { at });
                }
            }
        }
        if c.failed() {
            self.pipe = None;
            self.event(shared, c, Event::Failed);
            return;
        }
        if let (Phase::Playing { clock }, Some(heard)) = (self.phase, self.clock.get())
            && heard != clock
        {
            self.event(shared, c, Event::Synced { clock: heard });
        }
        let lead = machine::play_lead(shared.kind, vsync::period().as_secs_f64() / 2.0);
        match c.pending.take() {
            Some(Pending::Seek(seek)) => {
                self.event(shared, c, Event::Seek { to: seek.at, exact: seek.exact });
            }
            Some(Pending::Step(frames)) => {
                let was_playing = self.playing;
                self.playing = false;
                if let Some(meta) = c.meta {
                    let base = if self.phase.is_seeking() {
                        clip_time(c, self.at())
                    } else if was_playing {
                        clip_time(c, self.held(shared.kind, target))
                    } else {
                        self.presented_clip_time(c).unwrap_or(c.time)
                    };
                    if let Some((next, _)) = meta.step_from(base, frames) {
                        let to = meta.frame_start(next);
                        c.time = to;
                        self.event(shared, c, Event::Step { to });
                    } else if was_playing {
                        let at = self.held(shared.kind, target);
                        self.event(shared, c, Event::Pause { at });
                        self.sync_paused_time(shared.kind, c);
                    }
                } else {
                    // Clip has not opened yet: keep the step until News::Opened delivers Meta.
                    c.pending = Some(Pending::Step(frames));
                    if was_playing {
                        let at = self.held(shared.kind, target);
                        self.event(shared, c, Event::Pause { at });
                    }
                }
            }
            None => {}
        }
        if c.playing() != self.playing {
            self.playing = c.playing();
            let event = if self.playing {
                Event::Play { target, lead, rate: f64::from(c.rate) }
            } else {
                Event::Pause { at: self.held(shared.kind, target) }
            };
            self.event(shared, c, event);
            // Paused without a surface frame updating `c.time` (video on its layer, or audio):
            // mirror the paused position onto the handle here. A layered video's surface gets its
            // picture when the window draws the clip again (`show`).
            self.sync_paused_time(shared.kind, c);
        }
        if c.rate != self.rate {
            self.rate = c.rate;
            self.event(shared, c, Event::Rate { target, rate: f64::from(c.rate) });
        }
        if !shared.video_only
            && self.facts.is_some()
            && c.audio_tracks.request_gen != self.audio_track_gen
            && let Some(pipe) = &self.pipe
        {
            self.audio_track_gen = c.audio_tracks.request_gen;
            if let Some(id) = c.audio_tracks.requested {
                pipe.lock().audio_track = Some(id);
                pipe.poke();
                let pos = clip_time(c, self.held(shared.kind, target));
                if pos > 0.0 && c.pending.is_none() {
                    self.event(shared, c, Event::Seek { to: pos, exact: true });
                }
            }
        }
        if let Some(pipe) = &self.pipe {
            let mut inbox = pipe.lock();
            // Until the clip has opened, whether it has sound isn't known: the decoder keeps
            // the ask it started with. Taking it for "no sound" closed the output the decoder
            // had just opened and deselected the audio stream, which reads from the clip's
            // start when it's selected again.
            let sound = if self.facts.is_some() { self.sounding(c).then_some(c.volume) } else { inbox.sound };
            if inbox.looping != c.looping
                || inbox.sound != sound
                || inbox.output_device != c.output_device
            {
                inbox.looping = c.looping;
                inbox.sound = sound;
                inbox.output_device = c.output_device.clone();
                drop(inbox);
                pipe.poke();
            }
        }
        if let Phase::Idle { .. } = self.phase
            && may_open
            && self.wants_decoder(c.playing(), shared.kind)
        {
            self.event(shared, c, Event::Open { play: c.playing() });
        }
    }

    fn sync_paused_time(&self, kind: Kind, c: &mut Control) {
        let Phase::Paused { at } = self.phase else { return };
        if kind == Kind::Audio {
            c.time = machine::audio_paused_clip_time(at, c.duration, c.looping);
        } else if self.screen != Screen::Surface {
            let clamped = clip_time(c, at);
            c.time = clamped;
            c.presented = Some(clamped);
        }
    }

    /// Whether a frame that draws a clip with no decoder starts one: a clip that plays, one with
    /// no picture yet, and one whose surface is behind what its layer showed. A paused clip with
    /// its picture on the surface keeps it.
    fn wants_decoder(&self, playing: bool, kind: Kind) -> bool {
        playing || (kind == Kind::Video && (self.shown.is_none() || self.screen == Screen::Behind))
    }

    /// The newest picture of the current seek the layer showed.
    fn presented(&self) -> Option<f64> {
        let generation = self.seeks.current().0;
        self.pipe.as_ref().and_then(|pipe| pipe.lock().presented(generation))
    }

    /// Clip-relative presentation timestamp of the picture currently shown on screen (surface or
    /// layer), falling back to the last shown picture while a seek is in flight.
    fn presented_clip_time(&self, c: &Control) -> Option<f64> {
        let live = if self.screen == Screen::Layer { self.presented() } else { None };
        let pts = match (self.shown, live) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
        .or(self.last_shown);
        pts.map(|p| clip_time(c, p)).or(c.presented)
    }

    /// The picture on screen is at least the one the layer showed last (`presented`).
    fn follow_layer(&mut self, presented: Option<f64>) {
        if let Some(pts) = presented {
            let newest = self.shown.map_or(pts, |shown| shown.max(pts));
            self.shown = Some(newest);
            self.last_shown = Some(newest);
        }
    }

    /// The layer no longer shows the pictures. If it did (true), the picture on screen is the
    /// last it showed, and the surface is behind.
    fn leave_layer(&mut self, presented: Option<f64>) -> bool {
        let left = self.screen == Screen::Layer;
        if left {
            self.follow_layer(presented);
            self.screen = Screen::Behind;
        }
        left
    }

    /// Where a pause holds: for video, at the picture on screen; for audio, at the playback
    /// clock's current position. While the layer shows video pictures, and until the surface has
    /// one again, that is the decoder's to say, so the clock stops first: the decoder presents a
    /// picture only under the inbox lock and with the clock running, so nothing is presented after
    /// its answer.
    fn held(&mut self, kind: Kind, target: Instant) -> f64 {
        if kind == Kind::Video && self.screen != Screen::Surface {
            self.clock.set(None);
            let presented = self.presented();
            self.follow_layer(presented);
        }
        self.phase.held_at(kind, self.shown, self.clock.get(), target)
    }

    /// The phase's time, for a pause before any picture showed.
    fn at(&self) -> f64 {
        self.phase.at()
    }

    /// Puts the picture for `target` on the surface and notes where playback stands.
    fn show(&mut self, shared: &Arc<Shared>, c: &mut Control, surface: &NativeSurface, target: Instant, lead: f64) {
        let Some(pipe) = self.pipe.clone() else { return };
        let generation = self.seeks.current().0;
        // The layer shows the pictures: the surface keeps the one it has, so the window has
        // nothing to draw, and playback stands at the newest picture presented.
        if self.screen == Screen::Layer {
            let (presented, ended, audio_end) = {
                let inbox = pipe.lock();
                (inbox.presented(generation), inbox.eos.is_ended(generation), inbox.eos.audio_end(generation))
            };
            self.follow_layer(presented);
            if let (true, Phase::Playing { clock }, Some(shown)) = (ended, self.phase, self.shown) {
                let pos = clock.position(target);
                if pos >= self.end_pos(c, shown, audio_end) {
                    self.end(shared, c, shown, pos);
                }
            }
            return;
        }
        let behind = self.screen == Screen::Behind;
        let pick = match self.phase {
            Phase::Buffering { .. } => Pick::First,
            Phase::Paused { .. } if self.shown.is_none() => Pick::First,
            // The layer showed pictures the surface never got: it gets the one that holds.
            Phase::Paused { at } | Phase::Ended { at } if behind => Pick::Due(at),
            Phase::Playing { clock } => Pick::Due(clock.position(target)),
            _ => Pick::Hold,
        };
        let (picked, dropped) = {
            let mut inbox = pipe.lock();
            let picked = inbox.take(generation, pick);
            (picked, !inbox.unread.is_empty())
        };
        // Room in the queue, or textures to free: the decoder goes on.
        if picked.is_some() || dropped {
            pipe.poke();
        }
        let Some(frame) = picked else {
            // The picture a paused clip holds left the queue: the decoder gets it again.
            if let (true, Phase::Paused { at }) = (behind, self.phase) {
                return self.event(shared, c, Event::Seek { to: clip_time(c, at), exact: true });
            }
            self.check_end(shared, c, &pipe, generation, target);
            return;
        };
        let pts = frame.pts;
        self.put(c, surface, frame);
        if let Phase::Buffering { .. } = self.phase {
            self.event(shared, c, Event::Shown { pts, target, lead, rate: f64::from(c.rate) });
        }
    }

    /// Unwrapped media time at which playback ends once the clip's streams reached EOS.
    fn end_pos(&self, c: &Control, shown: f64, audio_end: Option<f64>) -> f64 {
        let frame = self.facts.map_or(DEFAULT_FRAME, |f| f.meta.frame_step());
        let shown = sanitize_non_neg(shown);
        let end = known_duration(c)
            .map(|d| (shown / d).floor() * d + d)
            .filter(|e| e.is_finite())
            .unwrap_or(shown + frame);
        let end = end.max(shown + frame);
        match audio_end.filter(|a| a.is_finite() && self.sounding(c)) {
            Some(a) => end.max(a),
            None => end,
        }
    }

    /// Playing with nothing due: the end, or a decoder that fell behind. Waiting for a seek's
    /// picture when the decoder ended with none: the clip ends, or holds, where it was asked to
    /// stand.
    fn check_end(&mut self, shared: &Arc<Shared>, c: &mut Control, pipe: &Pipe, generation: u32, target: Instant) {
        let (empty, video_ended, ended, audio_end) = {
            let inbox = pipe.lock();
            (
                inbox.frames.is_empty(),
                inbox.eos.is_video_ended(generation),
                inbox.eos.is_ended(generation),
                inbox.eos.audio_end(generation),
            )
        };
        if !empty {
            return;
        }
        let clock = match self.phase {
            Phase::Playing { clock } => clock,
            Phase::Buffering { at, play: true, .. } if ended => return self.end(shared, c, at, at),
            Phase::Buffering { at, play: false, .. } if ended => return self.event(shared, c, Event::Ended { at }),
            _ => return,
        };
        let pos = clock.position(target);
        // Played from a hold with no picture: nothing is left to show.
        if ended && self.shown.is_none() {
            return self.end(shared, c, clock.pos, pos);
        }
        let frame = self.facts.map_or(DEFAULT_FRAME, |f| f.meta.frame_step());
        let shown = self.shown.unwrap_or(clock.pos);
        if ended {
            if pos >= self.end_pos(c, shown, audio_end) {
                self.end(shared, c, shown, pos);
            }
        } else if !video_ended && pos > shown + frame * 2.0 + 0.1 {
            self.event(shared, c, Event::Stalled { at: shown + frame });
        }
    }

    /// The last picture showed (or the last sound played) and the decoder didn't loop. Looping
    /// turned on since starts the clip again from zero. When the clip's duration is unknown,
    /// `fallback_time` preserves the sanitized playback position instead of resetting to `0.0`.
    fn end(&mut self, shared: &Arc<Shared>, c: &mut Control, at: f64, fallback_time: f64) {
        let observed = known_duration(c).unwrap_or_else(|| sanitize_non_neg(fallback_time));
        if c.observe(observed, true) {
            c.pending = Some(Pending::Seek(Seek::exact(0.0)));
            return;
        }
        self.event(shared, c, Event::Ended { at });
        self.playing = c.playing();
    }

    /// Puts `frame` on the surface.
    fn put(&mut self, c: &mut Control, surface: &NativeSurface, frame: Decoded) {
        let Some(facts) = self.facts else { return };
        let Some(picture) = facts.picture else { return };
        let id = c.next_frame_id();
        let path = match frame.picture {
            Pic::Gpu(planes, value, path) => {
                surface.push_decoded(planes, value, id, picture.format, picture.color, picture.hdr_peak_nits, picture.orient);
                path
            }
            Pic::Cpu(bytes) => {
                if let Err(e) = surface.push_bytes_oriented_with_peak_nits(bytes, id, picture.orient, picture.hdr_peak_nits) {
                    c.fail(e);
                    return;
                }
                crate::video::DecodePath::Software
            }
        };
        c.decode_path = Some(path);
        let duration = facts.meta.duration;
        if duration.is_finite()
            && duration > 0.0
            && self.shown.is_some_and(|s| (s / duration).floor() < (frame.pts / duration).floor())
        {
            // A loop is news for anything showing progress from zero.
            c.generation += 1;
        }
        self.shown = Some(frame.pts);
        self.last_shown = Some(frame.pts);
        self.screen = Screen::Surface;
        let at = clip_time(c, frame.pts);
        c.time = at;
        c.presented = Some(at);
        if let Some(opened) = self.opened.take() {
            rune_core::marks::mark("video.first_frame.shown");
            if decoder::logging() {
                decoder::log!("first picture on the surface at {} us", decoder::us(opened));
            }
        }
    }

    /// Whether frames should keep coming, and when the next is due.
    fn next(&self, c: &Control, now: Instant) -> (bool, Option<Instant>) {
        let Phase::Playing { clock } = self.phase else { return (false, None) };
        let frame = self.facts.map_or(DEFAULT_FRAME, |f| f.meta.frame_step());
        let shown = self.shown.unwrap_or(clock.pos);
        let generation = self.seeks.current().0;
        let (next_frame, video_ended, ended, audio_end) = self.pipe.as_ref().map_or((None, false, false, None), |p| {
            let inbox = p.lock();
            (
                inbox.frames.front().map(|f| f.pts),
                inbox.eos.is_video_ended(generation),
                inbox.eos.is_ended(generation),
                inbox.eos.audio_end(generation),
            )
        });
        let ended_next = || {
            if !ended {
                return (false, None);
            }
            let end = self.end_pos(c, shown, audio_end);
            if self.sounding(c) && audio_end.is_some() && clock.when(end) > now + Duration::from_millis(50) {
                return (false, None);
            }
            (true, Some(clock.when(end).max(now)))
        };
        // The layer shows the pictures: a frame is due only to hear that the clip ended.
        if self.screen == Screen::Layer {
            return ended_next();
        }
        if let Some(pts) = next_frame {
            return (true, Some(clock.when(pts).max(now)));
        }
        if video_ended {
            return ended_next();
        }
        (true, Some(clock.when(shown + frame).max(now)))
    }
}

/// Finite, strictly positive clip duration on `c`, or `None` when unknown.
fn known_duration(c: &Control) -> Option<f64> {
    c.duration.filter(|d| d.is_finite() && *d > 0.0)
}

/// Unwrapped seconds (counting on through loops) as the clip's own time.
fn clip_time(c: &Control, pts: f64) -> f64 {
    match c.duration.filter(|d| d.is_finite() && *d > 0.0) {
        Some(duration) => pts.rem_euclid(duration).min(duration),
        None => pts,
    }
}

#[cfg(test)]
mod buffering_tests;
#[cfg(test)]
mod tests;