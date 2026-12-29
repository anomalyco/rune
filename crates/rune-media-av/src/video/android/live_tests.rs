use super::super::{LiveSegmentFormat, LiveStreamError, MediaSource, MediaStream, ReadCancel};
use super::live::{AndroidLiveStreamReader, LIVE_FMP4_UNSUPPORTED_ERROR, validate_live_stream};
use super::state::{resolve_source_for_open, validate_source_syntax};
use std::io;
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[test]
fn validate_live_stream_accepts_ts_mp3_aac_and_rejects_flv_fmp4_and_seek_only() {
    for (mime, ext) in [
        ("video/mp2t", "ts"),
        ("video/mp2t", "m2ts"),
        ("video/mp2t", "mts"),
        ("audio/mpeg", "mp3"),
        ("audio/aac", "aac"),
        ("audio/aac-adts", "adts"),
    ] {
        let (stream, _w) = MediaStream::live(mime, ext);
        assert!(validate_live_stream(&stream).is_ok(), "expected ok for {mime} .{ext}");
        let src = MediaSource::Stream(stream);
        assert!(validate_source_syntax(&src, &[]).is_ok());
        assert!(resolve_source_for_open(&src, &[]).is_ok());
    }

    for (mime, ext) in [
        ("video/x-flv", "flv"),
        ("video/flv", "f4v"),
        ("video/x-flv", "ts"),
        ("video/mp4", "mp4"),
        ("video/mp4", "m4s"),
        ("video/quicktime", "mov"),
        ("video/webm", "webm"),
        ("video/x-matroska", "mkv"),
        ("audio/ogg", "ogg"),
        ("video/x-msvideo", "avi"),
        ("video/mp2t", ""),
    ] {
        let (stream, _w) = MediaStream::live(mime, ext);
        assert!(validate_live_stream(&stream).is_err(), "expected err for {mime} .{ext}");
    }

    let (ts_seg, _w) = MediaStream::live_segments(LiveSegmentFormat::MpegTs, None);
    assert!(validate_live_stream(&ts_seg).is_ok());
    assert!(validate_source_syntax(&MediaSource::Stream(ts_seg), &[]).is_ok());

    let (fmp4_seg, _w) = MediaStream::live_segments(LiveSegmentFormat::Fmp4, None);
    assert_eq!(validate_live_stream(&fmp4_seg).unwrap_err(), LIVE_FMP4_UNSUPPORTED_ERROR);

    let finite = MediaStream::from_bytes(Arc::from([1u8, 2, 3]), "video/mp4", "mp4");
    assert!(AndroidLiveStreamReader::new(&finite).is_none());
}

#[test]
fn live_read_window_supports_sniffer_rereads_eviction_forward_skip_and_eof() {
    let (stream, writer) = MediaStream::live("video/mp2t", "ts");
    let reader = AndroidLiveStreamReader::with_limits(&stream, 8, 16).unwrap();
    let cancel = ReadCancel::new();

    writer.push(b"01234567").unwrap();
    let mut buf = [0u8; 4];
    assert_eq!(reader.read_at(0, &mut buf, &cancel).unwrap(), 4);
    assert_eq!(&buf, b"0123");

    // Sniffer re-reads offset 0 and overlapping offset 2 without failing.
    assert_eq!(reader.read_at(0, &mut buf, &cancel).unwrap(), 4);
    assert_eq!(&buf, b"0123");
    assert_eq!(reader.read_at(2, &mut buf, &cancel).unwrap(), 2);
    assert_eq!(&buf[..2], b"23");

    // Huge forward probe fails immediately with InvalidInput instead of blocking.
    let err = reader.read_at(100, &mut buf, &cancel).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // Advance past the 8-byte window and confirm old offsets are evicted.
    writer.push(b"89abcdef").unwrap();
    let mut big = [0u8; 8];
    assert_eq!(reader.read_at(8, &mut big, &cancel).unwrap(), 8);
    assert_eq!(&big, b"89abcdef");
    assert_eq!(reader.read_at(0, &mut buf, &cancel).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    // Offset 8 is still inside the 8-byte window [8..16).
    assert_eq!(reader.read_at(8, &mut buf, &cancel).unwrap(), 4);
    assert_eq!(&buf, b"89ab");

    // Clean EOF after finish().
    writer.finish();
    assert_eq!(reader.read_at(16, &mut buf, &cancel).unwrap(), 0);
}

#[test]
fn live_read_window_handles_read_cancel_writer_cancel_and_drop_wakes_writer() {
    let (stream, writer) = MediaStream::live_with_capacity("video/mp2t", "ts", 4);
    let reader = Arc::new(AndroidLiveStreamReader::new(&stream).unwrap());
    let cancel = ReadCancel::new();

    // Blocked read wakes on ReadCancel.
    let r2 = Arc::clone(&reader);
    let c2 = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        let res = r2.read_at(0, &mut buf, &c2).map_err(|e| e.kind());
        tx.send(res).ok();
    });
    std::thread::sleep(Duration::from_millis(20));
    cancel.cancel();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Err(io::ErrorKind::Interrupted));
    t.join().unwrap();

    // Writer cancel surfaces BrokenPipe.
    writer.cancel();
    let mut buf = [0u8; 4];
    assert_eq!(
        reader.read_at(0, &mut buf, &ReadCancel::new()).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );

    // Dropping stream + reader wakes a blocked writer with Closed.
    let (stream2, writer2) = MediaStream::live_with_capacity("video/mp2t", "ts", 4);
    let reader2 = AndroidLiveStreamReader::new(&stream2).unwrap();
    writer2.push(b"1234").unwrap();
    let (tx2, rx2) = mpsc::channel();
    let t2 = std::thread::spawn(move || {
        tx2.send(writer2.push(b"5678")).ok();
    });
    std::thread::sleep(Duration::from_millis(20));
    drop(stream2);
    drop(reader2);
    assert_eq!(rx2.recv_timeout(Duration::from_secs(5)).unwrap(), Err(LiveStreamError::Closed));
    t2.join().unwrap();
}

#[test]
fn live_segments_mpegts_concatenates_late_init_marks_served_and_respects_eof() {
    let (stream, writer) =
        MediaStream::live_segments_with_capacity(LiveSegmentFormat::MpegTs, None, 1);
    let reader = AndroidLiveStreamReader::with_limits(&stream, 64, 64).unwrap();
    let cancel = ReadCancel::new();

    // set_init called after construction and before the first push.
    writer.set_init(&b"INIT"[..]).unwrap();
    writer.push(&b"SEG0"[..], Duration::from_secs(1)).unwrap();
    assert_eq!(
        writer.try_push(&b"SEG1"[..], Duration::from_secs(1)),
        Err(LiveStreamError::Full)
    );

    let mut out = Vec::new();
    let mut buf = [0u8; 4];
    let n = reader.read_at(0, &mut buf, &cancel).unwrap();
    out.extend_from_slice(&buf[..n]);
    let n = reader.read_at(4, &mut buf, &cancel).unwrap();
    out.extend_from_slice(&buf[..n]);
    assert_eq!(&out, b"INITSEG0");

    // Segment 0 is now marked served so segment 1 can evict it and fit in capacity 1.
    writer.try_push(&b"SEG1"[..], Duration::from_secs(1)).unwrap();
    writer.finish();

    let n = reader.read_at(8, &mut buf, &cancel).unwrap();
    assert_eq!(&buf[..n], b"SEG1");
    assert_eq!(reader.read_at(12, &mut buf, &cancel).unwrap(), 0);
}
