use std::io::{BufReader, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use super::*;

fn encode_frame(fin: bool, opcode: u8, mask: Option<[u8; 4]>, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0f));
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    if payload.len() <= 125 {
        out.push(mask_bit | (payload.len() as u8));
    } else if payload.len() <= u16::MAX as usize {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    if let Some(key) = mask {
        out.extend_from_slice(&key);
        for (i, &b) in payload.iter().enumerate() {
            out.push(b ^ key[i & 3]);
        }
    } else {
        out.extend_from_slice(payload);
    }
    out
}

#[test]
fn sec_websocket_accept_matches_rfc_6455_vector() {
    // RFC 6455 Section 1.3 official example.
    assert_eq!(
        sec_websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    // SHA-1 NIST empty-input and "abc" vectors.
    assert_eq!(
        sha1(b""),
        [
            0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55,
            0xbf, 0xef, 0x95, 0x60, 0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09,
        ]
    );
    assert_eq!(
        sha1(b"abc"),
        [
            0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e,
            0x25, 0x71, 0x78, 0x50, 0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
        ]
    );
}

#[test]
fn handshake_accepts_valid_101_and_rejects_bad_or_oversized_responses() {
    let key = "dGhlIHNhbXBsZSBub25jZQ==";
    let ok_response = concat!(
        "HTTP/1.1 101 Switching Protocols\r\n",
        "Upgrade: websocket\r\n",
        "Connection: keep-alive, Upgrade\r\n",
        "Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n",
        "\r\n"
    );
    let mut reader = BufReader::new(Cursor::new(ok_response.as_bytes()));
    let mut sent = Vec::new();
    handshake(&mut reader, &mut sent, "127.0.0.1:8080", "/_dioxus?pid=7", key)
        .expect("valid RFC 6455 handshake");
    let req = String::from_utf8(sent).unwrap();
    assert!(req.starts_with("GET /_dioxus?pid=7 HTTP/1.1\r\n"));
    assert!(req.contains("Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"));
    assert!(req.contains("Sec-WebSocket-Version: 13\r\n"));

    let bad_accept =
        ok_response.replace("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", "AAAAAAAAAAAAAAAAAAAAAAAAAAA=");
    let mut reader = BufReader::new(Cursor::new(bad_accept.as_bytes()));
    let mut sent = Vec::new();
    assert!(handshake(&mut reader, &mut sent, "127.0.0.1:8080", "/_dioxus", key).is_err());

    let wrong_status = ok_response.replace("101 Switching Protocols", "200 OK");
    let mut reader = BufReader::new(Cursor::new(wrong_status.as_bytes()));
    let mut sent = Vec::new();
    assert!(handshake(&mut reader, &mut sent, "127.0.0.1:8080", "/_dioxus", key).is_err());

    // Hostile peer sending > 16 KiB with zero newlines must be rejected before unbounded allocation.
    let huge_status = vec![b'A'; MAX_HEADER_BYTES + 1024];
    let mut reader = BufReader::new(Cursor::new(huge_status.as_slice()));
    let mut sent = Vec::new();
    let err = handshake(&mut reader, &mut sent, "127.0.0.1:8080", "/_dioxus", key)
        .expect_err("oversized newline-free response must fail");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn frame_reader_reassembles_fragments_pongs_ping_and_verifies_client_wire_masking() {
    let mut wire = Vec::new();
    // Fragment 1 (unmasked server-to-client)
    wire.extend(encode_frame(false, OP_TEXT, None, b"{\"HotReload\":"));
    // Interleaved Ping mid-fragment (RFC 6455 Section 5.5)
    wire.extend(encode_frame(true, OP_PING, None, b"hi"));
    // Fragment 2 (unmasked, 16-bit extended length > 125 bytes)
    let tail = format!("{{\"for_pid\":42,\"pad\":\"{}\"}}}}", "x".repeat(160));
    wire.extend(encode_frame(true, OP_CONT, None, tail.as_bytes()));
    // Clean Close frame after message
    wire.extend(encode_frame(true, OP_CLOSE, None, &1000u16.to_be_bytes()));

    let mut reader = Cursor::new(wire);
    let mut outgoing = Vec::new();

    let msg = read_text_message(&mut reader, &mut outgoing)
        .expect("read fragmented text")
        .expect("some message");
    assert_eq!(msg, format!("{{\"HotReload\":{tail}"));

    // Next read observes the Close frame and replies with a masked Close.
    assert!(read_text_message(&mut reader, &mut outgoing).unwrap().is_none());

    // Explicitly verify the wire MASK bit (0x80) is set on both client-to-server replies.
    // Pong("hi"): 2-byte header + 4-byte mask + 2-byte payload = 8 bytes.
    // Close(1000): 2-byte header + 4-byte mask + 2-byte payload = 8 bytes.
    assert_eq!(outgoing.len(), 16);
    assert_ne!(outgoing[1] & 0x80, 0, "client Pong frame must set RFC 6455 MASK bit");
    assert_ne!(outgoing[9] & 0x80, 0, "client Close frame must set RFC 6455 MASK bit");

    // Verify client replies unmask back to the expected payloads.
    let mut out_reader = Cursor::new(outgoing);
    let pong = read_frame(&mut out_reader, true).unwrap().unwrap();
    assert!(pong.fin && pong.opcode == OP_PONG && pong.payload == b"hi");
    let close = read_frame(&mut out_reader, true).unwrap().unwrap();
    assert!(close.fin && close.opcode == OP_CLOSE && close.payload == 1000u16.to_be_bytes());
}

#[test]
fn frame_reader_rejects_masked_server_frames_orphan_cont_and_fragmented_control() {
    // RFC 6455 Section 5.1: server-to-client frames must NOT be masked.
    let mut reader = Cursor::new(encode_frame(
        true,
        OP_TEXT,
        Some([0x37, 0xfa, 0x21, 0x3d]),
        b"masked-from-server",
    ));
    let mut out = Vec::new();
    let err = read_text_message(&mut reader, &mut out)
        .expect_err("masked server frame must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);

    let mut reader = Cursor::new(encode_frame(true, OP_CONT, None, b"orphan"));
    assert!(read_text_message(&mut reader, &mut out).is_err());

    let mut reader = Cursor::new(encode_frame(false, OP_PING, None, b"bad"));
    assert!(read_text_message(&mut reader, &mut out).is_err());
}

#[test]
fn decode_hot_reload_patch_filters_pid_and_parses_jump_table() {
    let json = r#"{
        "HotReload": {
            "templates": [],
            "assets": [],
            "ms_elapsed": 12,
            "for_build_id": 0,
            "for_pid": 42,
            "jump_table": {
                "lib": "/tmp/libpatch-1.so",
                "map": {"4294983856": 4295000000},
                "aslr_reference": 100,
                "new_base_address": 200,
                "ifunc_count": 3
            }
        }
    }"#;

    let table = decode_hot_reload_patch(json, 42).expect("matching pid decodes");
    assert_eq!(table.lib, PathBuf::from("/tmp/libpatch-1.so"));
    assert_eq!(table.aslr_reference, 100);
    assert_eq!(table.new_base_address, 200);
    assert_eq!(table.ifunc_count, 3);
    assert_eq!(table.map.get(&4_294_983_856), Some(&4_295_000_000));

    assert!(decode_hot_reload_patch(json, 99).is_none());
    assert!(decode_hot_reload_patch("\"HotPatchStart\"", 42).is_none());
    assert!(decode_hot_reload_patch(r#"{"HotReload":{"for_pid":42,"jump_table":null}}"#, 42).is_none());
    assert!(decode_hot_reload_patch("not json", 42).is_none());
}

#[test]
fn loopback_devserver_delivers_patch_frame_bundled_with_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut req_buf = Vec::new();
        let mut chunk = [0u8; 512];
        while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut chunk).unwrap();
            assert!(n > 0);
            req_buf.extend_from_slice(&chunk[..n]);
        }
        let req = String::from_utf8(req_buf).unwrap();
        assert!(req.contains("GET /_dioxus?aslr_reference=1234&build_id=7&pid=42 HTTP/1.1"));
        let key = req
            .lines()
            .find_map(|l| l.strip_prefix("Sec-WebSocket-Key:"))
            .unwrap()
            .trim();
        let accept = sec_websocket_accept(key);
        let payload = r#"{"HotReload":{"for_pid":42,"jump_table":{"lib":"patch.dylib","map":{},"aslr_reference":1234,"new_base_address":5678,"ifunc_count":0}}}"#;
        let mut resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .into_bytes();
        // Coalesce the first WebSocket frame into the same write as the 101 response.
        resp.extend(encode_frame(true, OP_TEXT, None, payload.as_bytes()));
        resp.extend(encode_frame(true, OP_CLOSE, None, &[]));
        sock.write_all(&resp).unwrap();
        sock.flush().unwrap();
    });

    let stream = TcpStream::connect(addr).unwrap();
    let (tx, rx) = mpsc::channel();
    spawn_devserver_listener(stream, addr, 1234, 7, 42, move |table| {
        tx.send(table).ok();
    });

    let table = rx.recv_timeout(Duration::from_secs(5)).expect("received patch table");
    assert_eq!(table.lib, PathBuf::from("patch.dylib"));
    assert_eq!(table.new_base_address, 5678);
    server.join().unwrap();
}