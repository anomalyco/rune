//! Explicit, platform-independent state machines and decode policies shared between the
//! Windows Media Foundation decoder thread and the UI thread (`Inbox` and `Decoder`).
//!
//! Kept free of Win32 / Media Foundation imports so every transition and exhaustive walk runs
//! under `cargo test -p rune-media-av` on every platform.

use rune_core::machine::Effects;
use std::time::Duration;

/// How long before a picture's time the decoder presents it on the clip's layer: the display
/// shows it at the first refresh after.
pub(super) const LAYER_LEAD: Duration = Duration::from_millis(2);

/// Sound samples read in a row while a picture could be read instead. Enough for the sound to
/// gain on the clock at any picture rate (8 AAC packets are about 170 ms of sound), and few
/// enough that sound with a lot to catch up on (after a seek, or right after unmute) never holds
/// the pictures back.
pub(super) const SOUND_BURST: u32 = 8;

/// While muted, the audio stream stays selected and advances this far behind playback so
/// unmuting mid-clip starts at once and in sync without opening a WASAPI output while muted, and
/// without discarding a sample before it would be heard.
pub(super) const MUTE_MARGIN: f64 = 0.1;

/// A layer that presented nothing for this long shows its decoder's next picture however late
/// (`superseded`), so a decoder that can't keep up with the clip still moves.
pub(super) const LAYER_STARVED: Duration = Duration::from_millis(250);

/// DirectComposition layer negotiation and presentation status shared under the `Inbox` lock.
///
/// Generic over `S` (`LayerSurface` on Windows) so all transitions are tested on every host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum LayerChannel<S> {
    /// No layer is requested and no D3D11 layer is attached. `last_presented` outlives the
    /// layer so `unlayer` and `pause` can still ask what picture the layer showed last.
    Off { last_presented: Option<(f64, u32)> },
    /// The window asked for a layer at `ask`; the decoder has not attached a layer yet.
    Requested { ask: (u32, u32), last_presented: Option<(f64, u32)> },
    /// The decoder owns a live layer (`surface`). `ask` is the window's current request
    /// (`None` while teardown awaits `follow_layer`), and `shown` is the `(size, generation)`
    /// of the last picture presented on this layer.
    Active {
        ask: Option<(u32, u32)>,
        surface: S,
        shown: Option<((u32, u32), u32)>,
        last_presented: Option<(f64, u32)>,
    },
    /// This clip cannot use a layer (rotated, software pictures, or a D3D11 layer/blit/present
    /// error). Surface and shown state cannot coexist with refusal; `last_presented` is kept
    /// until `Flush` so `unlayer` still sees the last picture shown before refusal.
    Refused { last_presented: Option<(f64, u32)> },
}

impl<S> Default for LayerChannel<S> {
    fn default() -> Self {
        Self::Off { last_presented: None }
    }
}

/// Snapshot read by the UI thread (`video::windows::layer`) from a `LayerChannel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LayerQuery<S> {
    pub surface: Option<S>,
    pub showing: bool,
    pub refused: bool,
}

/// Action the decoder's `follow_layer` must carry out for the current `LayerChannel` state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LayerAction {
    None,
    Create((u32, u32)),
    Resize((u32, u32)),
    Destroy,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum LayerEvent<S> {
    /// UI updates its desired layer size (`None` means the UI draws the pictures).
    Ask(Option<(u32, u32)>),
    /// Decoder created a new layer exposing `surface`.
    Attach(S),
    /// Decoder destroyed its layer after teardown was requested.
    Detach,
    /// Decoder is about to present `(pts, generation)` on the layer.
    NotePresented { pts: f64, generation: u32 },
    /// Decoder's `swap.Present` succeeded for `(size, generation)`.
    MarkShown { size: (u32, u32), generation: u32 },
    /// Layer creation, resize, blit, or present failed: permanently fall back to UI rendering.
    Refuse,
    /// A seek landed (`Inbox::flush`): reset stale `shown` and `last_presented` atomically
    /// while preserving any live layer handle, ask, or refusal.
    Flush,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LayerEffect {
    /// The ask changed and the decoder thread should be woken (`pipe.poke()`).
    PokeDecoder,
}

pub(super) fn step_layer<S: Copy>(state: &mut LayerChannel<S>, event: LayerEvent<S>) -> Effects<LayerEffect> {
    use LayerChannel as C;
    match (*state, event) {
        (C::Off { last_presented }, LayerEvent::Ask(None)) => {
            *state = C::Off { last_presented };
            Effects::none()
        }
        (C::Off { last_presented }, LayerEvent::Ask(Some(ask))) => {
            *state = C::Requested { ask, last_presented };
            Effects::one(LayerEffect::PokeDecoder)
        }
        (C::Requested { last_presented, .. }, LayerEvent::Ask(None)) => {
            *state = C::Off { last_presented };
            Effects::one(LayerEffect::PokeDecoder)
        }
        (C::Requested { ask: cur, last_presented }, LayerEvent::Ask(Some(next))) => {
            if cur == next {
                Effects::none()
            } else {
                *state = C::Requested { ask: next, last_presented };
                Effects::one(LayerEffect::PokeDecoder)
            }
        }
        (C::Active { ask: cur, surface, shown, last_presented }, LayerEvent::Ask(next)) => {
            if cur == next {
                Effects::none()
            } else {
                *state = C::Active { ask: next, surface, shown, last_presented };
                Effects::one(LayerEffect::PokeDecoder)
            }
        }
        (C::Refused { .. }, LayerEvent::Ask(_)) => Effects::none(),

        (C::Requested { ask, last_presented }, LayerEvent::Attach(surface)) => {
            *state = C::Active { ask: Some(ask), surface, shown: None, last_presented };
            Effects::none()
        }
        (C::Active { ask, last_presented, .. }, LayerEvent::Attach(surface)) => {
            *state = C::Active { ask, surface, shown: None, last_presented };
            Effects::none()
        }
        (C::Off { .. } | C::Refused { .. }, LayerEvent::Attach(_)) => Effects::none(),

        (C::Active { last_presented, .. }, LayerEvent::Detach) => {
            *state = C::Off { last_presented };
            Effects::none()
        }
        (C::Off { .. } | C::Requested { .. } | C::Refused { .. }, LayerEvent::Detach) => Effects::none(),

        (C::Off { .. }, LayerEvent::NotePresented { pts, generation }) => {
            *state = C::Off { last_presented: Some((pts, generation)) };
            Effects::none()
        }
        (C::Requested { ask, .. }, LayerEvent::NotePresented { pts, generation }) => {
            *state = C::Requested { ask, last_presented: Some((pts, generation)) };
            Effects::none()
        }
        (C::Active { ask, surface, shown, .. }, LayerEvent::NotePresented { pts, generation }) => {
            *state = C::Active { ask, surface, shown, last_presented: Some((pts, generation)) };
            Effects::none()
        }
        (C::Refused { .. }, LayerEvent::NotePresented { .. }) => Effects::none(),

        (C::Active { ask, surface, last_presented, .. }, LayerEvent::MarkShown { size, generation }) => {
            *state = C::Active { ask, surface, shown: Some((size, generation)), last_presented };
            Effects::none()
        }
        (C::Off { .. } | C::Requested { .. } | C::Refused { .. }, LayerEvent::MarkShown { .. }) => Effects::none(),

        (state_now, LayerEvent::Refuse) => {
            *state = C::Refused { last_presented: state_now.last_presented() };
            Effects::none()
        }

        (C::Off { .. }, LayerEvent::Flush) => {
            *state = C::Off { last_presented: None };
            Effects::none()
        }
        (C::Requested { ask, .. }, LayerEvent::Flush) => {
            *state = C::Requested { ask, last_presented: None };
            Effects::none()
        }
        (C::Active { ask, surface, .. }, LayerEvent::Flush) => {
            *state = C::Active { ask, surface, shown: None, last_presented: None };
            Effects::none()
        }
        (C::Refused { .. }, LayerEvent::Flush) => {
            *state = C::Refused { last_presented: None };
            Effects::none()
        }
    }
}

impl<S: Copy> LayerChannel<S> {
    fn last_presented(self) -> Option<(f64, u32)> {
        match self {
            Self::Off { last_presented }
            | Self::Requested { last_presented, .. }
            | Self::Active { last_presented, .. }
            | Self::Refused { last_presented } => last_presented,
        }
    }

    /// Status visible to the window after an `Ask`.
    pub(super) fn status(self, running: bool, generation: u32) -> LayerQuery<S> {
        match self {
            Self::Off { .. } | Self::Requested { .. } => {
                LayerQuery { surface: None, showing: false, refused: false }
            }
            Self::Active { ask, surface, shown, .. } => LayerQuery {
                surface: Some(surface),
                showing: running && ask.is_some_and(|size| shown == Some((size, generation))),
                refused: false,
            },
            Self::Refused { .. } => LayerQuery { surface: None, showing: false, refused: true },
        }
    }

    /// Read-only check of whether the layer is active and showing `size` for `generation`.
    pub(super) fn is_showing(self, size: (u32, u32), generation: u32) -> bool {
        matches!(self, Self::Active { ask: Some(ask), shown: Some((shown_size, g)), .. } if ask == size && shown_size == size && g == generation)
    }

    /// The newest picture of `generation` the layer presented, if any.
    pub(super) fn presented(self, generation: u32) -> Option<f64> {
        self.last_presented().filter(|(_, g)| *g == generation).map(|(pts, _)| pts)
    }

    /// Currently requested layer size, or `None` when off, detaching, or refused.
    pub(super) fn ask(self) -> Option<(u32, u32)> {
        match self {
            Self::Requested { ask, .. } => Some(ask),
            Self::Active { ask, .. } => ask,
            Self::Off { .. } | Self::Refused { .. } => None,
        }
    }

    /// True while a live layer is attached and the window still wants pictures presented on it.
    pub(super) fn wants_present(self) -> bool {
        matches!(self, Self::Active { ask: Some(_), .. })
    }

    /// What the decoder's `follow_layer` should do given whether it currently owns a D3D11 layer.
    pub(super) fn follow_action(self, has_layer: bool) -> LayerAction {
        match (self.ask(), has_layer) {
            (Some(size), false) => LayerAction::Create(size),
            (Some(size), true) => LayerAction::Resize(size),
            (None, true) => LayerAction::Destroy,
            (None, false) => LayerAction::None,
        }
    }
}

/// End-of-stream phase for the current seek generation, stored under the `Inbox` lock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum EosPhase {
    /// Streams for the current generation are still open.
    #[default]
    Open,
    /// Video reached EOS for `generation`; trailing audio is still decoding.
    VideoEnded { generation: u32 },
    /// Every controlling stream reached EOS for `generation`. `audio_end` holds the unwrapped
    /// end time of active sound output when it may play past video or duration.
    Ended { generation: u32, audio_end: Option<f64> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum EosEvent {
    /// Video stream hit EOS before all controlling streams finished.
    VideoEnded { generation: u32 },
    /// Every controlling stream hit EOS and the clip is not looping.
    ClipEnded { generation: u32, audio_end: Option<f64> },
    /// Sound output turned off (muted): ends any pending trailing audio drain immediately.
    AudioMuted { generation: u32 },
    /// A seek landed or a loop restarted from 0.
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EosEffect {
    /// Muting cleared an active trailing audio drain after clip EOS: wake the UI.
    WakeUi,
}

pub(super) fn step_eos(state: &mut EosPhase, event: EosEvent) -> Effects<EosEffect> {
    match (*state, event) {
        (_, EosEvent::Reset) => {
            *state = EosPhase::Open;
            Effects::none()
        }
        (EosPhase::Ended { generation: g, .. }, EosEvent::VideoEnded { generation }) if g == generation => {
            Effects::none()
        }
        (_, EosEvent::VideoEnded { generation }) => {
            *state = EosPhase::VideoEnded { generation };
            Effects::none()
        }
        (_, EosEvent::ClipEnded { generation, audio_end }) => {
            *state = EosPhase::Ended { generation, audio_end };
            Effects::none()
        }
        (EosPhase::Ended { generation: g, audio_end: Some(_) }, EosEvent::AudioMuted { generation })
            if g == generation =>
        {
            *state = EosPhase::Ended { generation: g, audio_end: None };
            Effects::one(EosEffect::WakeUi)
        }
        (_, EosEvent::AudioMuted { .. }) => Effects::none(),
    }
}

impl EosPhase {
    pub(super) const fn is_ended(self, generation: u32) -> bool {
        matches!(self, Self::Ended { generation: g, .. } if g == generation)
    }

    pub(super) const fn is_video_ended(self, generation: u32) -> bool {
        matches!(self, Self::VideoEnded { generation: g } | Self::Ended { generation: g, .. } if g == generation)
    }

    pub(super) const fn audio_end(self, generation: u32) -> Option<f64> {
        match self {
            Self::Ended { generation: g, audio_end } if g == generation => audio_end,
            _ => None,
        }
    }
}

/// One Media Foundation stream's selection and EOS status. Replaces parallel `Option<u32>` +
/// `bool` fields so an absent stream can never be marked open or ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum StreamTrack {
    #[default]
    Absent,
    Open { index: u32 },
    Ended { index: u32 },
}

impl StreamTrack {
    pub(super) const fn from_index(index: Option<u32>) -> Self {
        match index {
            Some(index) => Self::Open { index },
            None => Self::Absent,
        }
    }

    pub(super) const fn index(self) -> Option<u32> {
        match self {
            Self::Absent => None,
            Self::Open { index } | Self::Ended { index } => Some(index),
        }
    }

    pub(super) const fn is_present(self) -> bool {
        !matches!(self, Self::Absent)
    }

    pub(super) const fn is_open(self) -> bool {
        matches!(self, Self::Open { .. })
    }

    pub(super) const fn is_ended(self) -> bool {
        matches!(self, Self::Ended { .. })
    }

    pub(super) const fn matches_stream(self, stream: u32) -> bool {
        matches!(self, Self::Open { index } | Self::Ended { index } if index == stream)
    }

    pub(super) fn mark_ended(&mut self) {
        if let Self::Open { index } = *self {
            *self = Self::Ended { index };
        }
    }

    pub(super) fn reopen(&mut self) {
        if let Self::Ended { index } = *self {
            *self = Self::Open { index };
        }
    }
}

/// Where a seek lands. The reader starts at the key frame before the target, so pictures before
/// an exact target are decoded only to reach it. A keyframe seek keeps the first decoded picture
/// unconditionally. An exact target past the clip's last picture keeps none on the first pass: at
/// the stream's end the decoder goes back once for the newest picture it passed (`RetryLast`), so
/// the clip shows its last picture instead of waiting for one that never comes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Landing {
    /// Keyframe seek: keep the first decoded picture returned after `mf::seek`.
    Keyframe,
    /// Exact seek to `target`: drop pictures before `target`, remembering the newest dropped.
    Seeking { target: f64, passed: Option<f64> },
    /// Second pass after an exact seek hit EOS with nothing kept: seek back once to `target`.
    RetryLast { target: f64 },
    /// At least one picture was kept; `skip_before` is `None` for keyframe seeks and
    /// `Some(target)` for exact seeks.
    Landed { skip_before: Option<f64> },
}

impl Landing {
    pub(super) fn at(skip_before: f64) -> Self {
        Self::Seeking { target: skip_before, passed: None }
    }

    /// Keeps the first decoded picture returned after `mf::seek` without decoding forward to a
    /// target time.
    pub(super) fn keyframe() -> Self {
        Self::Keyframe
    }

    pub(super) fn for_seek(target: f64, exact: bool) -> Self {
        if exact { Self::at(target) } else { Self::keyframe() }
    }

    /// Landing state for a seamless loop wrap back to `0.0`: keeps pictures at or after `0.0`
    /// while remaining `landed()` so `next_read` refills active audio before decoding and waiting
    /// on the next pass's first picture.
    pub(super) fn for_loop() -> Self {
        Self::Landed { skip_before: Some(0.0) }
    }

    /// Current exact-seek cutoff, or `None` for a keyframe seek.
    #[cfg(test)]
    pub(super) fn skip_before(&self) -> Option<f64> {
        match *self {
            Self::Keyframe => None,
            Self::Seeking { target, .. } | Self::RetryLast { target } => Some(target),
            Self::Landed { skip_before } => skip_before,
        }
    }

    /// Whether the picture at clip second `time` is kept: the one nearest the target, and all
    /// after it. `frame` is the seconds a picture lasts.
    pub(super) fn keeps(&mut self, time: f64, frame: f64) -> bool {
        match self {
            Self::Keyframe => {
                *self = Self::Landed { skip_before: None };
                true
            }
            Self::Seeking { target, passed } => {
                let t = *target;
                if time + frame * 0.5 >= t {
                    *self = Self::Landed { skip_before: Some(t) };
                    true
                } else {
                    *passed = Some(passed.map_or(time, |p| p.max(time)));
                    false
                }
            }
            Self::RetryLast { target } => {
                let t = *target;
                if time + frame * 0.5 >= t {
                    *self = Self::Landed { skip_before: Some(t) };
                    true
                } else {
                    false
                }
            }
            Self::Landed { skip_before } => skip_before.is_none_or(|t| time + frame * 0.5 >= t),
        }
    }

    /// A picture was kept: the seek has landed.
    pub(super) fn landed(&self) -> bool {
        matches!(self, Self::Landed { .. })
    }

    /// The video stream ended. When no picture was kept, the time of the last one to seek back
    /// to; the landing then keeps that picture. None once a picture was kept, or the second time.
    pub(super) fn ended(&mut self) -> Option<f64> {
        match *self {
            Self::Seeking { passed: Some(last), .. } => {
                *self = Self::RetryLast { target: last };
                Some(last)
            }
            Self::Keyframe | Self::Seeking { passed: None, .. } | Self::RetryLast { .. } | Self::Landed { .. } => None,
        }
    }
}

/// Unwrapped media time before which decoded audio samples are discarded on push.
/// Replaces the `f64::NEG_INFINITY` sentinel previously used while awaiting a keyframe seek.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum AudioSkip {
    /// Keyframe seek on a video clip before its first video keyframe has landed: the cutoff
    /// latches to that keyframe's PTS (or the playback clock if unmuted first).
    AwaitKeyframe,
    /// Drop decoded audio chunks whose end time is at or before `at`.
    Before(f64),
}

impl AudioSkip {
    pub(super) fn for_seek(target: f64, exact: bool, has_video: bool) -> Self {
        if exact || !has_video {
            Self::Before(target)
        } else {
            Self::AwaitKeyframe
        }
    }

    /// Latches the cutoff to the first kept video picture's unwrapped PTS after a keyframe seek.
    pub(super) fn on_video_kept(&mut self, pts: f64) {
        if matches!(*self, Self::AwaitKeyframe) {
            *self = Self::Before(pts);
        }
    }

    /// Advances the cutoff to at least `clock_pos` when unmuting mid-clip.
    pub(super) fn advance_to(&mut self, clock_pos: f64) {
        *self = match *self {
            Self::AwaitKeyframe => Self::Before(clock_pos),
            Self::Before(cur) => Self::Before(cur.max(clock_pos)),
        };
    }

    /// Cutoff passed to `audio::Queue::push` (chunks ending at or before this value are dropped).
    pub(super) fn push_threshold(self) -> f64 {
        match self {
            Self::AwaitKeyframe => f64::NEG_INFINITY,
            Self::Before(t) => t,
        }
    }
}

/// A stream of the clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stream {
    Sound,
    Picture,
}

/// Which stream the decoder reads next; None when it waits. `sound`: the sound output wants
/// more (it holds less than a second ahead). `picture`: the queue has room and a texture is
/// free. `landed`: a picture of the current seek was kept, before which nothing is heard and the
/// pictures come first. `burst`: sound samples read since the last picture (`SOUND_BURST`).
pub(super) fn next_read(sound: bool, picture: bool, landed: bool, burst: u32) -> Option<Stream> {
    match (sound, picture) {
        (false, false) => None,
        (true, false) => Some(Stream::Sound),
        (false, true) => Some(Stream::Picture),
        (true, true) if !landed || burst >= SOUND_BURST => Some(Stream::Picture),
        (true, true) => Some(Stream::Sound),
    }
}

/// Unwrapped media time up to which muted audio may advance without discarding unplayed sound.
/// Caps at both the running clock (so a low-fps clip whose picture queue sits seconds ahead never
/// drops future sound) and the screen's video position (so an undrawn muted clip whose picture
/// queue froze stops advancing and stays ready for resume or parking). `front` is the first
/// queued picture (one frame ahead of screen off the layer; the presented picture on it).
pub(super) fn muted_audio_target(clock_pos: Option<f64>, front: Option<f64>, frame: f64, layered: bool, has_video: bool) -> Option<f64> {
    let video_pos = front.map(|pts| if layered { pts } else { (pts - frame).max(0.0) });
    let pos = match (clock_pos, video_pos) {
        (Some(c), Some(v)) => Some(c.min(v)),
        (None, Some(v)) => Some(v),
        (Some(c), None) if !has_video => Some(c),
        _ => None,
    };
    pos.map(|p| p - MUTE_MARGIN)
}

/// Whether muted audio should read the next sample to stay near playback: true while the stream
/// is still behind `target` (defaulting to `epoch` before any sample was read after a seek or
/// loop, so a clip at the start of a loop never discards its first packet).
pub(super) fn muted_audio_want(audio_pts: Option<f64>, epoch: f64, target: Option<f64>) -> bool {
    target.is_some_and(|t| audio_pts.unwrap_or(epoch) < t)
}

/// Whether every stream that controls the clip's end or loop has reached its end. A muted video
/// keeps its audio stream selected to stay in position for unmute, but still ends or loops with
/// its pictures so trailing muted audio never stalls the end.
pub(super) fn clip_done(video: StreamTrack, audio: StreamTrack, output_open: bool) -> bool {
    !video.is_open() && (!audio.is_open() || (video.is_present() && !output_open))
}

/// Maximum decoded-audio overrun past `epoch + duration` treated as untrimmed lossy-codec
/// priming and final-frame padding (for example, AAC-LC/HE-AAC encoder delay plus a padded final
/// frame, ~29–130 ms) rather than genuinely trailing audio.
pub(super) const LOOP_AUDIO_OVERRUN: f64 = 0.15;

/// Next loop's unwrapped start: `epoch + duration`, extended past `audio_end` only when active
/// audio genuinely trails the clip beyond [`LOOP_AUDIO_OVERRUN`]. Small overruns from untrimmed
/// codec priming/padding stay anchored to `epoch + duration` so video pictures do not hold extra
/// time at the loop seam and `rem_euclid(duration)` clip times do not drift across loops.
pub(super) fn next_loop_epoch(epoch: f64, duration: f64, audio_end: Option<f64>) -> f64 {
    let next = epoch + duration;
    audio_end.filter(|end| end.is_finite() && *end > next + LOOP_AUDIO_OVERRUN).unwrap_or(next)
}

/// Unwrapped cutoff for the next loop's decoded audio: at least `epoch`, and past any
/// already-queued tail from the previous pass so wholly overlapped priming chunks are dropped on
/// push instead of sitting in the playout queue.
pub(super) fn loop_audio_skip(epoch: f64, audio_end: Option<f64>) -> f64 {
    audio_end.filter(|end| end.is_finite()).map_or(epoch, |end| epoch.max(end))
}

/// Unwrapped time when trailing audio or an audio-only clip finishes draining.
pub(super) fn drain_end(epoch: f64, duration: f64, video_end: Option<f64>, audio_end: Option<f64>) -> Option<f64> {
    let duration_end = (duration > 0.0).then_some(epoch + duration);
    [duration_end, video_end, audio_end].into_iter().flatten().reduce(f64::max)
}

/// Whether the layer skips the picture at `pts`: on the clock, now at `pos`, its successor is
/// due too (`frame` is the seconds a picture lasts). `since` is how long ago the layer last
/// presented (None: not yet): after `LAYER_STARVED` it shows the picture anyway.
pub(super) fn superseded(pos: f64, pts: f64, frame: f64, since: Option<Duration>) -> bool {
    pos >= pts + frame && since.is_some_and(|since| since < LAYER_STARVED)
}

/// Margin before a known clip end where seeking may legitimately return immediate EOS with no
/// decoded audio sample (for example, within the final compressed AAC frame).
const EMPTY_AUDIO_EOS_MARGIN: f64 = 0.1;

/// Whether an audio stream reaching `MF_SOURCE_READERF_ENDOFSTREAM` should fail playback instead
/// of ending silently. Media Foundation returns immediate EOS with zero samples on fragmented MP4
/// audio clips that carry a non-zero `elst` edit list without an `mfra` trailer; reporting an
/// error on audio-only clips lets callers detect the failure and fall back.
pub(super) fn empty_audio_eos(audio_only: bool, saw_sample: bool, start: f64, duration: f64) -> bool {
    if !audio_only || saw_sample {
        return false;
    }
    let start = if start.is_finite() { start.max(0.0) } else { 0.0 };
    if start <= 0.0 || !duration.is_finite() {
        return true;
    }
    if duration <= 0.0 {
        return false;
    }
    start + EMPTY_AUDIO_EOS_MARGIN < duration
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
