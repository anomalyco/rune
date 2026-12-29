//! Shared WebVTT and ASS/SSA text-track registry, pure-Rust parsers, structured cue types, and
//! `Player` text-track methods.
//!
//! On web (`wasm32`, `web-video`), WebVTT cues are fetched and timed by the browser via detached
//! `<track kind="subtitles">` elements, while in-memory ASS/SSA tracks are parsed and timed in
//! pure Rust because browser `<track>` only supports WebVTT. On native targets and in headless
//! runs, both WebVTT and ASS/SSA payloads are parsed into interval-indexed cue tables evaluated
//! directly against `Player`'s clock, waking registered wakers and windows on cue boundaries.

#![forbid(unsafe_code)]

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
mod ass;
mod cue;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native;
#[cfg_attr(
    all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"), not(test)),
    allow(dead_code)
)]
mod registry;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod source;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
mod webvtt;

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(in crate::video) use self::ass::{AssCueTable, parse_ass};
pub use self::cue::{
    SubtitleAlign, SubtitleBorderStyle, SubtitleCue, SubtitleFade, SubtitleMargins,
    SubtitlePosition, SubtitleRun, SubtitleStyle,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(in crate::video) use self::native::TextTrackSlot;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(in crate::video) use self::registry::TextTrackKind;
pub(in crate::video) use self::registry::{
    TextTrackRegistry, TextTrackSpec, TrackReplaceOutcome, join_active_cues,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(in crate::video) use self::source::parse_file_url_to_path;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
pub(in crate::video) use self::webvtt::count_webvtt_cues;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
pub(in crate::video) use self::webvtt::sanitize_time;

use super::Player;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use super::backend;

/// Maximum accepted WebVTT payload size in bytes (8 MiB).
#[cfg_attr(
    all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"), not(test)),
    allow(dead_code)
)]
pub(in crate::video) const MAX_WEBVTT_BYTES: usize = 8 * 1024 * 1024;

/// Returns `true` when `input` begins with an optional UTF-8 BOM followed by the W3C WebVTT
/// `WEBVTT` file signature (terminated by EOF, space, tab, or line break).
#[cfg_attr(
    all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"), not(test)),
    allow(dead_code)
)]
pub(in crate::video) fn has_webvtt_header(input: &str) -> bool {
    let stripped = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let Some(rest) = stripped.strip_prefix("WEBVTT") else {
        return false;
    };
    matches!(rest.as_bytes().first(), None | Some(b' ' | b'\t' | b'\r' | b'\n'))
}

impl Player {
    /// Registers a subtitle track by `url`, BCP 47 `language` tag (for example `"en"`), and
    /// optional display `label`, returning its stable track ID.
    ///
    /// - **Native (macOS, iOS, Windows, Linux, Android, and headless):** accepts local regular
    ///   file paths, local `file://` URLs, and `data:` URLs (`text/vtt`, `text/x-ssa`,
    ///   `text/x-ass`, `text/ass`, `text/ssa`; percent-encoded or `;base64`), parsing WebVTT or
    ///   ASS/SSA immediately in pure Rust (local files are detected by header). Network URLs such
    ///   as `http(s)://` are not fetched and return `None`; fetch remote captions with your own
    ///   HTTP client and pass the UTF-8 payload to
    ///   [`add_text_track_webvtt`](Self::add_text_track_webvtt) or
    ///   [`add_text_track_ass`](Self::add_text_track_ass).
    /// - **Web (`wasm32`, with `web-video`):** tracks attach as `<track kind="subtitles">`
    ///   children of the underlying media element (immediately if it exists, or once it is
    ///   created) with the selected track in `"hidden"` mode (switching to `"showing"` during
    ///   Picture-in-Picture if opted in via
    ///   [`set_pip_native_captions`](Self::set_pip_native_captions)) so the browser fetches and
    ///   parses cues while the app draws them in Rune via
    ///   [`active_text_cues`](Self::active_text_cues) or
    ///   [`active_text_cue`](Self::active_text_cue).
    ///
    /// When the track list is empty, the newly added track is selected automatically; adding more
    /// tracks keeps the current selection (including an explicit
    /// [`select_text_track(None)`](Self::select_text_track) disable).
    ///
    /// Returns `None` for empty or unsupported URLs, unreadable, oversized, or headerless local
    /// sources, failed clips, or `wasm32` builds without `web-video`.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::url("https://example.com/movie.mp4");
    /// if let Some(en) = clip.add_text_track("https://example.com/en.vtt", "en", Some("English")) {
    ///     clip.replace_text_track(en, "https://example.com/fr.vtt", "fr", Some("French"));
    /// }
    /// ```
    pub fn add_text_track(&self, url: &str, language: &str, label: Option<&str>) -> Option<u64> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::add_text_track(&self.shared, url, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::add_text_track(&self.shared, url, language, label)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = (url, language, label);
            None
        }
    }

    /// Registers an in-memory WebVTT subtitle track from UTF-8 `vtt` text, a BCP 47 `language`
    /// tag (for example `"en"`), and an optional display `label`, returning its stable track ID.
    ///
    /// On native targets (macOS, iOS, Windows, Linux, Android, and headless runs), the payload is
    /// parsed immediately with no temporary files or network I/O and timed against the player
    /// clock. On web (`wasm32`, with `web-video`), the payload is backed by a `text/vtt` `Blob`
    /// URL revoked automatically when the track is replaced, removed, cleared, or dropped.
    ///
    /// When the track list is empty, the newly added track is selected automatically; adding more
    /// tracks keeps the current selection (including an explicit
    /// [`select_text_track(None)`](Self::select_text_track) disable).
    ///
    /// Returns `None` when `vtt` exceeds the 8 MiB or 65,536-cue limit, lacks a `WEBVTT` header,
    /// the clip has failed, or the build targets `wasm32` without `web-video`.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::file("clip.mp4");
    /// let vtt = "WEBVTT\n\n00:00.500 --> 00:02.000\nHello!\n";
    /// let _id = clip.add_text_track_webvtt(vtt, "en", Some("English"));
    /// ```
    pub fn add_text_track_webvtt(
        &self,
        vtt: &str,
        language: &str,
        label: Option<&str>,
    ) -> Option<u64> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::add_text_track_webvtt(&self.shared, vtt, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::add_text_track_webvtt(&self.shared, vtt, language, label)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = (vtt, language, label);
            None
        }
    }

    /// Registers an in-memory ASS (v4+) or SSA (v4) styled subtitle track from UTF-8 `ass` text,
    /// a BCP 47 `language` tag (for example `"en"`), and an optional display `label`, returning
    /// its stable track ID in the same registry as WebVTT tracks.
    ///
    /// Works on native targets (macOS, iOS, Windows, Linux, Android, and headless runs) and on web
    /// (`wasm32`, with `web-video`) using the pure-Rust parser and player-clock timing (no
    /// temporary files or network I/O). On web, ASS/SSA tracks do not attach a browser `<track>`
    /// element, so native Picture-in-Picture captions do not render them.
    ///
    /// Read structured styling, positioning, layer order, and inline runs via
    /// [`active_styled_cues`](Self::active_styled_cues). [`active_text_cues`](Self::active_text_cues)
    /// and [`active_text_cue`](Self::active_text_cue) continue returning plain text with override
    /// tags stripped for accessibility and simple fallback overlays.
    ///
    /// # Supported subset and limitations
    ///
    /// Parses `[Script Info]` (`PlayResX`, `PlayResY`, `WrapStyle`), `[V4+ Styles]` /
    /// `[V4 Styles]`, and `[Events]` (`Dialogue:` only; `Comment:` and non-dialogue events are
    /// skipped), plus `\an`, `\a`, `\pos`, `\move`, `\fad`, `\b`, `\i`, `\u`, `\s`, `\fn`, `\fs`,
    /// `\fscx`, `\fscy`, `\fsp`, `\frz`/`\fr`, `\c`/`\1c`–`\4c`, `\alpha`/`\1a`–`\4a`, `\bord`,
    /// `\shad`, `\blur`/`\be`, `\k`/`\K`/`\kf`/`\ko` (raw syllable duration in ms), `\q`, and
    /// `\r`, as well as `\N`, `\n`, and `\h` escapes.
    ///
    /// `Player` stays rendering-free and wakes views only on discrete cue start/end boundaries;
    /// apps animating `\move`, `\fad`, or karaoke `\k` timing evaluate them on their own frame
    /// loop (see [`SubtitlePosition::at`] and [`SubtitleFade::opacity_at`]). `libass`-only
    /// features are not rendered or evaluated: `\p<n>` vector drawing blocks (`n > 0`) are
    /// suppressed until `\p0`, and `\t(...)` animations, 7-argument `\fade(...)`,
    /// `\clip`/`\iclip`, `\org`, `\frx`/`\fry`, `\fax`/`\fay`, per-axis
    /// `\xbord`/`\ybord`/`\xshad`/`\yshad`, `\pbo`, `\fe`, `\kt`, and embedded
    /// `[Fonts]`/`[Graphics]` sections are ignored while keeping surrounding styled text.
    ///
    /// Returns `None` when `ass` exceeds the 8 MiB, 4,096-style, or 65,536-cue limit, lacks a
    /// recognized ASS/SSA section header, the clip has failed, or the build targets `wasm32`
    /// without `web-video`.
    pub fn add_text_track_ass(
        &self,
        ass: &str,
        language: &str,
        label: Option<&str>,
    ) -> Option<u64> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::add_text_track_ass(&self.shared, ass, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::add_text_track_ass(&self.shared, ass, language, label)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = (ass, language, label);
            None
        }
    }

    /// Replaces the subtitle track identified by `id` in place with a new `url`, `language`, and
    /// optional `label`, keeping `id` and whether the track is currently active.
    ///
    /// Calling this with an unchanged normalized track is a no-op and returns `true`. If the
    /// replaced track was active and changed, active cues refresh immediately on native (or clear
    /// on web until the new WebVTT resource emits cues).
    ///
    /// Returns `false` if `id` is unknown, `url` is invalid or unreadable, the clip has failed,
    /// or the build targets `wasm32` without `web-video`.
    pub fn replace_text_track(
        &self,
        id: u64,
        url: &str,
        language: &str,
        label: Option<&str>,
    ) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::replace_text_track(&self.shared, id, url, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::replace_text_track(&self.shared, id, url, language, label)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = (id, url, language, label);
            false
        }
    }

    /// Replaces the WebVTT track identified by `id` in place with new in-memory UTF-8 `vtt` text,
    /// `language`, and optional `label`, keeping `id` and whether the track is currently active.
    ///
    /// Returns `false` if `id` is unknown, `vtt` fails header, size, or cue-limit validation, the clip has
    /// failed, or the build targets `wasm32` without `web-video`.
    pub fn replace_text_track_webvtt(
        &self,
        id: u64,
        vtt: &str,
        language: &str,
        label: Option<&str>,
    ) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::replace_text_track_webvtt(&self.shared, id, vtt, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::replace_text_track_webvtt(&self.shared, id, vtt, language, label)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = (id, vtt, language, label);
            false
        }
    }

    /// Replaces the subtitle track identified by `id` in place with new in-memory UTF-8 ASS/SSA
    /// `ass` text, `language`, and optional `label`, keeping `id` and whether the track is
    /// currently active. May replace either a WebVTT or an ASS/SSA track.
    ///
    /// Returns `false` if `id` is unknown, `ass` fails header, size, style-limit, or cue-limit
    /// validation, the clip has failed, or the build targets `wasm32` without `web-video`.
    pub fn replace_text_track_ass(
        &self,
        id: u64,
        ass: &str,
        language: &str,
        label: Option<&str>,
    ) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::replace_text_track_ass(&self.shared, id, ass, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::replace_text_track_ass(&self.shared, id, ass, language, label)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = (id, ass, language, label);
            false
        }
    }

    /// Removes the subtitle track identified by `id`. If it was active, clears the active track and
    /// any active cues and wakes windows drawing this clip.
    ///
    /// Returns `false` if `id` is unknown or on `wasm32` builds without `web-video`.
    pub fn remove_text_track(&self, id: u64) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::remove_text_track(&self.shared, id)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::remove_text_track(&self.shared, id)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = id;
            false
        }
    }

    /// Removes all registered WebVTT text tracks, clearing the active selection and cues.
    /// No-op on `wasm32` builds without `web-video`.
    pub fn clear_text_tracks(&self) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        backend::clear_text_tracks(&self.shared);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        native::clear_text_tracks(&self.shared);
    }

    /// Selects the active WebVTT track by `id` (`Some(id)`), or disables all tracks (`None`).
    ///
    /// Returns `true` when `id` is `None` or matches a registered track; `false` when `id` is
    /// unknown or on `wasm32` builds without `web-video`.
    pub fn select_text_track(&self, id: Option<u64>) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::select_text_track(&self.shared, id)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::select_text_track(&self.shared, id)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            let _ = id;
            false
        }
    }

    /// Returns the ID of the currently selected WebVTT text track, or `None` when disabled or on
    /// `wasm32` builds without `web-video`.
    pub fn active_text_track(&self) -> Option<u64> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::active_text_track(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::active_text_track(&self.shared)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            None
        }
    }

    /// Returns the non-empty cue texts currently active on the selected WebVTT track, in order,
    /// for rendering subtitles inside Rune over the video surface (for example inside a
    /// `live_region` text element).
    ///
    /// The player's waker and windows drawing this player wake automatically when active cues
    /// change across playback ticks or seeks (or browser `cuechange` on web). Returns an empty
    /// `Vec` when no track is active, between cues, or on `wasm32` builds without `web-video`.
    pub fn active_text_cues(&self) -> Vec<String> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::active_text_cues(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::active_text_cues(&self.shared)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            Vec::new()
        }
    }

    /// Convenience wrapper over [`active_text_cues`](Self::active_text_cues) that joins all
    /// simultaneous active cues with `"\n"`, returning `None` when no cue is active.
    pub fn active_text_cue(&self) -> Option<String> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::active_text_cue(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::active_text_cue(&self.shared)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            None
        }
    }

    /// Returns the structured, styled subtitle cues currently active on the selected track.
    ///
    /// For ASS/SSA tracks, cues are ordered by `(layer, start, order)` so higher layers draw on
    /// top, and preserve `play_res`, margins, alignment, `\pos`/`\move`, `\fad`, base style, and
    /// inline styled [`SubtitleRun`]s. For WebVTT tracks, each active cue is returned as a single
    /// default-styled run with `play_res: None` so apps can draw both formats through one path.
    ///
    /// Returns an empty `Vec` when no track is active, between cues, or on `wasm32` builds without
    /// `web-video`.
    pub fn active_styled_cues(&self) -> Vec<SubtitleCue> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::active_styled_cues(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            native::active_styled_cues(&self.shared)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
        {
            Vec::new()
        }
    }
}
