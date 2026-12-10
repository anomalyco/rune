//! Toast XML, protocol links, and their percent-encoded activation arguments.

use std::fmt::Write as _;

use super::{ID, SCHEME, activator};
use crate::windows_format::XmlEscaped;
use crate::{Click, Notification};

/// The host of a notification link.
const HOST: &str = "notification";

/// Appends the scheme's link for `n` (`<scheme>://<HOST>/<id>?<user info>`) to `out`.
fn write_link(out: &mut String, scheme: &str, n: &Notification) {
    out.push_str(scheme);
    out.push_str("://");
    out.push_str(HOST);
    out.push('/');
    push_percent(out, &n.id);
    out.push('?');
    encode_into(out, &n.info, &[]);
}

pub(crate) fn click_from_url(url: &str) -> Option<Click> {
    let scheme = SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let (head, rest) = url.trim().split_once("://")?;
    let rest = rest.strip_prefix(HOST)?.strip_prefix('/')?;
    if !head.eq_ignore_ascii_case(&scheme) {
        return None;
    }
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    Some(Click { id: unpercent(id.trim_end_matches('/')), info: decode(query) })
}

/// The toast's XML: a generic toast with the title and body, its buttons and text boxes, and no
/// sound. Its launch arguments are the user info, or with an activation scheme the link a click
/// opens. A button's arguments are the user info with its action and the notification's id;
/// it's a background activation when the install registered the app's activator (it reaches
/// `serve`, or starts the app for `wait`), else a foreground one the toast's own event takes in
/// the running app, which doesn't bring itself forward for it.
pub(crate) fn xml(n: &Notification, scheme: Option<&str>) -> String {
    let mut out = String::with_capacity(192 + n.title.len() + n.body.len() + n.actions.len() * 128);
    let mut scratch = String::new();
    out.push_str("<toast ");
    match scheme {
        Some(scheme) => {
            write_link(&mut scratch, scheme, n);
            write!(out, "activationType=\"protocol\" launch=\"{}\"", XmlEscaped(&scratch)).ok();
        }
        None => {
            encode_into(&mut scratch, &n.info, &[]);
            write!(out, "launch=\"{}\"", XmlEscaped(&scratch)).ok();
        }
    }
    write!(out, "><visual><binding template=\"ToastGeneric\"><text>{}</text>", XmlEscaped(&n.title)).ok();
    if !n.body.is_empty() {
        write!(out, "<text>{}</text>", XmlEscaped(&n.body)).ok();
    }
    out.push_str("</binding></visual>");
    if !n.actions.is_empty() {
        let activation = if activator().is_some() { "background" } else { "foreground" };
        out.push_str("<actions>");
        // Inputs come before buttons in the schema.
        for a in n.actions.iter().take(5) {
            if let crate::Action::Reply { id, placeholder, .. } = a {
                write!(
                    out,
                    "<input id=\"{}\" type=\"text\" placeHolderContent=\"{}\"/>",
                    XmlEscaped(id),
                    XmlEscaped(placeholder),
                )
                .ok();
            }
        }
        for a in n.actions.iter().take(5) {
            match a {
                crate::Action::Button { id, label } => {
                    scratch.clear();
                    encode_into(&mut scratch, &n.info, &[(crate::ACTION, id.as_str()), (ID, n.id.as_str())]);
                    write!(
                        out,
                        "<action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\"/>",
                        XmlEscaped(label),
                        XmlEscaped(&scratch),
                    )
                    .ok();
                }
                crate::Action::Reply { id, label, .. } => {
                    scratch.clear();
                    encode_into(&mut scratch, &n.info, &[(crate::ACTION, id.as_str()), (ID, n.id.as_str())]);
                    write!(
                        out,
                        "<action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\" hint-inputId=\"{}\"/>",
                        XmlEscaped(label),
                        XmlEscaped(&scratch),
                        XmlEscaped(id),
                    )
                    .ok();
                }
            }
        }
        out.push_str("</actions>");
    }
    if !n.sound {
        out.push_str("<audio silent=\"true\"/>");
    }
    out.push_str("</toast>");
    out
}

/// Appends user info as `key=value&key=value`, each part percent-encoded.
fn encode_into(out: &mut String, info: &[(String, String)], extra: &[(&str, &str)]) {
    let mut first = true;
    for (k, v) in info
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(extra.iter().copied())
    {
        if !first {
            out.push('&');
        }
        first = false;
        push_percent(out, k);
        out.push('=');
        push_percent(out, v);
    }
}

pub(crate) fn decode(args: &str) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = args
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unpercent(k), unpercent(v))
        })
        .collect();
    pairs.sort_unstable();
    pairs
}

fn push_percent(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
}

fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len()).then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
