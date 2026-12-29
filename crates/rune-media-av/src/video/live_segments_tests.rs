use super::live_segments::{
    HlsResource, LiveSegmentBuffer, LiveSegmentReader, encode_data_uri, parse_hls_uri, playlist_url,
};
use super::{
    LiveSegmentFormat, LiveSegmentWriter, LiveStreamError, MediaSource, MediaStream, Player,
    PlayerState, ReadCancel, probe_media,
};
use std::io;
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[test]
fn live_segments_fmp4_playlist_and_endlist() {
    let init: Arc<[u8]> = Arc::from(&b"ftypmoov"[..]);
    let (stream, writer) = MediaStream::live_segments(LiveSegmentFormat::Fmp4, Some(init));
    assert!(stream.is_live());
    assert!(stream.is_live_segments());
    assert!(!stream.is_empty());
    assert_eq!(stream.len(), 0);
    assert_eq!(stream.mime(), "video/mp4");
    assert_eq!(stream.ext(), "mp4");
    assert_eq!(writer.format(), LiveSegmentFormat::Fmp4);
    assert!(writer.capacity() > 0);
    assert!(writer.max_bytes() > 0);

    // Raw byte reads are explicitly unsupported on segment streams.
    let mut buf = [0u8; 4];
    assert_eq!(stream.read_at(0, &mut buf).unwrap_err().kind(), io::ErrorKind::Unsupported);
    assert_eq!(
        stream.read_live(&mut buf, &ReadCancel::new()).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );

    // Empty segments are ignored while open.
    writer.push(&b""[..], Duration::from_secs(1)).unwrap();
    assert_eq!(writer.buffered_segments(), 0);

    writer.push(&b"seg0"[..], Duration::from_millis(1500)).unwrap();
    writer.push(&b"seg11"[..], Duration::from_millis(2000)).unwrap();
    assert_eq!(writer.buffered_segments(), 2);
    assert_eq!(writer.buffered_bytes(), 9);

    let reader = stream.live_segments_reader().expect("segment reader");
    let id = stream.id();
    let cancel = ReadCancel::new();
    let playlist = reader.wait_playlist(id, &cancel, || false).unwrap();
    assert!(playlist.starts_with("#EXTM3U\n"));
    assert!(playlist.contains("#EXT-X-VERSION:7\n"));
    assert!(playlist.contains("#EXT-X-TARGETDURATION:2\n"));
    assert!(playlist.contains("#EXT-X-MEDIA-SEQUENCE:0\n"));
    assert!(playlist.contains(&format!("#EXT-X-MAP:URI=\"rune-hls://{id}/init.mp4\"\n")));
    assert!(playlist.contains(&format!("#EXTINF:1.500,\nrune-hls://{id}/seg-0.m4s\n")));
    assert!(playlist.contains(&format!("#EXTINF:2.000,\nrune-hls://{id}/seg-1.m4s\n")));
    assert!(!playlist.contains("#EXT-X-ENDLIST"));

    assert_eq!(&*reader.init_bytes().unwrap(), b"ftypmoov");
    assert_eq!(&*reader.segment_bytes(0).unwrap(), b"seg0");
    assert_eq!(&*reader.segment_bytes(1).unwrap(), b"seg11");
    assert_eq!(reader.segment_bytes(2).unwrap_err().kind(), io::ErrorKind::NotFound);

    writer.finish();
    assert!(writer.is_closed());
    assert_eq!(writer.push(&b"late"[..], Duration::from_secs(1)), Err(LiveStreamError::Closed));
    let ended = reader.wait_playlist(id, &cancel, || false).unwrap();
    assert!(ended.ends_with("#EXT-X-ENDLIST\n"));
}

#[test]
fn live_segments_mpegts_sliding_window_and_live_edge_skip() {
    let (stream, writer) =
        MediaStream::live_segments_with_capacity(LiveSegmentFormat::MpegTs, None, 3);
    assert_eq!(stream.mime(), "video/mp2t");
    assert_eq!(stream.ext(), "ts");
    assert_eq!(writer.capacity(), 3);

    writer.try_push(&b"s0"[..], Duration::from_secs(1)).unwrap();
    writer.try_push(&b"s1"[..], Duration::from_secs(1)).unwrap();
    writer.try_push(&b"s2"[..], Duration::from_secs(1)).unwrap();
    // Unconsumed window applies backpressure without dropping segments.
    assert_eq!(writer.try_push(&b"s3"[..], Duration::from_secs(1)), Err(LiveStreamError::Full));

    let reader = stream.live_segments_reader().unwrap();
    assert_eq!(reader.init_bytes().unwrap_err().kind(), io::ErrorKind::NotFound);

    // Simulating AVFoundation starting near the live edge at seg-1 allows seg-0 and seg-1 to be
    // evicted in order without deadlocking on skipped seg-0.
    reader.mark_segment_served(1);
    writer.try_push(&b"s3"[..], Duration::from_secs(1)).unwrap();
    writer.try_push(&b"s4"[..], Duration::from_secs(1)).unwrap();
    assert_eq!(writer.try_push(&b"s5"[..], Duration::from_secs(1)), Err(LiveStreamError::Full));

    assert_eq!(reader.segment_bytes(0).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(reader.segment_bytes(1).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(&*reader.segment_bytes(2).unwrap(), b"s2");
    assert_eq!(&*reader.segment_bytes(4).unwrap(), b"s4");

    let playlist = reader.wait_playlist(stream.id(), &ReadCancel::new(), || false).unwrap();
    assert!(playlist.contains("#EXT-X-VERSION:3\n"));
    assert!(playlist.contains("#EXT-X-MEDIA-SEQUENCE:2\n"));
    assert!(!playlist.contains("#EXT-X-MAP"));
    assert!(playlist.contains(&format!("rune-hls://{}/seg-2.ts\n", stream.id())));
    assert!(playlist.contains(&format!("rune-hls://{}/seg-4.ts\n", stream.id())));
}

#[test]
fn live_segments_byte_budget_allows_single_oversized_segment() {
    let buf = LiveSegmentBuffer::new(LiveSegmentFormat::MpegTs, None, 4, 8);
    let reader = LiveSegmentReader::new(Arc::clone(&buf));
    let writer = LiveSegmentWriter::new(buf);

    // Single segment exceeding max_bytes is accepted when empty so producers never deadlock.
    writer.try_push(&b"0123456789"[..], Duration::from_secs(1)).unwrap();
    assert_eq!(writer.try_push(&b"a"[..], Duration::from_secs(1)), Err(LiveStreamError::Full));
    reader.mark_segment_served(0);
    writer.try_push(&b"abcd"[..], Duration::from_secs(1)).unwrap();
    assert_eq!(writer.buffered_segments(), 1);
    assert_eq!(writer.buffered_bytes(), 4);
}

#[test]
fn live_segments_deferred_set_init_and_empty_finish() {
    let (stream, writer) = MediaStream::live_segments(LiveSegmentFormat::Fmp4, None);
    writer.set_init(&b"init"[..]).unwrap();
    let reader = stream.live_segments_reader().unwrap();
    assert_eq!(&*reader.init_bytes().unwrap(), b"init");
    drop(writer);
    let err = reader.wait_playlist(stream.id(), &ReadCancel::new(), || false).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn live_segments_encode_data_uri_matches_rfc4648() {
    assert_eq!(encode_data_uri("video/mp2t", b""), "data:video/mp2t;base64,");
    assert_eq!(encode_data_uri("video/mp2t", b"f"), "data:video/mp2t;base64,Zg==");
    assert_eq!(encode_data_uri("video/mp2t", b"fo"), "data:video/mp2t;base64,Zm8=");
    assert_eq!(encode_data_uri("video/mp2t", b"foo"), "data:video/mp2t;base64,Zm9v");
    assert_eq!(encode_data_uri("video/mp4", b"foob"), "data:video/mp4;base64,Zm9vYg==");
    assert_eq!(encode_data_uri("video/mp4", b"fooba"), "data:video/mp4;base64,Zm9vYmE=");
    assert_eq!(encode_data_uri("video/mp4", b"foobar"), "data:video/mp4;base64,Zm9vYmFy");
    assert_eq!(encode_data_uri("video/mp4", &[0xfb, 0xff, 0x00]), "data:video/mp4;base64,+/8A");
}

#[test]
fn live_segments_uri_validation_rejects_traversal_and_foreign_uris() {
    let id = 42;
    assert_eq!(playlist_url(id), "rune-hls://42/playlist.m3u8");
    assert_eq!(
        parse_hls_uri("rune-hls://42/playlist.m3u8", id, LiveSegmentFormat::Fmp4),
        Some(HlsResource::Playlist)
    );
    assert_eq!(
        parse_hls_uri("rune-hls://42/init.mp4", id, LiveSegmentFormat::Fmp4),
        Some(HlsResource::Init)
    );
    assert_eq!(
        parse_hls_uri("rune-hls://42/seg-0.m4s", id, LiveSegmentFormat::Fmp4),
        Some(HlsResource::Segment(0))
    );
    assert_eq!(
        parse_hls_uri("rune-hls://42/seg-123.ts", id, LiveSegmentFormat::MpegTs),
        Some(HlsResource::Segment(123))
    );

    let rejected = [
        "https://42/playlist.m3u8",
        "file:///etc/passwd",
        "rune-stream://42/playlist.m3u8",
        "rune-hls://43/playlist.m3u8",
        "rune-hls://042/playlist.m3u8",
        "rune-hls://42:80/playlist.m3u8",
        "rune-hls://user@42/playlist.m3u8",
        "rune-hls://42/../playlist.m3u8",
        "rune-hls://42/./playlist.m3u8",
        "rune-hls://42/sub/seg-0.m4s",
        "rune-hls://42/seg-0.m4s?foo=1",
        "rune-hls://42/seg-0.m4s#frag",
        "rune-hls://42/seg-0%2em4s",
        "rune-hls://42/seg-00.m4s",
        "rune-hls://42/seg-+1.m4s",
        "rune-hls://42/seg--1.m4s",
        "rune-hls://42/seg-.m4s",
        "rune-hls://42/seg-0.ts",
        "rune-hls://42/init.ts",
        "rune-hls://42/..\\init.mp4",
    ];
    for uri in rejected {
        assert_eq!(parse_hls_uri(uri, id, LiveSegmentFormat::Fmp4), None, "must reject {uri}");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn live_segments_blocking_push_and_playlist_wait_unblock_cleanly() {
    let (stream, writer) =
        MediaStream::live_segments_with_capacity(LiveSegmentFormat::MpegTs, None, 1);
    let reader = stream.live_segments_reader().unwrap().clone();
    let id = stream.id();
    let cancel = ReadCancel::new();
    let cancel_clone = cancel.clone();
    let (ptx, prx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        ptx.send(reader.wait_playlist(id, &cancel_clone, || false).map_err(|e| e.kind())).ok();
    });
    std::thread::sleep(Duration::from_millis(20));
    cancel.cancel();
    assert_eq!(prx.recv_timeout(Duration::from_secs(5)).unwrap(), Err(io::ErrorKind::Interrupted));
    waiter.join().unwrap();

    // Fill capacity and verify dropping the last reader unblocks a blocked push with Closed.
    writer.push(&b"one"[..], Duration::from_secs(1)).unwrap();
    let (wtx, wrx) = mpsc::channel();
    let writer = Arc::new(writer);
    let writer_clone = Arc::clone(&writer);
    let producer = std::thread::spawn(move || {
        wtx.send(writer_clone.push(&b"two"[..], Duration::from_secs(1))).ok();
    });
    std::thread::sleep(Duration::from_millis(20));
    assert!(wrx.try_recv().is_err());
    drop(stream);
    assert_eq!(wrx.recv_timeout(Duration::from_secs(5)).unwrap(), Err(LiveStreamError::Closed));
    producer.join().unwrap();

    // Writer cancel discards buffered segments and reports BrokenPipe.
    let (stream2, writer2) = MediaStream::live_segments(LiveSegmentFormat::MpegTs, None);
    writer2.push(&b"abc"[..], Duration::from_secs(1)).unwrap();
    writer2.cancel();
    assert_eq!(writer2.buffered_segments(), 0);
    assert_eq!(writer2.buffered_bytes(), 0);
    let err = stream2
        .live_segments_reader()
        .unwrap()
        .wait_playlist(stream2.id(), &ReadCancel::new(), || false)
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn live_segments_player_controls_and_platform_validation() {
    let (raw, _raw_w) = MediaStream::live("video/mp2t", "ts");
    assert!(raw.is_live());
    assert!(!raw.is_live_segments());

    let (stream, _writer) = MediaStream::live_segments(LiveSegmentFormat::MpegTs, None);
    assert!(probe_media(MediaSource::Stream(stream.clone())).is_err());

    // Linux rejects segment-based live streams; Android accepts MPEG-TS and rejects fMP4.
    assert!(
        super::linux::state::validate_source_syntax(&MediaSource::Stream(stream.clone()), &[])
            .is_err()
    );
    assert!(
        super::android::state::validate_source_syntax(&MediaSource::Stream(stream.clone()), &[])
            .is_ok()
    );
    let (fmp4, _fmp4_w) = MediaStream::live_segments(LiveSegmentFormat::Fmp4, None);
    assert!(
        super::android::state::validate_source_syntax(&MediaSource::Stream(fmp4), &[]).is_err()
    );

    let player = Player::stream(stream);
    assert_eq!(player.duration(), None);
    player.set_looping(true);
    assert!(!crate::lock::lock(&player.shared.ctl).looping);
    player.seek(10.0);
    player.seek_fast(10.0);
    player.step(1);
    assert!(!player.is_seeking());

    #[cfg(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "android"
    ))]
    assert!(!matches!(player.state(), PlayerState::Failed(_)), "got {:?}", player.state());

    #[cfg(not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        target_os = "android"
    )))]
    assert!(matches!(player.state(), PlayerState::Failed(_)), "got {:?}", player.state());
}
