use std::os::raw::*;
use std::path::{Path, PathBuf};
use std::str::Utf8Error;
use std::sync::Arc;

use percent_encoding::percent_decode;
use x11rb::protocol::xproto::{self, ConnectionExt};

use super::atoms::AtomName::None as DndNone;
use super::atoms::*;
use super::{util, CookieResultExt, X11Error, XConnection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DndState {
    Accepted,
    Rejected,
}

#[derive(Debug)]
pub enum DndDataParseError {
    EmptyData,
    InvalidUtf8(#[allow(dead_code)] Utf8Error),
    HostnameSpecified(#[allow(dead_code)] String),
    UnexpectedProtocol(#[allow(dead_code)] String),
}

impl From<Utf8Error> for DndDataParseError {
    fn from(e: Utf8Error) -> Self {
        DndDataParseError::InvalidUtf8(e)
    }
}

pub struct Dnd {
    xconn: Arc<XConnection>,
    // Populated by XdndEnter event handler
    pub version: Option<c_long>,
    pub type_list: Option<Vec<xproto::Atom>>,
    // Populated by XdndPosition event handler
    pub source_window: Option<xproto::Window>,
    // Populated by SelectionNotify event handler (triggered by XdndPosition event handler)
    pub result: Option<Result<Vec<PathBuf>, DndDataParseError>>,
}

impl Dnd {
    pub fn new(xconn: Arc<XConnection>) -> Result<Self, X11Error> {
        Ok(Dnd { xconn, version: None, type_list: None, source_window: None, result: None })
    }

    pub fn reset(&mut self) {
        self.version = None;
        self.type_list = None;
        self.source_window = None;
        self.result = None;
    }

    pub unsafe fn send_status(
        &self,
        this_window: xproto::Window,
        target_window: xproto::Window,
        state: DndState,
    ) -> Result<(), X11Error> {
        let atoms = self.xconn.atoms();
        let (accepted, action) = match state {
            DndState::Accepted => (1, atoms[XdndActionPrivate]),
            DndState::Rejected => (0, atoms[DndNone]),
        };
        self.xconn
            .send_client_msg(target_window, target_window, atoms[XdndStatus] as _, None, [
                this_window,
                accepted,
                0,
                0,
                action as _,
            ])?
            .ignore_error();

        Ok(())
    }

    pub unsafe fn send_finished(
        &self,
        this_window: xproto::Window,
        target_window: xproto::Window,
        state: DndState,
    ) -> Result<(), X11Error> {
        let atoms = self.xconn.atoms();
        let (accepted, action) = match state {
            DndState::Accepted => (1, atoms[XdndActionPrivate]),
            DndState::Rejected => (0, atoms[DndNone]),
        };
        self.xconn
            .send_client_msg(target_window, target_window, atoms[XdndFinished] as _, None, [
                this_window,
                accepted,
                action as _,
                0,
                0,
            ])?
            .ignore_error();

        Ok(())
    }

    pub unsafe fn get_type_list(
        &self,
        source_window: xproto::Window,
    ) -> Result<Vec<xproto::Atom>, util::GetPropertyError> {
        let atoms = self.xconn.atoms();
        self.xconn.get_property(
            source_window,
            atoms[XdndTypeList],
            xproto::Atom::from(xproto::AtomEnum::ATOM),
        )
    }

    pub unsafe fn convert_selection(&self, window: xproto::Window, time: xproto::Timestamp) {
        let atoms = self.xconn.atoms();
        self.xconn
            .xcb_connection()
            .convert_selection(
                window,
                atoms[XdndSelection],
                atoms[TextUriList],
                atoms[XdndSelection],
                time,
            )
            .expect_then_ignore_error("Failed to send XdndSelection event")
    }

    pub unsafe fn read_data(
        &self,
        window: xproto::Window,
    ) -> Result<Vec<c_uchar>, util::GetPropertyError> {
        let atoms = self.xconn.atoms();
        self.xconn.get_property(window, atoms[XdndSelection], atoms[TextUriList])
    }

    /// Returns the `XdndStatus` acceptance state for the current drag payload.
    ///
    /// Before `SelectionNotify` populates `result`, we report `Accepted` so the source can
    /// continue the drag after we requested `text/uri-list`. Once `result` is known, we accept
    /// only if at least one local file path was parsed.
    pub fn status_state(result: Option<&Result<Vec<PathBuf>, DndDataParseError>>) -> DndState {
        match result {
            None => DndState::Accepted,
            Some(Ok(paths)) if !paths.is_empty() => DndState::Accepted,
            _ => DndState::Rejected,
        }
    }

    /// Returns the `XdndFinished` acceptance state for a completed drop.
    ///
    /// Reports `Accepted` only when at least one local file path was delivered; empty payloads,
    /// parse errors, or drops whose selection data never arrived report `Rejected`.
    pub fn finish_state(result: Option<&Result<Vec<PathBuf>, DndDataParseError>>) -> DndState {
        match result {
            Some(Ok(paths)) if !paths.is_empty() => DndState::Accepted,
            _ => DndState::Rejected,
        }
    }

    pub fn parse_data(data: &[c_uchar]) -> Result<Vec<PathBuf>, DndDataParseError> {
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

            // The format is specified as protocol://host/path
            // However, it's typically simply protocol:///path (or file://localhost/path).
            let path_bytes = if line.len() >= 7 && line[..7].eq_ignore_ascii_case(b"file://") {
                let after_scheme = &line[7..];
                if after_scheme.starts_with(b"/") {
                    after_scheme
                } else if after_scheme.len() >= 10
                    && after_scheme[..10].eq_ignore_ascii_case(b"localhost/")
                {
                    &after_scheme[9..]
                } else {
                    // A non-local hostname is specified
                    first_err.get_or_insert_with(|| match percent_decode(after_scheme).decode_utf8()
                    {
                        Ok(host) => DndDataParseError::HostnameSpecified(host.into_owned()),
                        Err(e) => DndDataParseError::InvalidUtf8(e),
                    });
                    continue;
                }
            } else {
                // Only the file protocol is supported
                first_err.get_or_insert_with(|| match percent_decode(line).decode_utf8() {
                    Ok(uri) => DndDataParseError::UnexpectedProtocol(uri.into_owned()),
                    Err(e) => DndDataParseError::InvalidUtf8(e),
                });
                continue;
            };

            let path_str = match percent_decode(path_bytes).decode_utf8() {
                Ok(decoded) => decoded,
                Err(e) => {
                    first_err.get_or_insert(DndDataParseError::InvalidUtf8(e));
                    continue;
                }
            };
            if path_str.contains('\0') {
                continue;
            }

            // Canonicalize when possible, but fall back to the decoded path so a missing file,
            // broken symlink, or inaccessible entry does not discard itself or sibling paths.
            let path = Path::new(path_str.as_ref())
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(path_str.as_ref()));
            path_list.push(path);
        }

        if !path_list.is_empty() {
            Ok(path_list)
        } else {
            Err(first_err.unwrap_or(DndDataParseError::EmptyData))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Dnd, DndDataParseError, DndState};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "winit-x11-dnd-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn parse_data_keeps_existing_and_unresolvable_paths_together() {
        let dir = unique_temp_dir("mixed");
        let existing = dir.join("a.txt");
        fs::write(&existing, b"hello").expect("write existing file");
        let missing = dir.join("missing.txt");
        let broken_link = dir.join("dangling.txt");
        symlink(dir.join("nowhere.txt"), &broken_link).expect("create dangling symlink");

        let payload = format!(
            "file://{}\r\nfile://{}\r\nfile://{}\r\n",
            existing.display(),
            missing.display(),
            broken_link.display(),
        );
        let parsed = Dnd::parse_data(payload.as_bytes()).expect("mixed batch must succeed");
        let expected_existing = existing.canonicalize().expect("canonicalize existing");
        assert_eq!(parsed, vec![expected_existing, missing, broken_link]);
        assert_eq!(Dnd::finish_state(Some(&Ok(parsed))), DndState::Accepted);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_data_delivers_unresolvable_only_file_uri_and_accepts_finish() {
        let missing = PathBuf::from("/nonexistent/winit-x11-dnd-only-missing/a.txt");
        let payload = format!("file://{}\r\n", missing.display());
        let parsed = Dnd::parse_data(payload.as_bytes()).expect("unresolvable file URI succeeds");
        assert_eq!(parsed, vec![missing]);
        assert_eq!(Dnd::finish_state(Some(&Ok(parsed))), DndState::Accepted);
    }

    #[test]
    fn parse_data_supports_localhost_comments_lf_nuls_and_percent_encoding() {
        let payload = b"# RFC 2483 comment\r\nfile://localhost/nonexistent/winit-x11-dnd/with%20space.txt\nfile:///nonexistent/winit-x11-dnd/line%0D%0Abreak.txt\r\n\0";
        let parsed = Dnd::parse_data(payload).expect("valid URIs must parse");
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/nonexistent/winit-x11-dnd/with space.txt"),
                PathBuf::from("/nonexistent/winit-x11-dnd/line\r\nbreak.txt"),
            ]
        );
    }

    #[test]
    fn parse_data_keeps_valid_file_uri_alongside_non_file_or_foreign_host() {
        let payload = b"https://example.com/a.txt\r\nfile://remote/b.txt\r\nfile:///nonexistent/winit-x11-dnd/valid.txt\r\n";
        let parsed = Dnd::parse_data(payload).expect("valid file URI must survive sibling non-file URIs");
        assert_eq!(parsed, vec![PathBuf::from("/nonexistent/winit-x11-dnd/valid.txt")]);
    }

    #[test]
    fn parse_data_rejects_empty_non_file_foreign_host_and_invalid_utf8() {
        assert!(matches!(Dnd::parse_data(b""), Err(DndDataParseError::EmptyData)));
        assert!(matches!(Dnd::parse_data(b"\r\n\0"), Err(DndDataParseError::EmptyData)));
        assert!(matches!(Dnd::parse_data(b"# only comment\r\n"), Err(DndDataParseError::EmptyData)));
        assert!(matches!(
            Dnd::parse_data(b"https://example.com/a.txt\r\n"),
            Err(DndDataParseError::UnexpectedProtocol(_))
        ));
        assert!(matches!(
            Dnd::parse_data(b"file://remote/a.txt\r\n"),
            Err(DndDataParseError::HostnameSpecified(_))
        ));
        assert!(matches!(
            Dnd::parse_data(&[0xff, 0xfe]),
            Err(DndDataParseError::InvalidUtf8(_))
        ));
        assert!(matches!(
            Dnd::parse_data(b"file:///tmp/%FF%FE\r\n"),
            Err(DndDataParseError::InvalidUtf8(_))
        ));
    }

    #[test]
    fn finish_and_status_states_reject_empty_errors_and_missing_data() {
        assert_eq!(Dnd::finish_state(None), DndState::Rejected);
        assert_eq!(Dnd::finish_state(Some(&Ok(Vec::new()))), DndState::Rejected);
        assert_eq!(
            Dnd::finish_state(Some(&Err(DndDataParseError::EmptyData))),
            DndState::Rejected
        );
        assert_eq!(
            Dnd::finish_state(Some(&Err(DndDataParseError::UnexpectedProtocol(
                "https://example.com".into()
            )))),
            DndState::Rejected
        );
        assert_eq!(
            Dnd::finish_state(Some(&Ok(vec![PathBuf::from("/tmp/a.txt")]))),
            DndState::Accepted
        );

        // Status stays Accepted while selection data is still in flight, then mirrors delivery.
        assert_eq!(Dnd::status_state(None), DndState::Accepted);
        assert_eq!(
            Dnd::status_state(Some(&Ok(vec![PathBuf::from("/tmp/a.txt")]))),
            DndState::Accepted
        );
        assert_eq!(Dnd::status_state(Some(&Ok(Vec::new()))), DndState::Rejected);
        assert_eq!(
            Dnd::status_state(Some(&Err(DndDataParseError::EmptyData))),
            DndState::Rejected
        );
    }
}
