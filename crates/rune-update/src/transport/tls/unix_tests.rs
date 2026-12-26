//! Unit tests for Unix OpenSSL custom BIO callbacks (`bio_read` / `bio_write`).

use std::ffi::{c_char, c_int, c_void};
use std::io::{self, Read, Write};
use std::mem::MaybeUninit;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_http::IoStream;

use super::{BIO_NOCLOSE, Bio, BioState, NativeStream, bio_read, bio_write, client};

struct ScriptedStream {
    payload: Vec<u8>,
    observed_read_buf: Arc<Mutex<Vec<u8>>>,
    over_read: bool,
    over_write: bool,
}

impl Read for ScriptedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        *self.observed_read_buf.lock().expect("lock observed buf") = buf.to_vec();
        if self.over_read {
            return Ok(buf.len() + 1);
        }
        let n = self.payload.len().min(buf.len());
        buf[..n].copy_from_slice(&self.payload[..n]);
        Ok(n)
    }
}

impl Write for ScriptedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.over_write {
            return Ok(buf.len() + 1);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl IoStream for ScriptedStream {
    fn set_read_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn set_write_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
        Ok(())
    }
}

/// Builds a live OpenSSL `SSL` + custom `BIO` pair owned by [`NativeStream`] so teardown frees
/// both `SSL`/`BIO` and [`BioState`] cleanly even on assertion failure.
fn make_bio(sock: Box<dyn IoStream>) -> (NativeStream, *mut Bio) {
    let openssl = client().expect("system OpenSSL must be available");
    let api = &openssl.api;
    // SAFETY: `openssl.ctx` is a valid shared `SSL_CTX`.
    let ssl = unsafe { (api.ssl_new)(openssl.ctx) };
    assert!(!ssl.is_null(), "SSL_new returned null");
    // SAFETY: `openssl.bio_method` is a valid shared `BIO_METHOD`.
    let bio = unsafe { (api.bio_new)(openssl.bio_method) };
    assert!(!bio.is_null(), "BIO_new returned null");
    let state = Box::into_raw(Box::new(BioState {
        sock,
        last_err: None,
    }));
    // SAFETY: `bio` and `ssl` are freshly allocated; `SSL_set_bio` takes ownership of `bio` and
    // `NativeStream::drop` frees `ssl` before reclaiming `state`.
    unsafe {
        (api.bio_set_data)(bio, state.cast::<c_void>());
        (api.bio_set_shutdown)(bio, BIO_NOCLOSE);
        (api.bio_set_init)(bio, 1);
        (api.ssl_set_bio)(ssl, bio, bio);
    }
    (NativeStream { api, ssl, state }, bio)
}

#[test]
fn bio_read_zero_initializes_output_buffer_before_socket_read() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let stream = ScriptedStream {
        payload: b"hello-tls".to_vec(),
        observed_read_buf: Arc::clone(&observed),
        over_read: false,
        over_write: false,
    };
    let (_guard, bio) = make_bio(Box::new(stream));

    let mut out = [0xA5u8; 32];
    // SAFETY: `bio` is owned by `_guard` and `out` is writable for `out.len()` bytes.
    let rc = unsafe { bio_read(bio, out.as_mut_ptr().cast::<c_char>(), out.len() as c_int) };

    assert_eq!(rc, 9);
    assert_eq!(
        *observed.lock().expect("lock observed buf"),
        vec![0u8; 32],
        "bio_read must zero-initialize OpenSSL's output buffer before forming &mut [u8]"
    );
    assert_eq!(&out[..9], b"hello-tls");
    assert_eq!(&out[9..], &[0u8; 23]);
}

#[test]
fn bio_read_accepts_uninitialized_output_buffer() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let stream = ScriptedStream {
        payload: b"tls-record".to_vec(),
        observed_read_buf: Arc::clone(&observed),
        over_read: false,
        over_write: false,
    };
    let (_guard, bio) = make_bio(Box::new(stream));

    let mut out = MaybeUninit::<[u8; 24]>::uninit();
    // SAFETY: `bio` is owned by `_guard` and `out` is writable for 24 bytes; `bio_read`
    // zero-initializes all 24 bytes before forming `&mut [u8]`.
    let rc = unsafe { bio_read(bio, out.as_mut_ptr().cast::<c_char>(), 24) };

    assert_eq!(rc, 10);
    // SAFETY: `bio_read` initialized all 24 bytes of `out`.
    let bytes = unsafe { out.assume_init() };
    assert_eq!(&bytes[..10], b"tls-record");
    assert_eq!(&bytes[10..], &[0u8; 14]);
}

#[test]
fn bio_read_rejects_over_read_from_stream() {
    let stream = ScriptedStream {
        payload: Vec::new(),
        observed_read_buf: Arc::new(Mutex::new(Vec::new())),
        over_read: true,
        over_write: false,
    };
    let (guard, bio) = make_bio(Box::new(stream));

    let mut out = [0u8; 16];
    // SAFETY: `bio` is owned by `guard` and `out` is writable for 16 bytes.
    let rc = unsafe { bio_read(bio, out.as_mut_ptr().cast::<c_char>(), out.len() as c_int) };

    assert_eq!(rc, -1);
    // SAFETY: No `SSL_*` or BIO callback is active.
    let err = unsafe { (&mut *guard.state).last_err.take() }.expect("recorded InvalidData error");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn bio_write_rejects_over_write_from_stream() {
    let stream = ScriptedStream {
        payload: Vec::new(),
        observed_read_buf: Arc::new(Mutex::new(Vec::new())),
        over_read: false,
        over_write: true,
    };
    let (guard, bio) = make_bio(Box::new(stream));

    let input = [0x5Au8; 16];
    // SAFETY: `bio` is owned by `guard` and `input` is readable for 16 bytes.
    let rc = unsafe { bio_write(bio, input.as_ptr().cast::<c_char>(), input.len() as c_int) };

    assert_eq!(rc, -1);
    // SAFETY: No `SSL_*` or BIO callback is active.
    let err = unsafe { (&mut *guard.state).last_err.take() }.expect("recorded InvalidData error");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}
