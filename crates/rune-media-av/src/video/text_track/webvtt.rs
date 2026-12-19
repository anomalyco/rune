//! Pure-Rust, zero-dependency WebVTT parser and binary-searched cue interval table.
//!
//! Handles optional UTF-8 BOM, the `WEBVTT` signature and header metadata, `NOTE`/`STYLE`/`REGION`
//! blocks, `MM:SS.mmm` and `HH:MM:SS.mmm` timestamps (with optional cue identifiers and settings),
//! multi-line payloads, single-pass inline tag stripping (`<v ...>`, `<i>`, `<b>`, `<c>`, and
//! other cue span/timestamp tags), and HTML entity decoding (`&amp;`, `&lt;`, `&gt;`, `&nbsp;`,
//! `&quot;`, `&apos;`, `&lrm;`, `&rlm;`, and numeric character references). Malformed cues are
//! skipped without panicking.

use super::{MAX_WEBVTT_BYTES, has_webvtt_header};

/// Maximum accepted number of valid cues in a single WebVTT track.
pub(super) const MAX_WEBVTT_CUES: usize = 65_536;

/// Reason a WebVTT payload could not be parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WebVttError {
    InputTooLarge,
    MissingHeader,
    TooManyCues,
}

/// A single parsed WebVTT cue over the half-open interval `[start, end)` in seconds.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct WebVttCue {
    pub(super) start: f64,
    pub(super) end: f64,
    prefix_max_end: f64,
    order: u32,
    pub(super) text: Box<str>,
}

/// Sorted cue interval table augmented with prefix maximum end times for fast overlap queries and
/// a deduplicated boundary table for scheduling the next cue transition.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct CueTable {
    cues: Vec<WebVttCue>,
    boundaries: Vec<f64>,
}

/// Normalizes a playback timestamp to a finite, non-negative value (collapsing `-0.0` to `0.0`).
pub(in crate::video) fn sanitize_time(t: f64) -> f64 {
    if t.is_finite() && t > 0.0 { t } else { 0.0 }
}

impl CueTable {
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.cues.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.cues.is_empty()
    }

    #[cfg(test)]
    pub(super) fn cues(&self) -> &[WebVttCue] {
        &self.cues
    }

    /// Returns all cues active at `time` (`start <= time < end`), ordered by start time then
    /// source order.
    pub(super) fn active_at(&self, time: f64) -> Vec<String> {
        let t = sanitize_time(time);
        let upper = self.cues.partition_point(|c| c.start <= t);
        let mut indices = Vec::new();
        let mut i = upper;
        while i > 0 {
            i -= 1;
            let cue = &self.cues[i];
            if cue.prefix_max_end <= t {
                break;
            }
            if cue.end > t {
                indices.push(i);
            }
        }
        indices.reverse();
        indices.into_iter().map(|idx| self.cues[idx].text.to_string()).collect()
    }

    /// Returns the earliest cue boundary (`start` or `end`) strictly after `time`, or `None`
    /// once `time` is at or past every boundary.
    pub(super) fn next_boundary_after(&self, time: f64) -> Option<f64> {
        let t = sanitize_time(time);
        let idx = self.boundaries.partition_point(|&b| b <= t);
        self.boundaries.get(idx).copied()
    }
}

/// Parses `input` as WebVTT using the default byte and cue limits.
pub(super) fn parse_webvtt(input: &str) -> Result<CueTable, WebVttError> {
    parse_webvtt_with_limits(input, MAX_WEBVTT_BYTES, MAX_WEBVTT_CUES)
}

/// Parses `input` as WebVTT with explicit byte and cue caps.
pub(super) fn parse_webvtt_with_limits(
    input: &str,
    max_bytes: usize,
    max_cues: usize,
) -> Result<CueTable, WebVttError> {
    if input.len() > max_bytes {
        return Err(WebVttError::InputTooLarge);
    }
    if !has_webvtt_header(input) {
        return Err(WebVttError::MissingHeader);
    }

    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut lines = VttLines::new(body);
    let _header = lines.next();
    skip_until_blank(&mut lines);

    let mut cues: Vec<WebVttCue> = Vec::new();
    let mut pending: Option<&str> = None;
    let mut payload: Vec<&str> = Vec::new();

    while let Some(first) = pending.take().or_else(|| lines.next()) {
        if first.is_empty() {
            continue;
        }
        if is_keyword_block(first, "NOTE")
            || is_keyword_block(first, "STYLE")
            || is_keyword_block(first, "REGION")
        {
            skip_until_blank(&mut lines);
            continue;
        }

        let timing_line = if first.contains("-->") {
            first
        } else {
            match lines.next() {
                Some(line) if !line.is_empty() => line,
                _ => continue,
            }
        };

        let Some((start, end)) = parse_timing_line(timing_line) else {
            skip_until_blank(&mut lines);
            continue;
        };

        payload.clear();
        for line in lines.by_ref() {
            if line.is_empty() {
                break;
            }
            if line.contains("-->") {
                pending = Some(line);
                break;
            }
            payload.push(line);
        }

        let text = clean_cue_text(&payload);
        if text.is_empty() {
            continue;
        }
        if cues.len() >= max_cues {
            return Err(WebVttError::TooManyCues);
        }
        let order = u32::try_from(cues.len()).map_err(|_| WebVttError::TooManyCues)?;
        cues.push(WebVttCue { start, end, prefix_max_end: end, order, text: text.into_boxed_str() });
    }

    cues.sort_unstable_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.order.cmp(&b.order)));
    let mut max_end = 0.0_f64;
    let mut boundaries = Vec::with_capacity(cues.len().saturating_mul(2));
    for cue in &mut cues {
        if cue.end > max_end {
            max_end = cue.end;
        }
        cue.prefix_max_end = max_end;
        boundaries.push(cue.start);
        boundaries.push(cue.end);
    }
    boundaries.sort_unstable_by(f64::total_cmp);
    boundaries.dedup();
    Ok(CueTable { cues, boundaries })
}

struct VttLines<'a>(&'a str);

impl<'a> VttLines<'a> {
    fn new(input: &'a str) -> Self {
        Self(input)
    }
}

impl<'a> Iterator for VttLines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let bytes = self.0.as_bytes();
        if let Some(pos) = bytes.iter().position(|&b| b == b'\r' || b == b'\n') {
            let line = &self.0[..pos];
            let advance = if bytes[pos] == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
                pos + 2
            } else {
                pos + 1
            };
            self.0 = &self.0[advance..];
            Some(line)
        } else {
            let line = self.0;
            self.0 = "";
            Some(line)
        }
    }
}

fn skip_until_blank(lines: &mut VttLines<'_>) {
    for line in lines.by_ref() {
        if line.is_empty() {
            break;
        }
    }
}

fn is_keyword_block(line: &str, keyword: &str) -> bool {
    line.strip_prefix(keyword)
        .is_some_and(|rest| matches!(rest.as_bytes().first(), None | Some(b' ' | b'\t')))
}

fn parse_timing_line(line: &str) -> Option<(f64, f64)> {
    let (left, right) = line.split_once("-->")?;
    if right.contains("-->") {
        return None;
    }
    let start_tok = left.trim_matches([' ', '\t']);
    let right = right.trim_start_matches([' ', '\t']);
    let end_tok = right.split([' ', '\t']).next().unwrap_or("");
    let start = parse_timestamp(start_tok)?;
    let end = parse_timestamp(end_tok)?;
    (end > start).then_some((start, end))
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_timestamp(tok: &str) -> Option<f64> {
    let (hms, frac) = tok.split_once('.')?;
    if frac.len() != 3 {
        return None;
    }
    let ms = parse_ascii_u64(frac)?;
    let mut parts = hms.split(':');
    let first = parts.next()?;
    let second = parts.next()?;
    let (hours, minutes, seconds) = match parts.next() {
        None => {
            if first.len() != 2 || second.len() != 2 {
                return None;
            }
            (0u64, parse_ascii_u64(first)?, parse_ascii_u64(second)?)
        }
        Some(third) => {
            if parts.next().is_some() || first.len() < 2 || second.len() != 2 || third.len() != 2 {
                return None;
            }
            (parse_ascii_u64(first)?, parse_ascii_u64(second)?, parse_ascii_u64(third)?)
        }
    };
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    let total_ms = hours
        .checked_mul(3_600_000)?
        .checked_add(minutes.checked_mul(60_000)?)?
        .checked_add(seconds.checked_mul(1_000)?)?
        .checked_add(ms)?;
    let secs = total_ms as f64 / 1000.0;
    secs.is_finite().then_some(secs)
}

fn clean_cue_text(lines: &[&str]) -> String {
    let cap: usize = lines.iter().map(|l| l.len().saturating_add(1)).sum();
    let mut out = String::with_capacity(cap);
    let mut in_tag = false;
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 && !in_tag {
            out.push('\n');
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if in_tag {
                if bytes[i] == b'>' {
                    in_tag = false;
                }
                i += 1;
                continue;
            }
            match bytes[i] {
                b'<' => {
                    in_tag = true;
                    i += 1;
                }
                b'&' => {
                    if let Some((decoded, consumed)) = decode_entity(&line[i..]) {
                        out.push(decoded);
                        i += consumed;
                    } else {
                        out.push('&');
                        i += 1;
                    }
                }
                b'\0' => {
                    out.push('\u{FFFD}');
                    i += 1;
                }
                b if b < 0x80 => {
                    out.push(b as char);
                    i += 1;
                }
                _ => {
                    let ch = line[i..].chars().next().unwrap_or('\u{FFFD}');
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
    }
    out
}

fn decode_entity(s: &str) -> Option<(char, usize)> {
    let rest = s.strip_prefix('&')?;
    let limit = rest.len().min(16);
    let semi = rest.as_bytes()[..limit].iter().position(|&b| b == b';')?;
    let body = &rest[..semi];
    let ch = match body {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "nbsp" => '\u{00A0}',
        "quot" => '"',
        "apos" => '\'',
        "lrm" => '\u{200E}',
        "rlm" => '\u{200F}',
        _ => {
            let num = body.strip_prefix('#')?;
            let (digits, radix) = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                (hex, 16)
            } else {
                (num, 10)
            };
            if digits.is_empty() || !digits.bytes().all(|b| (b as char).is_digit(radix)) {
                return None;
            }
            let code = u32::from_str_radix(digits, radix).ok()?;
            char::from_u32(code).filter(|&c| c != '\0')?
        }
    };
    Some((ch, semi + 2))
}
