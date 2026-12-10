//! Streaming incremental ANSI / ECMA-48 escape sequence parser.
//!
//! Processes chunks in `O(new_bytes)` using an explicit state machine (`EscapeState`), preserving
//! active [`AnsiStyle`] across chunk and line boundaries and buffering incomplete trailing escape
//! sequences up to a strict byte cap (`max_escape_bytes`). Because every transition depends solely
//! on the byte stream and not on chunk boundaries, splitting input at arbitrary positions yields
//! byte-for-byte identical decoded lines and runs to single-shot parsing.

use super::LogBuffer;
use super::palette::{AnsiColor, AnsiStyle, AnsiUnderline};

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

    /// Feeds raw bytes, reassembling incomplete trailing multi-byte UTF-8 sequences across chunks
    /// and emitting U+FFFD for invalid byte subsequences.
    pub(super) fn push_bytes(&mut self, mut bytes: &[u8], buf: &mut LogBuffer) {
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

    /// Feeds a valid UTF-8 chunk incrementally in `O(chunk.len())`.
    pub(super) fn push(&mut self, chunk: &str, buf: &mut LogBuffer) {
        let bytes = chunk.as_bytes();
        let mut pos = 0;

        while pos < bytes.len() {
            match self.state {
                EscapeState::Ground => {
                    let start = pos;
                    while pos < bytes.len() {
                        let b = bytes[pos];
                        if (b < 0x20 && b != b'\t') || b == DEL {
                            break;
                        }
                        pos += 1;
                    }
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
                        self.pending.clear();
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
            self.pending.clear();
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
        buf.append_text(slice, self.active_style);
    }

    fn dispatch_csi(&mut self, final_byte: u8, buf: &mut LogBuffer) {
        let params = self.pending.get(2..).unwrap_or(&[]);
        match final_byte {
            b'm' => {
                if params.iter().all(|&b| b.is_ascii_digit() || b == b';' || b == b':') {
                    apply_sgr(&mut self.active_style, params);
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

/// Applies ECMA-48 / ISO-8613-6 SGR parameters (`;` and `:` separated) to `style`.
fn apply_sgr(style: &mut AnsiStyle, params: &[u8]) {
    if params.is_empty() {
        *style = AnsiStyle::default();
        return;
    }
    let mut iter = params.split(|&b| b == b';');
    while let Some(seg) = iter.next() {
        if seg.contains(&b':') {
            apply_colon_sgr(style, seg);
            continue;
        }
        let code = parse_u16_opt(seg).unwrap_or(0);
        match code {
            0 => *style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = AnsiUnderline::Single,
            7 => style.inverse = true,
            8 => style.hidden = true,
            9 => style.strikethrough = true,
            21 => style.underline = AnsiUnderline::Double,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = AnsiUnderline::None,
            27 => style.inverse = false,
            28 => style.hidden = false,
            29 => style.strikethrough = false,
            30..=37 => style.fg = Some(AnsiColor::Indexed((code - 30) as u8)),
            38 => {
                if let Some(c) = parse_semicolon_color(&mut iter) {
                    style.fg = Some(c);
                }
            }
            39 => style.fg = None,
            40..=47 => style.bg = Some(AnsiColor::Indexed((code - 40) as u8)),
            48 => {
                if let Some(c) = parse_semicolon_color(&mut iter) {
                    style.bg = Some(c);
                }
            }
            49 => style.bg = None,
            53 => style.overline = true,
            55 => style.overline = false,
            58 => {
                if let Some(c) = parse_semicolon_color(&mut iter) {
                    style.underline_color = Some(c);
                }
            }
            59 => style.underline_color = None,
            90..=97 => style.fg = Some(AnsiColor::Indexed((code - 90 + 8) as u8)),
            100..=107 => style.bg = Some(AnsiColor::Indexed((code - 100 + 8) as u8)),
            _ => {}
        }
    }
}

fn apply_colon_sgr(style: &mut AnsiStyle, seg: &[u8]) {
    let mut parts = [None; 8];
    let mut count = 0;
    for sub in seg.split(|&b| b == b':') {
        if count >= parts.len() {
            break;
        }
        parts[count] = parse_u16_opt(sub);
        count += 1;
    }
    if count == 0 {
        return;
    }
    match parts[0].unwrap_or(0) {
        4 => match parts.get(1).copied().flatten().unwrap_or(1) {
            0 => style.underline = AnsiUnderline::None,
            2 => style.underline = AnsiUnderline::Double,
            1 | 3 | 4 | 5 => style.underline = AnsiUnderline::Single,
            _ => {}
        },
        38 => {
            if let Some(c) = parse_colon_color(&parts[1..count]) {
                style.fg = Some(c);
            }
        }
        48 => {
            if let Some(c) = parse_colon_color(&parts[1..count]) {
                style.bg = Some(c);
            }
        }
        58 => {
            if let Some(c) = parse_colon_color(&parts[1..count]) {
                style.underline_color = Some(c);
            }
        }
        _ => {}
    }
}

fn parse_semicolon_color<'a>(iter: &mut impl Iterator<Item = &'a [u8]>) -> Option<AnsiColor> {
    let mode = parse_u16_opt(iter.next()?)?;
    match mode {
        5 => {
            let idx = iter.next()?;
            Some(AnsiColor::Indexed(parse_u8_strict(idx)?))
        }
        2 => {
            // Consume all three channels before validating so out-of-range values never leak into
            // subsequent SGR codes.
            let r = iter.next()?;
            let g = iter.next()?;
            let b = iter.next()?;
            Some(AnsiColor::Rgb(parse_u8_strict(r)?, parse_u8_strict(g)?, parse_u8_strict(b)?))
        }
        _ => None,
    }
}

fn parse_colon_color(rest: &[Option<u16>]) -> Option<AnsiColor> {
    match rest.first().copied().flatten()? {
        5 => {
            let idx = rest.get(1).copied().flatten()?;
            u8::try_from(idx).ok().map(AnsiColor::Indexed)
        }
        2 => {
            // ISO-8613-6 allows `2:colorspace:r:g:b` (with optional empty colorspace `2::r:g:b`)
            // as well as the 4-part shorthand `2:r:g:b`.
            let (r, g, b) = if rest.len() >= 5 {
                (rest[2].unwrap_or(0), rest[3].unwrap_or(0), rest[4].unwrap_or(0))
            } else if rest.len() == 4 {
                (rest[1]?, rest[2]?, rest[3]?)
            } else {
                return None;
            };
            Some(AnsiColor::Rgb(u8::try_from(r).ok()?, u8::try_from(g).ok()?, u8::try_from(b).ok()?))
        }
        _ => None,
    }
}

#[inline]
fn parse_u16_opt(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc: u16 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.saturating_mul(10).saturating_add(u16::from(b - b'0'));
    }
    Some(acc)
}

#[inline]
fn parse_u8_strict(bytes: &[u8]) -> Option<u8> {
    u8::try_from(parse_u16_opt(bytes)?).ok()
}