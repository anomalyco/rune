//! Local `file://` URIs as paths (Linux): what a desktop entry's `%U` and
//! `org.freedesktop.Application.Open` hand the app for a file.

use std::path::PathBuf;

/// A `file://` URI's local path, percent-decoded; none for another scheme, another host, a
/// relative path, a malformed percent escape or a NUL byte.
pub(crate) fn file_path(uri: &str) -> Option<PathBuf> {
    crate::clipboard::uri_list::file_path(uri.as_bytes())
}

#[cfg(test)]
#[path = "file_uri_tests.rs"]
mod tests;
