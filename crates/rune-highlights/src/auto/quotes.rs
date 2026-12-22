//! String, raw-string, character-literal, lifetime, and escape scanners for [`super`].

use super::scan::{
    floor_or_ceil_char_boundary, is_ascii_ident_continue, is_ascii_ident_start, push_run,
    skip_ascii_except2_bounded,
};
use super::{
    AutoRun, CharTailMode, LexCtx, LineState, ScanState, SingleQuoteProbe, TOK_LABEL, TOK_STRING,
    TOK_STRING_ESCAPE,
};

pub(super) fn scan_multiline_string(
    line: &str,
    mut i: usize,
    budget_origin: usize,
    delim: LineState,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let stop_quote = match delim {
        LineState::TripleDoubleQuote => b'"',
        LineState::TripleSingleQuote => b'\'',
        LineState::BacktickString => b'`',
        _ => b'\\',
    };
    let mut seg_start = i;
    while i < len {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::Line(delim));
        }
        if bytes[i] == b'\\' {
            push_run(out, seg_start, i, TOK_STRING);
            let esc_end = scan_escape(line, i);
            push_run(out, i, esc_end, TOK_STRING_ESCAPE);
            i = esc_end;
            seg_start = i;
            continue;
        }
        let close_len = match delim {
            LineState::TripleDoubleQuote if bytes[i..].starts_with(b"\"\"\"") => 3,
            LineState::TripleSingleQuote if bytes[i..].starts_with(b"'''") => 3,
            LineState::BacktickString if bytes[i] == b'`' => 1,
            _ => 0,
        };
        if close_len > 0 {
            i += close_len;
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::Line(LineState::Normal));
        }
        if bytes[i] < 0x80 {
            i = skip_ascii_except2_bounded(bytes, i, budget_origin, max_bytes, b'\\', stop_quote);
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    push_run(out, seg_start, len, TOK_STRING);
    (len, ScanState::Line(delim))
}

pub(super) fn scan_raw_double_quote(
    line: &str,
    mut i: usize,
    budget_origin: usize,
    hashes: u8,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let need = hashes as usize;
    let seg_start = i;
    while i < len {
        #[cfg(test)]
        super::record_scan_ops(1);
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::Line(LineState::RawDoubleQuote { hashes }));
        }
        if bytes[i] == b'"' {
            let mut got = 0usize;
            while got < need && bytes.get(i + 1 + got) == Some(&b'#') {
                got += 1;
            }
            #[cfg(test)]
            super::record_scan_ops(got);
            if got == need {
                i += 1 + need;
                push_run(out, seg_start, i, TOK_STRING);
                return (i, ScanState::Line(LineState::Normal));
            }
            i += 1 + got;
        } else if bytes[i] < 0x80 {
            i += 1;
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    push_run(out, seg_start, len, TOK_STRING);
    (len, ScanState::Line(LineState::RawDoubleQuote { hashes }))
}

pub(super) fn scan_double_quote(
    line: &str,
    mut seg_start: usize,
    mut i: usize,
    budget_origin: usize,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    while i < len {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::SingleLineDoubleQuote);
        }
        match bytes[i] {
            b'\\' => {
                push_run(out, seg_start, i, TOK_STRING);
                let esc_end = scan_escape(line, i);
                push_run(out, i, esc_end, TOK_STRING_ESCAPE);
                i = esc_end;
                seg_start = i;
            }
            b'"' => {
                i += 1;
                push_run(out, seg_start, i, TOK_STRING);
                return (i, ScanState::Line(LineState::Normal));
            }
            b if b < 0x80 => {
                i = skip_ascii_except2_bounded(bytes, i, budget_origin, max_bytes, b'"', b'\\');
            }
            _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    push_run(out, seg_start, len, TOK_STRING);
    (len, ScanState::Line(LineState::Normal))
}

pub(super) fn scan_single_quote(
    line: &str,
    mut seg_start: usize,
    mut i: usize,
    close: usize,
    budget_origin: usize,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let end = close.min(len);
    while i < end {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
            && let Ok(close_u32) = u32::try_from(end)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::SingleLineSingleQuote { close: close_u32 });
        }
        #[cfg(test)]
        super::record_scan_ops(1);
        match bytes[i] {
            b'\\' => {
                push_run(out, seg_start, i, TOK_STRING);
                let esc_end = scan_escape(line, i).min(end);
                push_run(out, i, esc_end, TOK_STRING_ESCAPE);
                i = esc_end;
                seg_start = i;
            }
            b if b < 0x80 => i += 1,
            _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    let finish = if close < len { close + 1 } else { len };
    push_run(out, seg_start, finish, TOK_STRING);
    (finish, ScanState::Line(LineState::Normal))
}

fn scan_escape(line: &str, slash: usize) -> usize {
    let bytes = line.as_bytes();
    let Some(&next) = bytes.get(slash + 1) else {
        return slash + 1;
    };
    match next {
        b'u' if bytes.get(slash + 2) == Some(&b'{') => {
            let mut j = slash + 3;
            let mut digits = 0usize;
            while j < bytes.len()
                && digits < 8
                && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_')
            {
                j += 1;
                digits += 1;
            }
            if digits > 0 && bytes.get(j) == Some(&b'}') { j + 1 } else { slash + 2 }
        }
        b'u' => consume_fixed_hex(bytes, slash + 2, 4).unwrap_or(slash + 2),
        b'U' => consume_fixed_hex(bytes, slash + 2, 8).unwrap_or(slash + 2),
        b'x' => consume_fixed_hex(bytes, slash + 2, 2).unwrap_or(slash + 2),
        b'0'..=b'7' => {
            let mut j = slash + 2;
            while j < bytes.len() && j < slash + 4 && matches!(bytes[j], b'0'..=b'7') {
                j += 1;
            }
            j
        }
        b if b < 0x80 => slash + 2,
        _ => slash + 1 + line[slash + 1..].chars().next().map_or(1, char::len_utf8),
    }
}

#[inline]
fn consume_fixed_hex(bytes: &[u8], start: usize, count: usize) -> Option<usize> {
    let end = start.checked_add(count)?;
    bytes.get(start..end)?.iter().all(u8::is_ascii_hexdigit).then_some(end)
}

#[inline]
pub(super) fn char_literal_end_at(line: &str, at: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if bytes.get(at) != Some(&b'\'') {
        return None;
    }
    let inner_end = match *bytes.get(at + 1)? {
        b'\'' => return None,
        b'\\' => scan_escape(line, at + 1),
        b if b < 0x80 => at + 2,
        _ => at + 1 + line[at + 1..].chars().next().map_or(1, char::len_utf8),
    };
    (bytes.get(inner_end) == Some(&b'\'')).then_some(inner_end + 1)
}

#[inline]
pub(super) fn is_word_char_before(line: &str, idx: usize) -> bool {
    if idx == 0 {
        return false;
    }
    let prev = line.as_bytes()[idx - 1];
    if prev < 0x80 {
        is_ascii_ident_continue(prev)
    } else {
        line[..idx].chars().next_back().is_some_and(rune_unicode::is_xid_continue)
    }
}

#[inline]
fn is_word_char_at(line: &str, idx: usize) -> bool {
    let bytes = line.as_bytes();
    let Some(&b) = bytes.get(idx) else {
        return false;
    };
    if b < 0x80 {
        is_ascii_ident_continue(b)
    } else {
        line[idx..].chars().next().is_some_and(rune_unicode::is_xid_continue)
    }
}

const NO_BLOCKER: u32 = u32::MAX;

#[inline]
fn ident_start_end_at(line: &str, idx: usize) -> Option<usize> {
    let &b = line.as_bytes().get(idx)?;
    if b < 0x80 {
        is_ascii_ident_start(b).then_some(idx + 1)
    } else {
        let ch = line[idx..].chars().next()?;
        rune_unicode::is_xid_start(ch).then_some(idx + ch.len_utf8())
    }
}

#[inline]
fn char_literal_tail_start(line: &str, at: usize) -> Option<usize> {
    let lit_end = char_literal_end_at(line, at)?;
    let bytes = line.as_bytes();
    if is_word_char_before(line, at) {
        let standalone_b = bytes[at - 1] == b'b' && !is_word_char_before(line, at - 1);
        if !standalone_b {
            return None;
        }
    }
    if is_word_char_at(line, lit_end) || matches!(bytes.get(lit_end), Some(&b'\'' | &b'\\')) {
        return None;
    }
    Some(lit_end)
}

#[inline]
fn pack_blocker(blocker: Option<usize>) -> u32 {
    blocker.map_or(NO_BLOCKER, |idx| idx as u32)
}

fn scan_ident_step(line: &str, mut j: usize, max_scan: Option<usize>, probed: &mut usize) -> (usize, bool) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let start = j;
    while j < len {
        if let Some(limit) = max_scan && j > start && j - start >= limit && j < NO_BLOCKER as usize {
            *probed = probed.saturating_add(j - start);
            return (j, false);
        }
        #[cfg(test)]
        super::record_scan_ops(1);
        let b = bytes[j];
        if is_ascii_ident_continue(b) {
            j += 1;
        } else if b >= 0x80 {
            let ch = line[j..].chars().next().unwrap_or('\0');
            if rune_unicode::is_xid_continue(ch) {
                j += ch.len_utf8();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    *probed = probed.saturating_add(j - start);
    (j, true)
}

fn scan_close_step(
    line: &str,
    mut j: usize,
    last_blocker: &mut Option<usize>,
    max_scan: Option<usize>,
    probed: &mut usize,
) -> Result<Option<usize>, usize> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let start = j;
    while j < len {
        if let Some(limit) = max_scan && j > start && j - start >= limit && j < NO_BLOCKER as usize {
            *probed = probed.saturating_add(j - start);
            return Err(j);
        }
        #[cfg(test)]
        super::record_scan_ops(1);
        let b = bytes[j];
        if b == b'\\' {
            j = scan_escape(line, j);
            continue;
        }
        if b == b'\'' {
            *probed = probed.saturating_add(j - start);
            return Ok(Some(j));
        }
        let preceded_by_ws = j > 0 && bytes[j - 1].is_ascii_whitespace();
        let is_blocker = match b {
            b'"' | b'`' | b'{' | b'}' | b';' => true,
            b'/' => {
                bytes.get(j + 1) == Some(&b'*') || (preceded_by_ws && bytes.get(j + 1) == Some(&b'/'))
            }
            b'-' => preceded_by_ws && bytes.get(j + 1) == Some(&b'-'),
            b'#' => preceded_by_ws,
            _ => false,
        };
        if is_blocker {
            *last_blocker = Some(j);
        }
        j += 1;
    }
    *probed = probed.saturating_add(j - start);
    Ok(None)
}

fn scan_char_tail_step(
    line: &str,
    mut j: usize,
    mut mode: CharTailMode,
    max_scan: Option<usize>,
    probed: &mut usize,
) -> Result<bool, (usize, CharTailMode)> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let start = j;
    while j < len {
        if let Some(limit) = max_scan && j > start && j - start >= limit && j < NO_BLOCKER as usize {
            *probed = probed.saturating_add(j - start);
            return Err((j, mode));
        }
        #[cfg(test)]
        super::record_scan_ops(1);
        match mode {
            CharTailMode::Normal => match bytes[j] {
                b'/' if matches!(bytes.get(j + 1), Some(&b'/' | &b'*')) => {
                    *probed = probed.saturating_add(j - start);
                    return Ok(true);
                }
                b'"' => {
                    mode = CharTailMode::DoubleQuote;
                    j += 1;
                }
                b'\\' => j = scan_escape(line, j),
                b'\'' => {
                    if ident_start_end_at(line, j + 1).is_some() {
                        *probed = probed.saturating_add(j - start);
                        return Ok(true);
                    }
                    mode = CharTailMode::FindQuote;
                    j += 1;
                }
                _ => j += 1,
            },
            CharTailMode::DoubleQuote => match bytes[j] {
                b'\\' => j = scan_escape(line, j),
                b'"' => {
                    mode = CharTailMode::Normal;
                    j += 1;
                }
                _ => j += 1,
            },
            CharTailMode::FindQuote => match bytes[j] {
                b'\\' => j = scan_escape(line, j),
                b'\'' => {
                    *probed = probed.saturating_add(j - start);
                    return Ok(true);
                }
                _ => j += 1,
            },
        }
    }
    *probed = probed.saturating_add(j - start);
    Ok(!matches!(mode, CharTailMode::FindQuote))
}

struct ProbeCtx<'a, 'b, 'c, 'd, 'e> {
    line: &'a str,
    open: usize,
    ctx: &'b mut LexCtx,
    max_probe: Option<usize>,
    entry_probed: usize,
    probed: &'c mut usize,
    out: &'d mut Option<&'e mut Vec<AutoRun>>,
}

impl ProbeCtx<'_, '_, '_, '_, '_> {
    #[inline]
    fn rem(&self) -> Option<usize> {
        self.max_probe.map(|m| m.saturating_sub(*self.probed))
    }

    #[inline]
    fn exhausted(&self) -> bool {
        self.max_probe.is_some_and(|m| *self.probed >= m) && *self.probed > self.entry_probed
    }

    #[inline]
    fn fits(&self, bytes: usize) -> bool {
        self.rem().is_none_or(|rem| bytes <= rem)
    }

    fn emit_or_start_label(&mut self, ident_end: usize) -> (usize, ScanState) {
        let open = self.open;
        if self.fits(ident_end - open) || ident_end - open <= 1 {
            push_run(self.out, open, ident_end, TOK_LABEL);
            return (ident_end, ScanState::Line(LineState::Normal));
        }
        if let Ok(end) = u32::try_from(ident_end) {
            push_run(self.out, open, open + 1, TOK_LABEL);
            (open + 1, ScanState::SingleLineLabel { end })
        } else {
            push_run(self.out, open, ident_end, TOK_LABEL);
            (ident_end, ScanState::Line(LineState::Normal))
        }
    }

    fn start_string(&mut self, close: usize) -> (usize, ScanState) {
        let open = self.open;
        if let Ok(close_u32) = u32::try_from(close) {
            push_run(self.out, open, open + 1, TOK_STRING);
            (open + 1, ScanState::SingleLineSingleQuote { close: close_u32 })
        } else {
            scan_single_quote(self.line, open, open + 1, close, open, None, self.out)
        }
    }

    fn decide_ident_close(
        &mut self,
        ident_end: usize,
        close: usize,
        opens_char: bool,
        last_blocker: Option<usize>,
    ) -> (usize, ScanState) {
        let next_is_ident = ident_start_end_at(self.line, close + 1).is_some();
        let has_blocker = last_blocker.is_some_and(|idx| idx >= ident_end);
        if !next_is_ident && !opens_char && !has_blocker {
            return self.start_string(close);
        }
        self.emit_or_start_label(ident_end)
    }

    fn cache_and_decide(
        &mut self,
        ident_end: usize,
        close: usize,
        opens_char: bool,
        last_blocker: Option<usize>,
    ) -> (usize, ScanState) {
        if close < NO_BLOCKER as usize {
            self.ctx.sq_next_close = close as u32;
            self.ctx.sq_close_opens_char = opens_char;
            self.ctx.sq_last_blocker = pack_blocker(last_blocker);
            self.ctx.sq_blocker_checked = true;
        } else {
            self.ctx.sq_blocker_checked = false;
            self.ctx.sq_last_blocker = NO_BLOCKER;
        }
        self.decide_ident_close(ident_end, close, opens_char, last_blocker)
    }

    fn step_char_tail(
        &mut self,
        ident_end: usize,
        close: usize,
        last_blocker: Option<usize>,
        probe: usize,
        mode: CharTailMode,
    ) -> (usize, ScanState) {
        let rem = self.rem();
        match scan_char_tail_step(self.line, probe, mode, rem, self.probed) {
            Ok(opens_char) => self.cache_and_decide(ident_end, close, opens_char, last_blocker),
            Err((next_probe, next_mode)) => {
                let state = SingleQuoteProbe::CharTail {
                    ident_end: ident_end as u32,
                    close: close as u32,
                    last_blocker: pack_blocker(last_blocker),
                    probe: next_probe as u32,
                    mode: next_mode,
                };
                (self.open, ScanState::SingleLineSingleQuoteProbe(state))
            }
        }
    }

    fn step_close(
        &mut self,
        ident_end: usize,
        probe: usize,
        mut last_blocker: Option<usize>,
    ) -> (usize, ScanState) {
        let rem = self.rem();
        let close = match scan_close_step(self.line, probe, &mut last_blocker, rem, self.probed) {
            Ok(Some(close)) => close,
            Ok(None) => {
                self.ctx.no_sq_close = true;
                return if ident_end > self.open + 1 {
                    self.emit_or_start_label(ident_end)
                } else {
                    (self.open + 1, ScanState::Line(LineState::Normal))
                };
            }
            Err(next_probe) => {
                let state = SingleQuoteProbe::Close {
                    ident_end: ident_end as u32,
                    probe: next_probe as u32,
                    last_blocker: pack_blocker(last_blocker),
                };
                return (self.open, ScanState::SingleLineSingleQuoteProbe(state));
            }
        };
        if ident_end <= self.open + 1 {
            return self.start_string(close);
        }
        let lit_end = if ident_start_end_at(self.line, close + 1).is_some() {
            None
        } else {
            char_literal_tail_start(self.line, close)
        };
        let Some(lit_end) = lit_end else {
            return self.cache_and_decide(ident_end, close, false, last_blocker);
        };
        if self.exhausted() && lit_end < NO_BLOCKER as usize {
            let state = SingleQuoteProbe::CharTail {
                ident_end: ident_end as u32,
                close: close as u32,
                last_blocker: pack_blocker(last_blocker),
                probe: lit_end as u32,
                mode: CharTailMode::Normal,
            };
            return (self.open, ScanState::SingleLineSingleQuoteProbe(state));
        }
        self.step_char_tail(ident_end, close, last_blocker, lit_end, CharTailMode::Normal)
    }

    fn finish_ident(&mut self, ident_end: usize) -> (usize, ScanState) {
        let bytes = self.line.as_bytes();
        let open = self.open;
        if ident_end > open + 1 {
            if bytes.get(ident_end) == Some(&b'\'') {
                if self.fits(ident_end + 1 - open) {
                    push_run(self.out, open, ident_end + 1, TOK_STRING);
                    return (ident_end + 1, ScanState::Line(LineState::Normal));
                }
                return self.start_string(ident_end);
            }
            let is_label_colon = bytes.get(ident_end) == Some(&b':')
                && bytes.get(ident_end + 1) != Some(&b':')
                && !bytes[ident_end..].starts_with(b"://");
            let lifetime_prefix =
                self.ctx.in_lifetime_params || matches!(self.ctx.prev_non_ws, b'&' | b'<');
            if is_label_colon || lifetime_prefix {
                if self.ctx.prev_non_ws == b'<' {
                    self.ctx.in_lifetime_params = true;
                }
                return self.emit_or_start_label(ident_end);
            }
            if self.ctx.no_sq_close {
                return self.emit_or_start_label(ident_end);
            }
            let cached = self.ctx.sq_next_close as usize;
            if cached > open && self.ctx.sq_blocker_checked {
                let opens_char = self.ctx.sq_close_opens_char;
                let blocker = (self.ctx.sq_last_blocker != NO_BLOCKER)
                    .then_some(self.ctx.sq_last_blocker as usize);
                return self.decide_ident_close(ident_end, cached, opens_char, blocker);
            }
        } else if self.ctx.no_sq_close {
            return (open + 1, ScanState::Line(LineState::Normal));
        } else {
            let cached = self.ctx.sq_next_close as usize;
            if cached > open {
                return self.start_string(cached);
            }
        }
        if self.exhausted() && ident_end < NO_BLOCKER as usize {
            let pos = ident_end as u32;
            let state = SingleQuoteProbe::Close { ident_end: pos, probe: pos, last_blocker: NO_BLOCKER };
            return (open, ScanState::SingleLineSingleQuoteProbe(state));
        }
        self.step_close(ident_end, ident_end, None)
    }

    fn step_ident(&mut self, start: usize) -> (usize, ScanState) {
        let rem = self.rem();
        let (ident_end, done) = scan_ident_step(self.line, start, rem, self.probed);
        if !done {
            return (
                self.open,
                ScanState::SingleLineSingleQuoteProbe(SingleQuoteProbe::Ident {
                    probe: ident_end as u32,
                }),
            );
        }
        self.finish_ident(ident_end)
    }
}

pub(super) fn scan_single_quote_or_lifetime(
    line: &str,
    i: usize,
    ctx: &mut LexCtx,
    max_probe: Option<usize>,
    probed: &mut usize,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    if bytes.get(i + 1) == Some(&b'\'') {
        push_run(out, i, i + 2, TOK_STRING);
        return (i + 2, ScanState::Line(LineState::Normal));
    }
    if bytes.get(i + 1) == Some(&b'\\') {
        let esc_end = scan_escape(line, i + 1);
        if bytes.get(esc_end) == Some(&b'\'') {
            push_run(out, i, i + 1, TOK_STRING);
            push_run(out, i + 1, esc_end, TOK_STRING_ESCAPE);
            push_run(out, esc_end, esc_end + 1, TOK_STRING);
            return (esc_end + 1, ScanState::Line(LineState::Normal));
        }
    }
    if let Some(ch) = line[i + 1..].chars().next() && ch != '\\' && ch != '\'' {
        let after_ch = i + 1 + ch.len_utf8();
        if bytes.get(after_ch) == Some(&b'\'') {
            push_run(out, i, after_ch + 1, TOK_STRING);
            return (after_ch + 1, ScanState::Line(LineState::Normal));
        }
    }
    let entry_probed = *probed;
    let mut state = ProbeCtx { line, open: i, ctx, max_probe, entry_probed, probed, out };
    match ident_start_end_at(line, i + 1) {
        Some(first_end) => state.step_ident(first_end),
        None => state.finish_ident(i + 1),
    }
}

pub(super) fn resume_single_quote_probe(
    line: &str,
    open: usize,
    probe: SingleQuoteProbe,
    ctx: &mut LexCtx,
    max_probe: Option<usize>,
    probed: &mut usize,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let len = line.len();
    let min_after = (open + 1).min(len);
    let entry_probed = *probed;
    let mut state = ProbeCtx { line, open, ctx, max_probe, entry_probed, probed, out };
    match probe {
        SingleQuoteProbe::Ident { probe } => {
            let start = floor_or_ceil_char_boundary(line, (probe as usize).clamp(min_after, len));
            state.step_ident(start)
        }
        SingleQuoteProbe::Close { ident_end, probe, last_blocker } => {
            let ident_end = (ident_end as usize).clamp(min_after, len);
            let pos = (probe as usize).clamp(ident_end, len);
            let blocker =
                (last_blocker != NO_BLOCKER).then_some(last_blocker as usize).filter(|&idx| idx < pos);
            state.step_close(ident_end, pos, blocker)
        }
        SingleQuoteProbe::CharTail { ident_end, close, last_blocker, probe, mode } => {
            let ident_end = (ident_end as usize).clamp(min_after, len);
            let close = (close as usize).min(len);
            if line.as_bytes().get(close) != Some(&b'\'') || close <= ident_end {
                return state.emit_or_start_label(ident_end);
            }
            let pos = (probe as usize).clamp(close + 1, len);
            let blocker = (last_blocker != NO_BLOCKER)
                .then_some(last_blocker as usize)
                .filter(|&idx| idx < close);
            state.step_char_tail(ident_end, close, blocker, pos, mode)
        }
    }
}

pub(super) fn try_prefixed_literal(
    line: &str,
    i: usize,
    ctx: &mut LexCtx,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> Option<(usize, ScanState)> {
    let bytes = line.as_bytes();
    let prefix_len = match (bytes[i], bytes.get(i + 1)) {
        (b'b' | b'c' | b'f', Some(&b'r')) | (b'r', Some(&(b'b' | b'f'))) => 2,
        (b'r' | b'b' | b'c' | b'f', _) => 1,
        _ => return None,
    };
    let p_end = i + prefix_len;
    let has_r = bytes[i] == b'r' || bytes.get(i + 1) == Some(&b'r');

    if has_r && bytes.get(p_end) == Some(&b'#') {
        let mut hashes = 0usize;
        while hashes <= u8::MAX as usize && bytes.get(p_end + hashes) == Some(&b'#') {
            hashes += 1;
        }
        if hashes <= u8::MAX as usize && bytes.get(p_end + hashes) == Some(&b'"') {
            let open_end = p_end + hashes + 1;
            push_run(out, i, open_end, TOK_STRING);
            return Some((
                open_end,
                ScanState::Line(LineState::RawDoubleQuote { hashes: hashes as u8 }),
            ));
        }
        return None;
    }

    match bytes.get(p_end) {
        Some(&b'"') => {
            if bytes[p_end..].starts_with(b"\"\"\"") {
                push_run(out, i, p_end + 3, TOK_STRING);
                Some((p_end + 3, ScanState::Line(LineState::TripleDoubleQuote)))
            } else if has_r {
                push_run(out, i, p_end + 1, TOK_STRING);
                Some((p_end + 1, ScanState::Line(LineState::RawDoubleQuote { hashes: 0 })))
            } else {
                push_run(out, i, p_end + 1, TOK_STRING);
                Some((p_end + 1, ScanState::SingleLineDoubleQuote))
            }
        }
        Some(&b'\'')
            if prefix_len == 1 && bytes[i] == b'b' && char_literal_end_at(line, p_end).is_some() =>
        {
            push_run(out, i, p_end, TOK_STRING);
            let mut probed = 0usize;
            Some(scan_single_quote_or_lifetime(line, p_end, ctx, None, &mut probed, out))
        }
        _ => None,
    }
}