//! Public data types, command enums, and sanitization helpers for [`MediaSession`](super::MediaSession).

#![forbid(unsafe_code)]

use crate::video::{Player, PlayerState};
use std::fmt;
use std::sync::Arc;

/// Default skip-forward / skip-backward interval in seconds.
pub const DEFAULT_SKIP_INTERVAL_SECS: f64 = 15.0;

/// Minimum playback speed supported by [`MediaSession`](super::MediaSession) and [`Player`].
pub(super) const MIN_PLAYBACK_RATE: f32 = 0.01;
/// Maximum playback speed supported by [`MediaSession`](super::MediaSession) and [`Player`].
pub(super) const MAX_PLAYBACK_RATE: f32 = 64.0;
/// Default lower playback speed bound when [`MediaAction::PlaybackRate`] is enabled.
pub(super) const DEFAULT_MIN_PLAYBACK_RATE: f32 = 0.5;
/// Default upper playback speed bound when [`MediaAction::PlaybackRate`] is enabled.
pub(super) const DEFAULT_MAX_PLAYBACK_RATE: f32 = 2.0;

/// Configuration for opening a [`MediaSession`](super::MediaSession).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MediaSessionConfig {
    /// Stable application identifier (used for the Linux MPRIS2 bus name suffix and the Android
    /// `MediaSession` tag).
    pub app_id: String,
    /// Human-readable application name (used for Linux MPRIS2 `Identity`).
    pub display_name: String,
    /// Optional freedesktop `.desktop` file basename (without `.desktop`) for Linux MPRIS2.
    pub desktop_entry: Option<String>,
    /// Optional Win32 top-level `HWND` (as `isize`) for Windows SMTC. When `None`, Windows picks
    /// the current process's active or first visible top-level window. Ignored on other platforms.
    pub windows_hwnd: Option<isize>,
}

impl MediaSessionConfig {
    /// Creates a configuration with the given application identifier and display name.
    pub fn new(app_id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            display_name: display_name.into(),
            desktop_entry: None,
            windows_hwnd: None,
        }
    }

    /// Sets the freedesktop `.desktop` file basename (without `.desktop`) for Linux MPRIS2.
    pub fn desktop_entry(mut self, entry: impl Into<String>) -> Self {
        let entry = entry.into();
        self.desktop_entry = (!entry.is_empty()).then_some(entry);
        self
    }

    /// Sets the Win32 top-level `HWND` used by Windows `SystemMediaTransportControls`.
    /// Ignored on non-Windows targets.
    pub fn windows_hwnd(mut self, hwnd: isize) -> Self {
        self.windows_hwnd = (hwnd != 0).then_some(hwnd);
        self
    }
}

/// Error returned when opening a [`MediaSession`](super::MediaSession) fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MediaSessionError {
    /// This target or enabled feature set does not include a media-session backend.
    Unsupported,
    /// The platform media-session service is currently unavailable (for example, no D-Bus session
    /// bus on Linux, no browser `navigator.mediaSession`, no Android host context, or no Win32
    /// window handle on Windows).
    Unavailable(String),
    /// The platform backend returned an error while initializing.
    Backend(String),
}

impl fmt::Display for MediaSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("media session is not supported on this target"),
            Self::Unavailable(msg) => write!(f, "media session unavailable: {msg}"),
            Self::Backend(msg) => write!(f, "media session error: {msg}"),
        }
    }
}

impl std::error::Error for MediaSessionError {}

/// Cover artwork associated with a [`NowPlaying`] item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MediaArtwork {
    /// Artwork referenced by a URL (`http(s)://`, `file://`, or `data:`).
    ///
    /// Used by Linux MPRIS2 (`mpris:artUrl`), Web (`MediaMetadata.artwork`), and Android
    /// (`METADATA_KEY_ALBUM_ART_URI`). On Android, the system media panel does not fetch
    /// `http(s)://` URIs (only local URIs such as `content://`, `file://`, or
    /// `android.resource://`), so pass [`MediaArtwork::Bytes`] for remote cover art on Android.
    Url {
        /// Artwork URL.
        url: String,
        /// Optional MIME type (for example `"image/jpeg"` or `"image/png"`).
        mime_type: Option<String>,
    },
    /// Encoded image bytes (PNG, JPEG, or WebP).
    ///
    /// Used by macOS/iOS (`MPMediaItemArtwork`), Android (`BitmapFactory`), and Web (via a
    /// managed `blob:` object URL revoked when replaced or dropped). Payloads larger than 16 MiB
    /// are ignored by platform decoders.
    Bytes {
        /// Encoded image bytes.
        data: Arc<[u8]>,
        /// MIME type (for example `"image/png"` or `"image/jpeg"`).
        mime_type: String,
    },
}

impl MediaArtwork {
    /// Creates artwork from a URL.
    pub fn url(url: impl Into<String>) -> Self {
        Self::Url { url: url.into(), mime_type: None }
    }

    /// Creates artwork from a URL and MIME type.
    pub fn url_with_mime(url: impl Into<String>, mime_type: impl Into<String>) -> Self {
        let mime = mime_type.into();
        Self::Url { url: url.into(), mime_type: (!mime.is_empty()).then_some(mime) }
    }

    /// Creates artwork from encoded image bytes and a MIME type.
    pub fn bytes(data: impl Into<Arc<[u8]>>, mime_type: impl Into<String>) -> Self {
        Self::Bytes { data: data.into(), mime_type: mime_type.into() }
    }
}

/// Metadata displayed on system Now Playing surfaces.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct NowPlaying {
    /// Track or episode title.
    pub title: Option<String>,
    /// Primary artist or creator.
    pub artist: Option<String>,
    /// Album, show, or collection title.
    pub album: Option<String>,
    /// Album artist, when distinct from [`artist`](Self::artist).
    pub album_artist: Option<String>,
    /// Track duration in seconds (finite and non-negative).
    pub duration: Option<f64>,
    /// Optional cover artwork.
    pub artwork: Option<MediaArtwork>,
    /// Optional 1-based track number within the album.
    pub track_number: Option<u32>,
    /// Optional 0-based index of the current item in the playback queue.
    pub queue_index: Option<u32>,
    /// Optional total number of items in the playback queue.
    pub queue_count: Option<u32>,
    /// Optional caller-chosen identifier for the current track (for example, a queue-entry ID).
    ///
    /// On Linux MPRIS2, `mpris:trackid` stays unchanged while `track_id` matches, and advances when
    /// it changes (such as playing the same song twice in a row). When unset, track identity falls
    /// back to `title`, `artist`, `album`, and `track_number`.
    pub track_id: Option<String>,
}

impl NowPlaying {
    /// Creates an empty [`NowPlaying`] descriptor.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the track title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the primary artist.
    pub fn artist(mut self, artist: impl Into<String>) -> Self {
        self.artist = Some(artist.into());
        self
    }

    /// Sets the album title.
    pub fn album(mut self, album: impl Into<String>) -> Self {
        self.album = Some(album.into());
        self
    }

    /// Sets the album artist.
    pub fn album_artist(mut self, album_artist: impl Into<String>) -> Self {
        self.album_artist = Some(album_artist.into());
        self
    }

    /// Sets the duration in seconds. Non-finite and negative values are ignored.
    pub fn duration(mut self, seconds: f64) -> Self {
        self.duration = sanitize_non_neg(seconds);
        self
    }

    /// Sets the cover artwork.
    pub fn artwork(mut self, artwork: MediaArtwork) -> Self {
        self.artwork = Some(artwork);
        self
    }

    /// Sets the 1-based track number (`0` clears it).
    pub fn track_number(mut self, number: u32) -> Self {
        self.track_number = (number > 0).then_some(number);
        self
    }

    /// Sets the 0-based queue index and total queue length.
    pub fn queue(mut self, index: u32, count: u32) -> Self {
        if count > 0 {
            self.queue_index = Some(index.min(count - 1));
            self.queue_count = Some(count);
        } else {
            self.queue_index = None;
            self.queue_count = None;
        }
        self
    }

    /// Sets an optional caller-chosen identifier for the current track.
    ///
    /// Empty strings clear the identifier. See the `track_id` field for how Linux MPRIS2 uses it.
    pub fn track_id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        self.track_id = (!id.is_empty()).then_some(id);
        self
    }

    pub(super) fn sanitized(mut self) -> Self {
        self.duration = self.duration.and_then(sanitize_non_neg);
        self.track_number = self.track_number.filter(|&n| n > 0);
        self.track_id = self.track_id.filter(|id| !id.is_empty());
        if let Some(count) = self.queue_count {
            if count == 0 {
                self.queue_index = None;
                self.queue_count = None;
            } else if let Some(idx) = self.queue_index {
                self.queue_index = Some(idx.min(count - 1));
            }
        }
        self
    }
}

/// High-level playback state reported to the operating system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MediaPlaybackState {
    /// No active playback.
    #[default]
    Stopped,
    /// Actively advancing playback.
    Playing,
    /// Paused at a known position.
    Paused,
    /// Waiting for media data to buffer. Reported with an effective speed of `0.0` so system
    /// lock-screen clocks do not drift ahead during a stall. On Android, Linux, macOS, and Windows,
    /// this is reported as playing at speed `0.0` so the pause button and play/pause media key
    /// pause the stalled track. On Web, it stays reported as `"paused"` because W3C
    /// `setPositionState` rejects a zero `playbackRate`.
    Buffering,
}

/// Playback state and position anchor reported to the operating system.
///
/// System media panels advance their own clock from `(position, effective_rate)`. Call
/// [`MediaSession::set_playback`](super::MediaSession::set_playback) (or [`MediaSession::sync_player`](super::MediaSession::sync_player)) on state changes, seeks,
/// stalls, and rate changes rather than streaming updates every frame.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct MediaPlayback {
    /// Current playback state.
    pub state: MediaPlaybackState,
    /// Playback position anchor in seconds (finite and `>= 0.0`).
    pub position: f64,
    /// Configured playback rate while playing (for example `1.0`).
    pub rate: f32,
}

impl Default for MediaPlayback {
    fn default() -> Self {
        Self::stopped()
    }
}

impl MediaPlayback {
    /// Stopped playback at position `0.0`.
    pub const fn stopped() -> Self {
        Self { state: MediaPlaybackState::Stopped, position: 0.0, rate: 1.0 }
    }

    /// Active playback starting from `position` seconds at `rate`.
    pub fn playing(position: f64, rate: f32) -> Self {
        Self {
            state: MediaPlaybackState::Playing,
            position: sanitize_non_neg(position).unwrap_or(0.0),
            rate: sanitize_rate(rate),
        }
    }

    /// Paused playback at `position` seconds.
    pub fn paused(position: f64) -> Self {
        Self {
            state: MediaPlaybackState::Paused,
            position: sanitize_non_neg(position).unwrap_or(0.0),
            rate: 1.0,
        }
    }

    /// Buffering/stalled playback at `position` seconds (effective speed `0.0`).
    pub fn buffering(position: f64) -> Self {
        Self {
            state: MediaPlaybackState::Buffering,
            position: sanitize_non_neg(position).unwrap_or(0.0),
            rate: 1.0,
        }
    }

    /// Snapshots playback state, position, buffering stall, and rate from a [`Player`].
    pub fn from_player(player: &Player) -> Self {
        let pos = player.time();
        match player.state() {
            PlayerState::Playing => {
                if player.is_buffering() {
                    Self::buffering(pos)
                } else {
                    Self::playing(pos, player.rate())
                }
            }
            PlayerState::Loading => {
                if player.is_playing() {
                    Self::buffering(pos)
                } else {
                    Self::paused(pos)
                }
            }
            PlayerState::Ready => Self::paused(pos),
            PlayerState::Ended | PlayerState::Failed(_) | _ => Self::stopped(),
        }
    }

    /// Actual clock speed to report to the OS: `rate` while [`MediaPlaybackState::Playing`], and
    /// `0.0` while paused, buffering, or stopped.
    pub fn effective_rate(&self) -> f64 {
        if self.state == MediaPlaybackState::Playing {
            f64::from(sanitize_rate(self.rate))
        } else {
            0.0
        }
    }

    pub(super) fn sanitized(self) -> Self {
        Self {
            state: self.state,
            position: if self.state == MediaPlaybackState::Stopped {
                0.0
            } else {
                sanitize_non_neg(self.position).unwrap_or(0.0)
            },
            rate: sanitize_rate(self.rate),
        }
    }
}

/// Repeat (loop) mode reported to and requested by the operating system.
///
/// Supported on Windows (SMTC `AutoRepeatMode`), Linux (MPRIS2 `LoopStatus`), and macOS/iOS
/// (`MPChangeRepeatModeCommand.currentRepeatType`). Android's `MediaSession` has no built-in
/// repeat button in the system panel; use
/// [`MediaSession::set_custom_actions`](super::MediaSession::set_custom_actions) there instead.
/// Web's `navigator.mediaSession` has no repeat-mode API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MediaRepeatMode {
    /// Do not repeat after the track or queue finishes.
    #[default]
    Off,
    /// Repeat the current track.
    One,
    /// Repeat the entire playback queue or playlist.
    All,
}

/// An app-defined button displayed in the system media panel.
///
/// Currently rendered on Android via `PlaybackState.CustomAction` (API 21+); ignored on other
/// platforms. Register actions with
/// [`MediaSession::set_custom_actions`](super::MediaSession::set_custom_actions); pressing one
/// delivers [`MediaCommand::Custom`] with its [`id`](Self::id).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MediaCustomAction {
    /// Caller-chosen identifier returned in [`MediaCommand::Custom`].
    pub id: u32,
    /// Human-readable label and accessibility description shown by the system panel.
    pub label: String,
    /// Drawable resource name in the app's Android `res/drawable` without extension (for example
    /// `"ic_repeat_one"`).
    ///
    /// Resolved with `Resources.getIdentifier(name, "drawable", packageName)` on Android. Ignored
    /// when [`android_icon_res`](Self::android_icon_res) is non-zero.
    pub icon: String,
    /// Optional raw Android `@DrawableRes` resource ID (for example from `R.drawable.*`). When
    /// non-zero, Android uses it directly instead of resolving [`icon`](Self::icon).
    pub android_icon_res: u32,
}

impl MediaCustomAction {
    /// Creates a custom action whose icon is resolved by Android drawable resource name (for
    /// example `"ic_repeat_one"`).
    pub fn new(id: u32, label: impl Into<String>, icon: impl Into<String>) -> Self {
        Self { id, label: label.into(), icon: icon.into(), android_icon_res: 0 }
    }

    /// Creates a custom action with a raw Android `@DrawableRes` resource ID.
    pub fn with_android_icon_res(id: u32, label: impl Into<String>, icon_res: u32) -> Self {
        Self { id, label: label.into(), icon: String::new(), android_icon_res: icon_res }
    }

    pub(super) fn is_valid(&self) -> bool {
        !self.label.is_empty() && (!self.icon.is_empty() || self.android_icon_res != 0)
    }
}

/// A remote transport capability that an app can explicitly enable on a [`MediaSession`](super::MediaSession).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MediaAction {
    /// Start or resume playback.
    Play,
    /// Pause playback.
    Pause,
    /// Toggle between playing and paused (headset single-button press).
    TogglePlayPause,
    /// Stop playback.
    Stop,
    /// Advance to the next track in the queue.
    NextTrack,
    /// Return to the previous track in the queue.
    PreviousTrack,
    /// Seek to an absolute timestamp.
    SeekTo,
    /// Skip forward by an interval. On iOS, enabling this can replace the lock-screen next-track
    /// button, so enable it only for spoken-word/podcast-style players.
    SkipForward,
    /// Skip backward by an interval. On iOS, enabling this can replace the lock-screen
    /// previous-track button, so enable it only for spoken-word/podcast-style players.
    SkipBackward,
    /// Change the repeat (loop) mode (Windows SMTC, Linux MPRIS2, macOS/iOS).
    Repeat,
    /// Bring the application window to the front (Linux MPRIS2 `Raise`).
    Raise,
    /// Quit the application (Linux MPRIS2 `Quit`).
    Quit,
    /// Category returned by [`MediaCommand::action`] for [`MediaCommand::Custom`].
    ///
    /// Custom actions are registered and gated by
    /// [`MediaSession::set_custom_actions`](super::MediaSession::set_custom_actions); callers do
    /// not need to also include this variant in `set_actions`.
    Custom,
    /// Change playback speed (Linux MPRIS2 `Rate`, Windows SMTC `PlaybackRateChangeRequested`,
    /// macOS/iOS `changePlaybackRateCommand`, Android API 29+ `ACTION_SET_PLAYBACK_SPEED`).
    ///
    /// Bounds are configured with
    /// [`MediaSession::set_playback_rate_range`](super::MediaSession::set_playback_rate_range)
    /// (default `0.5..=2.0`). While disabled, Linux MPRIS2 advertises `MinimumRate = 1.0` and
    /// `MaximumRate = 1.0`.
    PlaybackRate,
}

impl MediaAction {
    pub(super) const ALL: [Self; 14] = [
        Self::Play,
        Self::Pause,
        Self::TogglePlayPause,
        Self::Stop,
        Self::NextTrack,
        Self::PreviousTrack,
        Self::SeekTo,
        Self::SkipForward,
        Self::SkipBackward,
        Self::Repeat,
        Self::Raise,
        Self::Quit,
        Self::Custom,
        Self::PlaybackRate,
    ];

    pub(super) const fn bit(self) -> u16 {
        match self {
            Self::Play => 1 << 0,
            Self::Pause => 1 << 1,
            Self::TogglePlayPause => 1 << 2,
            Self::Stop => 1 << 3,
            Self::NextTrack => 1 << 4,
            Self::PreviousTrack => 1 << 5,
            Self::SeekTo => 1 << 6,
            Self::SkipForward => 1 << 7,
            Self::SkipBackward => 1 << 8,
            Self::Repeat => 1 << 9,
            Self::Raise => 1 << 10,
            Self::Quit => 1 << 11,
            Self::Custom => 1 << 12,
            Self::PlaybackRate => 1 << 13,
        }
    }
}

/// Compact bitset of enabled [`MediaAction`]s shared across backends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ActionSet(u16);

impl ActionSet {
    pub(super) fn from_slice(actions: &[MediaAction]) -> Self {
        let mut bits = 0u16;
        for &action in actions {
            bits |= action.bit();
        }
        Self(bits)
    }

    pub(super) const fn contains(self, action: MediaAction) -> bool {
        (self.0 & action.bit()) != 0
    }

    #[allow(dead_code)]
    pub(super) const fn bits(self) -> u16 {
        self.0
    }

    pub(super) fn to_vec(self) -> Vec<MediaAction> {
        MediaAction::ALL.into_iter().filter(|&a| self.contains(a)).collect()
    }
}

/// A remote transport command received from the operating system.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum MediaCommand {
    /// Start or resume playback.
    Play,
    /// Pause playback.
    Pause,
    /// Toggle between playing and paused.
    TogglePlayPause,
    /// Stop playback.
    Stop,
    /// Advance to the next track.
    NextTrack,
    /// Return to the previous track.
    PreviousTrack,
    /// Seek to an absolute position in seconds (`>= 0.0`, finite).
    SeekTo(f64),
    /// Skip forward by the requested number of seconds, if provided by the platform.
    SkipForward(Option<f64>),
    /// Skip backward by the requested number of seconds, if provided by the platform.
    SkipBackward(Option<f64>),
    /// Change the repeat (loop) mode to the requested value.
    SetRepeatMode(MediaRepeatMode),
    /// Bring the application window to the front (Linux MPRIS2 `Raise`).
    Raise,
    /// Quit the application (Linux MPRIS2 `Quit`).
    Quit,
    /// Trigger an app-defined custom action registered via
    /// [`MediaSession::set_custom_actions`](super::MediaSession::set_custom_actions).
    Custom(u32),
    /// Change the playback speed multiplier (finite and `> 0.0`, clamped to the session's
    /// configured playback rate range).
    SetPlaybackRate(f32),
}

impl MediaCommand {
    /// Returns the [`MediaAction`] corresponding to this command.
    pub const fn action(&self) -> MediaAction {
        match self {
            Self::Play => MediaAction::Play,
            Self::Pause => MediaAction::Pause,
            Self::TogglePlayPause => MediaAction::TogglePlayPause,
            Self::Stop => MediaAction::Stop,
            Self::NextTrack => MediaAction::NextTrack,
            Self::PreviousTrack => MediaAction::PreviousTrack,
            Self::SeekTo(_) => MediaAction::SeekTo,
            Self::SkipForward(_) => MediaAction::SkipForward,
            Self::SkipBackward(_) => MediaAction::SkipBackward,
            Self::SetRepeatMode(_) => MediaAction::Repeat,
            Self::Raise => MediaAction::Raise,
            Self::Quit => MediaAction::Quit,
            Self::Custom(_) => MediaAction::Custom,
            Self::SetPlaybackRate(_) => MediaAction::PlaybackRate,
        }
    }

    /// Applies a single-track transport command directly to `player`.
    ///
    /// Returns `true` if handled (`Play`, `Pause`, `TogglePlayPause`, `Stop`, `SeekTo`,
    /// `SkipForward`, `SkipBackward`, `SetPlaybackRate`), or `false` for queue- or app-level
    /// commands (`NextTrack`, `PreviousTrack`, `SetRepeatMode`, `Raise`, `Quit`, `Custom`) that
    /// the application handles itself.
    pub fn apply(&self, player: &Player) -> bool {
        match *self {
            Self::Play => player.play(),
            Self::Pause => player.pause(),
            Self::TogglePlayPause => {
                if player.is_playing() {
                    player.pause();
                } else {
                    player.play();
                }
            }
            Self::Stop => {
                player.pause();
                player.seek(0.0);
            }
            Self::SeekTo(seconds) => {
                if let Some(secs) = sanitize_non_neg(seconds) {
                    player.seek(secs);
                }
            }
            Self::SkipForward(delta) => {
                let step = delta.and_then(sanitize_positive).unwrap_or(DEFAULT_SKIP_INTERVAL_SECS);
                player.seek((player.time() + step).max(0.0));
            }
            Self::SkipBackward(delta) => {
                let step = delta.and_then(sanitize_positive).unwrap_or(DEFAULT_SKIP_INTERVAL_SECS);
                player.seek((player.time() - step).max(0.0));
            }
            Self::SetPlaybackRate(rate) => {
                if let Some(rate) = sanitize_positive_rate(rate) {
                    player.set_rate(rate);
                }
            }
            Self::NextTrack
            | Self::PreviousTrack
            | Self::SetRepeatMode(_)
            | Self::Raise
            | Self::Quit
            | Self::Custom(_) => return false,
        }
        true
    }

    pub(super) fn sanitized(self) -> Option<Self> {
        match self {
            Self::SeekTo(secs) => sanitize_non_neg(secs).map(Self::SeekTo),
            Self::SkipForward(delta) => Some(Self::SkipForward(delta.and_then(sanitize_positive))),
            Self::SkipBackward(delta) => {
                Some(Self::SkipBackward(delta.and_then(sanitize_positive)))
            }
            Self::SetPlaybackRate(rate) => sanitize_positive_rate(rate).map(Self::SetPlaybackRate),
            other => Some(other),
        }
    }
}

/// Preferred skip intervals in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SkipIntervals {
    pub(super) forward: f64,
    pub(super) backward: f64,
}

impl Default for SkipIntervals {
    fn default() -> Self {
        Self { forward: DEFAULT_SKIP_INTERVAL_SECS, backward: DEFAULT_SKIP_INTERVAL_SECS }
    }
}

/// Allowed playback speed range (`MIN_PLAYBACK_RATE <= min <= 1.0 <= max <= MAX_PLAYBACK_RATE`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PlaybackRateRange {
    pub(super) min: f32,
    pub(super) max: f32,
}

impl Default for PlaybackRateRange {
    fn default() -> Self {
        Self { min: DEFAULT_MIN_PLAYBACK_RATE, max: DEFAULT_MAX_PLAYBACK_RATE }
    }
}

impl PlaybackRateRange {
    #[allow(dead_code)]
    pub(super) fn clamp(self, rate: f32) -> f32 {
        rate.clamp(self.min, self.max)
    }
}

/// Discrete playback rate stops intersected with `range` (always including `min`, `1.0`, and
/// `max`) for platform APIs such as Apple's `MPChangePlaybackRateCommand.supportedPlaybackRates`.
#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    test
))]
pub(super) fn supported_playback_rates(range: PlaybackRateRange) -> Vec<f32> {
    const STANDARD_STOPS: [f32; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];
    let mut rates = Vec::with_capacity(STANDARD_STOPS.len() + 2);
    rates.push(range.min);
    for &stop in &STANDARD_STOPS {
        if stop >= range.min && stop <= range.max {
            rates.push(stop);
        }
    }
    rates.push(range.max);
    rates.sort_by(f32::total_cmp);
    rates.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
    rates
}

pub(super) fn sanitize_non_neg(value: f64) -> Option<f64> {
    (value.is_finite() && value >= 0.0).then_some(value)
}

pub(super) fn sanitize_positive(value: f64) -> Option<f64> {
    (value.is_finite() && value > 0.0).then_some(value)
}

pub(super) fn sanitize_positive_rate(rate: f32) -> Option<f32> {
    (rate.is_finite() && rate > 0.0).then(|| rate.clamp(MIN_PLAYBACK_RATE, MAX_PLAYBACK_RATE))
}

pub(super) fn sanitize_min_rate(rate: f32) -> Option<f32> {
    (rate.is_finite() && rate > 0.0).then(|| rate.clamp(MIN_PLAYBACK_RATE, 1.0))
}

pub(super) fn sanitize_max_rate(rate: f32) -> Option<f32> {
    (rate.is_finite() && rate > 0.0).then(|| rate.clamp(1.0, MAX_PLAYBACK_RATE))
}

fn sanitize_rate(rate: f32) -> f32 {
    sanitize_positive_rate(rate).unwrap_or(1.0)
}

/// Whether `prev` and `next` refer to the same logical track for MPRIS2 `mpris:trackid`.
///
/// Later updates that only fill in duration, artwork, or queue position keep the same track ID so
/// in-flight `SetPosition` calls are not dropped.
#[cfg(any(target_os = "linux", test))]
pub(super) fn same_track(prev: Option<&NowPlaying>, next: &NowPlaying) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    if prev.track_id.is_some() || next.track_id.is_some() {
        return prev.track_id == next.track_id;
    }
    prev.title == next.title
        && prev.artist == next.artist
        && prev.album == next.album
        && prev.track_number == next.track_number
}

/// Resolves an MPRIS2 `PlayPause` call against the enabled actions and current playback state.
///
/// A buffering track still counts as active playback so pressing play/pause pauses the stall.
#[cfg(any(target_os = "linux", test))]
pub(super) fn resolve_play_pause(actions: ActionSet, state: MediaPlaybackState) -> MediaCommand {
    if actions.contains(MediaAction::TogglePlayPause) {
        MediaCommand::TogglePlayPause
    } else if matches!(state, MediaPlaybackState::Playing | MediaPlaybackState::Buffering) {
        MediaCommand::Pause
    } else {
        MediaCommand::Play
    }
}

/// Sanitizes an application ID into a valid single D-Bus bus-name element for MPRIS2
/// (`org.mpris.MediaPlayer2.<element>`).
#[cfg(any(target_os = "linux", test))]
pub(super) fn sanitize_mpris_name(app_id: &str) -> String {
    let mut out = String::with_capacity(app_id.len().max(4));
    for ch in app_id.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    let mut clean = if trimmed.is_empty() { "rune".to_owned() } else { trimmed.to_owned() };
    if clean.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        clean.insert(0, '_');
    }
    if clean.len() > 128 {
        clean.truncate(128);
    }
    clean
}
