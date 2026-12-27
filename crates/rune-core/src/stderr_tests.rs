use std::io::{self, ErrorKind, Write};

struct BrokenPipeWriter;

impl Write for BrokenPipeWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(ErrorKind::BrokenPipe, "pipe closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::new(ErrorKind::BrokenPipe, "pipe closed"))
    }
}

#[test]
fn write_line_lossy_appends_newline() {
    let mut buf = Vec::new();
    let value = 42;
    super::write_line_lossy(&mut buf, format_args!("rune: value={value}"));
    assert_eq!(buf, b"rune: value=42\n");
}

#[test]
fn write_line_lossy_ignores_broken_pipe() {
    let mut sink = BrokenPipeWriter;
    super::write_line_lossy(&mut sink, format_args!("rune: ignored"));
}
