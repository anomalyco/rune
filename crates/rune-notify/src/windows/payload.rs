//! Toast XML, protocol links, and their percent-encoded activation arguments.

use super::{SCHEME, activator};
use crate::windows_format;
use crate::{Click, Notification};

pub(crate) fn click_from_url(url: &str) -> Option<Click> {
    let scheme = SCHEME.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    windows_format::parse_protocol_click(url, Some(&scheme))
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
    windows_format::decode_args(args)
}
