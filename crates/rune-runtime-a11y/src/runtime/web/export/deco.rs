//! CSS `text-decoration-*` export for [`TextDecoration`](crate::text::TextDecoration) ranges.

use super::css::{write_color, write_px};
use crate::color::Color;
use crate::el::TextSpec;
use crate::text::{DecorationLine, DecorationStyle};

/// Adds byte-range boundaries of `spec.cold.text_decorations` to `cuts`.
#[doc(hidden)] pub fn push_cuts(cuts: &mut Vec<usize>, spec: &TextSpec) {
    for d in &spec.cold.text_decorations {
        cuts.extend([d.start as usize, d.end as usize]);
    }
}

/// Appends inline CSS declarations for any `Span::underline` and covering `TextDecoration`s on
/// byte interval `a..b`. Keeps the legacy `text-decoration:underline #rrggbb;` shorthand when no
/// `TextDecoration` covers the interval.
#[doc(hidden)] pub fn write_text_decorations(
    style: &mut String,
    spec: &TextSpec,
    a: usize,
    b: usize,
    span_underline: Option<Color>,
) {
    let mut has_under = span_underline.is_some();
    let mut has_strike = false;
    let mut has_over = false;
    let mut last_style: Option<DecorationStyle> = None;
    let mut last_color: Option<Color> = span_underline;
    let mut last_thickness: Option<f32> = None;
    let mut last_under_offset: Option<f32> = None;
    let mut last_skip_ink: Option<bool> = None;
    let mut any_styled = false;
    for d in &spec.cold.text_decorations {
        if (d.start as usize) <= a && b <= d.end as usize {
            any_styled = true;
            match d.decoration_line() {
                DecorationLine::Underline => {
                    has_under = true;
                    if let Some(off) = d.decoration_offset() {
                        last_under_offset = Some(off);
                    }
                    last_skip_ink = Some(d.skips_ink());
                }
                DecorationLine::Strikethrough => has_strike = true,
                DecorationLine::Overline => {
                    has_over = true;
                    last_skip_ink = Some(d.skips_ink());
                }
            }
            last_style = Some(d.decoration_style());
            if let Some(c) = d.decoration_color() {
                last_color = Some(c);
            }
            if let Some(t) = d.decoration_thickness() {
                last_thickness = Some(t);
            }
        }
    }
    if !any_styled {
        if let Some(c) = span_underline {
            style.push_str("text-decoration:underline ");
            write_color(style, c);
            style.push(';');
        }
        return;
    }
    style.push_str("text-decoration-line:");
    let mut sep = false;
    for (on, name) in [(has_under, "underline"), (has_over, "overline"), (has_strike, "line-through")] {
        if on {
            if sep {
                style.push(' ');
            }
            style.push_str(name);
            sep = true;
        }
    }
    style.push(';');
    if let Some(ds) = last_style {
        let name = match ds {
            DecorationStyle::Solid => "solid",
            DecorationStyle::Double => "double",
            DecorationStyle::Dotted => "dotted",
            DecorationStyle::Dashed => "dashed",
            DecorationStyle::Wavy => "wavy",
        };
        style.push_str("text-decoration-style:");
        style.push_str(name);
        style.push(';');
    }
    if let Some(c) = last_color {
        style.push_str("text-decoration-color:");
        write_color(style, c);
        style.push(';');
    }
    if let Some(t) = last_thickness {
        style.push_str("text-decoration-thickness:");
        write_px(style, t);
        style.push(';');
    }
    if let Some(off) = last_under_offset {
        style.push_str("text-underline-offset:");
        write_px(style, off);
        style.push(';');
    }
    if last_skip_ink == Some(false) {
        style.push_str("text-decoration-skip-ink:none;");
    }
}
