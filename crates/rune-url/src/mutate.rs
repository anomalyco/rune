//! In-place URL component setters, [`UrlQuery`], and [`PathSegmentsMut`].

use alloc::string::String;
use alloc::vec::Vec;
use core::mem;

use crate::Url;
use crate::error::ParseError;
use crate::form;
use crate::host::{Host, parse_host};
use crate::parser::builder::{
    ParsedPath, UrlBuilder, default_port, is_special_scheme, parse_path_override,
    strip_tab_and_newline,
};
use crate::percent::{
    FRAGMENT, PATH_SEGMENT, QUERY, SPECIAL_PATH_SEGMENT, SPECIAL_QUERY, USERINFO,
    append_percent_encoded,
};

impl Url {
    /// Changes this URL's scheme, returning `Err(())` for invalid or incompatible transitions.
    pub fn set_scheme(&mut self, scheme: &str) -> Result<(), ()> {
        let bytes = scheme.as_bytes();
        if bytes.is_empty()
            || !bytes[0].is_ascii_alphabetic()
            || !bytes[1..]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Err(());
        }
        let next = scheme.to_ascii_lowercase();
        let was_special = is_special_scheme(self.scheme());
        let is_special = is_special_scheme(&next);
        if was_special != is_special {
            return Err(());
        }
        let has_creds = !self.username().is_empty() || self.password().is_some();
        if next == "file" && (has_creds || self.port.is_some()) {
            return Err(());
        }
        if is_special && next != "file" && !self.has_host() {
            return Err(());
        }
        let mut builder = UrlBuilder::from_url(self);
        builder.scheme = next;
        if builder.scheme == "file" && builder.host_str == "localhost" {
            builder.clear_host(true);
        }
        if builder.port == default_port(&builder.scheme) {
            builder.port = None;
        }
        *self = builder.finish().map_err(|_| ())?;
        Ok(())
    }

    /// Changes this URL's username, percent-encoding with [`crate::percent::USERINFO`].
    pub fn set_username(&mut self, username: &str) -> Result<(), ()> {
        if !self.has_host() || self.scheme() == "file" {
            return Err(());
        }
        let mut builder = UrlBuilder::from_url(self);
        builder.username.clear();
        append_percent_encoded(&mut builder.username, username.as_bytes(), USERINFO);
        *self = builder.finish().map_err(|_| ())?;
        Ok(())
    }

    /// Changes this URL's password, percent-encoding with [`crate::percent::USERINFO`].
    pub fn set_password(&mut self, password: Option<&str>) -> Result<(), ()> {
        if !self.has_host() || self.scheme() == "file" {
            return Err(());
        }
        let mut builder = UrlBuilder::from_url(self);
        builder.password.clear();
        if let Some(pw) = password {
            append_percent_encoded(&mut builder.password, pw.as_bytes(), USERINFO);
        }
        *self = builder.finish().map_err(|_| ())?;
        Ok(())
    }

    /// Changes this URL's host.
    pub fn set_host(&mut self, host: Option<&str>) -> Result<(), ParseError> {
        if self.has_opaque_path {
            return Err(ParseError::SetHostOnCannotBeABaseUrl);
        }
        let mut builder = UrlBuilder::from_url(self);
        let special = builder.is_special();
        let is_file = builder.scheme == "file";
        let has_creds_or_port =
            builder.port.is_some() || !builder.username.is_empty() || !builder.password.is_empty();
        match host {
            None => {
                if (special && !is_file) || has_creds_or_port {
                    return Err(ParseError::EmptyHost);
                }
                builder.clear_host(is_file);
            }
            Some(raw) => {
                let cleaned = strip_tab_and_newline(raw);
                if cleaned.is_empty() {
                    if (special && !is_file) || (!is_file && has_creds_or_port) {
                        return Err(ParseError::EmptyHost);
                    }
                    builder.clear_host(true);
                } else {
                    let parsed = parse_host(&cleaned, !special)?;
                    if is_file && matches!(&parsed, Host::Domain(d) if d == "localhost") {
                        builder.clear_host(true);
                    } else {
                        builder.set_parsed_host(parsed);
                    }
                }
            }
        }
        *self = builder.finish()?;
        Ok(())
    }

    /// Changes this URL's port (setting `None` or the scheme's default port omits it).
    pub fn set_port(&mut self, port: Option<u16>) -> Result<(), ()> {
        if !self.has_host() || self.scheme() == "file" {
            return Err(());
        }
        let mut builder = UrlBuilder::from_url(self);
        builder.port = if port == default_port(&builder.scheme) {
            None
        } else {
            port
        };
        *self = builder.finish().map_err(|_| ())?;
        Ok(())
    }

    /// Replaces this URL's path (a no-op on cannot-be-a-base URLs).
    pub fn set_path(&mut self, path: &str) {
        if self.has_opaque_path {
            return;
        }
        let mut builder = UrlBuilder::from_url(self);
        builder.path = ParsedPath::List(parse_path_override(
            &builder.scheme,
            builder.has_authority,
            path,
        ));
        if let Ok(updated) = builder.finish() {
            *self = updated;
        }
    }

    /// Replaces or clears this URL's query string.
    pub fn set_query(&mut self, query: Option<&str>) {
        let mut builder = UrlBuilder::from_url(self);
        builder.query = query.map(|q| {
            let cleaned = strip_tab_and_newline(q);
            let set = if builder.is_special() {
                SPECIAL_QUERY
            } else {
                QUERY
            };
            let mut out = String::with_capacity(cleaned.len());
            append_percent_encoded(&mut out, cleaned.as_bytes(), set);
            out
        });
        if let Ok(updated) = builder.finish() {
            *self = updated;
        }
    }

    /// Replaces or clears this URL's fragment identifier.
    pub fn set_fragment(&mut self, fragment: Option<&str>) {
        let mut builder = UrlBuilder::from_url(self);
        builder.fragment = fragment.map(|f| {
            let cleaned = strip_tab_and_newline(f);
            let mut out = String::with_capacity(cleaned.len());
            append_percent_encoded(&mut out, cleaned.as_bytes(), FRAGMENT);
            out
        });
        if let Ok(updated) = builder.finish() {
            *self = updated;
        }
    }
}

/// Target used by [`Url::query_pairs_mut`] to write encoded query pairs back to a [`Url`].
#[derive(Debug)]
pub struct UrlQuery<'a> {
    pub(crate) url: Option<&'a mut Url>,
    pub(crate) buffer: String,
}

impl UrlQuery<'_> {
    fn apply(url: &mut Url, buffer: &str) {
        if buffer.is_empty() {
            url.set_query(None);
        } else {
            url.set_query(Some(buffer));
        }
    }
}

impl<'a> form::Target for UrlQuery<'a> {
    type Finished = &'a mut Url;

    #[inline]
    fn as_mut_string(&mut self) -> &mut String {
        &mut self.buffer
    }

    fn finish(mut self) -> &'a mut Url {
        let url = self.url.take().expect("UrlQuery double finish");
        Self::apply(url, &self.buffer);
        url
    }
}

impl Drop for UrlQuery<'_> {
    fn drop(&mut self) {
        if let Some(url) = self.url.take() {
            Self::apply(url, &self.buffer);
        }
    }
}

/// Mutable path-segment editor returned by [`Url::path_segments_mut`].
#[derive(Debug)]
pub struct PathSegmentsMut<'a> {
    pub(crate) url: &'a mut Url,
    pub(crate) segments: Vec<String>,
    pub(crate) had_leading_slash: bool,
    pub(crate) dirty: bool,
}

impl PathSegmentsMut<'_> {
    /// Clears all path segments.
    pub fn clear(&mut self) -> &mut Self {
        self.segments.clear();
        self.dirty = true;
        self
    }

    /// Removes the final path segment, if any.
    pub fn pop(&mut self) -> &mut Self {
        if self.segments.pop().is_some() {
            self.dirty = true;
        }
        self
    }

    /// Removes the final path segment if it is empty (such as a trailing slash).
    pub fn pop_if_empty(&mut self) -> &mut Self {
        if self.segments.last().is_some_and(String::is_empty) {
            self.segments.pop();
            self.dirty = true;
        }
        self
    }

    /// Appends a single percent-encoded path segment.
    ///
    /// Matches `url` 2.5 semantics: literal `.` and `..` segments are ignored so reparsing
    /// yields the same URL, while `%` is percent-encoded to `%25` (so `"%2e%2e"` is appended
    /// literally as `"%252e%252e"`). Special URLs also encode `\\` as `%5C`.
    pub fn push(&mut self, segment: &str) -> &mut Self {
        if matches!(segment, "." | "..") {
            return self;
        }
        let set = if is_special_scheme(self.url.scheme()) {
            SPECIAL_PATH_SEGMENT
        } else {
            PATH_SEGMENT
        };
        let mut out = String::with_capacity(segment.len());
        append_percent_encoded(&mut out, segment.as_bytes(), set);
        self.segments.push(out);
        self.dirty = true;
        self
    }

    /// Appends each segment from `segments`, applying the same encoding rules as [`Self::push`].
    pub fn extend<I>(&mut self, segments: I) -> &mut Self
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        for seg in segments {
            self.push(seg.as_ref());
        }
        self
    }
}

impl Drop for PathSegmentsMut<'_> {
    fn drop(&mut self) {
        if !self.dirty {
            return;
        }
        let mut builder = UrlBuilder::from_url(self.url);
        let mut segments = mem::take(&mut self.segments);
        if (builder.is_special() || self.had_leading_slash) && segments.is_empty() {
            segments.push(String::new());
        }
        builder.path = ParsedPath::List(segments);
        if let Ok(updated) = builder.finish() {
            *self.url = updated;
        }
    }
}
