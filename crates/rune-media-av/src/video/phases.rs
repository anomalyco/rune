//! A clip's phases as one machine, apart from AVFoundation so they're plain data: whether it
//! plays ([`Run`]), and what stands behind its surface ([`Stage`]): nothing yet, a poster, or a
//! native player and where that player's last seek stands ([`Settle`]). The handle, the clocks,
//! the poster worker and the native player all report to [`step`], and what it asks for comes
//! back as [`Effect`]s, carried out by `turn` or the caller.

mod model;
pub(super) use model::*;

use super::{Control, DEFAULT_FRAME, Kind, Meta, Pending, PlayerState, Seek};
use rune_core::machine::Effects;
use rune_core::time::Instant;
use std::time::Duration;

/// A player item that never becomes ready fails after this long.
pub(super) const LOAD_PATIENCE: Duration = Duration::from_secs(30);

/// Returns `t` when finite and strictly positive, otherwise `0.0`.
#[inline]
pub(super) fn sanitize_non_neg(t: f64) -> f64 {
    if t.is_finite() && t > 0.0 { t } else { 0.0 }
}

/// Returns `Some(d)` when `d` is a finite, strictly positive duration, otherwise `None`.
#[inline]
fn finite_positive_duration(d: f64) -> Option<f64> {
    (d.is_finite() && d > 0.0).then_some(d)
}

#[inline]
fn clear_autoplay_blocked(c: &mut Control) {
    if c.autoplay_blocked {
        c.autoplay_blocked = false;
        c.generation += 1;
    }
}

/// The one place a clip's phases change.
pub(super) fn step(c: &mut Control, event: Event) -> Effects<Effect> {
    match event {
        Event::Play => {
            if c.live_stream && matches!(c.run, Run::Ended) {
                return Effects::none();
            }
            clear_autoplay_blocked(c);
            c.focus_interrupted = false;
            match c.run {
                Run::Failed { .. } => return Effects::none(),
                Run::Ended => {
                    c.pending = Some(Pending::Seek(Seek::exact(0.0)));
                    c.time = 0.0;
                    c.bump_discontinuity();
                }
                Run::Paused | Run::Playing { .. } => {
                    // Playing overrides any unapplied paused step.
                    if matches!(c.pending, Some(Pending::Step(_))) {
                        c.pending = None;
                    }
                }
            }
            if let Stage::Ready { settle, cursor, .. } = &mut c.stage {
                if matches!(*settle, Settle::Snapping { .. }) {
                    *settle = Settle::Still;
                }
                *cursor = FrameCursor::OffBoundary;
            }
            c.play_pending_focus_sync = true;
            c.run = Run::Playing { anchor: None };
        }
        Event::Pause => {
            clear_autoplay_blocked(c);
            c.focus_interrupted = false;
            c.play_pending_focus_sync = false;
            if std::mem::take(&mut c.buffering) {
                c.generation = c.generation.wrapping_add(1);
            }
            if let Run::Playing { .. } = c.run {
                c.run = Run::Paused;
            }
        }
        Event::Seek { to: seconds, exact } => {
            if c.live_stream {
                return Effects::none();
            }
            clear_autoplay_blocked(c);
            let seconds = sanitize_non_neg(seconds);
            let seconds = c.duration.filter(|d| d.is_finite() && *d > 0.0).map_or(seconds, |d| seconds.min(d));
            c.pending = Some(Pending::Seek(Seek { at: seconds, exact }));
            c.time = seconds;
            c.bump_discontinuity();
            if let Stage::Ready { settle, cursor, .. } = &mut c.stage {
                if matches!(*settle, Settle::Snapping { .. }) {
                    *settle = Settle::Still;
                }
                *cursor = FrameCursor::OffBoundary;
            }
            if c.stage.has_player() && c.poster_at.take().is_some() {
                c.posters.next();
            }
            match c.run {
                Run::Ended => c.run = Run::Paused,
                Run::Playing { .. } => c.run = Run::Playing { anchor: None },
                Run::Paused | Run::Failed { .. } => {}
            }
        }
        Event::Step(frames) => {
            if c.kind == Kind::Audio || c.failed() || c.live_stream {
                return Effects::none();
            }
            c.focus_interrupted = false;
            c.play_pending_focus_sync = false;
            if std::mem::take(&mut c.buffering) {
                c.generation = c.generation.wrapping_add(1);
            }
            let was_playing = c.playing();
            if matches!(c.run, Run::Playing { .. } | Run::Ended) {
                c.run = Run::Paused;
            }
            if frames == 0 {
                return Effects::none();
            }
            match c.pending {
                Some(Pending::Step(prev)) => {
                    let total = prev.saturating_add(frames);
                    c.pending = (total != 0).then_some(Pending::Step(total));
                }
                Some(Pending::Seek(seek)) => {
                    if let Some(meta) = c.meta {
                        if let Some((next, _)) = meta.step_from(seek.at, frames) {
                            let at = meta.frame_time(next);
                            c.pending = Some(Pending::Seek(Seek::exact(at)));
                            c.time = at;
                        }
                    } else {
                        let at = (seek.at + f64::from(frames) * DEFAULT_FRAME).max(0.0);
                        c.pending = Some(Pending::Seek(Seek::exact(at)));
                        c.time = at;
                    }
                }
                None => {
                    // When already paused on a known shown frame and not seeking, stepping past
                    // a clip end is an immediate no-op (never enters is_seeking).
                    if !was_playing
                        && !c.is_seeking_stage()
                        && let (Some(meta), Some(shown)) = (c.meta, c.presented)
                        && meta.step_from(shown, frames).is_none()
                    {
                        return Effects::none();
                    }
                    // A newer step supersedes an in-flight snap so its stale completion is ignored
                    // while keeping is_seeking_stage() true until reconcile issues the exact seek.
                    if let Stage::Ready { settle, .. } = &mut c.stage
                        && let Settle::Snapping { since, to, .. } = *settle
                    {
                        *settle = Settle::Seeking { since, to };
                    }
                    c.pending = Some(Pending::Step(frames));
                }
            }
            c.bump_discontinuity();
        }
        Event::Rate(rate) => {
            c.set_rate_value(rate);
            if let Run::Playing { .. } = c.run {
                c.run = Run::Playing { anchor: None };
            }
        }
        Event::Open(Ok(meta)) => opened(c, meta),
        Event::Open(Err(error)) | Event::Fail(error) => failed(c, error),
        Event::Clock(now) => advance(c, now),
        Event::Drawn => {
            if let Run::Failed { drawn, .. } = &mut c.run
                && !*drawn
            {
                *drawn = true;
            }
        }
        Event::Preload => {
            if c.kind != Kind::Audio && c.stage == Stage::Unasked && !c.failed() {
                let at = c.time;
                return ask_poster(c, at);
            }
        }
        Event::LoadAudio => {
            if c.stage == Stage::Unasked && !c.opened() {
                return ask_poster(c, 0.0);
            }
        }
        Event::PosterDone { attempt, result } => {
            // A failed clip never shows a late poster.
            if c.failed() {
                return Effects::none();
            }
            // A request a player or a newer request took over from still brings the clip's facts
            // (its true frame timing), but its frame and its errors are for a time or a surface
            // that has moved on.
            let current = attempt == c.posters.current();
            match result {
                Ok(meta) => {
                    if !c.opened() {
                        opened(c, meta);
                    }
                    // A late poster never covers a frame a player made, or one a seek moved past.
                    let gap_fill = matches!(c.stage, Stage::Ready { has_shown: false, .. })
                        && c.presented.is_none()
                        && c.poster_at.is_some();
                    if current && !overtaken(c) && (c.stage == Stage::Poster || gap_fill) {
                        if c.poster_seeking == Some(attempt) {
                            c.poster_seeking = None;
                        }
                        return Effects::one(Effect::ShowPoster);
                    }
                }
                // Audio's load only opens it: once another open did, its error is old news.
                // A live video player's gap-fill still failing must not fail playback.
                Err(error)
                    if current
                        && !overtaken(c)
                        && ((c.kind == Kind::Video && !c.stage.has_player()) || !c.opened()) =>
                {
                    failed(c, error);
                }
                Err(_) => {}
            }
        }
        Event::PosterShown { shown: at } => {
            if c.kind == Kind::Video && !c.failed() {
                c.presented = Some(c.clamp_time(at));
            }
        }
        Event::Pull => return pull(c),
        Event::PlayerMade { created } => {
            // A fresh player starts at the handle's position.
            if !c.live_stream && c.time > 0.0 && c.pending.is_none() {
                c.pending = Some(Pending::Seek(Seek::exact(c.time)));
            }
            // Posters still in flight are for a surface the player now owns. Audio's load has
            // no surface to lose, so its answer always counts.
            if c.kind == Kind::Video {
                c.posters.next();
                c.poster_at = None;
                c.poster_seeking = None;
            }
            // A fresh player starts on the system output; only a chosen device needs applying.
            let output = if c.output_device.is_some() { c.output_generation.wrapping_sub(1) } else { c.output_generation };
            c.stage = Stage::Loading { created, muted: false, volume: 1.0, output };
        }
        Event::Item { item, now } => return item_reports(c, item, now),
        Event::Reconcile { now } => return reconcile(c, now),
        Event::SnapDone { attempt, finished } => {
            if !c.failed()
                && let Stage::Ready { settle, cursor, .. } = &mut c.stage
                && let Settle::Snapping { attempt: active, since, to, frames } = *settle
                && active == attempt
            {
                *settle = Settle::Seeking { since, to };
                *cursor = FrameCursor::OffBoundary;
                return Effects::one(if finished {
                    Effect::StepBy { frames, fallback: to }
                } else {
                    Effect::SeekTo { at: to, exact: true }
                });
            }
        }
        Event::Stepped => {
            if let Stage::Ready { cursor, .. } = &mut c.stage {
                *cursor = FrameCursor::Aligned;
            }
        }
        Event::Framed { shown: at } => {
            if let Stage::Ready { has_shown, shown_at, settle, .. } = &mut c.stage {
                *has_shown = true;
                *shown_at = at;
                settle.framed();
                if c.poster_at.take().is_some() {
                    c.posters.next();
                }
            }
            if c.kind == Kind::Video && !c.failed() {
                c.presented = Some(c.clamp_time(at));
            }
        }
        Event::PictureGap { at } => {
            if c.kind == Kind::Video
                && !c.failed()
                && matches!(c.stage, Stage::Ready { has_shown: false, .. })
                && c.presented.is_none()
                && c.poster_at.is_none()
            {
                let at = c.clamp_time(at);
                c.posters.next();
                c.poster_at = Some(at);
                return Effects::one(Effect::AskPoster(at, c.posters.current()));
            }
        }
        Event::Follow { current, stopped, frame_time, now } => return follow(c, current, stopped, frame_time, now),
        #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")))]
        Event::WebFollow { current, ended, now } => {
            if let Stage::Ready { settle, .. } = &mut c.stage {
                if c.kind == Kind::Audio || matches!(*settle, Settle::Holding { .. }) {
                    *settle = Settle::Still;
                }
                if !settle.pending() {
                    let restart = c.observe(current, ended);
                    return after_observe(c, restart, now);
                }
            }
        }
        Event::HoldSeek { now } => {
            if let Stage::Ready { settle, .. } = &mut c.stage {
                settle.hold(now);
            }
        }
        Event::Finish { now } => {
            if let Stage::Ready { settle, .. } = &mut c.stage {
                settle.expire(now);
            }
        }
        Event::Release => {
            c.focus_interrupted = false;
            c.play_pending_focus_sync = false;
            c.buffering = false;
            if c.stage.has_player() {
                c.stage = Stage::Bare;
                return Effects::one(Effect::DropPlayer);
            }
        }
        Event::Parked => {
            c.focus_interrupted = false;
            c.play_pending_focus_sync = false;
            c.buffering = false;
            // A video that never showed a frame shows a poster instead.
            let shown = c.stage.shown().is_some();
            if c.stage.has_player() {
                if c.poster_at.take().is_some() {
                    c.posters.next();
                }
                c.stage = if c.kind == Kind::Video && !shown { Stage::Unasked } else { Stage::Bare };
            }
        }
    }
    Effects::none()
}

/// A seek made since the poster request names another time, so its answer is for a time the
/// clip has left even before the next pull asks for the new one. Both times clamp to the clip's
/// length first: a seek past the end lands on the poster's own time, which is the same picture.
fn overtaken(c: &Control) -> bool {
    let clamp = |t: f64| c.duration.filter(|d| d.is_finite() && *d > 0.0).map_or(t, |d| t.min(d));
    c.poster_at.is_some_and(|asked| match c.pending {
        Some(Pending::Seek(target)) => clamp(target.at) != clamp(asked),
        Some(Pending::Step(frames)) => {
            c.meta.is_none_or(|meta| {
                meta.step_from(c.presented.unwrap_or(c.time), frames)
                    .is_some_and(|(next, _)| next != meta.frame_index(asked))
            })
        }
        None => false,
    })
}

fn opened(c: &mut Control, mut meta: Meta) {
    if c.video_only {
        meta.sound = false;
    }
    let duration = if c.live_stream { None } else { finite_positive_duration(meta.duration) };
    c.meta = Some(meta);
    c.duration = duration;
    c.size = meta.size;
    let time = sanitize_non_neg(c.time);
    c.time = duration.map_or(time, |d| time.min(d));
    c.pending = match c.pending {
        Some(Pending::Seek(s)) => {
            let at = sanitize_non_neg(s.at);
            Some(Pending::Seek(Seek { at: duration.map_or(at, |d| at.min(d)), ..s }))
        }
        Some(Pending::Step(frames)) => {
            meta.step_from(c.presented.unwrap_or(c.time), frames).map(|_| Pending::Step(frames))
        }
        None => None,
    };
    c.generation += 1;
}

fn failed(c: &mut Control, error: String) {
    if !c.failed() {
        c.run = Run::Failed { error, drawn: false };
        c.autoplay_blocked = false;
        c.focus_interrupted = false;
        c.play_pending_focus_sync = false;
        c.buffering = false;
        c.poster_seeking = None;
        c.presented = None;
        c.generation += 1;
    }
}

/// Headless clock: playback time follows the runtime clock from the first pull after `play`,
/// `seek` or a rate change.
fn advance(c: &mut Control, now: f64) {
    if !now.is_finite() {
        return;
    }
    let Some(meta) = c.meta else { return };
    let duration = c.duration.filter(|d| d.is_finite() && *d > 0.0);
    match c.pending.take() {
        Some(Pending::Seek(seek)) => {
            let at = sanitize_non_neg(seek.at);
            c.time = duration.map_or(at, |d| at.min(d));
            if let Run::Playing { anchor } = &mut c.run {
                *anchor = None;
            }
        }
        Some(Pending::Step(frames)) => {
            let base = c.presented.unwrap_or(c.time);
            if let Some((next, _)) = meta.step_from(base, frames) {
                c.time = meta.frame_time(next);
            }
        }
        None => {}
    }
    let Run::Playing { anchor } = &mut c.run else { return };
    // A clock behind the anchor (another runtime on this thread) restarts from here.
    let (start_clock, start_time) = match *anchor {
        Some((clock, time)) if clock.is_finite() && clock <= now => (clock, sanitize_non_neg(time)),
        _ => *anchor.insert((now, sanitize_non_neg(c.time))),
    };
    let rate = f64::from(c.rate);
    let rate = if rate.is_finite() && rate > 0.0 { rate } else { 0.0 };
    let t = sanitize_non_neg(start_time + sanitize_non_neg(now - start_clock) * rate);
    match duration {
        Some(d) if t < d => c.time = t,
        Some(d) if c.looping => c.wrap_loop(t % d),
        Some(d) => {
            c.time = d;
            c.run = Run::Ended;
            c.generation += 1;
        }
        None => c.time = t,
    }
}

/// Audio has no poster, so its worker only opens it. Called only while no player runs. A video's
/// request for a new time supersedes the ones before it, which may still be decoding an older
/// time; one for the same time shares their attempt.
fn ask_poster(c: &mut Control, at: f64) -> Effects<Effect> {
    if c.kind == Kind::Video && c.poster_at != Some(at) {
        c.posters.next();
        c.poster_at = Some(at);
    }
    c.stage = if c.kind == Kind::Video { Stage::Poster } else { Stage::Bare };
    Effects::one(Effect::AskPoster(at, c.posters.current()))
}

/// Nothing to do with a player already there. Without one, a paused video shows a poster, with
/// no player and no decoder session; a clip that should play gets one.
fn pull(c: &mut Control) -> Effects<Effect> {
    if c.stage.has_player() {
        return Effects::none();
    }
    if !c.playing() {
        if c.kind == Kind::Video {
            match c.pending.take() {
                Some(Pending::Seek(seek)) => {
                    let effects = ask_poster(c, seek.at);
                    c.poster_seeking = Some(c.posters.current());
                    return effects;
                }
                Some(Pending::Step(frames)) => {
                    if let Some(meta) = c.meta {
                        let base = if c.poster_seeking.is_some() { c.time } else { c.presented.unwrap_or(c.time) };
                        if let Some((next, _)) = meta.step_from(base, frames) {
                            let target = meta.frame_time(next);
                            c.time = target;
                            let effects = ask_poster(c, target);
                            c.poster_seeking = Some(c.posters.current());
                            return effects;
                        }
                    } else {
                        c.pending = Some(Pending::Step(frames));
                        if c.stage == Stage::Unasked {
                            let effects = ask_poster(c, c.time);
                            c.poster_seeking = Some(c.posters.current());
                            return effects;
                        }
                        return Effects::none();
                    }
                }
                None => {}
            }
            if c.stage == Stage::Unasked {
                return ask_poster(c, c.time);
            }
        }
        return Effects::none();
    }
    // Audio opens on the load worker first, which may find it needs decoding (an Ogg clip at a
    // URL with no extension); the worker then drives the clip again, starting a queued play.
    if c.kind == Kind::Audio && !c.opened() {
        if c.stage == Stage::Unasked {
            return ask_poster(c, 0.0);
        }
        return Effects::none();
    }
    Effects::one(Effect::MakePlayer)
}

/// Fails the clip if its item failed or never loaded; marks it ready once it can play.
fn item_reports(c: &mut Control, item: Item, now: Instant) -> Effects<Effect> {
    let (Stage::Loading { created, muted, volume, output } | Stage::Ready { created, muted, volume, output, .. }) = c.stage else { return Effects::none() };
    let failure = match &item {
        Item::Failed(error) => Some(error.clone()),
        Item::Loading if now.saturating_duration_since(created) > LOAD_PATIENCE => {
            Some(format!("timed out loading after {} s", LOAD_PATIENCE.as_secs()))
        }
        _ => None,
    };
    if let Some(error) = failure {
        failed(c, error);
        c.stage = Stage::Bare;
        return Effects::one(Effect::DropPlayer);
    }
    if item == Item::Ready && !c.stage.ready() {
        c.stage = Stage::Ready {
            created,
            output,
            shown_at: 0.0,
            settle: Settle::Still,
            volume,
            rate: 0.0,
            muted,
            has_shown: false,
            cursor: FrameCursor::OffBoundary,
        };
        let mut effects = Effects::one(Effect::Orient);
        // A playlist opens before its tracks are known; the ready item supplies duration and size.
        if !c.opened() || c.duration.is_none() || (c.kind == Kind::Video && c.size.is_none()) {
            effects.push(Effect::ReadFacts);
        }
        return effects;
    }
    Effects::none()
}

/// Brings the player in line with the handle: mute, volume, output device, seek, rate. Seeks wait
/// for the item to be ready, which drops earlier ones.
fn reconcile(c: &mut Control, now: Instant) -> Effects<Effect> {
    let mut effects = Effects::none();
    if let Stage::Loading { muted, .. } | Stage::Ready { muted, .. } = &mut c.stage
        && *muted != c.muted
    {
        *muted = c.muted;
        effects.push(Effect::SetMuted(c.muted));
    }
    if let Stage::Loading { volume, .. } | Stage::Ready { volume, .. } = &mut c.stage
        && *volume != c.volume
    {
        *volume = c.volume;
        effects.push(Effect::SetVolume(c.volume));
    }
    if let Stage::Loading { output, .. } | Stage::Ready { output, .. } = &mut c.stage
        && *output != c.output_generation
    {
        *output = c.output_generation;
        effects.push(Effect::SetOutputDevice);
    }
    let playing = c.playing();
    if let Stage::Ready { rate, settle, has_shown, shown_at, cursor, .. } = &mut c.stage {
        let shown = (*has_shown).then_some(*shown_at);
        match c.pending.take() {
            Some(Pending::Seek(seek)) => {
                *cursor = FrameCursor::OffBoundary;
                effects.push(Effect::SeekTo { at: seek.at, exact: seek.exact });
                // A paused seek within the frame on screen brings no new frame to wait for.
                let same_frame = !playing && c.meta.zip(shown).is_some_and(|(m, shown)| m.frame_index(shown) == m.frame_index(seek.at));
                settle.seek(seek.at, same_frame, now);
            }
            Some(Pending::Step(frames)) => {
                if *rate != 0.0 {
                    *rate = 0.0;
                    *cursor = FrameCursor::OffBoundary;
                    effects.push(Effect::SetRate(0.0));
                }
                let was_waiting = settle.waiting();
                let base = if was_waiting { c.time } else { shown.or(c.presented).unwrap_or(c.time) };
                if let Some(meta) = c.meta {
                    if let Some((next, delta)) = meta.step_from(base, frames) {
                        let target = meta.frame_time(next);
                        c.time = target;
                        if !was_waiting && shown.is_some() {
                            if *cursor == FrameCursor::Aligned {
                                *cursor = FrameCursor::OffBoundary;
                                effects.push(Effect::StepBy { frames: delta, fallback: target });
                                settle.seek(target, false, now);
                            } else {
                                let attempt = c.snaps.next();
                                settle.snap(attempt, target, delta, now);
                                effects.push(Effect::SnapForStep { attempt, frames: delta });
                            }
                        } else {
                            *cursor = FrameCursor::OffBoundary;
                            effects.push(Effect::SeekTo { at: target, exact: true });
                            settle.seek(target, false, now);
                        }
                    }
                } else {
                    let target = (base + f64::from(frames) * DEFAULT_FRAME).max(0.0);
                    c.time = target;
                    *cursor = FrameCursor::OffBoundary;
                    effects.push(Effect::SeekTo { at: target, exact: true });
                    settle.seek(target, false, now);
                }
            }
            None => {}
        }
        let want = if playing { c.rate } else { 0.0 };
        if *rate != want {
            *rate = want;
            if want > 0.0 {
                *cursor = FrameCursor::OffBoundary;
            }
            effects.push(Effect::SetRate(want));
        }
    }
    effects
}

/// Folds the player's position into the state: seeks landing, the end, loops.
fn follow(c: &mut Control, current: f64, stopped: bool, frame_time: Option<f64>, now: Instant) -> Effects<Effect> {
    let playing = c.playing();
    let Stage::Ready { settle, .. } = &mut c.stage else { return Effects::none() };
    let current = sanitize_non_neg(current);
    settle.observe(current, playing, frame_time.is_none());
    // Seeks land asynchronously: until then the player still reports the old position, which
    // may be the end.
    let seeking = settle.pending();
    let at_end = !seeking
        && (c.duration.filter(|d| d.is_finite() && *d > 0.0).is_some_and(|d| current >= (d - 1e-3).max(0.0)) || stopped);
    let time = if seeking {
        c.time
    } else if playing && !at_end {
        frame_time.map(sanitize_non_neg).unwrap_or(current)
    } else {
        current
    };
    let restart = c.observe(time, at_end);
    after_observe(c, restart, now)
}

fn after_observe(c: &mut Control, restart: bool, now: Instant) -> Effects<Effect> {
    let playing = c.playing();
    let Stage::Ready { rate, settle, cursor, .. } = &mut c.stage else { return Effects::none() };
    if restart {
        *rate = c.rate;
        *cursor = FrameCursor::OffBoundary;
        settle.seek(0.0, false, now);
        // A loop is news for anything showing play counts or progress from zero.
        c.generation += 1;
        return Effects::one(Effect::Restart(c.rate));
    }
    if !playing {
        *rate = 0.0;
    }
    Effects::none()
}

impl Control {
    pub(crate) fn state(&self) -> PlayerState {
        if let Run::Failed { error, .. } = &self.run {
            PlayerState::Failed(error.clone())
        } else if self.live_stream && matches!(self.run, Run::Ended) {
            PlayerState::Ended
        } else if self.meta.is_none() {
            PlayerState::Loading
        } else {
            match self.run {
                Run::Playing { .. } => PlayerState::Playing,
                Run::Ended => PlayerState::Ended,
                _ => PlayerState::Ready,
            }
        }
    }
    pub(crate) fn playing(&self) -> bool {
        matches!(self.run, Run::Playing { .. })
    }
    pub(crate) fn failed(&self) -> bool {
        matches!(self.run, Run::Failed { .. })
    }
    pub(crate) fn ended(&self) -> bool {
        matches!(self.run, Run::Ended)
    }
    /// Transitions a live stream to the terminal, non-restartable [`Run::Ended`] state.
    /// No-op when the clip has already failed or ended.
    pub(crate) fn end_live(&mut self) {
        if self.failed() || self.ended() {
            return;
        }
        self.run = Run::Ended;
        self.autoplay_blocked = false;
        self.focus_interrupted = false;
        self.play_pending_focus_sync = false;
        self.buffering = false;
        self.pending = None;
        if let Stage::Ready { rate, settle, .. } = &mut self.stage {
            *rate = 0.0;
            *settle = Settle::Still;
        }
        self.generation += 1;
    }
    pub(crate) fn opened(&self) -> bool {
        self.meta.is_some() || self.failed()
    }
    pub(crate) fn open(&mut self, meta: Result<Meta, String>) {
        step(self, Event::Open(meta));
    }
    pub(crate) fn fail(&mut self, error: String) {
        step(self, Event::Fail(error));
    }
    pub(crate) fn advance_virtual(&mut self, now: f64) {
        step(self, Event::Clock(now));
    }
    pub(crate) fn set_output_device(&mut self, uid: Option<&str>) {
        let uid = uid.filter(|s| !s.is_empty());
        if self.output_device.as_deref() != uid {
            self.output_device = uid.map(str::to_owned);
            self.output_generation = self.output_generation.wrapping_add(1);
        }
    }
    pub(crate) fn next_frame_id(&mut self) -> u64 {
        self.frame_id += 1;
        self.frame_id
    }

    pub(super) fn clamp_time(&self, t: f64) -> f64 {
        let clean = sanitize_non_neg(t);
        self.duration.filter(|d| d.is_finite() && *d > 0.0).map_or(clean, |d| clean.min(d))
    }

    pub(super) fn is_seeking_stage(&self) -> bool {
        self.poster_seeking.is_some()
            || matches!(self.stage, Stage::Ready { settle, .. } if settle.waiting())
    }

    /// Whether a seek or step is still waiting to be carried out or for its picture (or position,
    /// for audio) to land.
    pub(super) fn is_seeking(&self) -> bool {
        if self.failed() {
            return false;
        }
        self.pending.is_some() || self.is_seeking_stage()
    }

    /// Whether the player's own position is the one to read: it runs, and no seek is under way.
    pub(super) fn live(&self) -> bool {
        matches!(self.stage, Stage::Ready { rate, settle, .. } if rate > 0.0 && !settle.waiting())
    }

    /// Whether the clip is playing, seeking or loading (a seek waits for it).
    pub(super) fn active(&self) -> bool {
        if self.live_stream && self.ended() {
            return false;
        }
        match self.stage {
            Stage::Ready { settle, .. } => self.playing() || settle.waiting(),
            _ => true,
        }
    }

    /// Whether the player may be kept only as a parked one.
    pub(super) fn parkable(&self) -> bool {
        self.stage.ready() && !self.active()
    }

    /// The player reports `time`, at the end or not. Returns true when it should restart from
    /// zero.
    pub(super) fn observe(&mut self, time: f64, at_end: bool) -> bool {
        self.time = self.clamp_time(time);
        if self.live_stream && at_end {
            self.end_live();
            return false;
        }
        if !(self.playing() && at_end) {
            return false;
        }
        if self.looping {
            self.wrap_loop(0.0);
            return true;
        }
        self.run = Run::Ended;
        self.buffering = false;
        self.generation += 1;
        false
    }
}

#[cfg(test)]
#[path = "phases_tests.rs"]
mod tests;
