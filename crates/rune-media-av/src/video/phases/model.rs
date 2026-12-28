//! Phase, settle, item, event and effect types for [`super::step`].

use crate::video::Meta;
use rune_core::machine::Attempt;
use rune_core::time::Instant;
use std::time::Duration;

/// A seek that never lands stops requesting redraws (or ticks) after this long.
pub(in crate::video) const SEEK_PATIENCE: Duration = Duration::from_secs(2);
/// An audio seek has landed once the player reports a time this close to the target.
const AUDIO_SEEK_SLOP: f64 = 0.25;

/// Whether the clip plays. Loading is apart from this: `play` is intent until the clip opens.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::video) enum Run {
    #[default]
    Paused,
    /// Headless, `anchor` is (runtime clock, playback time) when playback last (re)started.
    Playing { anchor: Option<(f64, f64)> },
    /// Reached the end without looping.
    Ended,
    /// `drawn` once a failed video has been drawn and cleared from its surface.
    Failed { error: String, drawn: bool },
}

/// What stands behind the clip's surface.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::video) enum Stage {
    /// No player, and no poster asked for since the clip was made or since a player that never
    /// showed a frame was released.
    #[default]
    Unasked,
    /// No player, and a poster asked for: a finished one replaces the surface's frame.
    Poster,
    /// No player, and a finished load brings only the clip's facts: the clip is audio, or a
    /// released player's frame stays on the surface.
    Bare,
    /// A player that can't play yet.
    Loading { created: Instant, muted: bool, volume: f32, output: u64 },
    /// A player that can. `rate` was last applied to it (0 = paused); `has_shown` + `shown_at`
    /// pack the presented frame's item time without `Option<f64>`'s extra 8-byte alignment tag;
    /// `cursor` tracks whether the native item's current time stands on that frame's exact start.
    Ready {
        created: Instant,
        output: u64,
        shown_at: f64,
        settle: Settle,
        volume: f32,
        rate: f32,
        muted: bool,
        has_shown: bool,
        cursor: FrameCursor,
    },
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Settle>() <= std::mem::size_of::<Instant>() + 24);
    assert!(std::mem::size_of::<Stage>() <= 2 * std::mem::size_of::<Instant>() + 56);
    assert!(std::mem::size_of::<Stage>() <= 88);
};

/// Whether the native player's current time stands on the presented frame's exact start
/// (`Aligned`, as after native `stepByCount`) or may lie inside a frame (`OffBoundary`, as after
/// a seek, playback, or a seek-based step fallback).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::video) enum FrameCursor {
    #[default]
    OffBoundary,
    Aligned,
}

impl Stage {
    pub(in crate::video) fn has_player(self) -> bool {
        matches!(self, Stage::Loading { .. } | Stage::Ready { .. })
    }

    pub(in crate::video) fn ready(self) -> bool {
        matches!(self, Stage::Ready { .. })
    }

    /// The player was last told to run.
    pub(in crate::video) fn running(self) -> bool {
        matches!(self, Stage::Ready { rate, .. } if rate > 0.0)
    }

    /// Snapping an off-boundary player back to the presented frame's exact start before stepping.
    pub(in crate::video) fn snapping(self) -> bool {
        matches!(self, Stage::Ready { settle: Settle::Snapping { .. }, .. })
    }

    /// Item time of the frame currently on the surface, if any.
    #[inline]
    pub(in crate::video) const fn shown(self) -> Option<f64> {
        match self {
            Self::Ready { has_shown: true, shown_at, .. } => Some(shown_at),
            _ => None,
        }
    }
}

/// Where the player's last seek stands.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::video) enum Settle {
    #[default]
    Still,
    /// Waiting for the frame at `to` (for audio, the position), since `since`.
    Seeking { since: Instant, to: f64 },
    /// A paused seek within the frame on screen: nothing to wait for, but the player may report
    /// the old position until it lands, so the handle's time holds.
    Holding { to: f64 },
    /// Snapping an off-boundary native player to the presented frame's exact start before
    /// stepping by `frames`; guarded by `attempt`.
    Snapping { attempt: Attempt, since: Instant, to: f64, frames: i32 },
}

impl Settle {
    /// A seek to `to`, `same_frame` when it's paused within the frame on screen. It replaces
    /// any earlier seek, as the player cancels that one.
    pub(in crate::video) fn seek(&mut self, to: f64, same_frame: bool, now: Instant) {
        *self = if same_frame { Settle::Holding { to } } else { Settle::Seeking { since: now, to } };
    }

    /// A snap-before-step seek targeting `to` after stepping by `frames`, fenced by `attempt`.
    pub(in crate::video) fn snap(&mut self, attempt: Attempt, to: f64, frames: i32, now: Instant) {
        *self = Settle::Snapping { attempt, since: now, to, frames };
    }

    /// A new frame reached the surface.
    pub(in crate::video) fn framed(&mut self) {
        if let Settle::Seeking { .. } = self {
            *self = Settle::Still;
        }
    }

    /// The player reports `current`. Audio has no frames, so its seek lands at the position;
    /// a hold ends once the player catches up, or when playback moves on from it.
    pub(in crate::video) fn observe(&mut self, current: f64, playing: bool, audio: bool) {
        match *self {
            Settle::Seeking { to, .. } if audio && (current - to).abs() < AUDIO_SEEK_SLOP => *self = Settle::Still,
            Settle::Holding { to } if playing || (current - to).abs() < 1e-3 => *self = Settle::Still,
            _ => {}
        }
    }

    /// Keeps an in-flight seek alive while a non-local source is still waiting for the target's
    /// bytes, resetting its [`SEEK_PATIENCE`] window so the decoder still has time to emit the
    /// frame once the bytes arrive.
    pub(in crate::video) fn hold(&mut self, now: Instant) {
        if let Settle::Seeking { since, .. } = self {
            *since = now;
        }
    }

    /// A seek that hasn't landed by `now` stops being waited for.
    pub(in crate::video) fn expire(&mut self, now: Instant) {
        match *self {
            Settle::Seeking { since, .. } | Settle::Snapping { since, .. }
                if now.saturating_duration_since(since) > SEEK_PATIENCE =>
            {
                *self = Settle::Still;
            }
            _ => {}
        }
    }

    /// The player may still report the position from before the seek.
    pub(in crate::video) fn pending(self) -> bool {
        self != Settle::Still
    }

    /// A frame (or position) is still to come.
    pub(in crate::video) fn waiting(self) -> bool {
        matches!(self, Settle::Seeking { .. } | Settle::Snapping { .. })
    }
}

/// What the player item reports.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::video) enum Item {
    Loading,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::video) enum Event {
    // The handle.
    Play,
    Pause,
    Seek { to: f64, exact: bool },
    /// Pause and step by `frames` video pictures, clamped at the clip's ends.
    Step(i32),
    Rate(f32),
    // The clip's facts, or why there are none.
    Open(Result<Meta, String>),
    Fail(String),
    /// The headless clock reads this.
    Clock(f64),
    /// A pull drew the clip.
    Drawn,
    /// An app warms the page it shows next.
    Preload,
    /// The window loop can load an audio clip.
    LoadAudio,
    /// The poster worker finished the request made under `attempt`: the clip's facts, or why it
    /// couldn't open.
    PosterDone { attempt: Attempt, result: Result<Meta, String> },
    /// A poster frame reached the surface, at this presentation timestamp.
    PosterShown { shown: f64 },
    /// A pull or tick reached a clip that hasn't failed, on the main thread.
    Pull,
    PlayerMade { created: Instant },
    Item { item: Item, now: Instant },
    /// The handle's intent is due at the player.
    Reconcile { now: Instant },
    /// A snap-before-step seek for `attempt` completed (`finished == true`) or was interrupted.
    SnapDone { attempt: Attempt, finished: bool },
    /// Native `stepByCount` ran (rather than falling back to a seek), leaving the cursor aligned.
    Stepped,
    /// A new frame reached the surface, at this item time.
    Framed { shown: f64 },
    /// A ready video player reported `at`, which lies in a span with no picture in its track.
    PictureGap { at: f64 },
    /// The player reports its position, and that it stopped though told to run; `frame_time`
    /// is the frame's item time, for video.
    Follow { current: f64, stopped: bool, frame_time: Option<f64>, now: Instant },
    /// A browser media element reports its position after any in-flight DOM seek.
    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")))]
    WebFollow { current: f64, ended: bool, now: Instant },
    /// A non-local seek is still waiting for target bytes; refresh its settle timer without
    /// clearing it.
    HoldSeek { now: Instant },
    /// The turn is over.
    Finish { now: Instant },
    /// The player goes because the clip failed.
    Release,
    /// The player goes because parked players are over their limit.
    Parked,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::video) enum Effect {
    /// Have the worker open the clip and decode this time, answering under this attempt.
    AskPoster(f64, Attempt),
    /// A finished poster may land on the surface.
    ShowPoster,
    MakePlayer,
    DropPlayer,
    /// The item just became ready: read how its buffers turn upright.
    Orient,
    /// Nothing opened the clip before its item did: read the facts from the item.
    ReadFacts,
    SetMuted(bool),
    SetVolume(f32),
    SetOutputDevice,
    SeekTo { at: f64, exact: bool },
    /// Snap an off-boundary native player to the presented frame's exact start before stepping by
    /// `frames`, reporting completion under `attempt`.
    SnapForStep { attempt: Attempt, frames: i32 },
    /// Step by `frames` on the native item when supported, else fall back to an exact seek to `fallback`.
    StepBy { frames: i32, fallback: f64 },
    /// 0 pauses.
    SetRate(f32),
    /// Back to zero at this rate, for a loop.
    Restart(f32),
}
