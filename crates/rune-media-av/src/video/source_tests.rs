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