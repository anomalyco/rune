//! Pure-Rust SSIP (`speech-dispatcher`) wire protocol codec, async event parser,
//! SMTP dot-stuffing, and SSML `<mark>` word-checkpoint injector.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::net::Ipv6Addr;
use std::ops::Range;

use crate::model::{SpeechVoice, SpeechVoiceQuality};
use crate::utf16::next_word_range;

/// Hard cap on `<mark>` elements injected per utterance so huge documents stay fast.
pub(crate) const MAX_SSML_MARKS: usize = 4_096;

/// Default TCP port used by `speech-dispatcher`'s `inet_socket:` transport.
const DEFAULT_SSIP_PORT: u16 = 6560;

/// Parsed synchronous SSIP command reply (codes `100..=599`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SsipReply {
    pub(crate) code: u16,
    pub(crate) lines: Vec<String>,
    pub(crate) message: String,
}

impl SsipReply {
    pub(crate) fn is_ok(&self) -> bool {
        (200..300).contains(&self.code)
    }
}

/// Parsed asynchronous SSIP notification event (`700..=705`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SsipEvent {
    /// `700 INDEX MARK` (`msg_id`, `mark_name`).
    IndexMark { msg_id: u64, mark: String },
    /// `701 BEGIN`.
    Begin { msg_id: u64 },
    /// `702 END`.
    End { msg_id: u64 },
    /// `703 CANCEL`.
    Cancel { msg_id: u64 },
    /// `704 PAUSE`.
    Pause { msg_id: u64 },
    /// `705 RESUME`.
    Resume { msg_id: u64 },
}

/// Either an async SSIP event or a synchronous command reply yielded by [`SsipParser`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SsipMessage {
    Reply(SsipReply),
    Event(SsipEvent),
}

/// Incremental line-oriented SSIP response/event parser.
#[derive(Default, Debug)]
pub(crate) struct SsipParser {
    pending_code: Option<u16>,
    pending_lines: Vec<String>,
}

impl SsipParser {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feeds one CRLF-trimmed line from the SSIP stream and returns a complete message once
    /// the terminating `NNN <message>` line arrives.
    pub(crate) fn feed_line(&mut self, raw_line: &str) -> Option<SsipMessage> {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let bytes = line.as_bytes();
        if bytes.len() < 4
            || !bytes[0..3].iter().all(u8::is_ascii_digit)
            || !matches!(bytes[3], b'-' | b' ')
        {
            return None;
        }
        let (head, payload) = line.split_at_checked(4)?;
        let code: u16 = head.get(..3)?.parse().ok()?;
        let sep = bytes[3];
        match sep {
            b'-' => {
                if self.pending_code != Some(code) {
                    self.pending_code = Some(code);
                    self.pending_lines.clear();
                }
                self.pending_lines.push(payload.to_owned());
                None
            }
            b' ' => {
                let lines = if self.pending_code == Some(code) {
                    std::mem::take(&mut self.pending_lines)
                } else {
                    self.pending_lines.clear();
                    Vec::new()
                };
                self.pending_code = None;
                Some(classify_block(code, lines, payload.to_owned()))
            }
            _ => None,
        }
    }
}

fn classify_block(code: u16, lines: Vec<String>, message: String) -> SsipMessage {
    if (700..=705).contains(&code) {
        let msg_id = lines.first().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
        let ev = match code {
            700 => SsipEvent::IndexMark {
                msg_id,
                mark: lines.get(2).cloned().unwrap_or_default(),
            },
            701 => SsipEvent::Begin { msg_id },
            702 => SsipEvent::End { msg_id },
            703 => SsipEvent::Cancel { msg_id },
            704 => SsipEvent::Pause { msg_id },
            _ => SsipEvent::Resume { msg_id },
        };
        return SsipMessage::Event(ev);
    }
    SsipMessage::Reply(SsipReply { code, lines, message })
}

/// Builds an XML-escaped SSML `<speak>...</speak>` document with `<mark name="w{start}_{end}"/>`
/// word checkpoints (capped at [`MAX_SSML_MARKS`]) for UTF-8 byte ranges in `text`.
pub(crate) fn build_ssml_with_marks(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    out.push_str("<speak>");
    let mut cursor = 0usize;
    let mut marks = 0usize;

    while marks < MAX_SSML_MARKS {
        let Some(word) = next_word_range(text, cursor) else {
            break;
        };
        if word.start > cursor {
            push_xml_escaped(&mut out, &text[cursor..word.start]);
        }
        out.push_str("<mark name=\"w");
        out.push_str(&word.start.to_string());
        out.push('_');
        out.push_str(&word.end.to_string());
        out.push_str("\"/>");
        push_xml_escaped(&mut out, &text[word.clone()]);
        cursor = word.end;
        marks += 1;
    }

    if cursor < text.len() {
        push_xml_escaped(&mut out, &text[cursor..]);
    }
    out.push_str("</speak>");
    out
}

/// Parses a word checkpoint mark name (`"w{start}_{end}"`) back into a UTF-8 byte range.
pub(crate) fn parse_word_mark(mark: &str) -> Option<Range<usize>> {
    let body = mark.strip_prefix('w')?;
    let (start_s, end_s) = body.split_once('_')?;
    let start: usize = start_s.parse().ok()?;
    let end: usize = end_s.parse().ok()?;
    (start <= end).then_some(start..end)
}

/// Applies SMTP dot-stuffing to `payload` and appends the SSIP data terminator (`\r\n.\r\n`).
pub(crate) fn dot_stuff_payload(payload: &str) -> String {
    let mut out = String::with_capacity(payload.len() + 16);
    for line in payload.split('\n') {
        let clean = line.strip_suffix('\r').unwrap_or(line);
        if clean.starts_with('.') {
            out.push('.');
        }
        out.push_str(clean);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out
}

/// Parses `249-Name\tLang\tVariant` voice lines from `LIST SYNTHESIS_VOICES`.
pub(crate) fn parse_voice_list(lines: &[String]) -> Vec<SpeechVoice> {
    let mut voices = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        let mut parts = line.split('\t');
        let name = parts.next().unwrap_or("").trim();
        let lang_raw = parts.next().unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let language = normalize_lang_tag(lang_raw);
        voices.push(
            SpeechVoice::new(name, name, language)
                .quality(SpeechVoiceQuality::Standard)
                .is_default(idx == 0)
                .local_service(true),
        );
    }
    voices
}

/// Maps speaking rate (`0.1..=4.0`, `1.0 -> 0`) into SSIP `-100..=+100`.
pub(crate) fn map_rate(rate: f32) -> i32 {
    (50.0 * rate.log2()).round().clamp(-100.0, 100.0) as i32
}

/// Maps pitch (`0.5..=2.0`, `1.0 -> 0`) into SSIP `-100..=+100`.
pub(crate) fn map_pitch(pitch: f32) -> i32 {
    (100.0 * pitch.log2()).round().clamp(-100.0, 100.0) as i32
}

/// Maps volume (`0.0..=1.0`, `1.0 -> +100`, `0.0 -> -100`) into SSIP `-100..=+100`.
pub(crate) fn map_volume(volume: f32) -> i32 {
    (volume * 200.0 - 100.0).round().clamp(-100.0, 100.0) as i32
}

/// Strips CR/LF/NUL control characters before interpolating values into single-line SSIP commands.
pub(crate) fn sanitize_command_arg(value: &str) -> String {
    value
        .chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect()
}

/// Parsed `SPEECHD_ADDRESS` endpoint target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SsipEndpoint {
    Unix(String),
    Tcp { host: String, port: u16 },
}

/// Resolves the SSIP endpoint from `SPEECHD_ADDRESS`, `XDG_RUNTIME_DIR`, or `HOME`.
pub(crate) fn resolve_endpoint(
    speechd_address: Option<&str>,
    xdg_runtime_dir: Option<&str>,
    home: Option<&str>,
) -> Option<SsipEndpoint> {
    if let Some(addr) = speechd_address.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(path) = addr.strip_prefix("unix_socket:") {
            let p = path.trim();
            if !p.is_empty() {
                return Some(SsipEndpoint::Unix(p.to_owned()));
            }
        } else if let Some(rest) = addr.strip_prefix("inet_socket:") {
            let r = rest.trim();
            if !r.is_empty() {
                return parse_inet_socket(r);
            }
        } else {
            return Some(SsipEndpoint::Unix(addr.to_owned()));
        }
    }
    if let Some(xdg) = xdg_runtime_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(SsipEndpoint::Unix(format!(
            "{}/speech-dispatcher/speechd.sock",
            xdg.trim_end_matches('/')
        )));
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(SsipEndpoint::Unix(format!(
            "{}/.speech-dispatcher/speechd.sock",
            h.trim_end_matches('/')
        )));
    }
    None
}

fn is_valid_ipv6_host(host: &str) -> bool {
    match host.split_once('%') {
        Some((ip, zone)) => !zone.is_empty() && ip.parse::<Ipv6Addr>().is_ok(),
        None => host.parse::<Ipv6Addr>().is_ok(),
    }
}

fn parse_inet_socket(raw: &str) -> Option<SsipEndpoint> {
    if let Some(after_open) = raw.strip_prefix('[') {
        let (host, rest) = after_open.split_once(']')?;
        if !is_valid_ipv6_host(host) {
            return None;
        }
        let port = if rest.is_empty() {
            DEFAULT_SSIP_PORT
        } else {
            rest.strip_prefix(':')?.parse::<u16>().ok()?
        };
        return Some(SsipEndpoint::Tcp { host: host.to_owned(), port });
    }
    if raw.contains(['[', ']']) {
        return None;
    }
    if let Some((host, port_s)) = raw.rsplit_once(':') {
        // Multiple colons without brackets => unbracketed IPv6 literal with default port.
        if host.contains(':') {
            if !is_valid_ipv6_host(raw) {
                return None;
            }
            return Some(SsipEndpoint::Tcp { host: raw.to_owned(), port: DEFAULT_SSIP_PORT });
        }
        if host.is_empty() {
            return None;
        }
        let port = port_s.parse::<u16>().ok()?;
        return Some(SsipEndpoint::Tcp { host: host.to_owned(), port });
    }
    Some(SsipEndpoint::Tcp { host: raw.to_owned(), port: DEFAULT_SSIP_PORT })
}

fn push_xml_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
}

fn normalize_lang_tag(raw: &str) -> String {
    if raw.eq_ignore_ascii_case("none") {
        return String::new();
    }
    raw.replace('_', "-")
}