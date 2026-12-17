//! RFC 2483 `text/uri-list` decoding for Wayland drops, through the shared clipboard codec.

/// Parses an RFC 2483 `text/uri-list` payload into local filesystem paths.
///
/// Ignores comment lines (`#...`), blank lines, trailing NULs, non-`file://` schemes, foreign
/// hosts (anything other than empty authority or `localhost`), malformed percent escapes, and
/// paths containing NUL bytes. Shared with the clipboard and X11 drag sources
/// (`clipboard::uri_list`).
#[doc(hidden)] pub use rune_transfer::clipboard::uri_list::parse as parse_uri_list;
