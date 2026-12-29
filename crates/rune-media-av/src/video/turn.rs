//! The order of one video pull or audio tick, apart from AVFoundation: each piece of news goes
//! to [`step`], and what it asks for goes to a [`Port`], so the order runs in tests with no
//! native player.

use super::Control;
use super::Kind;
use super::Meta;
use super::phases::{Effect, Event, Item, step};
use rune_core::machine::{Attempt, Effects};
use rune_core::time::Instant;

/// What a clip's native side can read and do. Holds no phase of its own.
pub(super) trait Port {
    fn on_main(&mut self) -> bool;
    /// A finished poster load and the attempt it answers, keeping its frame for
    /// [`show_poster`](Self::show_poster).
    fn take_poster(&mut self) -> Option<(Attempt, Result<Meta, String>)>;
    /// Puts the kept frame on the surface, if there is one and a surface to take it. Returns
    /// the shown picture's presentation timestamp when one was pushed.
    fn show_poster(&mut self, next_id: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String>;
    fn ask_poster(&mut self, at: f64, attempt: Attempt);
    /// Returns when the player was made.
    fn make_player(&mut self) -> Result<Instant, String>;
    fn drop_player(&mut self);
    fn unpark(&mut self);
    fn item(&self) -> Item;
    fn orient(&mut self);
    fn item_facts(&self) -> Meta;
    /// Whether the player still holds its objects.
    fn alive(&self) -> bool;
    fn set_muted(&mut self, muted: bool);
    fn set_volume(&mut self, volume: f32);
    fn set_output_device(&mut self, uid: Option<&str>);
    /// Syncs native gapless looping (such as `AVPlayerLooper`) with the handle's `looping` flag.
    fn set_looping(&mut self, _looping: bool) {}
    /// Discovers audio tracks once ready and applies any pending audio-track selection.
    fn sync_audio_tracks(&mut self, _c: &mut Control) {}
    /// Whether the backend currently loops natively without needing `Effect::Restart`.
    fn native_looping(&self) -> bool { false }
    /// Returns `true` once when a native loop wrapped back to the start since the last turn.
    fn take_loop_wrap(&mut self) -> bool { false }
    fn seek_to(&mut self, at: f64, exact: bool);
    /// Starts a zero-tolerance seek to the presented frame's exact native timestamp before
    /// stepping by `frames`, delivering `Event::SnapDone { attempt, finished }` when done.
    /// Returns `false` when native stepping is unavailable (or no native frame timestamp is known),
    /// so the caller falls back to an exact seek immediately.
    fn snap_for_step(&mut self, attempt: Attempt, frames: i32) -> bool;
    /// Steps by `frames` video pictures when the native item supports it; returns `false` to fall
    /// back to an exact `seek_to`.
    fn step_by(&mut self, frames: i32) -> bool;
    fn set_rate(&mut self, rate: f32);
    fn restart(&mut self, rate: f32);
    /// The item time for this frame, and the new frame's item time if one reached the surface.
    fn frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>);
    /// The player's position.
    fn current(&self) -> f64;
    /// Whether the player has stopped at the end of its item. Asked only of one told to run.
    fn stopped(&mut self) -> bool;
    /// Whether a non-local seek is still waiting on its completion handler or target bytes and
    /// must not expire at `SEEK_PATIENCE`.
    fn hold_seek(&self) -> bool { false }
    /// Whether the native player is currently loading or waiting for buffered media to play.
    fn buffering(&self) -> bool { false }
    /// Whether `at` lies outside every non-empty picture segment of the ready video track.
    fn in_picture_gap(&self, _at: f64) -> bool { false }
}

/// How a turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Turn {
    /// Nothing more to do this frame.
    Idle,
    /// Audio still loading: tick until it does, or times out, so a pending seek or play lands.
    Loading,
    /// The player was driven: `Control::active` and `Control::parkable` say what's next.
    Finished,
}

/// Carries out what `step` asked for.
pub(super) fn carry(c: &mut Control, port: &mut impl Port, effects: Effects<Effect>) {
    for effect in effects {
        match effect {
            Effect::AskPoster(at, attempt) => port.ask_poster(at, attempt),
            Effect::ShowPoster => match port.show_poster(&mut || c.next_frame_id()) {
                Ok(Some(shown)) => {
                    step(c, Event::PosterShown { shown });
                }
                Ok(None) => {}
                Err(e) => c.fail(e),
            },
            Effect::MakePlayer => match port.make_player() {
                Ok(created) => {
                    step(c, Event::PlayerMade { created });
                }
                Err(e) => c.fail(e),
            },
            Effect::DropPlayer => port.drop_player(),
            Effect::Orient => port.orient(),
            Effect::ReadFacts => c.open(Ok(port.item_facts())),
            Effect::SetMuted(muted) => port.set_muted(muted),
            Effect::SetVolume(volume) => port.set_volume(volume),
            Effect::SetOutputDevice => port.set_output_device(c.output_device.as_deref()),
            Effect::SeekTo { at, exact } => port.seek_to(at, exact),
            Effect::SnapForStep { attempt, frames } => {
                if !port.snap_for_step(attempt, frames) {
                    send(c, port, Event::SnapDone { attempt, finished: false });
                }
            }
            Effect::StepBy { frames, fallback } => {
                if port.step_by(frames) {
                    step(c, Event::Stepped);
                } else {
                    port.seek_to(fallback, true);
                }
            }
            Effect::SetRate(rate) => port.set_rate(rate),
            Effect::Restart(rate) => port.restart(rate),
        }
    }
}

fn send(c: &mut Control, port: &mut impl Port, event: Event) {
    let effects = step(c, event);
    carry(c, port, effects);
}

/// Mirrors the native player's buffering state into `Control`, bumping `generation` on a change
/// so `set_waker` and views drawing the clip wake while `state()` stays `Playing`.
pub(super) fn sync_buffering(c: &mut Control, port: &impl Port) {
    let next = c.playing() && !c.failed() && !c.ended() && port.buffering();
    if c.buffering != next {
        c.buffering = next;
        c.generation = c.generation.wrapping_add(1);
    }
}

/// Bring the player in line with the handle.
pub(super) fn reconcile(c: &mut Control, port: &mut impl Port, now: Instant) {
    if port.alive() {
        if c.stage.ready() {
            port.set_looping(c.looping && !c.live_stream);
            port.sync_audio_tracks(c);
        }
        send(c, port, Event::Reconcile { now });
    }
}

/// A snap-before-step seek completed (or was interrupted) on the main thread.
pub(super) fn snap_done(c: &mut Control, port: &mut impl Port, attempt: Attempt, finished: bool) {
    if port.alive() {
        send(c, port, Event::SnapDone { attempt, finished });
    }
}

/// Takes a finished poster load: the clip's facts and, for video, its poster frame.
fn take_poster(c: &mut Control, port: &mut impl Port) {
    if let Some((attempt, result)) = port.take_poster() {
        send(c, port, Event::PosterDone { attempt, result });
    }
}

fn follow(c: &mut Control, port: &mut impl Port, frame_time: Option<f64>, now: Instant) {
    let current = port.current();
    let stopped = c.stage.running() && port.stopped();
    if port.take_loop_wrap() {
        // A loop is news for anything showing play counts or progress from zero.
        c.generation += 1;
    }
    let current = if c.looping && !stopped && port.native_looping() {
        // Keep `current` below `phases::follow`'s `duration - 1e-3` end threshold while the native
        // looper owns the seam so a pull in the final millisecond does not emit a pause-and-seek
        // `Effect::Restart`.
        c.duration
            .filter(|d| d.is_finite() && *d > 2e-3)
            .map_or(current, |d| current.min(d - 2e-3))
    } else {
        current
    };
    send(c, port, Event::Follow { current, stopped, frame_time, now });
}

/// One pull of a video, or one tick of audio: take a finished load, make or update the player,
/// pull its frame and follow it to the end.
pub(super) fn turn(c: &mut Control, port: &mut impl Port, now: Instant) -> Turn {
    take_poster(c, port);
    if c.failed() {
        send(c, port, Event::Release);
        return Turn::Idle;
    }
    if !port.on_main() {
        return Turn::Idle;
    }
    let fresh = !c.stage.has_player();
    send(c, port, Event::Pull);
    if !c.stage.has_player() {
        return Turn::Idle;
    }
    if fresh {
        port.unpark();
    }
    let item = port.item();
    send(c, port, Event::Item { item, now });
    if !c.stage.has_player() {
        return Turn::Idle;
    }
    reconcile(c, port, now);
    match (c.kind, c.stage.ready()) {
        (Kind::Video, true) => {
            // While snapping to the already-shown frame before stepping, do not pull or present
            // pixel buffers so the snap cannot flash a frame or clear the step early.
            if !c.stage.snapping() {
                let (item_time, landed) = port.frame(&mut || c.next_frame_id());
                match landed {
                    Ok(Some(shown)) => {
                        step(c, Event::Framed { shown });
                    }
                    Ok(None) => {
                        if c.presented.is_none() && port.in_picture_gap(item_time) {
                            send(c, port, Event::PictureGap { at: item_time });
                        }
                    }
                    Err(e) => {
                        c.fail(e);
                        send(c, port, Event::Release);
                        return Turn::Idle;
                    }
                }
                follow(c, port, Some(item_time), now);
            }
        }
        (Kind::Video, false) => {}
        (Kind::Audio, false) => {
            sync_buffering(c, port);
            return Turn::Loading;
        }
        (Kind::Audio, true) => follow(c, port, None, now),
    }
    if c.is_seeking_stage() && port.hold_seek() {
        step(c, Event::HoldSeek { now });
    }
    step(c, Event::Finish { now });
    sync_buffering(c, port);
    Turn::Finished
}
