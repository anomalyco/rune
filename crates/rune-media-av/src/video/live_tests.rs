use super::{LiveStreamError, MediaSource, MediaStream, Player, PlayerState, ReadCancel, probe_media};
use std::io;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn live_stream_metadata_and_sequential_eof() {
    let (stream, writer) = MediaStream::live("video/mp2t", ".TS");
    assert!(stream.is_live());
    assert!(!stream.is_empty());
    assert_eq!(stream.len(), 0);
    assert_eq!(stream.mime(), "video/mp2t");
    assert_eq!(stream.ext(), "ts");
    assert!(!stream.is_live_eof());
    assert!(writer.capacity() > 0);
    assert_eq!(writer.buffered_len(), 0);
    assert!(!writer.is_closed());

    let finite = MediaStream::from_bytes(Arc::from(&b"abc"[..]), "video/mp4", "mp4");
    assert!(!finite.is_live());

    writer.push(b"hello ").unwrap();
    writer.push(b"world").unwrap();
    assert_eq!(writer.buffered_len(), 11);
    writer.finish();
    assert!(writer.is_closed());
    assert_eq!(writer.push(b"!"), Err(LiveStreamError::Closed));
    assert!(!stream.is_live_eof());

    let cancel = ReadCancel::new();
    let mut out = Vec::new();
    let mut buf = [0u8; 4];
    loop {
        let n = stream.read_live(&mut buf, &cancel).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out, b"hello world");
    assert!(stream.is_live_eof());
}

#[test]
fn live_stream_try_push_backpressure_and_drop_signals_eof() {
    let (stream, writer) = MediaStream::live_with_capacity("video/mp2t", "ts", 4);
    assert_eq!(writer.capacity(), 4);
    assert_eq!(writer.try_push(b""), Ok(0));
    assert_eq!(writer.try_push(b"abcdef"), Ok(4));
    assert_eq!(writer.try_push(b"ef"), Err(LiveStreamError::Full));

    let mut buf = [0u8; 2];
    assert_eq!(stream.try_read_live(&mut buf).unwrap(), 2);
    assert_eq!(&buf, b"ab");
    assert_eq!(writer.try_push(b"ef"), Ok(2));

    drop(writer);
    let mut rest = [0u8; 8];
    let n = stream.read_live(&mut rest, &ReadCancel::new()).unwrap();
    assert_eq!(&rest[..n], b"cdef");
    assert_eq!(stream.read_live(&mut rest, &ReadCancel::new()).unwrap(), 0);
}

#[test]
fn live_stream_read_at_rejects_non_sequential_offset() {
    let (stream, writer) = MediaStream::live_with_capacity("video/mp2t", "ts", 16);
    writer.push(b"01234567").unwrap();
    let mut buf = [0u8; 4];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 4);
    assert_eq!(&buf, b"0123");
    assert_eq!(stream.read_at(0, &mut buf).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(stream.read_at(6, &mut buf).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(stream.read_at(4, &mut buf).unwrap(), 4);
    assert_eq!(&buf, b"4567");
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn live_stream_push_larger_than_capacity_streams_before_eof() {
    let (stream, writer) = MediaStream::live_with_capacity("video/mp2t", "ts", 8);
    let payload: Vec<u8> = (0u8..100).collect();
    let expected = payload.clone();
    let (first_tx, first_rx) = mpsc::channel();

    let producer = std::thread::spawn(move || {
        writer.push(&payload).unwrap();
        // Wait until the consumer observed data before finishing (EOF).
        first_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.finish();
    });

    let cancel = ReadCancel::new();
    let mut got = Vec::new();
    let mut buf = [0u8; 16];
    let mut signaled = false;
    loop {
        let n = stream.read_live(&mut buf, &cancel).unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
        if !signaled {
            signaled = true;
            first_tx.send(()).ok();
        }
    }
    producer.join().unwrap();
    assert_eq!(got, expected);
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn live_stream_read_cancel_and_writer_cancel_unblock_reader() {
    let (stream, writer) = MediaStream::live_with_capacity("video/mp2t", "ts", 16);
    let cancel = ReadCancel::new();
    let cancel_clone = cancel.clone();
    let reader_stream = stream.clone();
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        let mut buf = [0u8; 8];
        let res = reader_stream.read_live(&mut buf, &cancel_clone);
        tx.send(res.map_err(|e| e.kind())).ok();
    });
    std::thread::sleep(Duration::from_millis(20));
    cancel.cancel();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Err(io::ErrorKind::Interrupted));
    t.join().unwrap();

    // Writer cancel aborts a blocked reader and discards buffered bytes.
    writer.push(b"abc").unwrap();
    writer.cancel();
    assert!(writer.is_closed());
    assert_eq!(writer.buffered_len(), 0);
    let mut buf = [0u8; 8];
    assert_eq!(
        stream.read_live(&mut buf, &ReadCancel::new()).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn live_stream_dropping_last_reader_unblocks_writer() {
    let (stream, writer) = MediaStream::live_with_capacity("video/mp2t", "ts", 4);
    let clone = stream.clone();
    writer.push(b"1234").unwrap();
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        tx.send(writer.push(b"5678")).ok();
    });
    std::thread::sleep(Duration::from_millis(20));
    drop(clone);
    assert!(rx.try_recv().is_err(), "writer must stay blocked while one reader remains");
    drop(stream);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Err(LiveStreamError::Closed));
    t.join().unwrap();
}

#[test]
fn live_stream_player_controls_and_probe_rejection() {
    let (stream, _writer) = MediaStream::live("video/mp2t", "ts");
    assert!(probe_media(MediaSource::Stream(stream.clone())).is_err());

    // Linux syntax validation accepts an initially empty live stream.
    assert!(super::linux::state::validate_source_syntax(&MediaSource::Stream(stream.clone()), &[]).is_ok());
    // Android accepts live MPEG-TS byte streams and rejects FLV/MP4 explicitly.
    assert!(super::android::state::validate_source_syntax(&MediaSource::Stream(stream.clone()), &[]).is_ok());
    let (flv, _flv_w) = MediaStream::live("video/x-flv", "flv");
    assert!(super::android::state::validate_source_syntax(&MediaSource::Stream(flv), &[]).is_err());

    let player = Player::stream(stream);
    assert_eq!(player.duration(), None);
    player.set_looping(true);
    assert!(!crate::lock::lock(&player.shared.ctl).looping);
    player.seek(10.0);
    player.seek_fast(10.0);
    player.step(1);
    assert!(!player.is_seeking());

    #[cfg(any(target_os = "macos", target_os = "ios", target_arch = "wasm32"))]
    assert!(matches!(player.state(), PlayerState::Failed(_)));
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_arch = "wasm32")))]
    let _ = PlayerState::Loading;
}

#[test]
fn live_stream_control_opened_keeps_duration_none() {
    let mut ctl = super::Control { live_stream: true, ..super::Control::default() };
    ctl.open(Ok(super::Meta { duration: 42.0, size: Some((320, 240)), frame: Some(1.0 / 30.0), sound: true }));
    assert_eq!(ctl.duration, None);
    assert_eq!(ctl.size, Some((320, 240)));
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn windows_live_stream_rejects_flv_and_seek_only_mp4() {
    let (flv, _w1) = MediaStream::live("video/x-flv", "flv");
    assert!(matches!(Player::stream(flv).state(), PlayerState::Failed(_)));
    let (mp4, _w2) = MediaStream::live("video/mp4", "mp4");
    assert!(matches!(Player::stream(mp4).state(), PlayerState::Failed(_)));
    let (ts, _w3) = MediaStream::live("video/mp2t", "ts");
    assert!(!matches!(Player::stream(ts).state(), PlayerState::Failed(_)));
}
