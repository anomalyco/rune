//! Pure-Rust HLS URL/manifest classification, bounded redirect sanitization, and `NuPlayer` +
//! `ImageReader` lifecycle state machine for Android HLS playback (`dev.rune.RuneHlsEngine`).
//!
//! Compiles unconditionally across all targets so cross-platform CI exercises HLS routing,
//! manifest sniffing, redirect downgrade/cross-origin stripping, live duration normalization,
//! delayed `0x0` `onPrepared` -> `VideoSizeChanged` gating, mid-stream ABR `ImageReader`
//! resizing, background pause, and idempotent teardown without an Android device.

#![cfg_attr(not(test), allow(dead_code))]

use super::bridge::AndroidSourceSpec;
use super::state::sanitize_playback_rate;
use super::yuv::validate_frame_dimensions;

/// Maximum number of HTTP redirects followed during bounded HLS manifest sniffing.
pub(crate) const MAX_REDIRECT_HOPS: usize = 5;

/// UTF-8 byte-order mark occasionally prepended to `.m3u8` playlists.
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Returns `true` when `source` looks like an HLS playlist URL or local `.m3u8` path.
///
/// Strips query (`?`) and fragment (`#`) suffixes before checking the final path segment for an
/// ASCII case-insensitive `.m3u8` extension, while rejecting control characters and bare
/// hostnames ending in `.m3u8` (for example `https://example.m3u8`).
pub(crate) fn looks_like_hls_url(source: &str) -> bool {
    if has_crlf_or_nul(source) {
        return false;
    }
    let trimmed = source.trim();
    if trimmed.is_empty() || has_control_bytes(trimmed) {
        return false;
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);

    let path = if let Some((scheme, rest)) = without_query.split_once("://") {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            let Some((_, path_part)) = rest.split_once('/') else {
                return false;
            };
            path_part
        } else if scheme.eq_ignore_ascii_case("file") || scheme.eq_ignore_ascii_case("content") {
            rest
        } else {
            return false;
        }
    } else {
        without_query
    };

    let segment = path.rsplit(['/', '\\']).next().unwrap_or("");
    let segment = segment.split(';').next().unwrap_or(segment);
    segment.len() > 5
        && segment
            .get(segment.len() - 5..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".m3u8"))
}

/// Returns `true` when an HTTP `Content-Type` header and/or initial body bytes identify an HLS
/// Extended M3U playlist (`#EXTM3U`), rejecting HTML, JSON, and ISO-BMFF/MP4 (`ftyp`) payloads.
pub(crate) fn looks_like_hls_manifest(content_type: Option<&str>, body_prefix: &[u8]) -> bool {
    // Reject ISO-BMFF / MP4 containers (`....ftyp`) even if served with an HLS MIME header.
    if body_prefix.len() >= 8 && &body_prefix[4..8] == b"ftyp" {
        return false;
    }

    let body = body_prefix.strip_prefix(&UTF8_BOM).unwrap_or(body_prefix);
    let start = body
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(body.len());
    let trimmed = &body[start..];

    if trimmed.is_empty() {
        return content_type.is_some_and(is_hls_mime);
    }

    if let Some(after) = trimmed.strip_prefix(b"#EXTM3U") {
        return after.is_empty() || matches!(after[0], b'\r' | b'\n' | b' ' | b'\t');
    }

    // Any non-empty body that does not begin with `#EXTM3U` (including HTML `<...`, JSON `{`/`[`,
    // binary containers, or plain error text) is not a valid RFC 8216 HLS manifest.
    false
}

/// Returns `true` when a MIME media type (ignoring `; charset=...` parameters) denotes HLS.
pub(crate) fn is_hls_mime(content_type: &str) -> bool {
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/vnd.apple.mpegurl")
        || media_type.eq_ignore_ascii_case("application/x-mpegurl")
        || media_type.eq_ignore_ascii_case("application/mpegurl")
        || media_type.eq_ignore_ascii_case("audio/mpegurl")
        || media_type.eq_ignore_ascii_case("audio/x-mpegurl")
}

/// Returns `true` when `MediaExtractor.setDataSource` failed with an `IOException` on a
/// non-`.m3u8` `http(s)://` URL and the player should run a bounded HTTP sniff for HLS fallback.
pub(crate) fn should_try_hls_fallback(
    source: &AndroidSourceSpec,
    extractor_io_error: bool,
) -> bool {
    if !extractor_io_error {
        return false;
    }
    let AndroidSourceSpec::Uri(url) = source else {
        return false;
    };
    if has_crlf_or_nul(url) {
        return false;
    }
    let trimmed = url.trim();
    if trimmed.is_empty() || has_control_bytes(trimmed) || looks_like_hls_url(trimmed) {
        return false;
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    !rest.is_empty()
        && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
}

/// Result of validating one HTTP redirect hop during bounded HLS manifest sniffing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SanitizedRedirect {
    pub(crate) url: String,
    pub(crate) cross_origin: bool,
}

/// Reason an HTTP redirect hop was rejected during HLS manifest sniffing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedirectError {
    TooManyHops,
    InvalidUrl,
    UnsupportedScheme,
    HttpsDowngrade,
}

/// Validates and resolves one HTTP redirect `location` relative to `current_url`.
///
/// Enforces at most [`MAX_REDIRECT_HOPS`] hops, restricts targets to `http://` and `https://`,
/// blocks `https -> http` downgrades, and reports whether the target crosses origin boundaries
/// (scheme, lowercased host, or effective port) so callers strip `Authorization`, `Cookie`, and
/// `Proxy-Authorization` headers.
pub(crate) fn sanitize_redirect_target(
    current_url: &str,
    location: &str,
    hops_taken: usize,
) -> Result<SanitizedRedirect, RedirectError> {
    if hops_taken >= MAX_REDIRECT_HOPS {
        return Err(RedirectError::TooManyHops);
    }
    if has_crlf_or_nul(current_url) || has_crlf_or_nul(location) {
        return Err(RedirectError::InvalidUrl);
    }
    let cur = current_url.trim();
    let loc = location.trim();
    if cur.is_empty() || loc.is_empty() || has_control_bytes(cur) || has_control_bytes(loc) {
        return Err(RedirectError::InvalidUrl);
    }

    let cur_parts = parse_http_url(cur)?;
    let resolved = resolve_location(cur, &cur_parts, loc)?;
    let next_parts = parse_http_url(&resolved)?;

    if cur_parts.scheme == "https" && next_parts.scheme == "http" {
        return Err(RedirectError::HttpsDowngrade);
    }

    let cross_origin = cur_parts.scheme != next_parts.scheme
        || cur_parts.host_lower != next_parts.host_lower
        || cur_parts.effective_port != next_parts.effective_port;

    Ok(SanitizedRedirect { url: resolved, cross_origin })
}

/// Strips credential-bearing headers (`Authorization`, `Cookie`, `Proxy-Authorization`) before
/// following a cross-origin redirect hop.
pub(crate) fn strip_cross_origin_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| !is_sensitive_redirect_header(name))
        .cloned()
        .collect()
}

/// Returns `true` when `header_name` must be stripped across cross-origin HTTP redirects.
pub(crate) fn is_sensitive_redirect_header(header_name: &str) -> bool {
    let trimmed = header_name.trim();
    trimmed.eq_ignore_ascii_case("authorization")
        || trimmed.eq_ignore_ascii_case("cookie")
        || trimmed.eq_ignore_ascii_case("proxy-authorization")
}

/// Converts `android.media.MediaPlayer.getDuration()` milliseconds into `duration_us`.
///
/// Live or unknown-duration HLS streams report `<= 0` ms (typically `-1`), which maps to `0` us
/// so [`super::state::normalize_duration_us`] produces `f64::INFINITY`.
pub(crate) fn hls_duration_ms_to_us(duration_ms: i32) -> i64 {
    if duration_ms <= 0 { 0 } else { i64::from(duration_ms) * 1_000 }
}

/// Explicit lifecycle state machine mirroring `dev.rune.RuneHlsEngine` on its owned
/// `HandlerThread("rune-hls-player")`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HlsEngineState {
    #[default]
    Idle,
    Preparing {
        video_enabled: bool,
    },
    /// `onPrepared` fired for a video stream while `videoWidth`/`videoHeight` were still `0x0`;
    /// readiness stays deferred until `OnVideoSizeChangedListener` delivers valid dimensions.
    AwaitingVideoSize {
        duration_us: i64,
        pending_play: bool,
    },
    Ready {
        width: u32,
        height: u32,
        duration_us: i64,
        playing: bool,
        seeking: bool,
    },
    BackgroundPaused {
        width: u32,
        height: u32,
        duration_us: i64,
        resume_playing: bool,
    },
    Ended {
        width: u32,
        height: u32,
        duration_us: i64,
    },
    Failed,
    Closed,
}

/// Events serialized onto `RuneHlsEngine`'s `HandlerThread`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HlsEngineEvent {
    StartPrepare { video_enabled: bool },
    Prepared { width: u32, height: u32, duration_ms: i32 },
    VideoSizeChanged { width: u32, height: u32 },
    SetRate(f32),
    SeekStart(i64),
    SeekComplete,
    Completion,
    BackgroundPause,
    Error,
    Close,
}

/// Deterministic side effect produced by [`step_hls_engine`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HlsEngineAction {
    None,
    BeginPrepare,
    /// Configure (or recreate on mid-stream ABR change) the `YUV_420_888` `ImageReader` after
    /// detaching `MediaPlayer.setSurface(null)` and clearing any prior listener.
    ConfigureImageReader { width: u32, height: u32, mark_ready: bool },
    /// Mark an audio-only HLS stream ready without allocating a video `ImageReader`.
    MarkAudioReady,
    /// Start playback and apply a strictly positive `PlaybackParams.setSpeed` value.
    StartAndApplySpeed(f32),
    /// Pause via `MediaPlayer.pause()` (never via `PlaybackParams.setSpeed(0f)`).
    PausePlayer,
    BeginSeek(i64),
    FinishSeek,
    MarkEnded,
    /// Detach surface, clear image listener, close `ImageReader`, release `MediaPlayer`, and stop
    /// the owned `HandlerThread`.
    ReleaseAll,
}

/// Advances [`HlsEngineState`] on `event` and returns the exact action `RuneHlsEngine` must take.
pub(crate) fn step_hls_engine(
    state: &mut HlsEngineState,
    event: HlsEngineEvent,
) -> HlsEngineAction {
    if *state == HlsEngineState::Closed {
        return HlsEngineAction::None;
    }
    match event {
        HlsEngineEvent::Close => {
            *state = HlsEngineState::Closed;
            HlsEngineAction::ReleaseAll
        }
        HlsEngineEvent::Error => {
            if *state == HlsEngineState::Failed {
                return HlsEngineAction::None;
            }
            *state = HlsEngineState::Failed;
            HlsEngineAction::ReleaseAll
        }
        HlsEngineEvent::StartPrepare { video_enabled } => {
            if *state == HlsEngineState::Idle {
                *state = HlsEngineState::Preparing { video_enabled };
                HlsEngineAction::BeginPrepare
            } else {
                HlsEngineAction::None
            }
        }
        HlsEngineEvent::Prepared { width, height, duration_ms } => {
            let HlsEngineState::Preparing { video_enabled } = *state else {
                return HlsEngineAction::None;
            };
            let duration_us = hls_duration_ms_to_us(duration_ms);
            if !video_enabled {
                *state = HlsEngineState::Ready {
                    width: 0,
                    height: 0,
                    duration_us,
                    playing: false,
                    seeking: false,
                };
                return HlsEngineAction::MarkAudioReady;
            }
            if width == 0 || height == 0 {
                *state = HlsEngineState::AwaitingVideoSize { duration_us, pending_play: false };
                return HlsEngineAction::None;
            }
            if validate_frame_dimensions(width, height).is_err() {
                *state = HlsEngineState::Failed;
                return HlsEngineAction::ReleaseAll;
            }
            *state = HlsEngineState::Ready {
                width,
                height,
                duration_us,
                playing: false,
                seeking: false,
            };
            HlsEngineAction::ConfigureImageReader { width, height, mark_ready: true }
        }
        HlsEngineEvent::VideoSizeChanged { width, height } => {
            if width == 0 || height == 0 {
                return HlsEngineAction::None;
            }
            match *state {
                HlsEngineState::AwaitingVideoSize { duration_us, pending_play } => {
                    if validate_frame_dimensions(width, height).is_err() {
                        *state = HlsEngineState::Failed;
                        return HlsEngineAction::ReleaseAll;
                    }
                    *state = HlsEngineState::Ready {
                        width,
                        height,
                        duration_us,
                        playing: pending_play,
                        seeking: false,
                    };
                    HlsEngineAction::ConfigureImageReader { width, height, mark_ready: true }
                }
                HlsEngineState::Ready {
                    width: cur_w,
                    height: cur_h,
                    duration_us,
                    playing,
                    seeking,
                } => {
                    if width == cur_w && height == cur_h {
                        return HlsEngineAction::None;
                    }
                    if validate_frame_dimensions(width, height).is_err() {
                        *state = HlsEngineState::Failed;
                        return HlsEngineAction::ReleaseAll;
                    }
                    *state = HlsEngineState::Ready {
                        width,
                        height,
                        duration_us,
                        playing,
                        seeking,
                    };
                    HlsEngineAction::ConfigureImageReader { width, height, mark_ready: false }
                }
                _ => HlsEngineAction::None,
            }
        }
        HlsEngineEvent::SetRate(rate) => {
            let want_play = rate.is_finite() && rate > 0.0;
            match *state {
                HlsEngineState::AwaitingVideoSize { duration_us, .. } => {
                    *state = HlsEngineState::AwaitingVideoSize {
                        duration_us,
                        pending_play: want_play,
                    };
                    HlsEngineAction::None
                }
                HlsEngineState::Ready { width, height, duration_us, playing, seeking } => {
                    if want_play {
                        *state = HlsEngineState::Ready {
                            width,
                            height,
                            duration_us,
                            playing: true,
                            seeking,
                        };
                        HlsEngineAction::StartAndApplySpeed(sanitize_playback_rate(rate))
                    } else if playing {
                        *state = HlsEngineState::Ready {
                            width,
                            height,
                            duration_us,
                            playing: false,
                            seeking,
                        };
                        HlsEngineAction::PausePlayer
                    } else {
                        // Already paused: never invoke PlaybackParams while paused or with 0f.
                        HlsEngineAction::None
                    }
                }
                HlsEngineState::BackgroundPaused { width, height, duration_us, .. } => {
                    if want_play {
                        *state = HlsEngineState::Ready {
                            width,
                            height,
                            duration_us,
                            playing: true,
                            seeking: false,
                        };
                        HlsEngineAction::StartAndApplySpeed(sanitize_playback_rate(rate))
                    } else {
                        *state = HlsEngineState::BackgroundPaused {
                            width,
                            height,
                            duration_us,
                            resume_playing: false,
                        };
                        HlsEngineAction::None
                    }
                }
                HlsEngineState::Ended { width, height, duration_us } if want_play => {
                    *state = HlsEngineState::Ready {
                        width,
                        height,
                        duration_us,
                        playing: true,
                        seeking: false,
                    };
                    HlsEngineAction::StartAndApplySpeed(sanitize_playback_rate(rate))
                }
                _ => HlsEngineAction::None,
            }
        }
        HlsEngineEvent::SeekStart(target_us) => {
            let clamped = target_us.max(0);
            match *state {
                HlsEngineState::Ready { width, height, duration_us, playing, .. } => {
                    *state = HlsEngineState::Ready {
                        width,
                        height,
                        duration_us,
                        playing,
                        seeking: true,
                    };
                    HlsEngineAction::BeginSeek(clamped)
                }
                HlsEngineState::Ended { width, height, duration_us } => {
                    *state = HlsEngineState::Ready {
                        width,
                        height,
                        duration_us,
                        playing: false,
                        seeking: true,
                    };
                    HlsEngineAction::BeginSeek(clamped)
                }
                _ => HlsEngineAction::None,
            }
        }
        HlsEngineEvent::SeekComplete => {
            if let HlsEngineState::Ready { width, height, duration_us, playing, seeking: true } =
                *state
            {
                *state = HlsEngineState::Ready {
                    width,
                    height,
                    duration_us,
                    playing,
                    seeking: false,
                };
                HlsEngineAction::FinishSeek
            } else {
                HlsEngineAction::None
            }
        }
        HlsEngineEvent::Completion => {
            if let HlsEngineState::Ready { width, height, duration_us, .. } = *state {
                *state = HlsEngineState::Ended { width, height, duration_us };
                HlsEngineAction::MarkEnded
            } else {
                HlsEngineAction::None
            }
        }
        HlsEngineEvent::BackgroundPause => match *state {
            HlsEngineState::Ready { width, height, duration_us, playing, .. } => {
                *state = HlsEngineState::BackgroundPaused {
                    width,
                    height,
                    duration_us,
                    resume_playing: playing,
                };
                HlsEngineAction::PausePlayer
            }
            HlsEngineState::AwaitingVideoSize { duration_us, .. } => {
                *state = HlsEngineState::AwaitingVideoSize { duration_us, pending_play: false };
                HlsEngineAction::PausePlayer
            }
            _ => HlsEngineAction::None,
        },
    }
}

struct ParsedHttpUrl {
    scheme: &'static str,
    authority: String,
    host_lower: String,
    effective_port: u16,
}

fn has_crlf_or_nul(s: &str) -> bool {
    s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

fn has_control_bytes(s: &str) -> bool {
    s.bytes().any(|b| b <= 0x1F || b == 0x7F)
}

fn parse_http_url(url: &str) -> Result<ParsedHttpUrl, RedirectError> {
    let Some((raw_scheme, rest)) = url.split_once("://") else {
        return Err(RedirectError::InvalidUrl);
    };
    let (scheme, default_port): (&'static str, u16) = if raw_scheme.eq_ignore_ascii_case("http") {
        ("http", 80)
    } else if raw_scheme.eq_ignore_ascii_case("https") {
        ("https", 443)
    } else {
        return Err(RedirectError::UnsupportedScheme);
    };

    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return Err(RedirectError::InvalidUrl);
    }

    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err(RedirectError::InvalidUrl);
        };
        if ipv6.is_empty() {
            return Err(RedirectError::InvalidUrl);
        }
        let port = if tail.is_empty() {
            default_port
        } else if let Some(port_str) = tail.strip_prefix(':') {
            parse_port(port_str)?
        } else {
            return Err(RedirectError::InvalidUrl);
        };
        (format!("[{ipv6}]"), port)
    } else if let Some((h, port_str)) = authority.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return Err(RedirectError::InvalidUrl);
        }
        (h.to_owned(), parse_port(port_str)?)
    } else {
        (authority.to_owned(), default_port)
    };

    if host.is_empty() || host.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(RedirectError::InvalidUrl);
    }

    Ok(ParsedHttpUrl {
        scheme,
        authority: authority.to_owned(),
        host_lower: host.to_ascii_lowercase(),
        effective_port: port,
    })
}

fn parse_port(raw: &str) -> Result<u16, RedirectError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(RedirectError::InvalidUrl);
    }
    raw.parse::<u16>()
        .ok()
        .filter(|&p| p > 0)
        .ok_or(RedirectError::InvalidUrl)
}

fn resolve_location(
    current_url: &str,
    cur: &ParsedHttpUrl,
    location: &str,
) -> Result<String, RedirectError> {
    if let Some(after_slashes) = location.strip_prefix("//") {
        if after_slashes.is_empty() {
            return Err(RedirectError::InvalidUrl);
        }
        return Ok(format!("{}://{after_slashes}", cur.scheme));
    }

    // Detect an explicit scheme (`scheme:...`) before any path/query/fragment delimiter.
    let prefix_end = location.find(['/', '?', '#']).unwrap_or(location.len());
    if let Some(colon) = location[..prefix_end].find(':') {
        let scheme = &location[..colon];
        if scheme.is_empty() {
            return Err(RedirectError::InvalidUrl);
        }
        if !location[colon..].starts_with("://") {
            return Err(RedirectError::UnsupportedScheme);
        }
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(RedirectError::UnsupportedScheme);
        }
        return Ok(location.to_owned());
    }

    if location.starts_with('/') {
        return Ok(format!("{}://{}{location}", cur.scheme, cur.authority));
    }

    let base_no_frag = current_url.split('#').next().unwrap_or(current_url);
    let base_no_query = base_no_frag.split('?').next().unwrap_or(base_no_frag);
    if location.starts_with('?') {
        return Ok(format!("{base_no_query}{location}"));
    }

    let scheme_end = base_no_query
        .find("://")
        .ok_or(RedirectError::InvalidUrl)?
        + 3;
    let after_auth = base_no_query[scheme_end..]
        .find('/')
        .map(|off| scheme_end + off);
    let dir = match after_auth {
        Some(path_start) => match base_no_query[path_start..].rfind('/') {
            Some(slash) => &base_no_query[..path_start + slash + 1],
            None => &base_no_query[..path_start + 1],
        },
        None => return Ok(format!("{base_no_query}/{location}")),
    };
    Ok(format!("{dir}{location}"))
}
