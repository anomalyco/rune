use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{
    DecodedMessage, HEAD_LEN, ID_ARG, LaunchArgs, MAGIC_LEN, MAGIC_V2, MAGIC_V3, RawFrame, TOKEN_ARG,
    decode_v2, decode_v3, decode_v3_raw, encode_v3, encode_v3_raw,
};

#[test]
fn magic_lengths_match_header_layout() {
    assert_eq!(MAGIC_V2.len(), MAGIC_LEN);
    assert_eq!(MAGIC_V3.len(), MAGIC_LEN);
    assert_eq!(HEAD_LEN, MAGIC_LEN + 4);
}

#[test]
fn v3_raw_framing_round_trips_non_utf8_bytes_and_cwd() {
    let raw_cwd: &[u8] = b"/home/user/caf\xe9-\xff";
    let arg_flag: &[u8] = b"--new-window";
    let arg_bad_utf8: &[u8] = b"./notes-\xfe\xff\x80.txt";
    let arg_empty: &[u8] = b"";
    let arg_literal_prefix: &[u8] = b"--rune-launch-id=user-value";

    let wire = encode_v3_raw(
        "launch-42",
        Some("xdg-token-1"),
        Some(raw_cwd),
        &[arg_flag, arg_bad_utf8, arg_empty, arg_literal_prefix],
    );
    assert!(wire.starts_with(MAGIC_V3));
    let body_len = u32::from_le_bytes(wire[MAGIC_LEN..HEAD_LEN].try_into().unwrap()) as usize;
    assert_eq!(body_len, wire.len() - HEAD_LEN);

    let decoded = decode_v3_raw(&wire[HEAD_LEN..]).expect("decode v3 raw");
    assert_eq!(
        decoded,
        RawFrame {
            id: Some("launch-42".into()),
            token: Some("xdg-token-1".into()),
            cwd: Some(raw_cwd.to_vec()),
            args: vec![
                arg_flag.to_vec(),
                arg_bad_utf8.to_vec(),
                arg_empty.to_vec(),
                arg_literal_prefix.to_vec(),
            ],
        }
    );
}

#[test]
fn v3_raw_rejects_truncated_and_invalid_metadata_and_skips_unknown_tags() {
    // Truncated tag header.
    assert_eq!(decode_v3_raw(&[1, 0, 0]), None);
    // Length past end of body.
    assert_eq!(decode_v3_raw(&[4, 10, 0, 0, 0, b'a', b'b']), None);
    // Overflowing length.
    assert_eq!(decode_v3_raw(&[4, 0xff, 0xff, 0xff, 0xff]), None);
    // Non-UTF-8 in TAG_ID is rejected.
    assert_eq!(decode_v3_raw(&[1, 1, 0, 0, 0, 0xff]), None);
    // Non-UTF-8 in TAG_TOKEN is rejected.
    assert_eq!(decode_v3_raw(&[2, 1, 0, 0, 0, 0xfe]), None);

    // Unknown tag with valid length is skipped cleanly.
    let mut body = vec![99, 3, 0, 0, 0, 1, 2, 3];
    body.extend_from_slice(&[4, 2, 0, 0, 0, b'o', b'k']);
    let decoded = decode_v3_raw(&body).expect("unknown tag skipped");
    assert_eq!(decoded.args, vec![b"ok".to_vec()]);
}

#[test]
fn v3_os_round_trips_cwd_and_args() {
    let cwd = PathBuf::from("/workspace/project");
    let args = vec![OsString::from("--new-window"), OsString::from("./notes")];
    let wire = encode_v3("id-1", Some("tok-1"), Some(&cwd), &args);
    let decoded = decode_v3(&wire[HEAD_LEN..]).expect("decode v3");
    assert_eq!(
        decoded,
        DecodedMessage {
            id: Some("id-1".into()),
            token: Some("tok-1".into()),
            cwd: Some(cwd),
            args,
        }
    );
}

#[cfg(unix)]
#[test]
fn v3_unix_preserves_non_utf8_os_strings_and_cwd() {
    use std::os::unix::ffi::OsStringExt;

    let raw_cwd = PathBuf::from(OsString::from_vec(b"/tmp/dir-\xff-\xfe".to_vec()));
    let raw_arg = OsString::from_vec(b"file-\x80\xff.bin".to_vec());
    let wire = encode_v3("unix-id", None, Some(&raw_cwd), std::slice::from_ref(&raw_arg));
    let decoded = decode_v3(&wire[HEAD_LEN..]).expect("decode unix v3");
    assert_eq!(decoded.cwd.as_ref(), Some(&raw_cwd));
    assert_eq!(decoded.args, vec![raw_arg]);
}

#[cfg(windows)]
#[test]
fn v3_windows_preserves_unpaired_surrogates_and_rejects_odd_byte_length() {
    use std::os::windows::ffi::OsStringExt;

    let bad_arg = OsString::from_wide(&[0xD800, b'a' as u16, 0xDC00]);
    let bad_cwd = PathBuf::from(OsString::from_wide(&[b'C' as u16, b':' as u16, b'\\' as u16, 0xD801]));
    let wire = encode_v3("win-id", None, Some(&bad_cwd), std::slice::from_ref(&bad_arg));
    let decoded = decode_v3(&wire[HEAD_LEN..]).expect("decode windows v3");
    assert_eq!(decoded.cwd.as_ref(), Some(&bad_cwd));
    assert_eq!(decoded.args, vec![bad_arg]);

    // Odd-length payload in TAG_ARG is not valid UTF-16LE.
    let odd_wire = encode_v3_raw("win-id", None, None, &[&[1, 2, 3]]);
    assert_eq!(decode_v3(&odd_wire[HEAD_LEN..]), None);
}

#[test]
fn v2_legacy_decoding_keeps_id_token_and_args_with_no_cwd() {
    let body = format!("{ID_ARG}legacy-1\0{TOKEN_ARG}tok-2\0myapp://open\0--flag");
    let decoded = decode_v2(body.as_bytes()).expect("decode v2");
    assert_eq!(
        decoded,
        DecodedMessage {
            id: Some("legacy-1".into()),
            token: Some("tok-2".into()),
            cwd: None,
            args: vec![OsString::from("myapp://open"), OsString::from("--flag")],
        }
    );
    assert_eq!(decode_v2(&[0xff]), None);
}

#[test]
fn launch_args_accessors_match_fields() {
    let args = vec![OsString::from("--new-window"), OsString::from("./notes")];
    let cwd = PathBuf::from("/tmp/work");
    let launch = LaunchArgs::new(args.clone(), Some(cwd.clone()));
    assert_eq!(launch.args(), args.as_slice());
    assert_eq!(launch.cwd(), Some(Path::new("/tmp/work")));
    assert_eq!(launch.args, args);
    assert_eq!(launch.cwd, Some(cwd));
}
