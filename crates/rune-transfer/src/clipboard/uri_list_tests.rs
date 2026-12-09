use std::path::PathBuf;

use super::{encode, file_path, parse};

#[test]
fn encodes_absolute_paths_and_skips_the_rest() {
    let paths = [
        PathBuf::from("/home/user/My File #1?.txt"),
        PathBuf::from("/tmp/100%_done.png"),
        PathBuf::from("/tmp/café.txt"),
        PathBuf::from("relative/ignored.txt"),
        PathBuf::from(""),
    ];
    let encoded = encode(&paths);
    assert_eq!(
        std::str::from_utf8(&encoded).unwrap(),
        "file:///home/user/My%20File%20%231%3F.txt\r\nfile:///tmp/100%25_done.png\r\nfile:///tmp/caf%C3%A9.txt\r\n"
    );
}

#[test]
fn roundtrips_paths_with_unsafe_bytes() {
    let paths = vec![
        PathBuf::from("/home/user/My File #1?.txt"),
        PathBuf::from("/tmp/100%_done.png"),
        PathBuf::from("/tmp/a+b=c;d,e@f"),
    ];
    assert_eq!(parse(&encode(&paths)), paths);
}

#[test]
fn parses_crlf_lf_comments_and_trailing_nuls() {
    let payload = b"# a comment\r\n\r\nfile:///tmp/one.txt\r\n   # indented comment\nfile://localhost/tmp/two.txt\r\n\x00\x00";
    assert_eq!(parse(payload), [PathBuf::from("/tmp/one.txt"), PathBuf::from("/tmp/two.txt")]);
    assert!(parse(b"\x00\x00").is_empty());
    assert!(parse(b"\r\n\n# only comments\r\n").is_empty());
}

#[test]
fn refuses_foreign_hosts_other_schemes_and_bad_escapes() {
    assert!(parse(b"file://other-host/tmp/x\r\n").is_empty());
    assert!(parse(b"https://example.com/x\r\n").is_empty());
    assert!(parse(b"/tmp/plain\r\n").is_empty());
    assert!(parse(b"file:///tmp/%zz\r\n").is_empty(), "malformed escape drops the line");
    assert!(parse(b"file:///tmp/%00\r\n").is_empty(), "NUL");
    assert_eq!(parse(b"file:///tmp/ok\r\nfile:///tmp/%zz\r\n"), [PathBuf::from("/tmp/ok")]);
}

#[test]
fn drops_query_and_fragment_after_the_path() {
    assert_eq!(file_path(b"file:///tmp/x?query#frag"), Some(PathBuf::from("/tmp/x")));
    assert_eq!(file_path(b"FILE://localhost/tmp/x"), Some(PathBuf::from("/tmp/x")));
    assert_eq!(file_path(b"file:///tmp/a%20b.txt"), Some(PathBuf::from("/tmp/a b.txt")));
    assert_eq!(file_path(b"file:///"), Some(PathBuf::from("/")));
    assert_eq!(file_path(b"file:"), None);
    assert_eq!(file_path(b"myapp://open"), None);
}

#[cfg(unix)]
#[test]
fn decodes_non_utf8_unix_paths() {
    use std::os::unix::ffi::OsStrExt as _;
    let paths = parse(b"file:///tmp/%FFname\r\n");
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].as_os_str().as_bytes(), b"/tmp/\xffname");
}

#[cfg(not(unix))]
#[test]
fn windows_drive_paths_lose_the_authority_slash() {
    let encoded = encode(&[PathBuf::from(r"C:\work\a b.txt")]);
    assert_eq!(std::str::from_utf8(&encoded).unwrap(), "file:///C:/work/a%20b.txt\r\n");
    assert_eq!(parse(&encoded), [PathBuf::from("C:/work/a b.txt")]);
    assert_eq!(file_path(b"file:///C:/work/x"), Some(PathBuf::from("C:/work/x")));
    assert!(
        encode(&[PathBuf::from("relative.txt"), PathBuf::from(r"\\server\share\a.txt"), PathBuf::from("")]).is_empty(),
        "relative, UNC and empty paths have no local file URI",
    );
    assert!(!encode(&[PathBuf::from("/tmp/rooted.txt")]).is_empty(), "a single rooted slash is local");
}
