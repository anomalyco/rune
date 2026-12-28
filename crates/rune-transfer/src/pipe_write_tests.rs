use std::collections::VecDeque;
use std::time::Duration;

use super::{Driver, MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT, Poll, Write, WriteOutcome, write_bounded};
use rune_core::time::Instant;

struct FakeDriver {
    now: Instant,
    cancelled: bool,
    polls: VecDeque<(Poll, Duration)>,
    writes: VecDeque<Write>,
    written: Vec<u8>,
}

impl FakeDriver {
    fn new() -> Self {
        Self {
            now: rune_core::time::now(),
            cancelled: false,
            polls: VecDeque::new(),
            writes: VecDeque::new(),
            written: Vec::new(),
        }
    }
}

impl Driver for FakeDriver {
    fn now(&mut self) -> Instant { self.now }
    fn cancelled(&self) -> bool { self.cancelled }
    fn poll_writable(&mut self, _timeout_ms: i32) -> Poll {
        let (poll, dt) = self.polls.pop_front().unwrap_or((Poll::Writable, Duration::ZERO));
        self.now += dt;
        poll
    }
    fn write(&mut self, buf: &[u8]) -> Write {
        match self.writes.pop_front().unwrap_or(Write::Bytes(buf.len())) {
            Write::Bytes(n) => {
                let take = n.min(buf.len());
                self.written.extend_from_slice(&buf[..take]);
                Write::Bytes(take)
            }
            other => other,
        }
    }
}

#[test]
fn write_bounded_handles_chunked_writes_eagain_and_interrupted() {
    let mut d = FakeDriver::new();
    d.polls.push_back((Poll::Interrupted, Duration::from_millis(1)));
    d.polls.push_back((Poll::Writable, Duration::from_millis(1)));
    d.writes.push_back(Write::WouldBlock);
    d.polls.push_back((Poll::Writable, Duration::from_millis(1)));
    d.writes.push_back(Write::Bytes(4));
    d.polls.push_back((Poll::Writable, Duration::from_millis(1)));
    d.writes.push_back(Write::Interrupted);
    d.polls.push_back((Poll::Writable, Duration::from_millis(1)));
    d.writes.push_back(Write::Bytes(6));

    let out = write_bounded(&mut d, b"0123456789", MAX_PIPE_WRITE_BYTES, Duration::from_secs(1));
    assert_eq!(out, WriteOutcome::Complete);
    assert_eq!(d.written, b"0123456789");
}

#[test]
fn write_bounded_enforces_size_cap_epipe_timeout_and_cancel() {
    // Exceeding max_bytes fails immediately without touching the fd.
    let mut d = FakeDriver::new();
    assert_eq!(write_bounded(&mut d, b"abcdef", 4, Duration::from_secs(1)), WriteOutcome::TooLarge);
    assert!(d.written.is_empty());

    // Empty payload succeeds immediately.
    assert_eq!(write_bounded(&mut d, b"", 4, Duration::from_secs(1)), WriteOutcome::Complete);

    // EPIPE maps to PeerClosed.
    d.writes.push_back(Write::BrokenPipe);
    assert_eq!(write_bounded(&mut d, b"hi", 64, Duration::from_secs(1)), WriteOutcome::PeerClosed);

    // Stalled peer expires at deadline.
    let mut d = FakeDriver::new();
    d.polls.push_back((Poll::Writable, Duration::from_millis(60)));
    d.writes.push_back(Write::WouldBlock);
    assert_eq!(write_bounded(&mut d, b"hi", 64, Duration::from_millis(50)), WriteOutcome::TimedOut);

    // Cancelled driver exits immediately.
    let mut d = FakeDriver::new();
    d.cancelled = true;
    assert_eq!(write_bounded(&mut d, b"hi", 64, PIPE_WRITE_TIMEOUT), WriteOutcome::Cancelled);

    // Poll-level PeerClosed, Cancelled, TimedOut, Error, and Write::Error all map cleanly.
    for (poll, expected) in [
        (Poll::PeerClosed, WriteOutcome::PeerClosed),
        (Poll::Cancelled, WriteOutcome::Cancelled),
        (Poll::TimedOut, WriteOutcome::TimedOut),
        (Poll::Error, WriteOutcome::Error),
    ] {
        let mut d = FakeDriver::new();
        d.polls.push_back((poll, Duration::ZERO));
        assert_eq!(write_bounded(&mut d, b"hi", 64, PIPE_WRITE_TIMEOUT), expected);
    }
    let mut d = FakeDriver::new();
    d.writes.push_back(Write::Error);
    assert_eq!(write_bounded(&mut d, b"hi", 64, PIPE_WRITE_TIMEOUT), WriteOutcome::Error);
}

#[test]
fn pipe_read_and_write_guard_zero_overflow_timeouts_and_oversized_counts() {
    use crate::pipe::{Driver as ReadDriver, Poll as ReadPoll, Read, ReadOutcome, read_bounded};

    struct RawReadDriver {
        now: Instant,
        cancelled: bool,
        polls: VecDeque<ReadPoll>,
        reads: VecDeque<Read>,
        fill: Vec<u8>,
        seen_timeouts: Vec<i32>,
    }

    impl ReadDriver for RawReadDriver {
        fn now(&mut self) -> Instant { self.now }
        fn cancelled(&self) -> bool { self.cancelled }
        fn poll(&mut self, timeout_ms: i32) -> ReadPoll {
            self.seen_timeouts.push(timeout_ms);
            self.polls.pop_front().unwrap_or(ReadPoll::Error)
        }
        fn read(&mut self, buf: &mut [u8]) -> Read {
            if !self.fill.is_empty() {
                let n = self.fill.len().min(buf.len());
                buf[..n].copy_from_slice(&self.fill[..n]);
                self.fill.drain(..n);
            }
            self.reads.pop_front().unwrap_or(Read::Eof)
        }
    }

    struct RawWriteDriver {
        now: Instant,
        cancelled: bool,
        polls: VecDeque<Poll>,
        writes: VecDeque<Write>,
        seen_timeouts: Vec<i32>,
    }

    impl Driver for RawWriteDriver {
        fn now(&mut self) -> Instant { self.now }
        fn cancelled(&self) -> bool { self.cancelled }
        fn poll_writable(&mut self, timeout_ms: i32) -> Poll {
            self.seen_timeouts.push(timeout_ms);
            self.polls.pop_front().unwrap_or(Poll::Error)
        }
        fn write(&mut self, _buf: &[u8]) -> Write {
            self.writes.pop_front().unwrap_or(Write::Error)
        }
    }

    let now = rune_core::time::now();
    let mut r = RawReadDriver {
        now,
        cancelled: false,
        polls: VecDeque::new(),
        reads: VecDeque::new(),
        fill: Vec::new(),
        seen_timeouts: Vec::new(),
    };
    assert_eq!(read_bounded(&mut r, 16, Duration::ZERO), Some(ReadOutcome::TimedOut));
    assert!(r.seen_timeouts.is_empty());
    r.cancelled = true;
    assert_eq!(read_bounded(&mut r, 16, Duration::ZERO), None);
    assert!(r.seen_timeouts.is_empty());

    let mut r_max = RawReadDriver {
        now,
        cancelled: false,
        polls: VecDeque::from([ReadPoll::TimedOut, ReadPoll::Readable]),
        reads: VecDeque::from([Read::Bytes(2), Read::Eof]),
        fill: b"ok".to_vec(),
        seen_timeouts: Vec::new(),
    };
    assert_eq!(
        read_bounded(&mut r_max, 16, Duration::MAX),
        Some(ReadOutcome::Bytes(b"ok".to_vec())),
    );
    assert_eq!(r_max.seen_timeouts, [i32::MAX, i32::MAX]);

    for (max_bytes, reported, expected) in [
        (8usize, 10usize, ReadOutcome::Error),
        (usize::MAX, usize::MAX, ReadOutcome::Error),
        (4usize, 5usize, ReadOutcome::TooLarge),
    ] {
        let mut r_bad = RawReadDriver {
            now,
            cancelled: false,
            polls: VecDeque::from([ReadPoll::Readable]),
            reads: VecDeque::from([Read::Bytes(reported)]),
            fill: Vec::new(),
            seen_timeouts: Vec::new(),
        };
        assert_eq!(read_bounded(&mut r_bad, max_bytes, Duration::from_secs(1)), Some(expected));
    }

    let mut w = RawWriteDriver {
        now,
        cancelled: false,
        polls: VecDeque::new(),
        writes: VecDeque::new(),
        seen_timeouts: Vec::new(),
    };
    assert_eq!(write_bounded(&mut w, b"hi", 16, Duration::ZERO), WriteOutcome::TimedOut);
    assert!(w.seen_timeouts.is_empty());
    w.cancelled = true;
    assert_eq!(write_bounded(&mut w, b"hi", 16, Duration::ZERO), WriteOutcome::Cancelled);
    assert!(w.seen_timeouts.is_empty());

    let mut w_max = RawWriteDriver {
        now,
        cancelled: false,
        polls: VecDeque::from([Poll::TimedOut, Poll::Writable]),
        writes: VecDeque::from([Write::Bytes(2)]),
        seen_timeouts: Vec::new(),
    };
    assert_eq!(write_bounded(&mut w_max, b"hi", 16, Duration::MAX), WriteOutcome::Complete);
    assert_eq!(w_max.seen_timeouts, [i32::MAX, i32::MAX]);

    let mut w_round = RawWriteDriver {
        now,
        cancelled: false,
        polls: VecDeque::from([Poll::Writable]),
        writes: VecDeque::from([Write::Bytes(2)]),
        seen_timeouts: Vec::new(),
    };
    assert_eq!(
        write_bounded(&mut w_round, b"hi", 16, Duration::from_nanos(1_500_000)),
        WriteOutcome::Complete,
    );
    assert_eq!(w_round.seen_timeouts, [2]);

    for writes in [
        &[Write::Bytes(3)][..],
        &[Write::Bytes(usize::MAX)][..],
        &[Write::Bytes(1), Write::Bytes(2)][..],
    ] {
        let mut w_bad = RawWriteDriver {
            now,
            cancelled: false,
            polls: VecDeque::from([Poll::Writable; 2]),
            writes: writes.iter().copied().collect(),
            seen_timeouts: Vec::new(),
        };
        assert_eq!(
            write_bounded(&mut w_bad, b"hi", 16, Duration::from_secs(1)),
            WriteOutcome::Error,
        );
    }
}

#[test]
fn pipe_read_and_write_recheck_deadline_before_io() {
    use crate::pipe::{Driver as ReadDriver, Poll as ReadPoll, Read, ReadOutcome, read_bounded};

    struct TickingReadDriver {
        now: Instant,
        poll_dt: Duration,
        reads: VecDeque<(Read, Duration)>,
        read_calls: usize,
    }

    impl ReadDriver for TickingReadDriver {
        fn now(&mut self) -> Instant { self.now }
        fn cancelled(&self) -> bool { false }
        fn poll(&mut self, _timeout_ms: i32) -> ReadPoll {
            self.now += self.poll_dt;
            ReadPoll::Readable
        }
        fn read(&mut self, buf: &mut [u8]) -> Read {
            self.read_calls += 1;
            let (res, dt) = self.reads.pop_front().unwrap_or((Read::Eof, Duration::ZERO));
            if let Read::Bytes(n) = res {
                buf[..n].fill(b'a');
            }
            self.now += dt;
            res
        }
    }

    // Inner read loop stops at the deadline on late poll, continuous reads, and Interrupted.
    for (poll_ms, first, expected_calls) in [
        (50, Read::Eof, 0),
        (0, Read::Bytes(1), 1),
        (0, Read::Interrupted, 1),
    ] {
        let mut r = TickingReadDriver {
            now: rune_core::time::now(),
            poll_dt: Duration::from_millis(poll_ms),
            reads: VecDeque::from([
                (first, Duration::from_millis(50)),
                (Read::Eof, Duration::ZERO),
            ]),
            read_calls: 0,
        };
        assert_eq!(
            read_bounded(&mut r, 16, Duration::from_millis(50)),
            Some(ReadOutcome::TimedOut),
        );
        assert_eq!(r.read_calls, expected_calls);
    }

    // Poll::Writable returning at or after the deadline times out without calling write.
    for elapsed_ms in [50, 60] {
        let mut d = FakeDriver::new();
        d.polls.push_back((Poll::Writable, Duration::from_millis(elapsed_ms)));
        d.writes.push_back(Write::Bytes(2));
        assert_eq!(
            write_bounded(&mut d, b"hi", 64, Duration::from_millis(50)),
            WriteOutcome::TimedOut,
        );
        assert!(d.written.is_empty());
        assert_eq!(d.writes.len(), 1);
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
mod unix_pipe_tests {
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    use std::sync::Arc;
    use std::time::Duration;

    use super::super::MAX_PIPE_WRITE_BYTES;
    use super::super::WriteOutcome;
    use super::super::unix::{WriteCancel, write_fd_bounded};

    fn make_unix_pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0 as RawFd; 2];
        // SAFETY: creates a fresh OS pipe pair for testing.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: newly created descriptors owned by this test.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn real_pipe_writes_over_64kib_to_slow_reader_without_blocking_caller() {
        let (read_fd, write_fd) = make_unix_pipe();
        let payload: Arc<[u8]> = Arc::from(vec![0x5Au8; 256 * 1024]);
        let cancel = Arc::new(WriteCancel::new().expect("WriteCancel"));
        let writer_payload = payload.clone();
        let writer_cancel = cancel.clone();
        let handle = std::thread::spawn(move || {
            write_fd_bounded(write_fd, &writer_payload, &writer_cancel, MAX_PIPE_WRITE_BYTES, Duration::from_secs(5))
        });

        // Slow reader drains in small chunks with brief sleeps to force backpressure / EAGAIN.
        let mut file = std::fs::File::from(read_fd);
        let mut received = Vec::with_capacity(payload.len());
        let mut chunk = [0u8; 4096];
        loop {
            let n = file.read(&mut chunk).expect("read");
            if n == 0 {
                break;
            }
            received.extend_from_slice(&chunk[..n]);
            if received.len() % (64 * 1024) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(handle.join().unwrap(), WriteOutcome::Complete);
        assert_eq!(received.len(), payload.len());
        assert!(received.iter().all(|&b| b == 0x5A));
    }

    #[test]
    fn real_pipe_early_reader_close_returns_peer_closed_without_sigpipe() {
        let (read_fd, write_fd) = make_unix_pipe();
        drop(read_fd);
        let cancel = WriteCancel::new().expect("WriteCancel");
        let payload = vec![1u8; 128 * 1024];
        let outcome = write_fd_bounded(write_fd, &payload, &cancel, MAX_PIPE_WRITE_BYTES, Duration::from_secs(2));
        assert_eq!(outcome, WriteOutcome::PeerClosed);
    }

    #[test]
    fn real_pipe_stalled_reader_times_out_and_cancel_wakes_immediately() {
        // 1. Timeout when pipe buffer fills and reader never drains.
        let (_read_fd, write_fd) = make_unix_pipe();
        let cancel = WriteCancel::new().expect("WriteCancel");
        let payload = vec![7u8; 2 * 1024 * 1024];
        let outcome = write_fd_bounded(write_fd, &payload, &cancel, MAX_PIPE_WRITE_BYTES, Duration::from_millis(80));
        assert_eq!(outcome, WriteOutcome::TimedOut);

        // 2. CancelToken aborts a blocked writer well before the 5 s timeout.
        let (_read_fd2, write_fd2) = make_unix_pipe();
        let cancel2 = Arc::new(WriteCancel::new().expect("WriteCancel"));
        let c2 = cancel2.clone();
        let t0 = rune_core::time::now();
        let handle = std::thread::spawn(move || {
            write_fd_bounded(write_fd2, &payload, &c2, MAX_PIPE_WRITE_BYTES, Duration::from_secs(5))
        });
        std::thread::sleep(Duration::from_millis(30));
        cancel2.cancel();
        assert_eq!(handle.join().unwrap(), WriteOutcome::Cancelled);
        assert!(t0.elapsed() < Duration::from_secs(2), "cancel must wake poll promptly");
    }

    #[test]
    fn active_reader_and_active_writer_spawn_reap_and_cancel_join() {
        use crate::pipe::ReadOutcome;
        use crate::pipe::unix::{ActiveReader, CancelToken};
        use crate::pipe_write::unix::ActiveWriter;
        use std::sync::mpsc;

        // 1. End-to-end transfer between `ActiveWriter::spawn` and `ActiveReader::spawn`.
        let (read_fd, write_fd) = make_unix_pipe();
        let (read_tx, read_rx) = mpsc::channel();
        let (write_tx, write_rx) = mpsc::channel();
        let cancel = Arc::new(CancelToken::new().expect("CancelToken"));

        let reader = ActiveReader::spawn(
            "test-pipe-read",
            read_fd,
            cancel,
            64 * 1024,
            Duration::from_secs(2),
            move |outcome| {
                read_tx.send(outcome).ok();
            },
        )
        .expect("spawn reader");
        let writer = ActiveWriter::spawn(
            "test-pipe-write",
            write_fd,
            b"hello-wayland-pipe".to_vec(),
            64 * 1024,
            Duration::from_secs(2),
            move || {
                write_tx.send(()).ok();
            },
        )
        .expect("spawn writer");

        write_rx.recv_timeout(Duration::from_secs(2)).expect("writer finished");
        assert_eq!(
            read_rx.recv_timeout(Duration::from_secs(2)).expect("reader finished"),
            ReadOutcome::Bytes(b"hello-wayland-pipe".to_vec())
        );
        let mut writers = vec![writer];
        ActiveWriter::reap_done(&mut writers);
        assert!(writers.is_empty());
        reader.join();

        // 2. `cancel_and_join_all` wakes blocked reader and stalled writer promptly.
        let (stalled_read, _keep_write) = make_unix_pipe();
        let cancel_stalled = Arc::new(CancelToken::new().expect("CancelToken"));
        let stalled_reader = ActiveReader::spawn(
            "test-stalled-read",
            stalled_read,
            cancel_stalled,
            1024,
            Duration::from_secs(5),
            |_| panic!("cancelled reader must not deliver outcome"),
        )
        .expect("spawn stalled reader");

        let (_keep_read, stalled_write) = make_unix_pipe();
        let mut stalled_writers = vec![
            ActiveWriter::spawn(
                "test-stalled-write",
                stalled_write,
                vec![0xABu8; 2 * 1024 * 1024],
                4 * 1024 * 1024,
                Duration::from_secs(5),
                || {},
            )
            .expect("spawn stalled writer"),
        ];

        let t0 = rune_core::time::now();
        ActiveReader::cancel_and_join_all([stalled_reader]);
        ActiveWriter::cancel_and_join_all(&mut stalled_writers);
        assert!(stalled_writers.is_empty());
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn stream_fd_bounded_handles_large_error_overflow_cancel_and_disconnect() {
        use crate::pipe_write::unix::{ActiveWriter, WriteCancel, stream_fd_bounded};
        use std::io::{self, Read};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc;

        // 1. Multi-chunk (> 64 KiB) stream completes intact.
        let (read_fd, write_fd) = make_unix_pipe();
        let cancel = WriteCancel::new().expect("cancel");
        let expected_len = 200 * 1024;
        let reader = std::thread::spawn(move || {
            let mut file = std::fs::File::from(read_fd);
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).expect("read");
            buf
        });
        let (outcome, err) = stream_fd_bounded(
            write_fd,
            &cancel,
            expected_len,
            Duration::from_secs(5),
            |out| {
                let chunk = [0x5Au8; 1024];
                for _ in 0..200 {
                    out.write_all(&chunk)?;
                }
                Ok(())
            },
        );
        assert_eq!(outcome, WriteOutcome::Complete);
        assert!(err.is_none());
        let received = reader.join().unwrap();
        assert_eq!(received.len(), expected_len);
        assert!(received.iter().all(|&b| b == 0x5A));

        // 2. Producer error within the first 64 KiB flushes zero bytes to the peer.
        let (read_fd, write_fd) = make_unix_pipe();
        let (outcome, err) = stream_fd_bounded(
            write_fd,
            &cancel,
            1024 * 1024,
            Duration::from_secs(2),
            |out| {
                out.write_all(b"partial-should-not-flush")?;
                Err(io::Error::new(io::ErrorKind::InvalidData, "bad uri"))
            },
        );
        assert_eq!(outcome, WriteOutcome::Error);
        assert_eq!(err.unwrap().kind(), io::ErrorKind::InvalidData);
        let mut got = Vec::new();
        std::fs::File::from(read_fd).read_to_end(&mut got).unwrap();
        assert!(got.is_empty(), "small failure must not flush partial bytes");

        // 3. Overflow is reported as TooLarge even if the producer ignores the write error.
        let (read_fd, write_fd) = make_unix_pipe();
        let (outcome, err) =
            stream_fd_bounded(write_fd, &cancel, 16, Duration::from_secs(2), |out| {
                let _ = out.write_all(b"0123456789abcdef!");
                Ok(())
            });
        assert_eq!(outcome, WriteOutcome::TooLarge);
        assert_eq!(err.unwrap().kind(), io::ErrorKind::FileTooLarge);
        got.clear();
        std::fs::File::from(read_fd).read_to_end(&mut got).unwrap();
        assert!(got.is_empty());

        // 4. Pre-cancelled stream never invokes the producer.
        let pre_cancel = WriteCancel::new().expect("cancel");
        pre_cancel.cancel();
        let (_read_fd, write_fd) = make_unix_pipe();
        let ran = AtomicBool::new(false);
        let (outcome, err) =
            stream_fd_bounded(write_fd, &pre_cancel, 1024, Duration::from_secs(2), |_| {
                ran.store(true, Ordering::SeqCst);
                Ok(())
            });
        assert_eq!(outcome, WriteOutcome::Cancelled);
        assert!(err.is_none());
        assert!(!ran.load(Ordering::SeqCst));

        // 5. Reader disconnecting mid-transfer stops the producer with PeerClosed and no error.
        let (read_fd, write_fd) = make_unix_pipe();
        drop(read_fd);
        let chunks = AtomicUsize::new(0);
        let (outcome, err) = stream_fd_bounded(
            write_fd,
            &cancel,
            4 * 1024 * 1024,
            Duration::from_secs(2),
            |out| {
                let block = vec![1u8; 64 * 1024];
                for _ in 0..32 {
                    chunks.fetch_add(1, Ordering::SeqCst);
                    out.write_all(&block)?;
                }
                Ok(())
            },
        );
        assert_eq!(outcome, WriteOutcome::PeerClosed);
        assert!(err.is_none());
        assert!(chunks.load(Ordering::SeqCst) <= 2);

        // 6. `ActiveWriter::spawn_stream` delivers `on_result` before closing `fd` (EOF).
        let (read_fd, write_fd) = make_unix_pipe();
        let recorded = Arc::new(AtomicBool::new(false));
        let rec_w = Arc::clone(&recorded);
        let (done_tx, done_rx) = mpsc::channel();
        let writer = ActiveWriter::spawn_stream(
            "test-stream-order",
            write_fd,
            1024,
            Duration::from_secs(2),
            |_| Err(io::Error::other("fail")),
            move |outcome, _| {
                assert_eq!(outcome, WriteOutcome::Error);
                rec_w.store(true, Ordering::Release);
            },
            move || {
                done_tx.send(()).ok();
            },
        )
        .expect("spawn_stream");
        got.clear();
        std::fs::File::from(read_fd).read_to_end(&mut got).unwrap();
        assert!(recorded.load(Ordering::Acquire), "on_result must happen before peer sees EOF");
        done_rx.recv_timeout(Duration::from_secs(2)).expect("done");
        writer.join();
    }
}
