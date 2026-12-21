//! Bounded depth-1 background writer that overlaps `bidiff` work with multithreaded Zstd input.
//!
//! Chunks travel over a FIFO `sync_channel(1)`, preserving exact byte order and chunk boundaries
//! so compressed output is byte-for-byte identical to direct writes.

#![forbid(unsafe_code)]

use std::io::{self, Write};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

const FEEDER_THREAD_NAME: &str = "rune-delta-zstd";

/// Writes delta payload bytes either directly to `W` or through a single bounded background thread.
pub(crate) enum EncoderSink<W: Write + Send + 'static> {
    Direct(W),
    Pipelined(PipelinedFeeder<W>),
}

/// Depth-1 FIFO background feeder. Kept as a separate inner type so [`EncoderSink::finish`] can
/// move out of `Direct(W)` while `Pipelined` still joins its worker thread on [`Drop`].
pub(crate) struct PipelinedFeeder<W: Write + Send + 'static> {
    tx: Option<SyncSender<Vec<u8>>>,
    handle: Option<JoinHandle<io::Result<W>>>,
}

impl<W: Write + Send + 'static> EncoderSink<W> {
    /// Wraps `writer`, spawning a bounded depth-1 feeder thread only when `pipelined` is `true`.
    pub(crate) fn new(writer: W, pipelined: bool) -> io::Result<Self> {
        if !pipelined {
            return Ok(Self::Direct(writer));
        }
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let handle = thread::Builder::new()
            .name(FEEDER_THREAD_NAME.to_owned())
            .spawn(move || -> io::Result<W> {
                let mut writer = writer;
                while let Ok(chunk) = rx.recv() {
                    writer.write_all(&chunk)?;
                }
                Ok(writer)
            })?;
        Ok(Self::Pipelined(PipelinedFeeder {
            tx: Some(tx),
            handle: Some(handle),
        }))
    }

    /// Writes an owned buffer without copying when pipelined.
    pub(crate) fn write_owned(&mut self, buf: Vec<u8>) -> io::Result<()> {
        match self {
            Self::Direct(writer) => writer.write_all(&buf),
            Self::Pipelined(feeder) => {
                if buf.is_empty() {
                    Ok(())
                } else {
                    feeder.send(buf)
                }
            }
        }
    }

    /// Drains any queued write, joins the feeder thread if active, and returns `W`.
    pub(crate) fn finish(self) -> io::Result<W> {
        match self {
            Self::Direct(writer) => Ok(writer),
            Self::Pipelined(mut feeder) => feeder.take_worker_result(),
        }
    }
}

impl<W: Write + Send + 'static> Write for EncoderSink<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Direct(writer) => writer.write(buf),
            Self::Pipelined(feeder) => {
                if !buf.is_empty() {
                    feeder.send(buf.to_vec())?;
                }
                Ok(buf.len())
            }
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            Self::Direct(writer) => writer.write_all(buf),
            Self::Pipelined(feeder) => {
                if !buf.is_empty() {
                    feeder.send(buf.to_vec())?;
                }
                Ok(())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Direct(writer) => writer.flush(),
            Self::Pipelined(feeder) => {
                if feeder.tx.is_some() {
                    Ok(())
                } else {
                    Err(closed_pipe("delta zstd feeder already closed"))
                }
            }
        }
    }
}

impl<W: Write + Send + 'static> PipelinedFeeder<W> {
    fn send(&mut self, buf: Vec<u8>) -> io::Result<()> {
        let Some(tx) = &self.tx else {
            return Err(closed_pipe("delta zstd feeder already closed"));
        };
        if tx.send(buf).is_ok() {
            return Ok(());
        }
        // The worker dropped `rx` early; join immediately so the caller gets the real I/O error.
        match self.take_worker_result() {
            Ok(_) => Err(closed_pipe("delta zstd feeder exited unexpectedly")),
            Err(err) => Err(err),
        }
    }

    fn take_worker_result(&mut self) -> io::Result<W> {
        drop(self.tx.take());
        let Some(handle) = self.handle.take() else {
            return Err(closed_pipe("delta zstd feeder already closed"));
        };
        match handle.join() {
            Ok(result) => result,
            Err(_) => Err(io::Error::other("delta zstd feeder thread panicked")),
        }
    }
}

impl<W: Write + Send + 'static> Drop for PipelinedFeeder<W> {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }
}

fn closed_pipe(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, msg)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use super::EncoderSink;

    #[test]
    fn pipelined_matches_direct_and_handles_empty_writes() {
        let mut direct = EncoderSink::new(Vec::new(), false).unwrap();
        let mut pipelined = EncoderSink::new(Vec::new(), true).unwrap();

        for sink in [&mut direct, &mut pipelined] {
            sink.write_owned(Vec::new()).unwrap();
            sink.write_all(b"").unwrap();
            sink.write_all(b"header:").unwrap();
            assert_eq!(sink.write(b"").unwrap(), 0);
            assert_eq!(sink.write(b"abc").unwrap(), 3);
            sink.write_owned(b"-payload-".to_vec()).unwrap();
            sink.write_owned(Vec::new()).unwrap();
            sink.write_owned(vec![0x5a; 128 * 1024]).unwrap();
            sink.write_all(b":tail").unwrap();
        }

        let direct_bytes = direct.finish().unwrap();
        let pipelined_bytes = pipelined.finish().unwrap();
        assert_eq!(pipelined_bytes, direct_bytes);
        assert_eq!(pipelined_bytes.len(), 7 + 3 + 9 + 128 * 1024 + 5);
    }

    #[derive(Debug)]
    struct FailWriter;

    impl Write for FailWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "simulated write failure",
            ))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn pipelined_propagates_write_error_on_send_and_finish() {
        // Bounded capacity 1 guarantees at most 3 non-empty sends hit `SendError` once the worker
        // exits on the first write failure, surfacing the real `io::Error`.
        let mut sink = EncoderSink::new(FailWriter, true).unwrap();
        let mut send_err = None;
        for _ in 0..4 {
            if let Err(err) = sink.write_owned(vec![1u8; 16]) {
                send_err = Some(err);
                break;
            }
        }
        let err = send_err.expect("expected write_owned to surface worker error");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("simulated write failure"), "{err}");

        // Single write followed directly by `finish` also surfaces the real `io::Error`.
        let mut sink = EncoderSink::new(FailWriter, true).unwrap();
        sink.write_owned(vec![2u8; 16]).unwrap();
        let err = sink
            .finish()
            .expect_err("expected finish to surface worker error");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("simulated write failure"), "{err}");
    }

    #[test]
    fn pipelined_drop_joins_worker_without_leaking() {
        struct DropTrackWriter {
            started: Option<mpsc::Sender<()>>,
            dropped: Arc<AtomicBool>,
        }

        impl Write for DropTrackWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if let Some(tx) = self.started.take() {
                    tx.send(()).ok();
                }
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl Drop for DropTrackWriter {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::Release);
            }
        }

        let (started_tx, started_rx) = mpsc::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let mut sink = EncoderSink::new(
            DropTrackWriter {
                started: Some(started_tx),
                dropped: Arc::clone(&dropped),
            },
            true,
        )
        .unwrap();
        sink.write_owned(vec![7u8; 8]).unwrap();
        started_rx.recv().unwrap();
        drop(sink);
        assert!(dropped.load(Ordering::Acquire));
    }

    #[derive(Debug)]
    struct PanicWriter;

    impl Write for PanicWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            panic!("boom");
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn pipelined_propagates_worker_panic() {
        let mut sink = EncoderSink::new(PanicWriter, true).unwrap();
        sink.write_owned(vec![1u8; 4]).unwrap();
        let err = sink
            .finish()
            .expect_err("expected finish to report worker panic");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(err.to_string().contains("panicked"), "{err}");
    }
}
