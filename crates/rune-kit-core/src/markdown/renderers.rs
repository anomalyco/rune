//! Runtime fenced-block, diagram, and math renderer hooks for [`Markdown`].
//!
//! Apps that keep their initial shell small (for example on web where diagram and math engines
//! live in lazily loaded chunks or Workers) can build `rune-kit` with only the `markdown` feature
//! and plug diagram, display-math, inline-math, or arbitrary fenced-block renderers in at run
//! time — either per [`Markdown`] instance (via [`MarkdownRenderers`] or
//! [`Markdown::diagram_renderer`] / [`Markdown::math_renderer`] / [`Markdown::fence_renderer`])
//! or process-wide via [`install_diagram_renderer`], [`install_math_renderer`],
//! [`install_inline_math_renderer`], and [`install_fence`].
//!
//! Installing or uninstalling a process-wide renderer bumps [`renderer_generation`] (invalidating
//! `Markdown`'s internal memos automatically) and wakes every [`RendererClient`], so open
//! documents redraw their fences as soon as the renderer arrives.

mod global;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Color, El, InlineImage, TextStyle, col};

use super::{Markdown, MarkdownStyle};

pub use global::{
    RendererClient, has_diagram_renderer, has_fence_renderer, has_inline_math_renderer,
    has_math_renderer, install_diagram_renderer, install_fence, install_fence_placeholder,
    install_inline_math_renderer, install_math_renderer, renderer_generation,
    uninstall_diagram_renderer, uninstall_fence, uninstall_fence_placeholder,
    uninstall_inline_math_renderer, uninstall_math_renderer,
};
pub(in crate::markdown) use global::{
    diagram_generation, global_code_placeholder, global_code_renderer, global_diagram_placeholder,
    global_inline_math_renderer, has_any_global_renderer, has_diagram_hook, has_global_code_hook,
    lang_generation,
};

#[inline]
fn preserve_diagram_key(el: El) -> El {
    if el.key_ref().is_some() {
        col().w_full().child(el)
    } else {
        el
    }
}

pub(in crate::markdown) fn global_diagram_renderer() -> Option<SharedFenceRenderer> {
    let f = global::global_diagram_renderer()?;
    Some(Arc::new(move |src: &str, ctx: &FenceContext<'_>| {
        f(src, ctx).map(preserve_diagram_key)
    }))
}

/// Plain non-generic function pointer for a runtime fenced-block, diagram, or display-math
/// renderer.
pub type FenceRendererFn = fn(&str, &FenceContext<'_>) -> Option<El>;

/// Reference-counted closure for per-instance [`Markdown`] fenced-block, diagram, or display-math
/// rendering.
pub type FenceRenderer = Rc<dyn Fn(&str, &FenceContext<'_>) -> Option<El>>;

/// Thread-safe shared closure stored in the process-wide runtime fence/diagram/math registry.
pub type SharedFenceRenderer = Arc<dyn Fn(&str, &FenceContext<'_>) -> Option<El> + Send + Sync>;

/// Plain non-generic function pointer for a runtime inline-math renderer (`$…$`, `\(…\)`,
/// `$$…$$`).
pub type InlineMathRendererFn = fn(&str, &InlineMathContext<'_>) -> Option<InlineImage>;

/// Reference-counted closure for per-instance [`Markdown`] inline-math rendering.
pub type InlineMathRenderer = Rc<dyn Fn(&str, &InlineMathContext<'_>) -> Option<InlineImage>>;

/// Thread-safe shared closure stored in the process-wide runtime inline-math registry.
pub type SharedInlineMathRenderer =
    Arc<dyn Fn(&str, &InlineMathContext<'_>) -> Option<InlineImage> + Send + Sync>;

/// Context passed to a runtime diagram, display-math, or fenced-block renderer.
#[non_exhaustive]
pub struct FenceContext<'a> {
    /// The fence's language tag (first word of the info string), e.g. `"mermaid"`, `"math"`,
    /// `"latex"`, or a custom language.
    pub language: &'a str,
    /// The resolved [`MarkdownStyle`] for this document.
    pub style: &'a MarkdownStyle,
    /// Active text ink colour at this block (may reflect an enclosing block quote).
    pub ink: Color,
    /// Available inner width for this block in points, if known.
    pub available_width: Option<f32>,
    /// Whether the document is currently streaming ([`Markdown::streaming`]).
    pub streaming: bool,
    /// Whether streaming motion is active (`streaming && streaming_motion`).
    pub streaming_motion: bool,
    /// Whether this fence is still open (its closing delimiter has not arrived yet).
    pub open: bool,
    /// Whether [`Markdown::scroll_wide`] is enabled on this document.
    pub scroll_wide: bool,
    /// 0-based index of this block among the document's fenced code and diagram blocks.
    pub index: usize,
}

/// Context passed to a runtime inline-math renderer (`$…$`, `\(…\)`, `$$…$$`).
#[non_exhaustive]
pub struct InlineMathContext<'a> {
    /// The resolved [`MarkdownStyle`] for this document.
    pub style: &'a MarkdownStyle,
    /// The surrounding text run's [`TextStyle`].
    pub font: TextStyle,
    /// The surrounding text run's ink colour.
    pub ink: Color,
    /// Rasterisation scale configured on [`MarkdownStyle::math_scale`].
    pub scale: f32,
}

/// Whether a fence language tag names display math (`latex` or `math`, ASCII case-insensitive).
#[inline]
pub(in crate::markdown) fn is_math_fence(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| l.eq_ignore_ascii_case("latex") || l.eq_ignore_ascii_case("math"))
}

/// Fast check for whether `src` may contain inline math or a `$$`/`\[` display equation.
#[inline]
pub(in crate::markdown) fn may_have_inline_math(src: &str) -> bool {
    src.contains('$') || src.contains("\\(") || src.contains("\\[")
}

const HINT_FENCE: u8 = 1 << 0;
const HINT_MATH: u8 = 1 << 1;
const HINT_MERMAID: u8 = 1 << 2;
const HINT_PIPE: u8 = 1 << 3;
const HINT_ALL: u8 = HINT_FENCE | HINT_MATH | HINT_MERMAID | HINT_PIPE;

/// Single-pass source hint bits scanned for whole-document Markdown caching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::markdown) struct SourceHints(u8);

impl SourceHints {
    #[inline]
    pub(in crate::markdown) const fn has_fence(self) -> bool { self.0 & HINT_FENCE != 0 }
    #[inline]
    pub(in crate::markdown) const fn may_have_math(self) -> bool { self.0 & HINT_MATH != 0 }
    #[inline]
    pub(in crate::markdown) const fn has_mermaid(self) -> bool { self.0 & HINT_MERMAID != 0 }
    #[inline]
    pub(in crate::markdown) const fn has_pipe(self) -> bool { self.0 & HINT_PIPE != 0 }
}

/// Whether a fenced code block's info line (after its opening fence run up to `\n`) names
/// `latex`/`math` (ASCII case-insensitive) or contains `&`/`\` escapes.
#[inline]
fn fence_info_may_be_math(info_line: &str) -> bool {
    let word = info_line
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()
        .unwrap_or("");
    word.contains(['&', '\\']) || is_math_fence(Some(word))
}

#[inline(always)]
const fn has_byte(word: u64, byte: u8) -> u64 {
    let x = word ^ u64::from_le_bytes([byte; 8]);
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080
}

/// Scans `src` for code fences (```` ``` ```` / `~~~`), inline or fenced math (matching
/// [`may_have_inline_math`] and `may_have_math_fence`), optional `mermaid` (`CHECK_MERMAID`), and
/// `|`, skipping 8-byte words without any still-needed trigger byte via SWAR and exiting early
/// once every enabled hint bit is set.
pub(in crate::markdown) fn scan_source_hints_with<const CHECK_MERMAID: bool>(src: &str) -> SourceHints {
    let done = if CHECK_MERMAID { HINT_ALL } else { HINT_ALL & !HINT_MERMAID };
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut bits = 0u8;
    // Matches `may_have_math_fence`'s per-marker jump to `\n` so a second fence of the same
    // delimiter on the same line is not re-inspected as an opening info string.
    let mut seen_bt_line = false;
    let mut seen_tilde_line = false;
    let mut i = 0usize;
    while i < len {
        let need_math = bits & HINT_MATH == 0;
        let need_nl = need_math && (seen_bt_line || seen_tilde_line);
        let need_pipe = bits & HINT_PIPE == 0;
        let need_fence = (bits & HINT_FENCE == 0) || need_math;
        let need_mermaid = CHECK_MERMAID && bits & HINT_MERMAID == 0;
        let mut chunks = bytes[i..].chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            let mut mask = if need_nl { has_byte(word, b'\n') } else { 0 };
            if need_math {
                mask |= has_byte(word, b'$') | has_byte(word, b'\\');
            }
            if need_pipe {
                mask |= has_byte(word, b'|');
            }
            if need_fence {
                mask |= has_byte(word, b'`') | has_byte(word, b'~');
            }
            if need_mermaid {
                mask |= has_byte(word, b'm');
            }
            if mask != 0 {
                i += (mask.trailing_zeros() as usize) >> 3;
                break;
            }
            i += 8;
        }
        if i >= len {
            break;
        }
        let b = bytes[i];
        match b {
            b'\n' => {
                seen_bt_line = false;
                seen_tilde_line = false;
                i += 1;
            }
            b'$' => {
                bits |= HINT_MATH;
                if bits == done { break; }
                i += 1;
            }
            b'\\' => {
                if i + 1 < len && matches!(bytes[i + 1], b'(' | b'[') {
                    bits |= HINT_MATH;
                    if bits == done { break; }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'|' => {
                bits |= HINT_PIPE;
                if bits == done { break; }
                i += 1;
            }
            b'm' if CHECK_MERMAID => {
                if bits & HINT_MERMAID == 0 && bytes[i..].starts_with(b"mermaid") {
                    bits |= HINT_MERMAID;
                    if bits == done { break; }
                    i += b"mermaid".len();
                } else {
                    i += 1;
                }
            }
            b'`' | b'~' => {
                if i + 2 < len && bytes[i + 1] == b && bytes[i + 2] == b {
                    bits |= HINT_FENCE;
                    let mut j = i + 3;
                    while j < len && bytes[j] == b { j += 1; }
                    let seen = if b == b'`' { &mut seen_bt_line } else { &mut seen_tilde_line };
                    if bits & HINT_MATH == 0 && !*seen {
                        *seen = true;
                        let line_end = bytes[j..].iter().position(|&c| c == b'\n').map_or(len, |p| j + p);
                        if fence_info_may_be_math(&src[j..line_end]) {
                            bits |= HINT_MATH;
                        }
                    }
                    if bits == done { break; }
                    i = j;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    SourceHints(bits)
}

/// Scans `src` for the hint bits consulted by whole-document Markdown caching.
///
/// Omits the `mermaid` substring scan when the `mermaid` feature is disabled (runtime diagram
/// renderers match fenced blocks via [`SourceHints::has_fence`]), while still scanning `$`/`\` so
/// cached hints stay valid if a global runtime math renderer is installed later.
#[inline]
pub(in crate::markdown) fn scan_cache_source_hints(src: &str) -> SourceHints {
    scan_source_hints_with::<{ cfg!(feature = "mermaid") }>(src)
}

/// Scans `src` for all [`SourceHints`] bits (including `mermaid` regardless of feature flags).
#[cfg(test)]
#[inline]
pub(in crate::markdown) fn scan_source_hints(src: &str) -> SourceHints {
    scan_source_hints_with::<true>(src)
}

/// Fast check for whether `src` may contain a `latex` or `math` code fence, including
/// entity-encoded (`m&#97;th`) or backslash-escaped (`\math`) fence info strings.
#[cfg(test)]
pub(in crate::markdown) fn may_have_math_fence(src: &str) -> bool {
    for marker in ["```", "~~~"] {
        let fence_byte = marker.as_bytes()[0];
        let mut rem = src;
        while let Some(pos) = rem.find(marker) {
            let after = &rem[pos + 3..];
            let skip = after.bytes().take_while(|&b| b == fence_byte).count();
            let rest = &after[skip..];
            let line_end = rest.find('\n').unwrap_or(rest.len());
            if fence_info_may_be_math(&rest[..line_end]) {
                return true;
            }
            rem = &rest[line_end..];
        }
    }
    false
}

/// Fast check for whether `src` may contain any inline or fenced math.
#[cfg(test)]
#[inline]
pub(in crate::markdown) fn may_have_math(src: &str) -> bool {
    may_have_inline_math(src) || may_have_math_fence(src)
}

static NEXT_RENDERERS_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Default)]
struct RenderersInner {
    id: u64,
    diagram: Option<FenceRenderer>,
    math: Option<FenceRenderer>,
    inline_math: Option<InlineMathRenderer>,
    fences: HashMap<String, FenceRenderer>,
    placeholders: HashMap<String, FenceRenderer>,
}

/// Shareable, cheaply cloneable set of runtime diagram, math, and custom fence renderers for
/// [`Markdown::renderers`].
#[derive(Clone, Default)]
pub struct MarkdownRenderers {
    inner: Rc<RenderersInner>,
}

impl MarkdownRenderers {
    /// Creates an empty renderer set.
    pub fn new() -> Self {
        Self::default()
    }

    fn mutate(&mut self, f: impl FnOnce(&mut RenderersInner)) {
        let inner = Rc::make_mut(&mut self.inner);
        f(inner);
        inner.id = NEXT_RENDERERS_ID.fetch_add(1, Ordering::Relaxed);
    }

    /// Sets a runtime renderer for ```` ```mermaid ```` diagram blocks. Returning `None` falls back
    /// to the code block.
    pub fn with_diagram(
        mut self,
        renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        self.mutate(|inner| {
            inner.diagram = Some(Rc::new(renderer));
        });
        self
    }

    /// Sets a runtime renderer for closed display-math blocks (```` ```math ````,
    /// ```` ```latex ````, and `$$…$$` display equations). Returning `None` falls back to the code
    /// block.
    pub fn with_math(
        mut self,
        renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        self.mutate(|inner| {
            inner.math = Some(Rc::new(renderer));
        });
        self
    }

    /// Sets a runtime renderer for inline math spans (`$…$`, `\(…\)`, and inline `$$…$$`).
    /// Returning `None` leaves the original TeX text in place.
    pub fn with_inline_math(
        mut self,
        renderer: impl Fn(&str, &InlineMathContext<'_>) -> Option<InlineImage> + 'static,
    ) -> Self {
        self.mutate(|inner| {
            inner.inline_math = Some(Rc::new(renderer));
        });
        self
    }

    /// Sets a runtime renderer for fenced code blocks whose info-string language matches `lang`
    /// (ASCII case-insensitive). Passing `"mermaid"` handles diagram blocks; returning `None`
    /// falls back to the ordinary code block.
    pub fn with_fence(
        mut self,
        lang: impl Into<String>,
        renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        let key = lang.into().to_ascii_lowercase();
        self.mutate(|inner| {
            inner.fences.insert(key, Rc::new(renderer));
        });
        self
    }

    /// Sets a placeholder rendered for `lang` fences when no renderer for `lang` is active yet.
    pub fn with_fence_placeholder(
        mut self,
        lang: impl Into<String>,
        placeholder: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        let key = lang.into().to_ascii_lowercase();
        self.mutate(|inner| {
            inner.placeholders.insert(key, Rc::new(placeholder));
        });
        self
    }

    /// Monotonic identity of this renderer configuration.
    #[inline]
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// Whether no renderers or placeholders are configured.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.diagram.is_none()
            && self.inner.math.is_none()
            && self.inner.inline_math.is_none()
            && self.inner.fences.is_empty()
            && self.inner.placeholders.is_empty()
    }

    #[inline]
    pub(in crate::markdown) fn has_diagram(&self) -> bool {
        self.inner.diagram.is_some()
            || self.inner.fences.contains_key("mermaid")
            || self.inner.placeholders.contains_key("mermaid")
    }

    #[inline]
    pub(in crate::markdown) fn has_code_or_math(&self) -> bool {
        self.inner.math.is_some()
            || !self.inner.fences.is_empty()
            || !self.inner.placeholders.is_empty()
    }

    pub(in crate::markdown) fn render_diagram(
        &self,
        src: &str,
        ctx: &FenceContext<'_>,
    ) -> Option<Option<El>> {
        let f = self
            .inner
            .diagram
            .as_ref()
            .or_else(|| self.inner.fences.get("mermaid"))?;
        Some(f(src, ctx).map(preserve_diagram_key))
    }

    pub(in crate::markdown) fn render_diagram_placeholder(
        &self,
        src: &str,
        ctx: &FenceContext<'_>,
    ) -> Option<El> {
        self.inner.placeholders.get("mermaid").and_then(|f| f(src, ctx))
    }

    pub(in crate::markdown) fn render_code_fence(
        &self,
        lang: &str,
        src: &str,
        ctx: &FenceContext<'_>,
    ) -> Option<Option<El>> {
        if !self.inner.fences.is_empty() {
            let key = lang.to_ascii_lowercase();
            if let Some(f) = self.inner.fences.get(&key) {
                return Some(f(src, ctx));
            }
        }
        if !ctx.open
            && is_math_fence(Some(lang))
            && let Some(f) = self.inner.math.as_ref()
        {
            return Some(f(src, ctx));
        }
        None
    }

    pub(in crate::markdown) fn render_code_placeholder(
        &self,
        lang: &str,
        src: &str,
        ctx: &FenceContext<'_>,
    ) -> Option<El> {
        if self.inner.placeholders.is_empty() {
            return None;
        }
        let key = lang.to_ascii_lowercase();
        if let Some(f) = self.inner.placeholders.get(&key) {
            return f(src, ctx);
        }
        if is_math_fence(Some(lang)) {
            if let Some(f) = self
                .inner
                .placeholders
                .get("math")
                .or_else(|| self.inner.placeholders.get("latex"))
            {
                return f(src, ctx);
            }
        }
        None
    }

    #[inline]
    pub(in crate::markdown) fn inline_math_renderer(&self) -> Option<InlineMathRenderer> {
        self.inner.inline_math.clone()
    }
}

impl Markdown {
    /// Attaches a shared [`MarkdownRenderers`] bundle of runtime diagram, math, and custom fence
    /// renderers to this document.
    pub fn renderers(mut self, renderers: MarkdownRenderers) -> Self {
        self.renderers = (!renderers.is_empty()).then_some(renderers);
        self
    }

    /// Sets a per-document runtime renderer for ```` ```mermaid ```` diagrams. Accepts plain
    /// function pointers ([`FenceRendererFn`]) or closures; returning `None` falls back to the
    /// code block.
    pub fn diagram_renderer(
        mut self,
        renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        let updated = self.renderers.take().unwrap_or_default().with_diagram(renderer);
        self.renderers = Some(updated);
        self
    }

    /// Sets a per-document runtime renderer for closed display math (```` ```math ````,
    /// ```` ```latex ````, and `$$…$$` display equations). Returning `None` falls back to the code
    /// block.
    pub fn math_renderer(
        mut self,
        renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        let updated = self.renderers.take().unwrap_or_default().with_math(renderer);
        self.renderers = Some(updated);
        self
    }

    /// Sets a per-document runtime renderer for inline math (`$…$`, `\(…\)`, and inline `$$…$$`).
    /// Returning `None` leaves the source text unchanged.
    pub fn inline_math_renderer(
        mut self,
        renderer: impl Fn(&str, &InlineMathContext<'_>) -> Option<InlineImage> + 'static,
    ) -> Self {
        let updated = self
            .renderers
            .take()
            .unwrap_or_default()
            .with_inline_math(renderer);
        self.renderers = Some(updated);
        self
    }

    /// Sets a per-document runtime renderer for fenced code blocks tagged `lang` (ASCII
    /// case-insensitive). Returning `None` falls back to the code block.
    pub fn fence_renderer(
        mut self,
        lang: impl Into<String>,
        renderer: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        let updated = self
            .renderers
            .take()
            .unwrap_or_default()
            .with_fence(lang, renderer);
        self.renderers = Some(updated);
        self
    }

    /// Sets a per-document placeholder for `lang` fences when no renderer for `lang` is active
    /// yet.
    pub fn fence_placeholder(
        mut self,
        lang: impl Into<String>,
        placeholder: impl Fn(&str, &FenceContext<'_>) -> Option<El> + 'static,
    ) -> Self {
        let updated = self
            .renderers
            .take()
            .unwrap_or_default()
            .with_fence_placeholder(lang, placeholder);
        self.renderers = Some(updated);
        self
    }
}
