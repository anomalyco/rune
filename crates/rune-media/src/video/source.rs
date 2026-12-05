//! Where a clip comes from: a file path or a URL, optionally with request headers.

use super::{Kind, Player, ThumbnailRequest};
use std::path::{Path, PathBuf};

/// Where media comes from. Strings containing `://` are URLs; anything else is a file path.
///
/// Local file sources ([`MediaSource::File`] and `file:` URLs) open strictly as self-contained
/// local media files: macOS forbids external references (`AVAssetReferenceRestrictions::ForbidAll`),
/// and Windows requires a plain local disk path with a direct media container extension and
/// resolves it from a local byte stream without wildcard handler fallback. Network `http(s)://`
/// URLs keep URL resolution unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaSource {
    File(PathBuf),
    Url(String),
}

impl From<&str> for MediaSource {
    fn from(s: &str) -> Self {
        if s.contains("://") { Self::Url(s.into()) } else { Self::File(s.into()) }
    }
}
impl From<String> for MediaSource {
    fn from(s: String) -> Self {
        if s.contains("://") { Self::Url(s) } else { Self::File(s.into()) }
    }
}
impl From<PathBuf> for MediaSource {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}
impl From<&Path> for MediaSource {
    fn from(path: &Path) -> Self {
        Self::File(path.into())
    }
}

/// A media URL with HTTP request headers, for clips behind authentication. Build it with
/// [`Player::request`], then make the player with [`audio`](Self::audio) or
/// [`video`](Self::video). Every request the player makes for the clip sends the headers.
/// Header values never appear in `Debug` output or logs. On the web, a request with headers
/// produces a failed player: HTML media elements cannot send custom headers.
///
/// ```no_run
/// let token = "…";
/// let clip = rune_media::Player::request("https://example.com/media/clip.m4a")
///     .header("Authorization", format!("Bearer {token}"))
///     .audio();
/// clip.play();
/// ```
#[derive(Clone)]
pub struct MediaRequest {
    url: String,
    headers: Vec<(String, String)>,
}

impl std::fmt::Debug for MediaRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("MediaRequest").field("url", &self.url).field("headers", &names).finish()
    }
}

pub(super) fn set_header(headers: &mut Vec<(String, String)>, name: impl Into<String>, value: impl Into<String>) {
    let (name, value) = (name.into(), value.into());
    headers.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
    headers.push((name, value));
}

impl MediaRequest {
    /// A request for `url` with no headers yet.
    pub(super) fn new(url: impl Into<String>) -> Self {
        Self { url: url.into(), headers: Vec::new() }
    }
    /// Adds a header sent with every request for the clip. A repeated name replaces the earlier
    /// value.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        set_header(&mut self.headers, name, value);
        self
    }
    /// An audio clip, as [`Player::audio`].
    pub fn audio(self) -> Player {
        Player::create(MediaSource::Url(self.url), Kind::Audio, self.headers)
    }
    /// A video, muted, as [`Player::url`].
    pub fn video(self) -> Player {
        Player::create(MediaSource::Url(self.url), Kind::Video, self.headers)
    }
    /// Starts a [`ThumbnailRequest`] for this URL, carrying the configured request headers.
    ///
    /// ```no_run
    /// let strip = rune_media::Player::request("https://example.com/clip.mp4")
    ///     .header("Authorization", "Bearer token")
    ///     .thumbnails()
    ///     .times([0.0, 2.0])
    ///     .start();
    /// assert_eq!(strip.len(), 2);
    /// ```
    pub fn thumbnails(self) -> ThumbnailRequest {
        ThumbnailRequest::with_headers(MediaSource::Url(self.url), self.headers)
    }
    /// Synchronously probes container metadata for this URL, sending the configured request
    /// headers without creating a [`Player`].
    ///
    /// Returns an error on Windows when headers are non-empty (Media Foundation's network source
    /// does not accept custom headers), and on platforms without a metadata probe backend.
    ///
    /// ```no_run
    /// let info = rune_media::Player::request("https://example.com/clip.mp4")
    ///     .header("Authorization", "Bearer token")
    ///     .probe()?;
    /// # let _ = info;
    /// # Ok::<(), String>(())
    /// ```
    pub fn probe(self) -> Result<super::MediaInfo, String> {
        super::probe::probe_with_headers(&MediaSource::Url(self.url), &self.headers)
    }
}
