//! Browser/system CSS font-family fallback formatting and per-span family scope resolution for
//! web (`wasm32`) text shaping and canvas rasterization (`platform_face`).
//!
//! Kept target-independent so every CSS formatting, sanitization, mono/sans fallback tail, and
//! span-scope lookup rule is unit-tested natively alongside `wasm32` builds.

use std::ops::Range;

use parley::{FontFamilyName, GenericFamily};

/// Internal synthetic family appended to every web stack so runs no loaded SFNT face covers
/// delegate cleanly to the browser's font stack (`platform_face`).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) const PLATFORM_FAMILY_NAME: &str = "Rune Platform";

/// Default browser/system sans-serif fallback stack used on web when bundled fonts are omitted.
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) const DEFAULT_WEB_SANS: &str = "system-ui, sans-serif";

/// Default browser/system monospace fallback stack used on web when bundled fonts are omitted.
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) const DEFAULT_WEB_MONO: &str = "ui-monospace, monospace";

/// Default `(sans, mono)` slot families on web: bundled Inter when `embedded_sans` is enabled
/// (else browser/system sans-serif) and bundled IBM Plex Mono when `embedded_mono` is enabled
/// (else browser/system monospace).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) const fn web_default_families(
    embedded_sans: bool,
    embedded_mono: bool,
) -> (&'static str, &'static str) {
    let sans = if embedded_sans { "Inter" } else { DEFAULT_WEB_SANS };
    let mono = if embedded_mono { "IBM Plex Mono" } else { DEFAULT_WEB_MONO };
    (sans, mono)
}

/// Builds web `(sans, mono)` slot CSS lists. Appends `, Inter` when `embedded_sans` is enabled
/// and `, IBM Plex Mono` when `embedded_mono` is enabled so custom/missing families fall back to
/// the bundled faces before the browser's own fonts; omits each suffix when its bundled family is
/// excluded.
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) fn web_slot_families(
    sans: &str,
    mono: &str,
    embedded_sans: bool,
    embedded_mono: bool,
) -> (String, String) {
    let sans_slot = if embedded_sans { [sans, ", Inter"].concat() } else { sans.to_owned() };
    let mono_slot = if embedded_mono { [mono, ", IBM Plex Mono"].concat() } else { mono.to_owned() };
    (sans_slot, mono_slot)
}

/// Converts a Parley family stack into a safe CSS `font-family` list for Canvas 2D fallback
/// shaping and rasterization, preserving requested host/system families (including monospace,
/// serif, and page `@font-face` names), stripping internal sentinels and control characters,
/// quoting non-keyword family names, deduplicating case-insensitively, and ensuring a generic
/// browser/system fallback tail (`ui-monospace, monospace` for mono, `system-ui, sans-serif`
/// otherwise).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) fn format_css_family_stack(families: &[FontFamilyName<'_>], is_mono: bool) -> String {
    use std::borrow::Cow;

    let mut out = String::new();
    let mut seen: Vec<Cow<'_, str>> = Vec::with_capacity(families.len() + 2);

    fn push_keyword<'a>(seen: &mut Vec<Cow<'a, str>>, out: &mut String, kw: &'static str) {
        if !seen.iter().any(|s| s.eq_ignore_ascii_case(kw)) {
            seen.push(Cow::Borrowed(kw));
            if !out.is_empty() {
                out.push_str(", ");
            }
            out.push_str(kw);
        }
    }

    for family in families {
        match family {
            FontFamilyName::Generic(g) => push_keyword(&mut seen, &mut out, generic_css_keyword(*g)),
            FontFamilyName::Named(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(PLATFORM_FAMILY_NAME) {
                    continue;
                }
                if let Some(kw) = css_keyword_name(trimmed) {
                    push_keyword(&mut seen, &mut out, kw);
                    continue;
                }
                let sanitized: Cow<'_, str> = if trimmed.chars().any(char::is_control) {
                    let cleaned: String = trimmed.chars().filter(|&c| !c.is_control()).collect();
                    let t = cleaned.trim();
                    if t.is_empty() || t.eq_ignore_ascii_case(PLATFORM_FAMILY_NAME) {
                        continue;
                    }
                    if t.len() == cleaned.len() {
                        Cow::Owned(cleaned)
                    } else {
                        Cow::Owned(t.to_owned())
                    }
                } else {
                    Cow::Borrowed(trimmed)
                };
                if seen.iter().any(|s| s.eq_ignore_ascii_case(&sanitized)) {
                    continue;
                }
                if !out.is_empty() {
                    out.push_str(", ");
                }
                out.push('"');
                for ch in sanitized.chars() {
                    if ch == '\\' || ch == '"' {
                        out.push('\\');
                    }
                    out.push(ch);
                }
                out.push('"');
                seen.push(sanitized);
            }
        }
    }

    if is_mono {
        push_keyword(&mut seen, &mut out, "ui-monospace");
        push_keyword(&mut seen, &mut out, "monospace");
    } else {
        push_keyword(&mut seen, &mut out, "system-ui");
        push_keyword(&mut seen, &mut out, "sans-serif");
    }

    out
}

/// Formats a CSS `font` shorthand string for Canvas 2D (`OffscreenCanvas` / `HTMLCanvasElement`).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) fn format_canvas_font(size_px: f32, weight: u16, italic: bool, css_family: &str) -> String {
    let weight = weight.clamp(1, 1000);
    let size = if size_px.is_finite() && size_px > 0.0 { size_px } else { 14.0 };
    let family = if css_family.trim().is_empty() { DEFAULT_WEB_SANS } else { css_family };
    format!("{}{weight} {size}px {family}", if italic { "italic " } else { "" })
}

#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
fn generic_css_keyword(g: GenericFamily) -> &'static str {
    match g {
        GenericFamily::Serif => "serif",
        GenericFamily::SansSerif => "sans-serif",
        GenericFamily::Monospace => "monospace",
        GenericFamily::Cursive => "cursive",
        GenericFamily::Fantasy => "fantasy",
        GenericFamily::SystemUi => "system-ui",
        GenericFamily::UiSerif => "ui-serif",
        GenericFamily::UiSansSerif => "ui-sans-serif",
        GenericFamily::UiMonospace => "ui-monospace",
        GenericFamily::UiRounded => "ui-rounded",
        GenericFamily::Emoji => "emoji",
        GenericFamily::Math => "math",
        GenericFamily::FangSong => "fangsong",
    }
}

#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
fn css_keyword_name(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("serif") {
        Some("serif")
    } else if name.eq_ignore_ascii_case("sans-serif") {
        Some("sans-serif")
    } else if name.eq_ignore_ascii_case("monospace") {
        Some("monospace")
    } else if name.eq_ignore_ascii_case("cursive") {
        Some("cursive")
    } else if name.eq_ignore_ascii_case("fantasy") {
        Some("fantasy")
    } else if name.eq_ignore_ascii_case("system-ui") {
        Some("system-ui")
    } else if name.eq_ignore_ascii_case("ui-serif") {
        Some("ui-serif")
    } else if name.eq_ignore_ascii_case("ui-sans-serif") {
        Some("ui-sans-serif")
    } else if name.eq_ignore_ascii_case("ui-monospace") {
        Some("ui-monospace")
    } else if name.eq_ignore_ascii_case("ui-rounded") {
        Some("ui-rounded")
    } else if name.eq_ignore_ascii_case("emoji") {
        Some("emoji")
    } else if name.eq_ignore_ascii_case("math") {
        Some("math")
    } else if name.eq_ignore_ascii_case("fangsong") {
        Some("fangsong")
    } else if name.eq_ignore_ascii_case("-apple-system") {
        Some("-apple-system")
    } else if name.eq_ignore_ascii_case("blinkmacsystemfont") {
        Some("BlinkMacSystemFont")
    } else {
        None
    }
}

/// Active text-layout family context mapping subslice byte offsets of the layout's source string
/// to their resolved browser CSS `font-family` stack.
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub(crate) struct PlatformFamilyScope {
    text_ptr: usize,
    text_len: usize,
    default_css: String,
    overrides: Vec<(Range<usize>, String)>,
}

impl PlatformFamilyScope {
    #[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
    pub(crate) fn new(
        text: &str,
        default_css: String,
        overrides: Vec<(Range<usize>, String)>,
    ) -> Self {
        Self {
            text_ptr: text.as_ptr().addr(),
            text_len: text.len(),
            default_css,
            overrides,
        }
    }

    /// Resolves the CSS `font-family` stack for `run_text`, which may be a subslice of the
    /// layout's source string. Falls back to `default_css` when outside any span override.
    #[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
    pub(crate) fn resolve(&self, run_text: &str) -> &str {
        if self.overrides.is_empty() || self.text_len == 0 {
            return &self.default_css;
        }
        let run_ptr = run_text.as_ptr().addr();
        let Some(offset) = run_ptr.checked_sub(self.text_ptr) else {
            return &self.default_css;
        };
        let Some(end) = offset.checked_add(run_text.len()) else {
            return &self.default_css;
        };
        if end > self.text_len {
            return &self.default_css;
        }
        // Last matching override wins (matching Parley `RangedBuilder` push order).
        for (range, css) in self.overrides.iter().rev() {
            if range.start <= offset && offset < range.end {
                return css.as_str();
            }
        }
        &self.default_css
    }
}

/// Builds `layout` from Parley's `RangedBuilder`, scoping the resolved browser CSS family stacks
/// on `wasm32` so runs delegated to `platform_face` inherit the exact requested sans, mono, or
/// named browser/system font families.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")), allow(unused_variables))]
pub(crate) fn build_layout_into(
    builder: parley::RangedBuilder<'_, crate::Ink>,
    layout: &mut parley::Layout<crate::Ink>,
    text: &str,
    byte_order: bool,
    no_wrap_analysis: bool,
    sans: &[FontFamilyName<'_>],
    mono: &[FontFamilyName<'_>],
    mono_style: bool,
    spans: &[crate::Span],
    span_families: &[(Range<usize>, Vec<FontFamilyName<'static>>)],
) {
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    {
        let default_css = format_css_family_stack(sans, mono_style);
        let mut overrides: Vec<(Range<usize>, String)> = Vec::new();
        let mut mono_css: Option<String> = None;
        for s in spans {
            if !s.mono || s.start >= s.end {
                continue;
            }
            let start = (s.start as usize).min(text.len());
            let end = (s.end as usize).min(text.len());
            if start < end {
                let css = mono_css
                    .get_or_insert_with(|| format_css_family_stack(mono, true))
                    .clone();
                overrides.push((start..end, css));
            }
        }
        for (range, stack) in span_families {
            let is_mono = stack.iter().any(|f| {
                matches!(
                    f,
                    FontFamilyName::Generic(GenericFamily::Monospace | GenericFamily::UiMonospace)
                )
            });
            overrides.push((range.clone(), format_css_family_stack(stack, is_mono)));
        }
        let scope = PlatformFamilyScope::new(text, default_css, overrides);
        crate::fonts::platform_face::with_family_scope(scope, || {
            parley_engine::with_byte_order_ltr(byte_order, || {
                parley_engine::with_no_wrap_analysis(no_wrap_analysis, || {
                    builder.build_into(layout, text);
                });
            });
        });
    }
    #[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
    {
        parley_engine::with_byte_order_ltr(byte_order, || {
            parley_engine::with_no_wrap_analysis(no_wrap_analysis, || {
                builder.build_into(layout, text);
            });
        });
    }
}

#[cfg(test)]
#[path = "web_fallback_tests.rs"]
mod tests;
