//! Small label, text and state helpers shared by the story modules.

use rune::{El, TextStyle, row, text};
use rune_kit::*;

/// The stories' `font-size: 12px; color: var(--text-weak)` labels (line height inherited).
pub(super) fn caption(k: &Kit, label: &str) -> El {
    text(label).font(TextStyle::new(12.0, 440.0).lh(24.0)).color(k.c.text_weak)
}

/// `display: flex; gap; align-items: center; flex-wrap: wrap`.
pub(super) fn flex(gap: f32) -> El {
    row().gap(gap).center_y().flex_wrap()
}

pub(crate) fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        return haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// CSS `text-transform: capitalize`: the first letter of every word (hyphens split words).
pub(super) fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for ch in s.chars() {
        if start {
            if ch.is_ascii() {
                out.push(ch.to_ascii_uppercase());
            } else {
                out.extend(ch.to_uppercase());
            }
        } else {
            out.push(ch);
        }
        start = !ch.is_alphanumeric();
    }
    out
}

/// The stories' own `toTitleCase`: only the first letter.
pub(super) fn cap_first(s: &str) -> String {
    let mut c = s.chars();
    let Some(f) = c.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    if f.is_ascii() {
        out.push(f.to_ascii_uppercase());
    } else {
        out.extend(f.to_uppercase());
    }
    out.push_str(c.as_str());
    out
}

pub(super) const STATES: [(&str, State); 5] = [
    ("default", State::Rest),
    ("hover", State::Hover),
    ("pressed", State::Pressed),
    ("focus", State::Focus),
    ("disabled", State::Disabled),
];
