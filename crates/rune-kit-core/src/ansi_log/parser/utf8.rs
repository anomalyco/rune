use super::StreamParser;
use crate::ansi_log::LogBuffer;

impl StreamParser {
    /// Flushes any buffered incomplete trailing UTF-8 sequence as U+FFFD and clears the buffer.
    pub(in crate::ansi_log) fn flush_incomplete_utf8(&mut self, buf: &mut LogBuffer) {
        if self.utf8_len > 0 {
            self.utf8_len = 0;
            self.push("\u{FFFD}", buf);
        }
    }

    /// Feeds raw bytes, reassembling incomplete trailing multi-byte UTF-8 sequences across chunks
    /// and emitting U+FFFD for invalid byte subsequences.
    pub(in crate::ansi_log) fn push_bytes(&mut self, mut bytes: &[u8], buf: &mut LogBuffer) {
        if bytes.is_empty() {
            return;
        }
        while self.utf8_len > 0 && !bytes.is_empty() {
            let len = usize::from(self.utf8_len);
            self.utf8_buf[len] = bytes[0];
            let next_len = len + 1;
            match std::str::from_utf8(&self.utf8_buf[..next_len]) {
                Ok(_) => {
                    let mut tmp = [0u8; 4];
                    tmp[..next_len].copy_from_slice(&self.utf8_buf[..next_len]);
                    self.utf8_len = 0;
                    bytes = &bytes[1..];
                    if let Ok(valid) = std::str::from_utf8(&tmp[..next_len]) {
                        self.push(valid, buf);
                    }
                }
                Err(err) => {
                    if err.error_len().is_some() {
                        // Buffered prefix is invalid; replace it and keep bytes[0] to re-parse.
                        self.utf8_len = 0;
                        self.push("\u{FFFD}", buf);
                    } else {
                        self.utf8_len = next_len as u8;
                        bytes = &bytes[1..];
                    }
                }
            }
        }
        while !bytes.is_empty() {
            match std::str::from_utf8(bytes) {
                Ok(valid) => {
                    self.push(valid, buf);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&bytes[..valid_up_to]) {
                            self.push(valid, buf);
                        }
                        bytes = &bytes[valid_up_to..];
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            self.push("\u{FFFD}", buf);
                            bytes = &bytes[bad_len..];
                        }
                        None => {
                            let rem = bytes.len().min(4);
                            self.utf8_buf[..rem].copy_from_slice(&bytes[..rem]);
                            self.utf8_len = rem as u8;
                            break;
                        }
                    }
                }
            }
        }
    }
}
