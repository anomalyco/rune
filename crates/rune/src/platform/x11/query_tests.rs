use std::cell::Cell;
use std::rc::Rc;

use super::*;

struct FakeConn {
    id: usize,
    dropped: Rc<Cell<usize>>,
}

impl Drop for FakeConn {
    fn drop(&mut self) {
        self.dropped.set(self.dropped.get() + 1);
    }
}

#[test]
fn reuses_one_connection_across_queries() {
    let cache = QueryCache::new();
    let connects = Cell::new(0usize);
    let dropped = Rc::new(Cell::new(0usize));
    let connect = || {
        connects.set(connects.get() + 1);
        Some(FakeConn { id: connects.get(), dropped: dropped.clone() })
    };

    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer((c.id, 10))), Some((1, 10)));
    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer((c.id, 20))), Some((1, 20)));
    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer(c.id)), Some(1));
    assert_eq!(connects.get(), 1);
    assert_eq!(dropped.get(), 0);
}

#[test]
fn keeps_connection_when_query_has_no_answer() {
    let cache = QueryCache::new();
    let connects = Cell::new(0usize);
    let dropped = Rc::new(Cell::new(0usize));
    let connect = || {
        connects.set(connects.get() + 1);
        Some(FakeConn { id: connects.get(), dropped: dropped.clone() })
    };

    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer(c.id)), Some(1));
    assert_eq!(cache.query::<usize>(connect, |_| QueryOutcome::NoAnswer), None);
    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer(c.id)), Some(1));
    assert_eq!(connects.get(), 1);
    assert_eq!(dropped.get(), 0);
}

#[test]
fn drops_and_reconnects_once_when_cached_connection_breaks() {
    let cache = QueryCache::new();
    let connects = Cell::new(0usize);
    let dropped = Rc::new(Cell::new(0usize));
    let connect = || {
        connects.set(connects.get() + 1);
        Some(FakeConn { id: connects.get(), dropped: dropped.clone() })
    };

    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer(c.id)), Some(1));
    // Connection 1 breaks (for instance, the X server restarted); the query drops it and
    // reconnects once so the caller gets an answer from connection 2.
    let answer = cache.query(connect, |c| {
        if c.id == 1 { QueryOutcome::Disconnected } else { QueryOutcome::Answer(c.id) }
    });
    assert_eq!(answer, Some(2));
    assert_eq!(connects.get(), 2);
    assert_eq!(dropped.get(), 1);
    // Subsequent queries reuse connection 2.
    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer(c.id)), Some(2));
    assert_eq!(connects.get(), 2);
}

#[test]
fn fresh_connection_failure_does_not_retry_immediately() {
    let cache = QueryCache::new();
    let connects = Cell::new(0usize);
    let dropped = Rc::new(Cell::new(0usize));
    let connect = || {
        connects.set(connects.get() + 1);
        Some(FakeConn { id: connects.get(), dropped: dropped.clone() })
    };

    assert_eq!(cache.query::<usize>(connect, |_| QueryOutcome::Disconnected), None);
    assert_eq!(connects.get(), 1);
    assert_eq!(dropped.get(), 1);
}

#[test]
fn recovers_once_server_returns_after_disconnect() {
    let cache = QueryCache::new();
    let connects = Cell::new(0usize);
    let server_up = Cell::new(true);
    let dropped = Rc::new(Cell::new(0usize));
    let connect = || {
        connects.set(connects.get() + 1);
        server_up.get().then(|| FakeConn { id: connects.get(), dropped: dropped.clone() })
    };

    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer(c.id)), Some(1));
    server_up.set(false);
    assert_eq!(cache.query::<usize>(connect, |_| QueryOutcome::Disconnected), None);
    assert_eq!(dropped.get(), 1);
    assert_eq!(connects.get(), 2);

    server_up.set(true);
    assert_eq!(cache.query(connect, |c| QueryOutcome::Answer(c.id)), Some(3));
    assert_eq!(connects.get(), 3);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[test]
fn classify_reply_distinguishes_protocol_errors_from_disconnects() {
    use rune_core::linux_x11::{ConnectionError, ErrorKind, ReplyError, X11Error};

    assert_eq!(classify_reply::<u32>(Ok(Some(7))), QueryOutcome::Answer(7));
    assert_eq!(classify_reply::<u32>(Ok(None)), QueryOutcome::NoAnswer);
    let x11_error = X11Error {
        error_kind: ErrorKind::Unknown(0),
        error_code: 0,
        sequence: 1,
        bad_value: 0,
        minor_opcode: 0,
        major_opcode: 0,
        extension_name: None,
        request_name: None,
    };
    assert_eq!(classify_reply::<u32>(Err(ReplyError::X11Error(x11_error))), QueryOutcome::NoAnswer);
    assert_eq!(
        classify_reply::<u32>(Err(ReplyError::ConnectionError(ConnectionError::UnsupportedExtension))),
        QueryOutcome::NoAnswer,
    );
    let io_error = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed");
    assert_eq!(
        classify_reply::<u32>(Err(ReplyError::ConnectionError(ConnectionError::IoError(io_error)))),
        QueryOutcome::Disconnected,
    );
    assert_eq!(
        classify_reply::<u32>(Err(ReplyError::ConnectionError(ConnectionError::UnknownError))),
        QueryOutcome::Disconnected,
    );
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[test]
fn classify_reply_or_id_distinguishes_protocol_errors_from_disconnects() {
    use rune_core::linux_x11::{ConnectionError, ErrorKind, ReplyOrIdError, X11Error};

    assert_eq!(classify_reply_or_id::<u32>(Ok(Some(7))), QueryOutcome::Answer(7));
    assert_eq!(classify_reply_or_id::<u32>(Ok(None)), QueryOutcome::NoAnswer);
    let x11_error = X11Error {
        error_kind: ErrorKind::Unknown(0),
        error_code: 0,
        sequence: 1,
        bad_value: 0,
        minor_opcode: 0,
        major_opcode: 0,
        extension_name: None,
        request_name: None,
    };
    assert_eq!(classify_reply_or_id::<u32>(Err(ReplyOrIdError::X11Error(x11_error))), QueryOutcome::NoAnswer);
    assert_eq!(
        classify_reply_or_id::<u32>(Err(ReplyOrIdError::ConnectionError(ConnectionError::UnsupportedExtension))),
        QueryOutcome::NoAnswer,
    );
    assert_eq!(classify_reply_or_id::<u32>(Err(ReplyOrIdError::IdsExhausted)), QueryOutcome::Disconnected);
    assert_eq!(
        classify_reply_or_id::<u32>(Err(ReplyOrIdError::ConnectionError(ConnectionError::UnknownError))),
        QueryOutcome::Disconnected,
    );
}

fn encode_xsettings(little: bool, entries: &[(&[u8], XSettingValue<'_>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(if little { b'l' } else { b'B' });
    out.extend_from_slice(&[0, 0, 0]);
    let put_u16 = |buf: &mut Vec<u8>, v: u16| {
        buf.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
    };
    let put_u32 = |buf: &mut Vec<u8>, v: u32| {
        buf.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
    };
    let put_i32 = |buf: &mut Vec<u8>, v: i32| {
        buf.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
    };
    let pad4 = |buf: &mut Vec<u8>, len: usize| {
        let rem = len & 3;
        if rem != 0 {
            buf.extend(std::iter::repeat_n(0u8, 4 - rem));
        }
    };
    put_u32(&mut out, 1); // serial
    put_u32(&mut out, entries.len() as u32);
    for (name, val) in entries {
        let kind = match val {
            XSettingValue::Int(_) => 0u8,
            XSettingValue::Str(_) => 1u8,
            XSettingValue::Color(_) => 2u8,
        };
        out.push(kind);
        out.push(0);
        put_u16(&mut out, name.len() as u16);
        out.extend_from_slice(name);
        pad4(&mut out, name.len());
        put_u32(&mut out, 0); // last-change-serial
        match val {
            XSettingValue::Int(v) => put_i32(&mut out, *v),
            XSettingValue::Str(s) => {
                put_u32(&mut out, s.len() as u32);
                out.extend_from_slice(s);
                pad4(&mut out, s.len());
            }
            XSettingValue::Color(c) => {
                for ch in c {
                    put_u16(&mut out, *ch);
                }
            }
        }
    }
    out
}

enum XSettingValue<'a> {
    Int(i32),
    Str(&'a [u8]),
    Color([u16; 4]),
}

#[test]
fn parses_xft_dpi_from_resource_manager() {
    assert_eq!(parse_xft_dpi(""), None);
    assert_eq!(parse_xft_dpi("Xft.antialias: 1\nXft.rgba: rgb\n"), None);
    assert_eq!(parse_xft_dpi("Xft.dpi: 96\n"), Some(96.0));
    assert_eq!(parse_xft_dpi("Xft.dpi:\t120\n"), Some(120.0));
    assert_eq!(parse_xft_dpi("  Xft.dpi: 144.0\n"), Some(144.0));
    assert_eq!(parse_xft_dpi("Xft.dpi: 96\nXft.dpi: 144\n"), Some(144.0));
    assert_eq!(parse_xft_dpi("Xft.dpi: 0\n"), None);
    assert_eq!(parse_xft_dpi("Xft.dpi: -96\n"), None);
    assert_eq!(parse_xft_dpi("Xft.dpi: NaN\n"), None);
    assert_eq!(parse_xft_dpi("Xft.dpi: inf\n"), None);
    assert_eq!(parse_xft_dpi("Xft.dpi: bogus\n"), None);
}

#[test]
fn parses_xsettings_dpi_in_both_endiannesses_and_rejects_unset_or_malformed() {
    for little in [true, false] {
        let blob = encode_xsettings(
            little,
            &[
                (b"Xft/RGBA", XSettingValue::Str(b"rgb")),
                (b"Net/Bg", XSettingValue::Color([1, 2, 3, 4])),
                (b"Xft/DPI", XSettingValue::Int(120 * 1024)),
            ],
        );
        assert_eq!(parse_xsettings_dpi(&blob), Some(120.0), "little={little}");

        let dpi_144 = encode_xsettings(little, &[(b"Xft/DPI", XSettingValue::Int(144 * 1024))]);
        assert_eq!(parse_xsettings_dpi(&dpi_144), Some(144.0), "little={little}");

        // GTK/GNOME uses -1 to indicate an unset DPI.
        let unset = encode_xsettings(little, &[(b"Xft/DPI", XSettingValue::Int(-1))]);
        assert_eq!(parse_xsettings_dpi(&unset), None, "little={little}");

        let zero = encode_xsettings(little, &[(b"Xft/DPI", XSettingValue::Int(0))]);
        assert_eq!(parse_xsettings_dpi(&zero), None, "little={little}");

        let missing = encode_xsettings(little, &[(b"Xft/Antialias", XSettingValue::Int(1))]);
        assert_eq!(parse_xsettings_dpi(&missing), None, "little={little}");

        // Truncated integer value must fail cleanly.
        assert_eq!(parse_xsettings_dpi(&dpi_144[..dpi_144.len() - 2]), None, "little={little}");
    }
    assert_eq!(parse_xsettings_dpi(&[]), None);
    assert_eq!(parse_xsettings_dpi(&[b'x'; 24]), None);
}
