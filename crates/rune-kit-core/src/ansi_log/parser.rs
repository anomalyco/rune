//! Streaming incremental ANSI / ECMA-48 escape sequence parser.
//!
//! Processes chunks in `O(new_bytes)` using an explicit state machine (`EscapeState`), preserving
//! active [`AnsiStyle`] across chunk and line boundaries and buffering incomplete trailing escape
//! sequences up to a strict byte cap (`max_escape_bytes`). Because every transition depends solely
//! on the byte stream and not on chunk boundaries, splitting input at arbitrary positions yields
//! byte-for-byte identical decoded lines and runs to single-shot parsing.

mod sgr;
mod utf8;

use super::LogBuffer;
use super::palette::AnsiStyle;

/// Default upper bound (in bytes) for an incomplete trailing escape sequence (CSI, OSC, DCS, etc.).
///
/// Sequences exceeding this cap without reaching a valid terminator flush safely as literal text
/// (excluding raw `ESC` and non-tab control bytes) so malformed streams cannot grow unboundedly.
pub const DEFAULT_MAX_ESCAPE_BYTES: usize = 4096;

/// Minimum allowed pending-escape byte cap (enough for a 2-byte introducer such as `ESC [`).
const MIN_ESCAPE_BYTES: usize = 2;

const ESC: u8 = 0x1B;
const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1A;
const DEL: u8 = 0x7F;

const SWAR_LO: u64 = 0x0101_0101_0101_0101u64;
const SWAR_HI: u64 = 0x8080_8080_8080_8080u64;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7fu64;
const SWAR_LT20_BIAS: u64 = 0x6060_6060_6060_6060u64;

/// Sets bit 7 of each byte lane iff that lane equals `b` (no cross-lane carry).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane is strictly less than `0x20` (no cross-lane carry).
#[inline]
const fn lt_0x20(w: u64) -> u64 {
    !w & !(w & SWAR_LO7).wrapping_add(SWAR_LT20_BIAS) & SWAR_HI
}

/// Returns `true` when `b` ends a plain `EscapeState::Ground` text run.
#[inline]
const fn is_ground_special(b: u8) -> bool {
    (b < 0x20 && b != b'\t') || b == DEL
}

/// Returns the offset of the first non-tab C0 control (`< 0x20`, `!= '\t'`) or `DEL` (`0x7F`) in
/// `bytes`, or `bytes.len()` when absent.
#[inline]
fn find_ground_special(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = (lt_0x20(w) & !eq_byte(w, b'\t')) | eq_byte(w, DEL);
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if is_ground_special(b) {
            return base + idx;
        }
    }
    bytes.len()
}

/// Explicit streaming state machine for ECMA-48 / xterm escape sequences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EscapeState {
    /// Normal printable UTF-8 text.
    #[default]
    Ground,
    /// Saw `0x1B` (`ESC`), awaiting introducer or intermediate/final byte.
    Escape,
    /// Saw `ESC` followed by one or more intermediate bytes (`0x20..=0x2F`).
    EscapeIntermediate,
    /// Saw `ESC [` (CSI), collecting parameter (`0x30..=0x3F`) and intermediate (`0x20..=0x2F`) bytes.
    Csi,
    /// Saw `ESC ]` (OSC, including OSC 8 hyperlinks), awaiting `BEL` (`0x07`) or `ST` (`ESC \`).
    Osc,
    /// Saw `ESC` inside an OSC sequence; `\` terminates cleanly, any other byte restarts `Escape`.
    OscEsc,
    /// Saw `ESC P` (DCS), `ESC X` (SOS), `ESC ^` (PM), or `ESC _` (APC); awaiting `ST` (`ESC \`).
    StringSeq,
    /// Saw `ESC` inside a DCS/SOS/PM/APC sequence; `\` terminates cleanly.
    StringSeqEsc,
}

#[derive(Clone, Debug)]
pub(super) struct StreamParser {
    state: EscapeState,
    pending: Vec<u8>,
    max_escape_bytes: usize,
    pub(super) active_style: AnsiStyle,
    active_link: Option<String>,
    pending_cr: bool,
    pub(super) overwrite_cr: bool,
    utf8_buf: [u8; 4],
    utf8_len: u8,
}

impl Default for StreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamParser {
    pub(super) fn new() -> Self {
        Self {
            state: EscapeState::Ground,
            pending: Vec::new(),
            max_escape_bytes: DEFAULT_MAX_ESCAPE_BYTES,
            active_style: AnsiStyle::default(),
            active_link: None,
            pending_cr: false,
            overwrite_cr: true,
            utf8_buf: [0; 4],
            utf8_len: 0,
        }
    }

    pub(super) fn set_max_escape_bytes(&mut self, cap: usize) {
        self.max_escape_bytes = cap.max(MIN_ESCAPE_BYTES);
    }

    pub(super) fn reset(&mut self) {
        self.state = EscapeState::Ground;
        self.pending.clear();
        self.active_style = AnsiStyle::default();
        self.active_link = None;
        self.pending_cr = false;
        self.utf8_len = 0;
    }

    pub(super) fn reset_style(&mut self) {
        self.active_style = AnsiStyle::default();
    }

    pub(super) fn has_pending(&self) -> bool {
        self.state != EscapeState::Ground || self.utf8_len > 0
    }

    pub(super) fn pending_bytes(&self) -> usize {
        self.pending.len() + usize::from(self.utf8_len)
    }

    /// Feeds a valid UTF-8 chunk incrementally in `O(chunk.len())`.
    pub(super) fn push(&mut self, chunk: &str, buf: &mut LogBuffer) {
        let bytes = chunk.as_bytes();
        let mut pos = 0;

        while pos < bytes.len() {
            match self.state {
                EscapeState::Ground => {
                    let start = pos;
                    pos += find_ground_special(&bytes[pos..]);
                    if pos > start {
                        self.emit_text(&chunk[start..pos], buf);
                    }
                    if pos >= bytes.len() {
                        break;
                    }
                    let b = bytes[pos];
                    pos += 1;
                    match b {
                        ESC => {
                            self.pending.clear();
                            self.pending.push(ESC);
                            self.state = EscapeState::Escape;
                        }
                        b'\n' => {
                            self.pending_cr = false;
                            buf.newline();
                        }
                        b'\r' => {
                            self.pending_cr = true;
                        }
                        _ => {}
                    }
                }
                EscapeState::Escape => {
                    let b = bytes[pos];
                    match b {
                        b'[' => {
                            pos += 1;
                            self.push_pending_byte(b, EscapeState::Csi, buf);
                        }
                        b']' => {
                            pos += 1;
                            self.push_pending_byte(b, EscapeState::Osc, buf);
                        }
                        b'P' | b'X' | b'^' | b'_' => {
                            pos += 1;
                            self.push_pending_byte(b, EscapeState::StringSeq, buf);
                        }
                        0x20..=0x2F => {
                            pos += 1;
                            self.push_pending_byte(b, EscapeState::EscapeIntermediate, buf);
                        }
                        0x30..=0x7E => {
                            // Completed 2-byte non-SGR escape sequence; strip cleanly.
                            pos += 1;
                            self.pending.clear();
                            self.state = EscapeState::Ground;
                        }
                        ESC => {
                            pos += 1;
                            self.pending.clear();
                            self.pending.push(ESC);
                        }
                        CAN | SUB => {
                            pos += 1;
                            self.pending.clear();
                            self.state = EscapeState::Ground;
                        }
                        _ => {
                            // Stray ESC followed by newline/control/UTF-8: drop ESC, keep byte.
                            self.pending.clear();
                            self.state = EscapeState::Ground;
                        }
                    }
                }
                EscapeState::EscapeIntermediate => {
                    let b = bytes[pos];
                    match b {
                        0x20..=0x2F => {
                            pos += 1;
                            self.push_pending_byte(b, EscapeState::EscapeIntermediate, buf);
                        }
                        0x30..=0x7E => {
                            pos += 1;
                            self.pending.clear();
                            self.state = EscapeState::Ground;
                        }
                        ESC => {
                            pos += 1;
                            self.pending.clear();
                            self.pending.push(ESC);
                            self.state = EscapeState::Escape;
                        }
                        CAN | SUB => {
                            pos += 1;
                            self.pending.clear();
                            self.state = EscapeState::Ground;
                        }
                        _ => {
                            self.flush_pending_literal(buf);
                            self.state = EscapeState::Ground;
                        }
                    }
                }
                EscapeState::Csi => {
                    let b = bytes[pos];
                    match b {
                        0x20..=0x3F => {
                            pos += 1;
                            self.push_pending_byte(b, EscapeState::Csi, buf);
                        }
                        0x40..=0x7E => {
                            pos += 1;
                            self.dispatch_csi(b, buf);
                            self.pending.clear();
                            self.state = EscapeState::Ground;
                        }
                        ESC => {
                            pos += 1;
                            self.pending.clear();
                            self.pending.push(ESC);
                            self.state = EscapeState::Escape;
                        }
                        CAN | SUB => {
                            pos += 1;
                            self.pending.clear();
                            self.state = EscapeState::Ground;
                        }
                        _ => {
                            self.flush_pending_literal(buf);
                            self.state = EscapeState::Ground;
                        }
                    }
                }
                EscapeState::Osc => {
                    pos = self.step_string_payload(chunk, pos, true, buf);
                }
                EscapeState::OscEsc => {
                    let b = bytes[pos];
                    if b == b'\\' {
                        pos += 1;
                        self.finish_osc();
                        self.state = EscapeState::Ground;
                    } else if b == ESC {
                        pos += 1;
                        self.pending.clear();
                        self.pending.push(ESC);
                        self.state = EscapeState::Escape;
                    } else {
                        // ESC started a new sequence, cancelling the unterminated OSC.
                        self.pending.clear();
                        self.pending.push(ESC);
                        self.state = EscapeState::Escape;
                    }
                }
                EscapeState::StringSeq => {
                    pos = self.step_string_payload(chunk, pos, false, buf);
                }
                EscapeState::StringSeqEsc => {
                    let b = bytes[pos];
                    if b == b'\\' {
                        pos += 1;
                        self.pending.clear();
                        self.state = EscapeState::Ground;
                    } else if b == ESC {
                        pos += 1;
                        self.pending.clear();
                        self.pending.push(ESC);
                        self.state = EscapeState::Escape;
                    } else {
                        self.pending.clear();
                        self.pending.push(ESC);
                        self.state = EscapeState::Escape;
                    }
                }
            }
        }
    }

    /// Flushes any incomplete trailing UTF-8 sequence (as U+FFFD) or unterminated escape sequence
    /// (as literal printable text without raw `ESC`) and clears any trailing `\r`.
    pub(super) fn finish(&mut self, buf: &mut LogBuffer) {
        if self.utf8_len > 0 {
            self.utf8_len = 0;
            self.push("\u{FFFD}", buf);
        }
        if self.state != EscapeState::Ground {
            self.flush_pending_literal(buf);
            self.state = EscapeState::Ground;
        }
        self.pending_cr = false;
    }

    fn step_string_payload(&mut self, chunk: &str, pos: usize, is_osc: bool, buf: &mut LogBuffer) -> usize {
        let b = chunk.as_bytes()[pos];
        if is_osc && b == BEL {
            self.finish_osc();
            self.state = EscapeState::Ground;
            return pos + 1;
        }
        match b {
            ESC => {
                self.state = if is_osc { EscapeState::OscEsc } else { EscapeState::StringSeqEsc };
                pos + 1
            }
            CAN | SUB => {
                self.pending.clear();
                self.state = EscapeState::Ground;
                pos + 1
            }
            b'\n' | b'\r' if is_osc => {
                // Valid OSC payloads never span line breaks; recover cleanly at EOL.
                self.flush_pending_literal(buf);
                self.state = EscapeState::Ground;
                pos
            }
            _ => {
                let char_len = if b < 0x80 {
                    1
                } else {
                    chunk[pos..].chars().next().map_or(1, char::len_utf8)
                };
                if self.pending.len().saturating_add(char_len) > self.max_escape_bytes {
                    self.flush_pending_literal(buf);
                    self.state = EscapeState::Ground;
                    // Re-process the byte/char at `pos` in Ground state.
                    pos
                } else {
                    self.pending.extend_from_slice(&chunk.as_bytes()[pos..pos + char_len]);
                    pos + char_len
                }
            }
        }
    }

    fn push_pending_byte(&mut self, b: u8, next: EscapeState, buf: &mut LogBuffer) {
        if self.pending.len() >= self.max_escape_bytes {
            self.flush_pending_literal(buf);
            let tmp = [b];
            if let Ok(s) = std::str::from_utf8(&tmp)
                && (b >= 0x20 || b == b'\t')
                && b != DEL
            {
                self.emit_text(s, buf);
            }
            self.state = EscapeState::Ground;
        } else {
            self.pending.push(b);
            self.state = next;
        }
    }

    fn flush_pending_literal(&mut self, buf: &mut LogBuffer) {
        if self.pending.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.pending);
        let mut clean = String::with_capacity(text.len());
        for ch in text.chars() {
            let code = ch as u32;
            if ch == '\t' || (code >= 0x20 && code != u32::from(DEL)) {
                clean.push(ch);
            }
        }
        // Keep the (cap-bounded) escape buffer's allocation for the next sequence.
        self.pending.clear();
        if !clean.is_empty() {
            self.emit_text(&clean, buf);
        }
    }

    fn finish_osc(&mut self) {
        if let Some(link) = super::filter::parse_osc8(&self.pending) {
            self.active_link = link;
        }
        self.pending.clear();
    }

    fn emit_text(&mut self, slice: &str, buf: &mut LogBuffer) {
        if slice.is_empty() {
            return;
        }
        if self.pending_cr {
            self.pending_cr = false;
            if self.overwrite_cr {
                buf.clear_open_line();
            }
        }
        buf.append_text(slice, self.active_style, self.active_link.as_deref());
    }

    fn dispatch_csi(&mut self, final_byte: u8, buf: &mut LogBuffer) {
        let params = self.pending.get(2..).unwrap_or(&[]);
        match final_byte {
            b'm' => {
                if params.iter().all(|&b| b.is_ascii_digit() || b == b';' || b == b':') {
                    sgr::apply_sgr(&mut self.active_style, params);
                }
            }
            b'K' if self.overwrite_cr
                && (params == b"2" || (self.pending_cr && (params.is_empty() || params == b"0"))) =>
            {
                // EL (Erase in Line): 2K clears the open line; K / 0K after \r is at column 0.
                buf.clear_open_line();
                self.pending_cr = false;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "swar_scratch_tests.rs"]
mod swar_scratch_tests;
