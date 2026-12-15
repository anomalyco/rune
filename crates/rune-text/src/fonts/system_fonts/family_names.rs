//! Resolve CSS font-family lists and system slots against the registered families.

use crate::fonts::aliases::FamilyAliases;
use crate::{Collection, FontFamilyName};

/// Whether the CSS family list `list` names `ui-monospace`, which stands for `Family::SystemMono`'s
/// families, so the mono slot can be SF Mono, whose family name is hidden.
pub(crate) fn names_system_mono(list: &str) -> bool {
    FontFamilyName::parse_css_list(list).flatten().any(|f| f == FontFamilyName::Generic(crate::fonts::locale::GenericFamily::UiMonospace))
}

/// Whether a `Family::Named` CSS list (containing a comma) names unquoted `ui-monospace`.
pub(crate) fn named_list_uses_system_mono(list: &str) -> bool {
    const NEEDLE: &[u8] = b"ui-monospace";
    list.contains(',')
        && list
            .as_bytes()
            .windows(NEEDLE.len())
            .any(|w| w.eq_ignore_ascii_case(NEEDLE))
        && names_system_mono(list)
}

/// Parses `list`, replacing unquoted `ui-monospace` with `system_mono`, returning `(out, saw)`.
fn expand_ui_monospace<'a>(list: &'a str, system_mono: &'a [String]) -> (Vec<FontFamilyName<'a>>, bool) {
    let mut saw = false;
    let mut out = Vec::new();
    for f in FontFamilyName::parse_css_list(list).flatten() {
        if f == FontFamilyName::Generic(crate::fonts::locale::GenericFamily::UiMonospace) {
            saw = true;
            out.extend(system_mono.iter().map(|name| FontFamilyName::named(name)));
        } else {
            out.push(f);
        }
    }
    (out, saw)
}

/// `list` parsed, with `ui-monospace` replaced by the installed `Family::SystemMono` families on
/// native targets, or preserved as `GenericFamily::UiMonospace` when `has_platform_face` is `true`
/// (browser `wasm32` with `web-browser`, where the browser's `platform_face` resolves generic CSS
/// monospace stacks directly instead of falling back to proportional `sans`).
pub(crate) fn family_list_for<'a>(
    list: &'a str,
    system_mono: &'a [String],
    sans: &'a str,
    has_platform_face: bool,
) -> Vec<FontFamilyName<'a>> {
    if has_platform_face {
        return FontFamilyName::parse_css_list(list).flatten().collect();
    }
    let (mut out, system) = expand_ui_monospace(list, system_mono);
    if system && !out.iter().any(|f| matches!(f, FontFamilyName::Named(_))) {
        out.extend(FontFamilyName::parse_css_list(sans).flatten());
    }
    out
}

/// `list` parsed, with `ui-monospace` replaced by the installed `Family::SystemMono` families.
/// On browser `wasm32` (`web-browser`), `ui-monospace` is preserved for the browser `platform_face`
/// instead of appending proportional `sans`. Otherwise, when expansion leaves no named family,
/// `sans` follows so text still finds a font.
pub(crate) fn family_list<'a>(list: &'a str, system_mono: &'a [String], sans: &'a str) -> Vec<FontFamilyName<'a>> {
    family_list_for(
        list,
        system_mono,
        sans,
        cfg!(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")),
    )
}

/// The families from `names` present in `collection`, in order.
pub(crate) fn present_families(
    collection: &Collection,
    aliases: &FamilyAliases,
    names: &[&'static str],
) -> Vec<&'static str> {
    names.iter().copied().filter(|name| aliases.resolve_id(collection, name).is_some()).collect()
}

/// Parses a CSS family list, falling back to one literal family name when CSS parsing yields
/// nothing (for hidden family names such as `.SF NS` that are not CSS identifiers).
pub(super) fn css_or_named(list: &str) -> Vec<FontFamilyName<'_>> {
    let parsed: Vec<FontFamilyName<'_>> = FontFamilyName::parse_css_list(list).flatten().collect();
    if parsed.is_empty() && !list.trim().is_empty() && !list.contains(',') {
        vec![FontFamilyName::named(list)]
    } else {
        parsed
    }
}

/// Parses an explicit emoji family setting: a CSS family list when it contains a comma or outer
/// quotes, or a single literal family name otherwise (so names with spaces, digits, or leading
/// dots such as `"Twemoji 17"` or `".Apple Color Emoji UI"` work without CSS quoting).
pub(crate) fn emoji_family_list(list: &str) -> Vec<FontFamilyName<'_>> {
    let trimmed = list.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains(',')
        || (trimmed.len() >= 2
            && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
                || (trimmed.starts_with('\'') && trimmed.ends_with('\''))))
    {
        css_or_named(trimmed)
            .into_iter()
            .filter(|f| matches!(f, FontFamilyName::Named(_)))
            .collect()
    } else {
        vec![FontFamilyName::named(trimmed)]
    }
}

/// Whether the slot `list` names a family the collection has, or `ui-monospace`, whose
/// families load with the text that asks for them (`family_list` then falls back to sans).
pub(super) fn slot_resolves(collection: &Collection, aliases: &FamilyAliases, list: &str) -> bool {
    names_system_mono(list)
        || css_or_named(list).iter().any(|f| matches!(f, FontFamilyName::Named(name) if aliases.resolve_id(collection, name).is_some()))
}

/// `Family::Named`'s families: one literal name, or a CSS list when it has a comma (with unquoted
/// `ui-monospace` replaced by `system_mono`, matching `family_list`).
pub(crate) fn named_list<'a>(list: &'a str, system_mono: &'a [String]) -> Vec<FontFamilyName<'a>> {
    if list.contains(',') {
        expand_ui_monospace(list, system_mono).0
    } else {
        vec![FontFamilyName::named(list)]
    }
}
