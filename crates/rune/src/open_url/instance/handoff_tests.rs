use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::Duration;

use super::handoff::{DecodedMessage, KeptToken, launch, reopens};

#[test]
fn a_launch_token_and_cwd_preserve_os_args_including_non_utf8() {
    let raw_file = OsString::from_vec(b"/tmp/caf\xe9-\xff.txt".to_vec());
    let cwd = PathBuf::from(OsString::from_vec(b"/home/user/dir-\xfe".to_vec()));
    let got = launch(DecodedMessage {
        id: Some("id-1".into()),
        token: Some("compositor-token".into()),
        cwd: Some(cwd.clone()),
        args: vec![OsString::from("myapp://open?id=1"), OsString::from("--flag"), raw_file.clone()],
    });
    assert_eq!(got.token.as_deref(), Some("compositor-token"));
    assert_eq!(got.cwd.as_ref(), Some(&cwd));
    assert_eq!(
        got.args,
        [OsString::from("myapp://open?id=1"), OsString::from("--flag"), raw_file],
        "non-UTF-8 args and flags stay intact for on_open_args and relaunch"
    );
    assert_eq!(got.links, ["myapp://open?id=1"]);
    assert!(got.files.is_empty());
    assert!(got.deliver_args);

    let file = launch(DecodedMessage {
        id: None,
        token: None,
        cwd: None,
        args: vec![OsString::from("file:///tmp/a.torrent")],
    });
    assert_eq!(
        (file.links.len(), file.files.as_slice()),
        (0, &[PathBuf::from("/tmp/a.torrent")][..]),
        "a later launch's %U file reaches on_open_files"
    );
    assert!(!reopens(&file.links, &file.files));
}

#[test]
fn a_kept_token_is_used_once_and_lapses() {
    let now = crate::time::now();
    let mut kept = KeptToken::default();
    kept.keep(Some(String::new()), now);
    assert!(!kept.waiting(now), "an empty token isn't kept");

    kept.keep(Some("t1".into()), now);
    assert!(kept.waiting(now + Duration::from_secs(19)));
    assert_eq!(kept.take(now + Duration::from_secs(1)).as_deref(), Some("t1"));
    assert_eq!(kept.take(now + Duration::from_secs(1)), None, "used once");

    kept.keep(Some("t2".into()), now);
    assert!(!kept.waiting(now + Duration::from_secs(20)), "lapsed");
    assert_eq!(kept.take(now + Duration::from_secs(20)), None);
}

#[test]
fn files_alone_dont_reopen() {
    let files = [PathBuf::from("/tmp/a.torrent")];
    assert!(!reopens(&[], &files), "files go to on_open_files, not a reopen");
    assert!(!reopens(&["myapp://open".to_owned()], &[]), "links go to on_open_url");
    assert!(reopens(&[], &[]), "a launch with neither reopens");
}

#[test]
fn unix_socket_read_round_trips_non_utf8_args_and_cwd() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let (mut client, mut server) = UnixStream::pair().expect("unix stream pair");
    let raw_cwd = PathBuf::from(OsString::from_vec(b"/tmp/cwd-\xff\xfe".to_vec()));
    let raw_arg = OsString::from_vec(b"./file-\x80\xff.bin".to_vec());
    let wire = super::frame::encode_v3(
        "sock-id",
        Some("xdg-tok"),
        Some(&raw_cwd),
        &[OsString::from("--new-window"), raw_arg.clone()],
    );
    client.write_all(&wire).expect("write v3 frame");
    drop(client);

    let got = super::linux::read(&mut server).expect("read v3 frame");
    assert_eq!(got.id.as_deref(), Some("sock-id"));
    assert_eq!(got.token.as_deref(), Some("xdg-tok"));
    assert_eq!(got.cwd.as_ref(), Some(&raw_cwd));
    assert_eq!(got.args, vec![OsString::from("--new-window"), raw_arg]);
}
