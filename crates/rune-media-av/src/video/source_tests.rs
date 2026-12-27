use super::*;
use std::sync::Arc;

/// A stream whose bytes are computed, to show `read_at` is honoured rather than a slice.
struct Pattern {
    len: u64,
    fail_at: Option<u64>,
}

impl ByteStream for Pattern {
    fn len(&self) -> u64 {
        self.len
    }

    fn mime(&self) -> &str {
        "application/x-pattern"
    }

    fn ext(&self) -> &str {
        "BIN"
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.len || dst.is_empty() {
            return Ok(0);
        }
        if self.fail_at.is_some_and(|at| offset >= at) {
            return Err(std::io::Error::other("pattern read failed"));
        }
        let len = dst.len().min((self.len - offset) as usize);
        for (i, byte) in dst[..len].iter_mut().enumerate() {
            *byte = (offset + i as u64) as u8;
        }
        Ok(len)
    }
}

#[test]
fn from_bytes_reads_ranges_and_stops_at_eof() {
    let bytes: Arc<[u8]> = Arc::from(&b"0123456789"[..]);
    let stream = MediaStream::from_bytes(bytes, "audio/wav", ".WAV");
    assert_eq!(stream.len(), 10);
    assert!(!stream.is_empty());
    assert_eq!(stream.mime(), "audio/wav");
    assert_eq!(stream.ext(), "wav", "extensions are lowercased without the dot");
    assert!(MediaStream::from_bytes(Arc::from(&b""[..]), "x/y", "bin").is_empty());

    let mut buf = [0u8; 4];
    assert_eq!(stream.read_at(3, &mut buf).unwrap(), 4);
    assert_eq!(&buf, b"3456");

    // A short buffer reads only what fits, and a long one stops at EOF.
    assert_eq!(stream.read_at(8, &mut buf).unwrap(), 2);
    assert_eq!(&buf[..2], b"89");
    assert_eq!(stream.read_at(10, &mut buf).unwrap(), 0);
    assert_eq!(stream.read_at(99, &mut buf).unwrap(), 0);
    assert_eq!(stream.read_at(u64::MAX, &mut buf).unwrap(), 0);
    assert_eq!(stream.read_at(0, &mut []).unwrap(), 0);

    // Reading in chunks reassembles the whole stream.
    assert_eq!(stream.read_to_end().unwrap(), b"0123456789");
}

#[test]
fn custom_byte_stream_reads_through_and_propagates_errors() {
    let stream = MediaStream::new(Arc::new(Pattern { len: 5, fail_at: Some(2) }));
    assert_eq!(stream.id(), stream.clone().id());
    assert_eq!(stream.mime(), "application/x-pattern");
    assert_eq!(stream.ext(), "BIN", "a custom stream's extension is used as given");
    let mut buf = [0u8; 8];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 5);
    assert_eq!(&buf[..5], &[0, 1, 2, 3, 4]);
    assert_eq!(stream.read_at(5, &mut buf).unwrap(), 0);
    assert!(stream.read_at(2, &mut buf).is_err());
    let failing = MediaStream::new(Arc::new(Pattern { len: 5, fail_at: Some(0) }));
    assert!(failing.read_to_end().is_err(), "errors surface, not truncated bytes");

    // A stream can also be built through `From<Arc<dyn ByteStream>>`.
    let from_arc: MediaStream = (Arc::new(Pattern { len: 3, fail_at: None }) as Arc<dyn ByteStream>).into();
    assert_eq!(from_arc.len(), 3);
}

#[test]
fn media_stream_identity_is_shared_by_clones_only() {
    let bytes: Arc<[u8]> = Arc::from(&b"abcd"[..]);
    let one = MediaStream::from_bytes(bytes.clone(), "video/mp4", "mp4");
    let clone = one.clone();
    let other = MediaStream::from_bytes(bytes, "video/mp4", "mp4");
    assert_eq!(one, clone);
    assert_ne!(one, other, "identical bytes still make distinct handles");
    assert_ne!(one.id(), other.id());
    assert_eq!(MediaSource::from(one.clone()), MediaSource::Stream(clone));
    assert!(format!("{one:?}").contains("mp4"));
    assert!(MediaSource::from(one) != MediaSource::from(other));
}

#[test]
fn video_only_player_and_media_request_stay_muted_with_no_sound() {
    let clip = Player::video_only("https://example.com/clip.mp4");
    assert!(clip.is_video_only());
    assert!(!clip.is_audio());
    assert!(clip.muted());
    assert_eq!(clip.has_sound(), Some(false));
    clip.set_muted(false);
    assert!(clip.muted(), "set_muted(false) must be a no-op for Player::video_only");
    assert_eq!(clip.has_sound(), Some(false));

    let req = Player::request("https://example.com/auth.mp4")
        .header("Authorization", "Bearer token")
        .video_only();
    assert!(req.is_video_only());
    assert!(!req.is_audio());
    assert!(req.muted());
    assert_eq!(req.has_sound(), Some(false));
    req.set_muted(false);
    assert!(req.muted(), "set_muted(false) must be a no-op for MediaRequest::video_only");
    assert_eq!(req.shared.headers, vec![("Authorization".to_owned(), "Bearer token".to_owned())]);

    let normal = Player::url("https://example.com/clip.mp4");
    assert!(!normal.is_video_only());
    assert!(normal.muted());
    normal.set_muted(false);
    assert!(!normal.muted());
    assert!(!Player::request("https://example.com/clip.mp4").video().is_video_only());
    assert!(!Player::audio("https://example.com/clip.m4a").is_video_only());

    let mut ctl = Control { kind: Kind::Video, video_only: true, ..Control::default() };
    ctl.open(Ok(Meta {
        duration: 5.0,
        size: Some((640, 360)),
        frame: Some(1.0 / 30.0),
        sound: true,
    }));
    assert_eq!(ctl.meta.map(|m| m.sound), Some(false));
}

#[test]
fn looks_like_hls_url_matches_m3u8_paths_and_rejects_non_hls() {
    use super::source::looks_like_hls_url;

    for hls in [
        "https://example.com/live/index.m3u8",
        "http://example.com/vod/master.m3u8",
        "https://example.com/live/index.m3u8?token=abc&hd=1",
        "https://example.com/live/index.m3u8#t=10",
        "https://example.com/live/index.m3u8?token=abc#t=10",
        "https://example.com/live/INDEX.M3U8?token=abc",
        "https://example.com/live/Index.M3u8#frag",
        "https://example.com/live/stream.m3u8;session=42?auth=1",
        "  https://example.com/live/index.m3u8  ",
        "file:///media/playlist.m3u8",
        "/var/media/playlist.m3u8",
        "playlist.M3U8",
    ] {
        assert!(looks_like_hls_url(hls), "expected HLS URL match for {hls:?}");
    }

    for non_hls in [
        "",
        "   ",
        "https://example.com/video.mp4",
        "https://example.com/video.webm",
        "https://example.com/live/index.m3u8.txt",
        "https://example.com/live/index.m3u8.mp4",
        "https://example.com/live/index.m3u",
        "https://example.com/live/notm3u8",
        "https://example.com/video.mp4?next=index.m3u8",
        "https://example.com/video.mp4#index.m3u8",
        "https://example.com/dir.m3u8/segment.mp4",
        "https://example.com/live/index.m3u8/",
        "https://example.m3u8",
        "https://example.m3u8?token=abc",
        "https://example.com/.m3u8",
        "ftp://example.com/live/index.m3u8",
        "https://example.com/live/index.m3u8\r\nX-Test: 1",
        "https://example.com/live/index.m3u8\0",
        "https://example.com/live/index.m3u8?a=\x07",
    ] {
        assert!(!looks_like_hls_url(non_hls), "expected non-HLS for {non_hls:?}");
    }
}

#[test]
fn read_cancel_runs_callbacks_once_and_guard_unregisters() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let cancel = ReadCancel::new();
    assert!(!cancel.is_cancelled());

    let dropped_hits = Arc::new(AtomicUsize::new(0));
    let dropped_clone = Arc::clone(&dropped_hits);
    let dropped_guard = cancel.on_cancel(move || {
        dropped_clone.fetch_add(1, Ordering::SeqCst);
    });
    drop(dropped_guard);

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let _guard = cancel.on_cancel(move || {
        hits_clone.fetch_add(1, Ordering::SeqCst);
    });

    cancel.cancel();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    assert_eq!(dropped_hits.load(Ordering::SeqCst), 0, "dropped guard must not fire");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "active callback fires exactly once");

    // Registering after cancellation runs inline immediately.
    let late_hits = Arc::new(AtomicUsize::new(0));
    let late_clone = Arc::clone(&late_hits);
    let _late = cancel.on_cancel(move || {
        late_clone.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(late_hits.load(Ordering::SeqCst), 1);

    // Default ByteStream::read_at_cancellable respects a pre-cancelled token and otherwise reads.
    let stream = MediaStream::from_bytes(Arc::from(&b"abcdef"[..]), "audio/mp4", "m4a");
    let mut buf = [0u8; 4];
    let err = stream.read_at_cancellable(0, &mut buf, &cancel).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    let fresh = ReadCancel::new();
    assert_eq!(stream.read_at_cancellable(1, &mut buf, &fresh).unwrap(), 4);
    assert_eq!(&buf, b"bcde");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn read_at_cancellable_wakes_only_the_cancelled_reader() {
    use std::sync::{Condvar, Mutex};

    struct ProgressiveStream {
        state: Arc<(Mutex<usize>, Condvar)>,
        data: [u8; 8],
    }

    impl ByteStream for ProgressiveStream {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn mime(&self) -> &str {
            "audio/mp4"
        }
        fn ext(&self) -> &str {
            "m4a"
        }
        fn read_at(&self, offset: u64, dst: &mut [u8]) -> std::io::Result<usize> {
            self.read_at_cancellable(offset, dst, &ReadCancel::new())
        }
        fn read_at_cancellable(
            &self,
            offset: u64,
            dst: &mut [u8],
            cancel: &ReadCancel,
        ) -> std::io::Result<usize> {
            let start = offset as usize;
            if start >= self.data.len() || dst.is_empty() {
                return Ok(0);
            }
            let wake = Arc::clone(&self.state);
            let _guard = cancel.on_cancel(move || {
                let _lock = wake.0.lock().unwrap();
                wake.1.notify_all();
            });
            let mut avail = self.state.0.lock().unwrap();
            while *avail <= start {
                if cancel.is_cancelled() {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
                }
                avail = self.state.1.wait(avail).unwrap();
            }
            let take = dst.len().min(*avail - start);
            dst[..take].copy_from_slice(&self.data[start..start + take]);
            Ok(take)
        }
    }

    let state = Arc::new((Mutex::new(4usize), Condvar::new()));
    let stream = MediaStream::new(Arc::new(ProgressiveStream {
        state: Arc::clone(&state),
        data: *b"01234567",
    }));
    let clone_a = stream.clone();
    let clone_b = stream.clone();
    let cancel_a = ReadCancel::new();
    let cancel_b = ReadCancel::new();
    let cancel_a_thread = cancel_a.clone();
    let cancel_b_thread = cancel_b.clone();

    let reader_a = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        clone_a.read_at_cancellable(4, &mut buf, &cancel_a_thread)
    });
    let reader_b = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        let n = clone_b.read_at_cancellable(4, &mut buf, &cancel_b_thread)?;
        Ok::<_, std::io::Error>((n, buf))
    });

    // Cancelling reader A unblocks A with Interrupted while reader B keeps waiting.
    cancel_a.cancel();
    let err_a = reader_a.join().unwrap().unwrap_err();
    assert_eq!(err_a.kind(), std::io::ErrorKind::Interrupted);
    assert!(!cancel_b.is_cancelled());

    // Already-available bytes remain readable immediately on the same stream.
    let mut head = [0u8; 4];
    assert_eq!(stream.read_at_cancellable(0, &mut head, &ReadCancel::new()).unwrap(), 4);
    assert_eq!(&head, b"0123");

    // Releasing the remaining bytes lets reader B finish normally.
    {
        let mut avail = state.0.lock().unwrap();
        *avail = 8;
        state.1.notify_all();
    }
    let (n, tail) = reader_b.join().unwrap().unwrap();
    assert_eq!((n, &tail), (4, b"4567"));
}