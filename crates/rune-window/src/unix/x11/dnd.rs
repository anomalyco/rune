//! Hardened X11 XDND v5 file drag-and-drop protocol and `text/uri-list` parser.

use std::path::{Path, PathBuf};
use std::str::Utf8Error;
use std::sync::Arc;

use rune_core::linux_x11::{self as x11, xproto::{self, EventMask}};

use super::connection::XConnection;

/// Maximum `text/uri-list` payload size read from `XdndSelection` (`1 MiB`).
pub(crate) const MAX_DND_URI_LIST_BYTES: usize = 1024 * 1024;

/// XDND acceptance state sent in `XdndStatus` / `XdndFinished`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DndState {
    Accepted,
    Rejected,
}

/// Error returned when parsing a `text/uri-list` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DndDataParseError {
    EmptyData,
    InvalidUtf8(Utf8Error),
    HostnameSpecified(String),
    UnexpectedProtocol(String),
}

impl From<Utf8Error> for DndDataParseError {
    fn from(err: Utf8Error) -> Self {
        Self::InvalidUtf8(err)
    }
}

/// Active XDND v5 session state.
pub(crate) struct Dnd {
    xconn: Arc<XConnection>,
    pub(crate) version: Option<u32>,
    pub(crate) type_list: Option<Vec<xproto::Atom>>,
    pub(crate) source_window: Option<xproto::Window>,
    pub(crate) result: Option<Result<Vec<PathBuf>, DndDataParseError>>,
}

impl Dnd {
    pub(crate) fn new(xconn: Arc<XConnection>) -> Self {
        Self { xconn, version: None, type_list: None, source_window: None, result: None }
    }

    pub(crate) fn reset(&mut self) {
        self.version = None;
        self.type_list = None;
        self.source_window = None;
        self.result = None;
    }

    pub(crate) fn send_status(
        &self,
        this_window: xproto::Window,
        target_window: xproto::Window,
        state: DndState,
    ) {
        let atoms = self.xconn.atoms();
        let (flags, action) = match state {
            DndState::Accepted => (1u32, atoms.XdndActionPrivate),
            DndState::Rejected => (0u32, x11::NONE),
        };
        self.xconn.send_client_msg(
            target_window,
            target_window,
            atoms.XdndStatus,
            EventMask::NO_EVENT,
            [this_window, flags, 0, 0, action],
        );
    }

    pub(crate) fn send_finished(
        &self,
        this_window: xproto::Window,
        target_window: xproto::Window,
        state: DndState,
    ) {
        let atoms = self.xconn.atoms();
        let (flags, action) = match state {
            DndState::Accepted => (1u32, atoms.XdndActionPrivate),
            DndState::Rejected => (0u32, x11::NONE),
        };
        self.xconn.send_client_msg(
            target_window,
            target_window,
            atoms.XdndFinished,
            EventMask::NO_EVENT,
            [this_window, flags, action, 0, 0],
        );
    }

    pub(crate) fn get_type_list(&self, source_window: xproto::Window) -> Vec<xproto::Atom> {
        let atoms = self.xconn.atoms();
        self.xconn
            .get_property_u32(source_window, atoms.XdndTypeList, xproto::AtomEnum::ATOM.into())
            .unwrap_or_default()
    }

    pub(crate) fn convert_selection(&self, window: xproto::Window, time: u32) {
        let atoms = self.xconn.atoms();
        if let Ok(c) = self.xconn.xcb().convert_selection(
            window,
            atoms.XdndSelection,
            atoms.TextUriList,
            atoms.XdndSelection,
            time,
        ) {
            c.ignore_error();
        }
    }

    pub(crate) fn read_data(&self, window: xproto::Window) -> Option<Vec<u8>> {
        let atoms = self.xconn.atoms();
        self.xconn.get_property_bytes_bounded(
            window,
            atoms.XdndSelection,
            atoms.TextUriList,
            true,
            MAX_DND_URI_LIST_BYTES,
        )
    }

    /// Returns the `XdndStatus` acceptance state for the current drag payload.
    pub(crate) fn status_state(
        result: Option<&Result<Vec<PathBuf>, DndDataParseError>>,
    ) -> DndState {
        match result {
            None => DndState::Accepted,
            Some(Ok(paths)) if !paths.is_empty() => DndState::Accepted,
            _ => DndState::Rejected,
        }
    }

    /// Returns the `XdndFinished` acceptance state for a completed drop.
    pub(crate) fn finish_state(
        result: Option<&Result<Vec<PathBuf>, DndDataParseError>>,
    ) -> DndState {
        match result {
            Some(Ok(paths)) if !paths.is_empty() => DndState::Accepted,
            _ => DndState::Rejected,
        }
    }

    /// Parses RFC 2483 `text/uri-list` data, supporting `file:///` and `file://localhost/`,
    /// percent-decoding, and non-canonicalized fallbacks without rejecting sibling paths.
    pub(crate) fn parse_data(data: &[u8]) -> Result<Vec<PathBuf>, DndDataParseError> {
        let mut trimmed = data;
        while let Some(rest) = trimmed.strip_suffix(&[0]) {
            trimmed = rest;
        }
        if trimmed.is_empty() {
            return Err(DndDataParseError::EmptyData);
        }

        let mut path_list = Vec::new();
        let mut first_err = None;
        for raw_line in trimmed.split(|&b| b == b'\n') {
            let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            let path_bytes = if line.len() >= 7 && line[..7].eq_ignore_ascii_case(b"file://") {
                let after_scheme = &line[7..];
                if after_scheme.starts_with(b"/") {
                    after_scheme
                } else if after_scheme.len() >= 10
                    && after_scheme[..10].eq_ignore_ascii_case(b"localhost/")
                {
                    &after_scheme[9..]
                } else {
                    first_err.get_or_insert_with(|| match decode_percent_utf8(after_scheme) {
                        Ok(host) => DndDataParseError::HostnameSpecified(host),
                        Err(err) => DndDataParseError::InvalidUtf8(err),
                    });
                    continue;
                }
            } else {
                first_err.get_or_insert_with(|| match decode_percent_utf8(line) {
                    Ok(uri) => DndDataParseError::UnexpectedProtocol(uri),
                    Err(err) => DndDataParseError::InvalidUtf8(err),
                });
                continue;
            };

            let path_str = match decode_percent_utf8(path_bytes) {
                Ok(decoded) => decoded,
                Err(err) => {
                    first_err.get_or_insert(DndDataParseError::InvalidUtf8(err));
                    continue;
                }
            };
            if path_str.contains('\0') {
                continue;
            }
            let path = Path::new(&path_str)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(&path_str));
            path_list.push(path);
        }

        if !path_list.is_empty() {
            Ok(path_list)
        } else {
            Err(first_err.unwrap_or(DndDataParseError::EmptyData))
        }
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_percent_utf8(input: &[u8]) -> Result<String, Utf8Error> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' && i + 2 < input.len() {
            if let (Some(hi), Some(lo)) = (hex_val(input[i + 1]), hex_val(input[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    let s = std::str::from_utf8(&out)?;
    Ok(s.to_owned())
}