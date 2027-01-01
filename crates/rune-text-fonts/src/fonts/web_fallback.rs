//! Browser/system CSS font-family fallback formatting and per-span family scope resolution for
//! web (`wasm32`) text shaping and canvas rasterization (`platform_face`).
//!
//! Kept target-independent so every CSS formatting, sanitization, mono/sans fallback tail, and
//! span-scope lookup rule is unit-tested natively alongside `wasm32` builds.

use std::ops::Range;

use crate::fonts::css::FontFamilyName;
use crate::fonts::locale::GenericFamily;
use crate::fonts::system_fonts::is_cjk;

/// Internal synthetic family appended to every web stack so runs no loaded SFNT face covers
/// delegate cleanly to the browser's font stack (`platform_face`).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub const PLATFORM_FAMILY_NAME: &str = "Rune Platform";

/// Unicode scalar ranges covered by the synthetic `"Rune Platform"` face (matching
/// `platform_face::font`'s `cmap` format-12 table).
pub const PLATFORM_COVERED_RANGES: &[(u32, u32)] = &[
    (0x20, 0x7E),
    (0xA0, 0x200A),
    (0x2010, 0x2027),
    (0x202F, 0x205F),
    (0x2070, 0xD7FF),
    (0xF900, 0xFDFF),
    (0xFE10, 0xFEFE),
    (0xFF00, 0xFFFD),
    (0x10000, 0xDFFFF),
];

/// Whether the synthetic `"Rune Platform"` face covers Unicode scalar `cp`.
#[inline]
pub fn platform_covers_codepoint(cp: u32) -> bool {
    PLATFORM_COVERED_RANGES.iter().any(|&(start, end)| cp >= start && cp <= end)
}

/// Default browser/system sans-serif fallback stack used on web when bundled fonts are omitted.
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub const DEFAULT_WEB_SANS: &str = "system-ui, sans-serif";

/// Default browser/system monospace fallback stack used on web when bundled fonts are omitted.
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub const DEFAULT_WEB_MONO: &str = "ui-monospace, monospace";

/// Default `(sans, mono)` slot families on web: bundled Inter when `embedded_sans` is enabled
/// (else browser/system sans-serif) and bundled IBM Plex Mono when `embedded_mono` is enabled
/// (else browser/system monospace).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub const fn web_default_families(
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
pub fn web_slot_families(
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
pub fn format_css_family_stack(families: &[FontFamilyName<'_>], is_mono: bool) -> String {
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

/// Snaps a fractional (non-multiple-of-100) CSS weight in `100..=900` to the nearest hundred for
/// Canvas 2D CJK runs, avoiding CSS Fonts Level 4 § 5.2 promotion of `401..=499` to `500` (Medium)
/// and `501..=599` to `600` (Semibold) on discrete CJK system families such as `PingFang SC`.
///
/// Exact `100` multiples and values outside `100..=900` (after clamping to `1..=1000`) pass through
/// unchanged. Exact `*50` ties break away from `400` on the requested side (`350 -> 300`,
/// `450 -> 500`, `550 -> 600`), matching [`crate::fonts::system_weight`].
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
pub(crate) fn normalize_cjk_canvas_weight(weight: u16) -> u16 {
    let w = weight.clamp(1, 1000);
    if w < 100 || w > 900 {
        return w;
    }
    let low = (w / 100) * 100;
    let rem = w - low;
    if rem == 0 {
        w
    } else if rem < 50 || (rem == 50 && w < 400) {
        low
    } else {
        low + 100
    }
}

/// Resolves the Canvas 2D CSS font weight (`1..=1000`) for one platform-face run.
///
/// Runs containing CJK text, punctuation, or fullwidth forms snap via
/// [`normalize_cjk_canvas_weight`] regardless of locale (so mixed-script runs and CJK text under
/// an English locale avoid heavier discrete faces), while runs without CJK characters keep their
/// exact rounded weight so variable Latin and other system/web fonts stay continuous.
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
pub(crate) fn canvas_weight_for_run(weight: f32, text: &str) -> u16 {
    let w = (weight.round().clamp(1.0, 1000.0) as u16).max(1);
    if !text.is_ascii() && text.chars().any(is_cjk) { normalize_cjk_canvas_weight(w) } else { w }
}

/// Canonicalizes a display scale factor (`devicePixelRatio`) for Canvas 2D measurement and
/// rasterization: finite positive values pass through unchanged; non-finite or non-positive values
/// fall back to `1.0`.
#[inline]
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
pub(crate) fn normalize_dpr(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

/// Splits a device-pixel font size and display scale (`devicePixelRatio`) into the logical CSS
/// font size (`device_size / dpr`) and canonical `dpr` passed to Canvas 2D. Falls back to
/// `(device_size, 1.0)` when `scale` is invalid or `device_size / scale` is not finite and
/// positive.
#[inline]
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
pub(crate) fn logical_size_and_dpr(device_size: f32, scale: f32) -> (f32, f32) {
    let dpr = normalize_dpr(scale);
    let logical = device_size / dpr;
    if logical.is_finite() && logical > 0.0 { (logical, dpr) } else { (device_size, 1.0) }
}

/// Formats a CSS `font` shorthand string for Canvas 2D (`OffscreenCanvas` / `HTMLCanvasElement`).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub fn format_canvas_font(size_px: f32, weight: u16, italic: bool, css_family: &str) -> String {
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
/// to their resolved browser CSS `font-family` stack and display scale (`devicePixelRatio`).
#[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
pub struct PlatformFamilyScope {
    text_ptr: usize,
    text_len: usize,
    scale: f32,
    default_css: String,
    overrides: Vec<(Range<usize>, String)>,
}

impl PlatformFamilyScope {
    #[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
    pub fn new(
        text: &str,
        default_css: String,
        overrides: Vec<(Range<usize>, String)>,
    ) -> Self {
        Self {
            text_ptr: text.as_ptr().addr(),
            text_len: text.len(),
            scale: 1.0,
            default_css,
            overrides,
        }
    }

    #[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
    pub fn with_scale(mut self, scale: f32) -> Self {
        self.scale = normalize_dpr(scale);
        self
    }

    #[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    fn run_byte_offset(&self, run_text: &str) -> Option<usize> {
        if self.overrides.is_empty() || self.text_len == 0 {
            return None;
        }
        let offset = run_text.as_ptr().addr().checked_sub(self.text_ptr)?;
        let end = offset.checked_add(run_text.len())?;
        (end <= self.text_len).then_some(offset)
    }

    fn resolve_at(&self, offset: usize) -> &str {
        // Last matching override wins (matching Parley `RangedBuilder` push order).
        for (range, css) in self.overrides.iter().rev() {
            if range.start <= offset && offset < range.end {
                return css.as_str();
            }
        }
        &self.default_css
    }

    /// Resolves the CSS `font-family` stack for `run_text`, which may be a subslice of the
    /// layout's source string. Falls back to `default_css` when outside any span override.
    #[cfg_attr(not(any(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), test)), allow(dead_code))]
    pub fn resolve(&self, run_text: &str) -> &str {
        self.run_byte_offset(run_text).map_or(&self.default_css, |offset| self.resolve_at(offset))
    }

    /// Splits `graphemes` (byte offsets relative to `run_text`, a subslice of the scope's source
    /// text) into maximal contiguous grapheme-index ranges sharing one resolved CSS family stack.
    ///
    /// Returns `None` when the entire run resolves to a single CSS stack (avoiding allocation and
    /// per-grapheme scanning whenever no override boundary falls strictly inside `run_text`), in
    /// which case [`Self::resolve`] supplies that stack.
    #[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
    pub fn split_grapheme_families<'a>(
        &'a self,
        run_text: &str,
        graphemes: &[u32],
    ) -> Option<Vec<(Range<usize>, &'a str)>> {
        if graphemes.len() <= 1 {
            return None;
        }
        let base = self.run_byte_offset(run_text)?;
        let run_end = base + run_text.len();
        let has_interior = self.overrides.iter().any(|(r, _)| {
            (r.start > base && r.start < run_end) || (r.end > base && r.end < run_end)
        });
        if !has_interior {
            return None;
        }
        let mut chunks: Option<Vec<(Range<usize>, &'a str)>> = None;
        let mut chunk_start = 0usize;
        let mut cur_css = self.resolve_at(base + graphemes[0] as usize);
        for (gi, &g_rel) in graphemes.iter().enumerate().skip(1) {
            let css = self.resolve_at(base + g_rel as usize);
            if css != cur_css {
                let out = chunks.get_or_insert_with(|| Vec::with_capacity(2));
                out.push((chunk_start..gi, cur_css));
                chunk_start = gi;
                cur_css = css;
            }
        }
        chunks.map(|mut out| {
            out.push((chunk_start..graphemes.len(), cur_css));
            out
        })
    }
}

/// Base family stack and selected colour-font prefix for one routed `Route::Emoji` slice in
/// [`build_platform_family_scope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
pub enum EmojiScopeStack<'a> {
    /// Paragraph base stack (`sans`, monospace when `mono_style` is `true`).
    Base,
    /// Inline monospace span stack (`mono`).
    Mono,
    /// Inline `SpanStyle::family` entry `span_families[span_idx]` with its own selected
    /// colour-font prefix (`is_mono` marks `SpanFamily::Mono` / `SpanFamily::SystemMono`).
    Span { span_idx: usize, is_mono: bool, selected: &'a [String] },
}

#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
fn stack_is_mono(stack: &[FontFamilyName<'_>]) -> bool {
    stack.iter().any(|f| {
        matches!(f, FontFamilyName::Generic(GenericFamily::Monospace | GenericFamily::UiMonospace))
    })
}

#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
fn format_emoji_css_family_stack(
    base: &[FontFamilyName<'_>],
    is_mono: bool,
    preferred_emoji: Option<&str>,
    selected_color: &[String],
) -> String {
    let mut combined: Vec<FontFamilyName<'_>> =
        Vec::with_capacity(selected_color.len() + base.len() + 2);
    if let Some(list) = preferred_emoji {
        combined.extend(rune_text_types::font_types::emoji_family_list(list));
    }
    combined.extend(selected_color.iter().map(|name| FontFamilyName::named(name.as_str())));
    combined.push(FontFamilyName::Generic(GenericFamily::Emoji));
    combined.extend(base.iter().cloned());
    format_css_family_stack(&combined, is_mono)
}

/// Builds a [`PlatformFamilyScope`] mapping byte ranges of `text` to their browser CSS
/// `font-family` stacks. Appends overrides for `routed_emoji` `(range, target)` entries last so
/// `Route::Emoji` slices prepend `preferred_emoji`, the slice's `selected_color` prefix, and CSS
/// generic `emoji` ahead of its own base stack (preventing `document.fonts` text faces from
/// drawing default-emoji glyphs monochrome on Canvas 2D while preserving inline span families).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"), test)), allow(dead_code))]
pub fn build_platform_family_scope<'a, S: AsRef<[FontFamilyName<'static>]>>(
    text: &str,
    sans: &[FontFamilyName<'_>],
    mono: &[FontFamilyName<'_>],
    mono_style: bool,
    spans: &[rune_text_types::Span],
    span_families: &[(Range<usize>, S)],
    routed_emoji: impl IntoIterator<Item = (Range<usize>, EmojiScopeStack<'a>)>,
    preferred_emoji: Option<&str>,
    selected_emoji_sans: &[String],
    selected_emoji_mono: &[String],
) -> PlatformFamilyScope {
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
        let stack = stack.as_ref();
        overrides.push((range.clone(), format_css_family_stack(stack, stack_is_mono(stack))));
    }
    let mut emoji_sans_css: Option<String> = None;
    let mut emoji_mono_css: Option<String> = None;
    let mut emoji_span_css: Vec<(usize, String)> = Vec::new();
    for (range, target) in routed_emoji {
        let start = range.start.min(text.len());
        let end = range.end.min(text.len());
        if start >= end {
            continue;
        }
        let css = match target {
            EmojiScopeStack::Base => emoji_sans_css
                .get_or_insert_with(|| {
                    format_emoji_css_family_stack(
                        sans,
                        mono_style,
                        preferred_emoji,
                        selected_emoji_sans,
                    )
                })
                .clone(),
            EmojiScopeStack::Mono => emoji_mono_css
                .get_or_insert_with(|| {
                    format_emoji_css_family_stack(mono, true, preferred_emoji, selected_emoji_mono)
                })
                .clone(),
            EmojiScopeStack::Span { span_idx, is_mono, selected } => {
                if let Some((_, cached)) = emoji_span_css.iter().find(|(i, _)| *i == span_idx) {
                    cached.clone()
                } else {
                    let Some((_, span_stack)) = span_families.get(span_idx) else {
                        continue;
                    };
                    let span_stack = span_stack.as_ref();
                    let formatted = format_emoji_css_family_stack(
                        span_stack,
                        is_mono || stack_is_mono(span_stack),
                        preferred_emoji,
                        selected,
                    );
                    emoji_span_css.push((span_idx, formatted.clone()));
                    formatted
                }
            }
        };
        overrides.push((start..end, css));
    }
    PlatformFamilyScope::new(text, default_css, overrides)
}

/// Runs `f` with the resolved browser CSS family scope installed on `wasm32` (`web-browser`),
/// including `Route::Emoji` overrides constructed by [`build_platform_family_scope`] and the
/// layout's display `scale` (`devicePixelRatio`).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")), allow(unused_variables))]
pub fn with_platform_family_scope_routed<'a, R, S: AsRef<[FontFamilyName<'static>]>>(
    text: &str,
    sans: &[FontFamilyName<'_>],
    mono: &[FontFamilyName<'_>],
    mono_style: bool,
    spans: &[rune_text_types::Span],
    span_families: &[(Range<usize>, S)],
    routed_emoji: impl IntoIterator<Item = (Range<usize>, EmojiScopeStack<'a>)>,
    preferred_emoji: Option<&str>,
    selected_emoji_sans: &[String],
    selected_emoji_mono: &[String],
    scale: f32,
    f: impl FnOnce() -> R,
) -> R {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
    {
        let scope = build_platform_family_scope(
            text,
            sans,
            mono,
            mono_style,
            spans,
            span_families,
            routed_emoji,
            preferred_emoji,
            selected_emoji_sans,
            selected_emoji_mono,
        )
        .with_scale(scale);
        crate::fonts::platform_face::with_family_scope(scope, f)
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
    {
        f()
    }
}

/// Runs `f` with the resolved browser CSS family scope and display `scale` installed on `wasm32`
/// (`web-browser`).
#[allow(clippy::too_many_arguments)]
pub fn with_platform_family_scope<R, S: AsRef<[FontFamilyName<'static>]>>(
    text: &str,
    sans: &[FontFamilyName<'_>],
    mono: &[FontFamilyName<'_>],
    mono_style: bool,
    spans: &[rune_text_types::Span],
    span_families: &[(Range<usize>, S)],
    scale: f32,
    f: impl FnOnce() -> R,
) -> R {
    with_platform_family_scope_routed(
        text,
        sans,
        mono,
        mono_style,
        spans,
        span_families,
        std::iter::empty::<(Range<usize>, EmojiScopeStack<'static>)>(),
        None,
        &[],
        &[],
        scale,
        f,
    )
}

#[cfg(test)]
#[path = "web_fallback_tests.rs"]
mod tests;
