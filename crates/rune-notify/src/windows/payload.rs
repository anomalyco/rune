//! Toast XML, protocol links, and their percent-encoded activation arguments.

use super::{SCHEME, activator};
use crate::windows_format::{self, LINK_HOST};
use crate::{Click, Notification};

pub(crate) fn click_from_url(url: &str) -> Option<Click> {
    let scheme = SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let (head, rest) = url.trim().split_once("://")?;
    let rest = rest.strip_prefix(LINK_HOST)?.strip_prefix('/')?;
    if !head.eq_ignore_ascii_case(&scheme) {
        return None;
    }
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    Some(Click { id: unpercent(id.trim_end_matches('/')), info: decode(query) })
}

/// The toast's XML without per-notification image overrides.
#[cfg(test)]
pub(crate) fn xml(n: &Notification, scheme: Option<&str>) -> String {
    xml_with_images(n, scheme, None, None)
}

/// The toast's XML: a generic toast with the title, body, urgency scenario, optional avatar/hero
/// images, buttons/text boxes, and optional sound. Its launch arguments are the user info, or with
/// an activation scheme the link a click opens.
pub(crate) fn xml_with_images(
    n: &Notification,
    scheme: Option<&str>,
    avatar_uri: Option<&str>,
    image_uri: Option<&str>,
) -> String {
    windows_format::format_toast_xml_with_images(
        n,
        scheme,
        activator().is_some(),
        avatar_uri,
        image_uri,
    )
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

fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| {
                std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .flatten();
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
