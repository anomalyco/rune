use std::borrow::Cow;
use std::fmt;
use crate::el::Tx;

/// Default maximum combined UTF-8 byte length for a runtime static HTML/CSS snapshot (512 KiB).
pub const DEFAULT_STATIC_HTML_MAX_BYTES: usize = 512 * 1024;

#[doc(hidden)] pub const STYLE_OPEN: &str = "<style data-rune-static>";
#[doc(hidden)] pub const STYLE_CLOSE: &str = "</style>";
#[doc(hidden)] pub const CSS_MARK: &str = "<!-- rune:css -->";
#[doc(hidden)] pub const BODY_MARK: &str = "<!-- rune:body -->";

/// Deferred callback for [`Tx::snapshot_static_html`](crate::Tx::snapshot_static_html) and
/// [`Tx::snapshot_static_html_erased`](crate::Tx::snapshot_static_html_erased).
#[doc(hidden)] pub type StaticHtmlReadFn = Box<
    dyn FnOnce(
        crate::states::States<'_>,
        Result<StaticHtmlSnapshot, StaticHtmlError>,
        &mut Tx,
    ),
>;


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
#[non_exhaustive]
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
    /// The static HTML snapshot exporter is not compiled in.
    ///
    /// Returned when `rune` is built with `default-features = false` without enabling
    /// `static-html-snapshot` or `headless` (including `devtools` / `tooling`), or when the
    /// snapshot hook has not been registered.
    FeatureDisabled,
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
            Self::FeatureDisabled => f.write_str(
                "static HTML snapshot exporter is not compiled in; enable the `static-html-snapshot` Cargo feature on `rune`",
            ),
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
#[doc(hidden)] pub fn escape_style_text(css: &str) -> Cow<'_, str> {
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
#[doc(hidden)] pub fn fill_template(template: &str, css: &str, body: &str) -> String {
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
