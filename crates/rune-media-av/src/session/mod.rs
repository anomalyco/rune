//! Cross-platform system media session and remote transport controls.
//!
//! [`MediaSession`] publishes Now Playing metadata ([`NowPlaying`]) and playback position/rate
//! anchors ([`MediaPlayback`]) to the operating system's lock screen, media center, headset, and
//! Bluetooth/car controls, and queues incoming remote commands ([`MediaCommand`]) with an optional
//! [`rune_core::Waker`].
//!
//! # Platform backends
//!
//! - **macOS** (`macos-media`) and **iOS** (`ios-media`): `MPNowPlayingInfoCenter` and
//!   `MPRemoteCommandCenter` (public `MediaPlayer` APIs). On iOS, active playback also holds a
//!   shared, reference-counted `AVAudioSessionCategoryPlayback` lease that never downgrades an
//!   active `PlayAndRecord` voice session.
//! - **Linux**: MPRIS2 (`org.mpris.MediaPlayer2` and `org.mpris.MediaPlayer2.Player`) over the
//!   session D-Bus via `rune-dbus`.
//! - **Windows** (`windows-media`): `SystemMediaTransportControls` (SMTC) via WinRT and
//!   `ISystemMediaTransportControlsInterop::GetForWindow`.
//! - **Web** (`wasm32-unknown-unknown`, `web-audio`): `navigator.mediaSession`.
//! - **Android**: `android.media.session.MediaSession` via `dev.rune.RuneMediaSession` (API 21+,
//!   AndroidX-free). Apps that need uninterrupted background playback manage their own foreground
//!   `mediaPlayback` service and `MediaStyle` notification, and can read the active token from
//!   `dev.rune.RuneMediaSession.activeToken()`. Re-post that notification after calling
//!   [`MediaSession::set_now_playing`] for a track change so the system media panel in the
//!   notification shade refreshes its metadata. Pass remote cover art as [`MediaArtwork::Bytes`]
//!   rather than an `http(s)://` URL (see [`MediaArtwork::Url`]).
//!
//! # Explicit command registration
//!
//! Only actions passed to [`MediaSession::set_actions`] are enabled on the platform surface. In
//! particular, [`MediaAction::SkipForward`] and [`MediaAction::SkipBackward`] stay disabled unless
//! explicitly requested, so iOS keeps lock-screen and Bluetooth next/previous track buttons instead
//! of replacing them with skip-interval buttons.
//!
//! On macOS, avoid enabling `App::media_keys()` while a [`MediaSession`] is active, or a single
//! hardware media-key press may be delivered twice.

#[cfg(target_os = "android")]
mod android;
#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
))]
mod apple;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(test)]
mod tests;
mod types;
#[cfg(not(any(
    target_os = "android",
    target_os = "linux",
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"),
)))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
mod web;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod windows;

#[cfg(target_os = "android")]
#[doc(hidden)]
pub use android::bridge as android_bridge;

#[cfg(target_os = "android")]
use android as platform;
#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
))]
use apple as platform;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(not(any(
    target_os = "android",
    target_os = "linux",
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"),
)))]
use unsupported as platform;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use web as platform;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use windows as platform;

use crate::lock::lock;
use crate::video::Player;
use rune_core::Waker;
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

pub use types::{
    DEFAULT_SKIP_INTERVAL_SECS, MediaAction, MediaArtwork, MediaCommand, MediaCustomAction,
    MediaPlayback, MediaPlaybackState, MediaRepeatMode, MediaSessionConfig, MediaSessionError,
    NowPlaying,
};
#[cfg(any(target_os = "linux", test))]
use types::{resolve_play_pause, same_track, sanitize_mpris_name};
use types::{ActionSet, RateRange, SkipIntervals, sanitize_non_neg, sanitize_positive};

/// Maximum number of queued remote commands retained before dropping the oldest entry.
const MAX_QUEUED_COMMANDS: usize = 64;

/// Maximum number of custom actions retained by [`MediaSession::set_custom_actions`].
const MAX_CUSTOM_ACTIONS: usize = 16;

/// Maximum encoded artwork byte length passed to native image decoders (16 MiB).
#[allow(dead_code)]
const MAX_ARTWORK_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
struct SinkInner {
    actions: ActionSet,
    rate_range: RateRange,
    custom_ids: Vec<u32>,
    queue: VecDeque<MediaCommand>,
    waker: Option<Waker>,
}

/// Thread-safe bounded FIFO queue and waker shared with platform callbacks.
#[derive(Clone, Default)]
struct CommandSink {
    inner: Arc<Mutex<SinkInner>>,
}

impl CommandSink {
    /// Enqueues `command` if its [`MediaAction`] is currently enabled and wakes the app.
    #[allow(dead_code)]
    fn push(&self, command: MediaCommand) {
        self.push_inner(command, false);
    }

    /// Enqueues `command`, falling back from [`MediaCommand::Play`] or [`MediaCommand::Pause`] to
    /// [`MediaCommand::TogglePlayPause`] when the discrete action is disabled and the toggle is
    /// enabled.
    #[allow(dead_code)]
    fn push_or_toggle(&self, command: MediaCommand) {
        self.push_inner(command, true);
    }

    #[allow(dead_code)]
    fn push_inner(&self, command: MediaCommand, toggle_fallback: bool) {
        let Some(command) = command.sanitized() else {
            return;
        };
        let waker = {
            let mut g = lock(&self.inner);
            let command = match command {
                MediaCommand::Custom(id) if g.custom_ids.contains(&id) => command,
                MediaCommand::Custom(_) => return,
                MediaCommand::SetPlaybackRate(rate)
                    if g.actions.contains(MediaAction::PlaybackRate) =>
                {
                    MediaCommand::SetPlaybackRate(rate.clamp(g.rate_range.min, g.rate_range.max))
                }
                _ if g.actions.contains(command.action()) => command,
                MediaCommand::Play | MediaCommand::Pause
                    if toggle_fallback && g.actions.contains(MediaAction::TogglePlayPause) =>
                {
                    MediaCommand::TogglePlayPause
                }
                _ => return,
            };
            if g.queue.len() >= MAX_QUEUED_COMMANDS {
                g.queue.pop_front();
            }
            g.queue.push_back(command);
            g.waker.clone()
        };
        if let Some(waker) = waker {
            waker();
        }
    }

    fn set_actions(&self, actions: ActionSet) {
        let mut g = lock(&self.inner);
        g.actions = actions;
    }

    fn set_rate_range(&self, range: RateRange) {
        lock(&self.inner).rate_range = range;
    }

    fn set_custom_ids(&self, ids: Vec<u32>) {
        let mut g = lock(&self.inner);
        g.custom_ids = ids;
    }

    #[allow(dead_code)]
    fn actions(&self) -> ActionSet {
        lock(&self.inner).actions
    }

    fn set_waker(&self, waker: Waker) {
        let wake_now = {
            let mut g = lock(&self.inner);
            g.waker = Some(Arc::clone(&waker));
            !g.queue.is_empty()
        };
        if wake_now {
            waker();
        }
    }

    fn pop(&self) -> Option<MediaCommand> {
        lock(&self.inner).queue.pop_front()
    }

    fn drain(&self) -> Vec<MediaCommand> {
        lock(&self.inner).queue.drain(..).collect()
    }
}

trait SessionBackend: Send + Sync {
    fn set_actions(&self, actions: ActionSet, intervals: SkipIntervals);
    fn set_now_playing(&self, metadata: Option<&NowPlaying>);
    fn set_playback(&self, playback: MediaPlayback);
    fn set_repeat_mode(&self, _mode: MediaRepeatMode) {}
    fn set_rate_range(&self, _range: RateRange) {}
    fn set_custom_actions(&self, _actions: &[MediaCustomAction]) {}
    fn set_reserved_actions(&self, _actions: ActionSet) {}
}

#[derive(Default)]
struct SessionState {
    actions: ActionSet,
    intervals: SkipIntervals,
    now_playing: Option<NowPlaying>,
    playback: MediaPlayback,
    repeat_mode: MediaRepeatMode,
    rate_range: RateRange,
    custom_actions: Vec<MediaCustomAction>,
    reserved_actions: ActionSet,
}

struct Shared {
    state: Mutex<SessionState>,
    sink: CommandSink,
    backend: Box<dyn SessionBackend>,
}

/// Handle to the operating system's media session and remote transport controls.
///
/// Clones share one underlying session; dropping the last clone unregisters all remote command
/// handlers and clears published Now Playing state. Keep one `MediaSession` alive across track
/// changes so replacing a [`Player`] does not tear down the lock-screen session.
#[derive(Clone)]
pub struct MediaSession {
    shared: Arc<Shared>,
}

impl fmt::Debug for MediaSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = lock(&self.shared.state);
        f.debug_struct("MediaSession")
            .field("actions", &s.actions.to_vec())
            .field("playback", &s.playback)
            .field("repeat_mode", &s.repeat_mode)
            .field("rate_range", &(s.rate_range.min, s.rate_range.max))
            .field("custom_actions", &s.custom_actions.len())
            .field("reserved_actions", &s.reserved_actions.to_vec())
            .field("has_now_playing", &s.now_playing.is_some())
            .finish_non_exhaustive()
    }
}

impl MediaSession {
    /// Opens a platform media session.
    pub fn open(config: MediaSessionConfig) -> Result<Self, MediaSessionError> {
        let sink = CommandSink::default();
        let backend = platform::open(&config, sink.clone())?;
        Ok(Self::from_backend(backend, sink))
    }

    fn from_backend(backend: Box<dyn SessionBackend>, sink: CommandSink) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(SessionState::default()),
                sink,
                backend,
            }),
        }
    }

    /// Whether this target and active feature set compile a native media-session backend.
    pub fn is_supported() -> bool {
        platform::is_supported()
    }

    /// Registers a waker called from any thread when a remote [`MediaCommand`] arrives.
    ///
    /// If commands are already queued, `waker` is invoked once immediately.
    pub fn set_waker(&self, waker: Waker) {
        self.shared.sink.set_waker(waker);
    }

    /// Replaces the set of enabled remote transport commands.
    ///
    /// Only the listed actions are enabled on the OS surface; all others are disabled.
    pub fn set_actions(&self, actions: &[MediaAction]) {
        let set = ActionSet::from_slice(actions);
        let intervals = {
            let mut s = lock(&self.shared.state);
            if s.actions == set {
                return;
            }
            s.actions = set;
            s.intervals
        };
        self.shared.sink.set_actions(set);
        self.shared.backend.set_actions(set, intervals);
    }

    /// Sets the preferred skip-forward and skip-backward intervals in seconds (default `15.0`).
    ///
    /// Non-finite or non-positive values are ignored.
    pub fn set_skip_intervals(&self, forward_secs: f64, backward_secs: f64) {
        let (actions, intervals) = {
            let mut s = lock(&self.shared.state);
            let next = SkipIntervals {
                forward: sanitize_positive(forward_secs).unwrap_or(s.intervals.forward),
                backward: sanitize_positive(backward_secs).unwrap_or(s.intervals.backward),
            };
            if s.intervals == next {
                return;
            }
            s.intervals = next;
            (s.actions, next)
        };
        self.shared.backend.set_actions(actions, intervals);
    }

    /// Sets or clears the displayed Now Playing metadata.
    pub fn set_now_playing(&self, metadata: Option<NowPlaying>) {
        let metadata = metadata.map(NowPlaying::sanitized);
        {
            let mut s = lock(&self.shared.state);
            if s.now_playing == metadata {
                return;
            }
            s.now_playing.clone_from(&metadata);
        }
        self.shared.backend.set_now_playing(metadata.as_ref());
    }

    /// Updates the playback state, position anchor, and rate.
    pub fn set_playback(&self, playback: MediaPlayback) {
        let playback = playback.sanitized();
        {
            let mut s = lock(&self.shared.state);
            s.playback = playback;
        }
        self.shared.backend.set_playback(playback);
    }

    /// Updates the repeat (loop) mode shown by the operating system.
    ///
    /// Published on Windows (SMTC `AutoRepeatMode`), Linux (MPRIS2 `LoopStatus`), and macOS/iOS
    /// (`MPChangeRepeatModeCommand.currentRepeatType`). Enable [`MediaAction::Repeat`] via
    /// [`set_actions`](Self::set_actions) to advertise the control and receive
    /// [`MediaCommand::SetRepeatMode`].
    pub fn set_repeat_mode(&self, mode: MediaRepeatMode) {
        {
            let mut s = lock(&self.shared.state);
            if s.repeat_mode == mode {
                return;
            }
            s.repeat_mode = mode;
        }
        self.shared.backend.set_repeat_mode(mode);
    }

    /// Sets the supported playback-rate range reported to the operating system (default
    /// `1.0..=1.0`).
    ///
    /// Non-finite, non-positive, or inverted (`min > max`) ranges are ignored; valid bounds are
    /// clamped to `0.01..=64.0`. Incoming [`MediaCommand::SetPlaybackRate`] commands are clamped to
    /// this range. Published on Linux MPRIS2 (`MinimumRate` / `MaximumRate`) and macOS/iOS
    /// (`MPChangePlaybackRateCommand.supportedPlaybackRates`); enable
    /// [`MediaAction::PlaybackRate`] via [`set_actions`](Self::set_actions) to receive rate-change
    /// commands.
    pub fn set_rate_range(&self, min: f32, max: f32) {
        let Some(range) = RateRange::from_bounds(min, max) else {
            return;
        };
        {
            let mut s = lock(&self.shared.state);
            if s.rate_range == range {
                return;
            }
            s.rate_range = range;
        }
        self.shared.sink.set_rate_range(range);
        self.shared.backend.set_rate_range(range);
    }

    /// Replaces the app-defined custom action buttons displayed in the system media panel.
    ///
    /// Currently rendered on Android via `PlaybackState.CustomAction` (API 21+); ignored on other
    /// platforms. Entries with an empty label or missing icon are skipped, duplicate IDs keep the
    /// first entry, and at most 16 actions are retained. Pressing a registered button delivers
    /// [`MediaCommand::Custom`] without needing [`MediaAction::Custom`] in
    /// [`set_actions`](Self::set_actions).
    pub fn set_custom_actions(&self, actions: &[MediaCustomAction]) {
        let mut sanitized = Vec::with_capacity(actions.len().min(MAX_CUSTOM_ACTIONS));
        for action in actions {
            if sanitized.len() >= MAX_CUSTOM_ACTIONS {
                break;
            }
            if !action.is_valid()
                || sanitized.iter().any(|existing: &MediaCustomAction| existing.id == action.id)
            {
                continue;
            }
            sanitized.push(action.clone());
        }
        {
            let mut s = lock(&self.shared.state);
            if s.custom_actions == sanitized {
                return;
            }
            s.custom_actions.clone_from(&sanitized);
        }
        self.shared.sink.set_custom_ids(sanitized.iter().map(|a| a.id).collect());
        self.shared.backend.set_custom_actions(&sanitized);
    }

    /// Reserves empty system media-panel slots for disabled transport actions so custom action
    /// buttons do not shift into their place.
    ///
    /// Only [`MediaAction::PreviousTrack`] and [`MediaAction::NextTrack`] are supported; other
    /// variants are ignored. Both slots are unreserved by default so apps without previous/next
    /// controls can let custom actions occupy those slots.
    ///
    /// On Android 13+, this sets
    /// `android.media.playback.ALWAYS_RESERVE_SPACE_FOR.ACTION_SKIP_TO_PREVIOUS` and
    /// `android.media.playback.ALWAYS_RESERVE_SPACE_FOR.ACTION_SKIP_TO_NEXT` via
    /// `MediaSession.setExtras` (ignored on older Android versions and other platforms). When
    /// custom actions are registered, their extras are updated in the same `PlaybackState` so the
    /// media panel refreshes immediately; without custom actions, Android's media panel picks up
    /// the updated extras on the next playback, action, or notification update.
    pub fn set_reserved_actions(&self, actions: &[MediaAction]) {
        let mut filtered = Vec::with_capacity(2);
        for &action in actions {
            if matches!(action, MediaAction::PreviousTrack | MediaAction::NextTrack) {
                filtered.push(action);
            }
        }
        let set = ActionSet::from_slice(&filtered);
        {
            let mut s = lock(&self.shared.state);
            if s.reserved_actions == set {
                return;
            }
            s.reserved_actions = set;
        }
        self.shared.backend.set_reserved_actions(set);
    }

    /// Syncs playback state, position, buffering stall, and rate from `player`.
    ///
    /// If Now Playing metadata is already set without a duration and `player.duration()` is now
    /// known, the duration is filled in automatically.
    pub fn sync_player(&self, player: &Player) {
        if let Some(dur) = player.duration().and_then(sanitize_non_neg) {
            let updated = {
                let mut s = lock(&self.shared.state);
                if let Some(meta) = s.now_playing.as_mut()
                    && meta.duration.is_none()
                {
                    meta.duration = Some(dur);
                    Some(meta.clone())
                } else {
                    None
                }
            };
            if let Some(meta) = updated {
                self.shared.backend.set_now_playing(Some(&meta));
            }
        }
        self.set_playback(MediaPlayback::from_player(player));
    }

    /// Clears Now Playing metadata and sets playback to [`MediaPlaybackState::Stopped`].
    pub fn clear(&self) {
        self.set_now_playing(None);
        self.set_playback(MediaPlayback::stopped());
    }

    /// Pops the oldest queued remote command, if any.
    pub fn next_command(&self) -> Option<MediaCommand> {
        self.shared.sink.pop()
    }

    /// Drains all queued remote commands in FIFO order.
    pub fn drain_commands(&self) -> Vec<MediaCommand> {
        self.shared.sink.drain()
    }

    /// Returns the currently enabled actions.
    pub fn actions(&self) -> Vec<MediaAction> {
        lock(&self.shared.state).actions.to_vec()
    }

    /// Returns the last published Now Playing metadata, if any.
    pub fn now_playing(&self) -> Option<NowPlaying> {
        lock(&self.shared.state).now_playing.clone()
    }

    /// Returns the last published playback state and position anchor.
    pub fn playback(&self) -> MediaPlayback {
        lock(&self.shared.state).playback
    }

    /// Returns the last published repeat (loop) mode.
    pub fn repeat_mode(&self) -> MediaRepeatMode {
        lock(&self.shared.state).repeat_mode
    }

    /// Returns the configured `(min, max)` playback-rate range (default `(1.0, 1.0)`).
    pub fn rate_range(&self) -> (f32, f32) {
        let r = lock(&self.shared.state).rate_range;
        (r.min, r.max)
    }

    /// Returns the currently registered custom actions.
    pub fn custom_actions(&self) -> Vec<MediaCustomAction> {
        lock(&self.shared.state).custom_actions.clone()
    }

    /// Returns the actions whose media-panel slots stay reserved while disabled.
    pub fn reserved_actions(&self) -> Vec<MediaAction> {
        lock(&self.shared.state).reserved_actions.to_vec()
    }
}
