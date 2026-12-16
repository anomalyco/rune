//! Runtime static HTML/CSS first-frame snapshot matching CLI `--html` (`[data-rune-static]`),
//! with strict escaping, unconditional `El::secure` redaction, and safe output size bounds.

use std::borrow::Cow;
use std::fmt;

use crate::el::Tx;
use crate::runtime::RuntimeCore;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
use super::{css, page_with_limit};

/// Default maximum combined UTF-8 byte length for a runtime static HTML/CSS snapshot (512 KiB).
pub const DEFAULT_STATIC_HTML_MAX_BYTES: usize = 512 * 1024;

const STYLE_OPEN: &str = "<style data-rune-static>";
const STYLE_CLOSE: &str = "</style>";
pub(crate) const CSS_MARK: &str = "<!-- rune:css -->";
pub(crate) const BODY_MARK: &str = "<!-- rune:body -->";

/// Deferred callback for [`Tx::snapshot_static_html`](crate::Tx::snapshot_static_html) and
/// [`Tx::snapshot_static_html_erased`](crate::Tx::snapshot_static_html_erased).
pub(crate) type StaticHtmlReadFn = Box<
    dyn FnOnce(
        crate::states::States<'_>,
        Result<StaticHtmlSnapshot, StaticHtmlError>,
        &mut Tx,
    ),
>;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
type StaticHtmlSnapshotFn =
    fn(&RuntimeCore, StaticHtmlOptions) -> Result<StaticHtmlSnapshot, StaticHtmlError>;

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
static STATIC_HTML_SNAPSHOT_HOOK: std::sync::OnceLock<StaticHtmlSnapshotFn> =
    std::sync::OnceLock::new();

/// Registers the static-HTML snapshot builder on first [`Tx::snapshot_static_html`] /
/// [`Tx::snapshot_static_html_erased`] use so `RuntimeCore::run_pick_reads` does not root
/// `runtime::web::export` (and transitively `runtime::web::a11y`) into native apps that never
/// capture static HTML snapshots.
#[inline]
pub(crate) fn register_static_html_snapshot() {
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
    {
        if STATIC_HTML_SNAPSHOT_HOOK.get().is_some() {
            return;
        }
        register_static_html_snapshot_cold();
    }
}

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
#[cold]
#[inline(never)]
fn register_static_html_snapshot_cold() {
    STATIC_HTML_SNAPSHOT_HOOK
        .set(RuntimeCore::snapshot_static_html as StaticHtmlSnapshotFn)
        .ok();
}

/// Dispatches a queued [`PickRead::StaticHtml`](crate::el::PickRead::StaticHtml) read through the
/// lazily registered snapshot builder.
#[inline]
pub(crate) fn dispatch_static_html_snapshot(
    rt: &RuntimeCore,
    opts: StaticHtmlOptions,
) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
    {
        let Some(run) = STATIC_HTML_SNAPSHOT_HOOK.get().copied() else {
            debug_assert!(
                false,
                "PickRead::StaticHtml dispatched without STATIC_HTML_SNAPSHOT_HOOK registered"
            );
            return Err(StaticHtmlError::Empty);
        };
        run(rt, opts)
    }
    #[cfg(not(any(feature = "headless", feature = "devtools", feature = "tooling", test)))]
    {
        let _ = (rt, opts);
        Err(StaticHtmlError::Empty)
    }
}

#[cfg(test)]
pub(crate) fn static_html_snapshot_hook_registered() -> bool {
    STATIC_HTML_SNAPSHOT_HOOK.get().is_some()
}

/// Configuration for capturing a static `[data-rune-static]` first-frame snapshot at runtime.
///
/// Contents of [`El::secure`](crate::El::secure) elements (including password fields, whether
/// hidden or revealed) are **always** unconditionally redacted regardless of options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticHtmlOptions {
    /// Maximum combined UTF-8 byte length of the serialized `<style data-rune-static>…</style>`
    /// stylesheet and `[data-rune-static]` HTML body fragment (default: 512 KiB).
    pub max_bytes: usize,
    /// When `true` (default, matching CLI `--html`), [`El::secure`](crate::El::secure) subtrees
    /// are omitted entirely from the snapshot. When `false`, they are emitted only as empty,
    /// inert `aria-hidden="true"` style-only layout boxes whose text, values, masks, labels, and
    /// children are still unconditionally redacted.
    pub exclude_secure: bool,
    /// When `true` (default), attaches `data-rune-scroll-y` on the `[data-rune-static]` root when
    /// the document scroll position is positive so a repeat-visit loader can restore scroll before
    /// Rune's first frame swaps the snapshot out. When `scroll_y == 0.0`, no extra attribute is
    /// emitted so the output matches `--html` byte-for-byte.
    pub include_scroll_metadata: bool,
}

impl StaticHtmlOptions {
    /// Default maximum combined byte length (`512 KiB`).
    pub const DEFAULT_MAX_BYTES: usize = DEFAULT_STATIC_HTML_MAX_BYTES;

    /// Creates default snapshot options (`max_bytes = 512 KiB`, `exclude_secure = true`,
    /// `include_scroll_metadata = true`).
    #[inline]
    pub const fn new() -> Self {
        Self {
            max_bytes: DEFAULT_STATIC_HTML_MAX_BYTES,
            exclude_secure: true,
            include_scroll_metadata: true,
        }
    }

    /// Sets the maximum combined UTF-8 byte length of the snapshot fragment (`css` + `body` +
    /// `<style data-rune-static>` wrapper). Snapshots larger than `max_bytes` fail with
    /// [`StaticHtmlError::ExceedsMaxBytes`] rather than truncating mid-tag.
    #[inline]
    pub const fn max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Controls whether [`El::secure`](crate::El::secure) subtrees are omitted completely
    /// (`true`, default) or replaced by empty `aria-hidden="true"` layout placeholders (`false`).
    /// Secure text, passwords, masks, labels, and descendants are never emitted in either mode.
    #[inline]
    pub const fn exclude_secure(mut self, exclude: bool) -> Self {
        self.exclude_secure = exclude;
        self
    }

    /// Controls whether positive document scroll offsets are recorded as `data-rune-scroll-y` on
    /// the `[data-rune-static]` root element (default: `true`).
    #[inline]
    pub const fn include_scroll_metadata(mut self, include: bool) -> Self {
        self.include_scroll_metadata = include;
        self
    }
}

impl Default for StaticHtmlOptions {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// Failure returned when a runtime static HTML snapshot cannot be produced within bounds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StaticHtmlError {
    /// No visible elements were present in the laid-out frame.
    Empty,
    /// The serialized `<style data-rune-static>…</style>` + `[data-rune-static]` fragment
    /// exceeded [`StaticHtmlOptions::max_bytes`].
    ExceedsMaxBytes {
        /// Running UTF-8 byte length observed when serialization aborted (always `> max_bytes`).
        actual: usize,
        /// Configured byte cap from [`StaticHtmlOptions::max_bytes`].
        max_bytes: usize,
    },
}

impl fmt::Display for StaticHtmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("no visible laid-out elements to snapshot"),
            Self::ExceedsMaxBytes { actual, max_bytes } => {
                write!(
                    f,
                    "static HTML snapshot is {actual} bytes, exceeding max_bytes cap of {max_bytes}"
                )
            }
        }
    }
}

impl std::error::Error for StaticHtmlError {}

/// A captured `[data-rune-static]` static first-frame HTML and CSS snapshot of a laid-out frame.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticHtmlSnapshot {
    /// The `[data-rune-static]` root HTML fragment, matching CLI `--html` body output.
    pub body: String,
    /// The CSS stylesheet for `body`, starting with `BASE_CSS` and escaped for inline
    /// `<style data-rune-static>` embedding.
    pub css: String,
    /// Total number of HTML elements emitted in `body`.
    pub element_count: usize,
    /// Logical viewport `(width, height)` in CSS points at capture time.
    pub viewport: (f32, f32),
    /// Document vertical scroll position in CSS points (`0.0` outside `web_document` mode).
    pub scroll_y: f32,
    /// Visible horizontal scroll container offsets `(path, x)` in CSS points for `web_document`
    /// mode (secure and hidden subtrees are never included).
    pub scroll_x: Vec<(String, f32)>,
    /// Number of visible [`El::secure`](crate::El::secure) subtrees excluded or redacted.
    pub redacted_secure_count: usize,
}

impl StaticHtmlSnapshot {
    /// Exact UTF-8 byte length of [`Self::to_fragment`].
    #[inline]
    pub fn byte_len(&self) -> usize {
        STYLE_OPEN.len() + escape_style_text(&self.css).len() + STYLE_CLOSE.len() + self.body.len()
    }

    /// Returns `<style data-rune-static>…</style>` with defense-in-depth CSS escaping applied.
    pub fn style_tag(&self) -> String {
        let safe_css = escape_style_text(&self.css);
        let mut out = String::with_capacity(STYLE_OPEN.len() + safe_css.len() + STYLE_CLOSE.len());
        out.push_str(STYLE_OPEN);
        out.push_str(&safe_css);
        out.push_str(STYLE_CLOSE);
        out
    }

    /// Returns the self-contained `<style data-rune-static>…</style><… data-rune-static>…</…>`
    /// HTML fragment ready for `localStorage`, Cache API, or Service Worker storage and instant
    /// injection before wasm loads. Rune's web bridge automatically removes both `[data-rune-static]`
    /// nodes on `runepresent`, preserving scroll position and transferring focus.
    pub fn to_fragment(&self) -> String {
        let safe_css = escape_style_text(&self.css);
        let mut out = String::with_capacity(
            STYLE_OPEN.len() + safe_css.len() + STYLE_CLOSE.len() + self.body.len(),
        );
        out.push_str(STYLE_OPEN);
        out.push_str(&safe_css);
        out.push_str(STYLE_CLOSE);
        out.push_str(&self.body);
        out
    }

    /// Inserts this snapshot's stylesheet and body into `template` at `<!-- rune:css -->` and
    /// `<!-- rune:body -->` (or before `</head>` and after `<body…>`), matching CLI `--html`.
    pub fn into_template(&self, template: &str) -> String {
        fill_template(template, &self.css, &self.body)
    }
}

/// Neutralizes `<` (so `</style`, `</STYLE`, and `<!--` can never break out of `<style>`), NUL
/// bytes, and raw line breaks inside CSS text.
pub(crate) fn escape_style_text(css: &str) -> Cow<'_, str> {
    if css.bytes().all(|b| b != b'<' && b != 0 && b != b'\r' && b != b'\n') {
        return Cow::Borrowed(css);
    }
    let mut out = String::with_capacity(css.len() + 8);
    for ch in css.chars() {
        match ch {
            '<' => out.push_str("\\3c "),
            '\0' | '\r' | '\n' => {}
            _ => out.push(ch),
        }
    }
    Cow::Owned(out)
}

/// Puts the escaped stylesheet and body into `template` at `<!-- rune:css -->` and
/// `<!-- rune:body -->`; without those markers, before `</head>` and after `<body…>`.
pub(crate) fn fill_template(template: &str, css: &str, body: &str) -> String {
    let safe_css = escape_style_text(css);
    let style = [STYLE_OPEN, safe_css.as_ref(), STYLE_CLOSE].concat();
    let with_css = if let Some(at) = template.find(CSS_MARK) {
        [&template[..at], style.as_str(), &template[at + CSS_MARK.len()..]].concat()
    } else if let Some(at) = template.find("</head>") {
        [&template[..at], style.as_str(), &template[at..]].concat()
    } else {
        [style.as_str(), template].concat()
    };
    if let Some(at) = with_css.find(BODY_MARK) {
        return [&with_css[..at], body, &with_css[at + BODY_MARK.len()..]].concat();
    }
    let at = with_css.find("<body").and_then(|b| with_css[b..].find('>').map(|e| b + e + 1));
    match at {
        Some(at) => [&with_css[..at], body, &with_css[at..]].concat(),
        None => [with_css.as_str(), body].concat(),
    }
}

#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
impl RuntimeCore {
    /// Captures the current laid-out frame as a static `[data-rune-static]` HTML + CSS snapshot
    /// without mutating layout, viewport, scroll, or animations.
    pub(crate) fn snapshot_static_html(
        &self,
        opts: StaticHtmlOptions,
    ) -> Result<StaticHtmlSnapshot, StaticHtmlError> {
        let raw_scroll_y = self.page_scroll_y();
        let scroll_y = if raw_scroll_y.is_finite() && raw_scroll_y > 0.0 {
            raw_scroll_y
        } else {
            0.0
        };
        let scroll_attr = (opts.include_scroll_metadata && scroll_y > 0.0).then(|| {
            let mut attr = String::with_capacity(32);
            attr.push_str(" data-rune-scroll-y=\"");
            css::write_num(&mut attr, scroll_y);
            attr.push('"');
            attr
        });
        let wrapper_bytes = STYLE_OPEN.len() + STYLE_CLOSE.len();
        let export_base = wrapper_bytes
            + super::page::BASE_CSS.len()
            + scroll_attr.as_deref().map_or(0, str::len);
        let (nodes, redacted_secure_count) = self
            .export_nodes_with_limit(opts.exclude_secure, Some(opts.max_bytes), export_base)
            .map_err(|actual| StaticHtmlError::ExceedsMaxBytes {
                actual,
                max_bytes: opts.max_bytes,
            })?;
        if nodes.is_empty() {
            return Err(StaticHtmlError::Empty);
        }
        let width = if self.viewport.0.is_finite() && self.viewport.0 > 0.0 {
            self.viewport.0
        } else {
            1.0
        };
        let (body, css, element_count) = page_with_limit(
            &[(width, nodes)],
            Some(opts.max_bytes),
            wrapper_bytes,
            scroll_attr.as_deref(),
            true,
        )
        .map_err(|actual| StaticHtmlError::ExceedsMaxBytes {
            actual,
            max_bytes: opts.max_bytes,
        })?;
        let scroll_x = self.snapshot_scroll_x();
        Ok(StaticHtmlSnapshot {
            body,
            css,
            element_count,
            viewport: self.viewport,
            scroll_y,
            scroll_x,
            redacted_secure_count,
        })
    }

    fn snapshot_scroll_x(&self) -> Vec<(String, f32)> {
        if self.host.page.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < self.tree.nodes.len() {
            let n = &self.tree.nodes[i];
            let end = self.subtree_end(i);
            if !self.modal_member(i)
                || n.hidden()
                || self.subtree_exiting(i)
                || n.vis.opacity <= 0.01
                || n.is_secure()
            {
                i = end;
                continue;
            }
            if n.scroll_axes == crate::el::ScrollAxes::X
                && let Some(st) = self.scroll.scrolls.get(&n.id)
            {
                let x = st.x.offset as f32;
                if x.is_finite() && x > 0.0 {
                    out.push((n.path.to_string(), x));
                }
            }
            i += 1;
        }
        out
    }
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
