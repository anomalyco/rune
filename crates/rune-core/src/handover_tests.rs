//! Unit tests for the `RHO1` live-handover envelope codec and coordination primitives.

use super::*;

fn sample_window() -> HandoverWindow {
    HandoverWindow {
        window_number: 4242,
        x: 120.5,
        y: -40.25,
        width: 1280.0,
        height: 800.0,
        was_active: true,
    }
}

#[test]
fn envelope_round_trips_empty_and_non_empty_state() {
    for (was_active, state) in [
        (true, Vec::new()),
        (false, b"v1:{\"tab\":\"/docs\"}".to_vec()),
        (true, vec![0xAB; 4096]),
    ] {
        let mut window = sample_window();
        window.was_active = was_active;
        let env = HandoverEnvelope {
            old_pid: 9876,
            window,
            state,
        };
        let encoded = encode_envelope(&env).expect("encode valid envelope");
        assert_eq!(encoded.len(), ENVELOPE_HEADER_LEN + env.state.len());
        let decoded = decode_envelope(&encoded).expect("decode valid envelope");
        assert_eq!(decoded, env);
    }
}

#[test]
fn envelope_rejects_oversized_state_and_invalid_geometry() {
    let oversized = HandoverEnvelope {
        old_pid: 1,
        window: sample_window(),
        state: vec![0u8; MAX_HANDOVER_STATE_BYTES + 1],
    };
    assert!(encode_envelope(&oversized).is_err());

    let mut bad_header = [0u8; ENVELOPE_HEADER_LEN];
    let ok = encode_envelope(&HandoverEnvelope {
        old_pid: 1,
        window: sample_window(),
        state: Vec::new(),
    })
    .unwrap();
    bad_header.copy_from_slice(&ok);
    let too_big = (MAX_HANDOVER_STATE_BYTES as u32 + 1).to_le_bytes();
    bad_header[52..56].copy_from_slice(&too_big);
    assert!(decode_header(&bad_header).is_err());

    for mutate in [
        |w: &mut HandoverWindow| w.window_number = 0,
        |w: &mut HandoverWindow| w.window_number = -5,
        |w: &mut HandoverWindow| w.width = 0.0,
        |w: &mut HandoverWindow| w.height = -10.0,
        |w: &mut HandoverWindow| w.x = f64::NAN,
        |w: &mut HandoverWindow| w.y = f64::INFINITY,
    ] {
        let mut window = sample_window();
        mutate(&mut window);
        assert!(!window.is_valid());
        assert!(
            encode_envelope(&HandoverEnvelope {
                old_pid: 1,
                window,
                state: Vec::new(),
            })
            .is_err()
        );
    }
}

#[test]
fn envelope_rejects_bad_magic_and_truncated_or_trailing_bytes() {
    let mut encoded = encode_envelope(&HandoverEnvelope {
        old_pid: 7,
        window: sample_window(),
        state: b"abc".to_vec(),
    })
    .unwrap();
    assert!(decode_envelope(&encoded[..10]).is_err());
    assert!(decode_envelope(&encoded[..encoded.len() - 1]).is_err());

    let mut trailing = encoded.clone();
    trailing.push(0);
    assert!(decode_envelope(&trailing).is_err());

    encoded[0] = b'X';
    assert!(decode_envelope(&encoded).is_err());
}

#[test]
fn input_freeze_toggles_and_abort_clears() {
    set_input_frozen(true);
    assert!(is_input_frozen());
    abort_host();
    assert!(!is_input_frozen());
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn socketpair_transfers_large_envelope_and_control_bytes() {
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

    let mut fds = [-1; 2];
    // SAFETY: `fds` is a valid 2-element array for `socketpair(2)`.
    let rc = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
    assert_eq!(rc, 0);
    // SAFETY: both descriptors are newly created and uniquely owned here.
    let (parent, child) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    secure_socket_fd(parent.as_raw_fd());
    secure_socket_fd(child.as_raw_fd());

    let env = HandoverEnvelope {
        old_pid: 1234,
        window: sample_window(),
        state: vec![0x5A; 256 * 1024],
    };
    let wire = encode_envelope(&env).unwrap();
    let pfd = parent.as_raw_fd();
    let writer = std::thread::spawn(move || {
        write_all_timeout(pfd, &wire, Duration::from_secs(2)).expect("write envelope");
        write_all_timeout(pfd, &[SIGNAL_PROMOTE], Duration::from_secs(2)).expect("write promote");
        let mut ack = [0u8; 1];
        read_exact_timeout(pfd, &mut ack, Duration::from_secs(2)).expect("read ack");
        ack[0]
    });

    let got = read_envelope_from_fd(child.as_raw_fd(), Duration::from_secs(2)).expect("read env");
    assert_eq!(got, env);
    let mut sig = [0u8; 1];
    read_exact_timeout(child.as_raw_fd(), &mut sig, Duration::from_secs(2)).expect("read sig");
    assert_eq!(sig[0], SIGNAL_PROMOTE);
    write_all_timeout(child.as_raw_fd(), &[SIGNAL_PROMOTED_ACK], Duration::from_secs(2))
        .expect("write ack");
    assert_eq!(writer.join().unwrap(), SIGNAL_PROMOTED_ACK);
    drop(parent);
}

#[cfg(windows)]
#[test]
fn named_pipe_validates_names_and_round_trips_large_envelope() {
    assert!(is_valid_pipe_name(r"\\.\pipe\rune-handover-123-1-deadbeef"));
    assert!(!is_valid_pipe_name(r"\\.\pipe\rune-handover-"));
    assert!(!is_valid_pipe_name(r"\\other\pipe\rune-handover-123"));
    assert!(!is_valid_pipe_name(r"\\.\pipe\other-123"));
    assert!(!is_valid_pipe_name(r"\\.\pipe\rune-handover-123\..\x"));
    assert!(!is_valid_pipe_name(r"C:\temp\rune-handover-123"));

    let server = HandoverPipeServer::create().expect("create pipe server");
    let name = server.name().to_owned();
    let env = HandoverEnvelope {
        old_pid: std::process::id(),
        window: sample_window(),
        state: vec![0x5A; 256 * 1024],
    };
    let wire = encode_envelope(&env).unwrap();
    let host = std::thread::spawn(move || {
        let pipe = server.accept(None, Duration::from_secs(2)).expect("accept");
        pipe.write_all_timeout(&wire, None, Duration::from_secs(2))
            .expect("write envelope");
        let mut sig = [0u8; 2];
        pipe.read_exact_timeout(&mut sig, None, Duration::from_secs(2))
            .expect("read M and R");
        assert_eq!(sig, [SIGNAL_MAIN, SIGNAL_READY]);
        pipe.write_all_timeout(&[SIGNAL_PROMOTE], None, Duration::from_secs(2))
            .expect("write promote");
        let mut ack = [0u8; 1];
        pipe.read_exact_timeout(&mut ack, None, Duration::from_secs(2))
            .expect("read ack");
        ack[0]
    });

    let client = HandoverPipe::connect(&name).expect("connect pipe");
    let got = client.read_envelope(Duration::from_secs(2)).expect("read env");
    assert_eq!(got, env);
    client
        .write_all_timeout(&[SIGNAL_MAIN, SIGNAL_READY], None, Duration::from_secs(2))
        .expect("write M and R");
    let mut promote = [0u8; 1];
    client
        .read_exact_timeout(&mut promote, None, Duration::from_secs(2))
        .expect("read promote");
    assert_eq!(promote[0], SIGNAL_PROMOTE);
    client
        .write_all_timeout(&[SIGNAL_PROMOTED_ACK], None, Duration::from_secs(2))
        .expect("write ack");
    assert_eq!(host.join().unwrap(), SIGNAL_PROMOTED_ACK);
}

#[cfg(windows)]
#[test]
fn named_pipe_rejects_mismatched_server_pid_and_times_out_cleanly() {
    let server = HandoverPipeServer::create().expect("create pipe server");
    let name = server.name().to_owned();
    let spoofed = HandoverEnvelope {
        old_pid: std::process::id().wrapping_add(4),
        window: sample_window(),
        state: Vec::new(),
    };
    let wire = encode_envelope(&spoofed).unwrap();
    let host = std::thread::spawn(move || {
        let pipe = server.accept(None, Duration::from_secs(2)).expect("accept");
        pipe.write_all_timeout(&wire, None, Duration::from_secs(2))
            .expect("write spoofed");
        pipe
    });
    let client = HandoverPipe::connect(&name).expect("connect");
    let err = client
        .read_envelope(Duration::from_secs(2))
        .expect_err("mismatched server pid must fail");
    assert!(err.contains("does not match"), "unexpected error: {err}");
    let server_pipe = host.join().unwrap();

    let mut byte = [0u8; 1];
    let err = server_pipe
        .read_exact_timeout(&mut byte, None, Duration::from_millis(30))
        .expect_err("idle read must time out");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
}
