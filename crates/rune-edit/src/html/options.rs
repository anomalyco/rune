//! Options and value types for mapping HTML `<img>` elements to and from [`Mark::Pill`](crate::Mark::Pill).

/// Fallback pill label (`U+FFFC`, Object Replacement Character) substituted when an imported
/// HTML `<img>` element has no `alt` attribute or an empty label.
///
/// [`Mark::Pill`](crate::Mark::Pill) requires a non-empty byte range in
/// [`TextEdit::text`](crate::TextEdit::text); using `U+FFFC` gives image pills an atomic
/// placeholder that [`HtmlImage::pill_alt`] automatically strips back out on export.
pub const IMAGE_FALLBACK_LABEL: &str = "\u{fffc}";

/// A [`Mark::Pill`](crate::Mark::Pill) descriptor returned by an HTML `<img>` import callback.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HtmlPill {
    id: String,
    label: String,
}

/// Normalizes a pill label with [`TextEdit::replace_with_pill`](crate::TextEdit::replace_with_pill)'s
/// control/line-separator rule and substitutes [`IMAGE_FALLBACK_LABEL`] whenever empty.
fn normalize_pill_label(label: &str) -> String {
    if label.is_empty() {
        return IMAGE_FALLBACK_LABEL.to_owned();
    }
    let mut clean = String::with_capacity(label.len());
    for c in label.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            clean.push(' ');
        } else {
            clean.push(c);
        }
    }
    clean
}

impl HtmlPill {
    /// Creates an [`HtmlPill`] with the given app `id` and display `label`.
    ///
    /// Control characters and Unicode line/paragraph separators (`\u{2028}`, `\u{2029}`) in
    /// `label` are normalized to ASCII spaces (matching
    /// [`TextEdit::replace_with_pill`](crate::TextEdit::replace_with_pill)), and an empty `label`
    /// falls back to [`IMAGE_FALLBACK_LABEL`].
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        let raw = label.into();
        Self {
            id: id.into(),
            label: normalize_pill_label(&raw),
        }
    }

    /// Creates an [`HtmlPill`] with `id`, using `alt` as the normalized label when present and
    /// non-empty, or [`IMAGE_FALLBACK_LABEL`] otherwise.
    ///
    /// ```
    /// use rune_edit::{HtmlPill, IMAGE_FALLBACK_LABEL};
    ///
    /// let named = HtmlPill::from_alt("img:1", Some("diagram"));
    /// assert_eq!((named.id(), named.label()), ("img:1", "diagram"));
    ///
    /// let multiline = HtmlPill::from_alt("img:2", Some("line1\nline2"));
    /// assert_eq!(multiline.label(), "line1 line2");
    ///
    /// let unnamed = HtmlPill::from_alt("img:3", None);
    /// assert_eq!(unnamed.label(), IMAGE_FALLBACK_LABEL);
    ///
    /// let empty = HtmlPill::from_alt("img:4", Some(""));
    /// assert_eq!(empty.label(), IMAGE_FALLBACK_LABEL);
    /// ```
    pub fn from_alt(id: impl Into<String>, alt: Option<&str>) -> Self {
        Self {
            id: id.into(),
            label: normalize_pill_label(alt.unwrap_or("")),
        }
    }

    /// The [`Mark::Pill`](crate::Mark::Pill) identifier carried by this pill.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The plain-text label carried by this pill.
    pub fn label(&self) -> &str {
        &self.label
    }

    pub(crate) fn into_parts(self) -> (String, String) {
        (self.id, self.label)
    }
}

/// An HTML `<img>` descriptor returned by a [`Mark::Pill`](crate::Mark::Pill) export callback.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HtmlImage {
    src: String,
    alt: Option<String>,
}

impl HtmlImage {
    /// Creates an [`HtmlImage`] with the given `src` URL or URI and no `alt` attribute.
    ///
    /// During HTML export, empty/whitespace-only sources and active-script schemes
    /// (`javascript:`, `vbscript:`) are rejected and fall back to `<span data-pill="...">`.
    pub fn new(src: impl Into<String>) -> Self {
        Self {
            src: src.into(),
            alt: None,
        }
    }

    /// Sets an explicit `alt` attribute value on this image (including `alt=""` when empty).
    pub fn alt(mut self, alt: impl Into<String>) -> Self {
        self.alt = Some(alt.into());
        self
    }

    /// Sets `alt` from a pill's display `label`, omitting the `alt` attribute when `label` is
    /// empty or equals [`IMAGE_FALLBACK_LABEL`].
    ///
    /// ```
    /// use rune_edit::{HtmlImage, IMAGE_FALLBACK_LABEL};
    ///
    /// assert_eq!(HtmlImage::new("a.png").pill_alt("chart").alt_text(), Some("chart"));
    /// assert_eq!(HtmlImage::new("a.png").pill_alt("").alt_text(), None);
    /// assert_eq!(HtmlImage::new("a.png").pill_alt(IMAGE_FALLBACK_LABEL).alt_text(), None);
    /// ```
    pub fn pill_alt(mut self, label: &str) -> Self {
        self.alt = (!label.is_empty() && label != IMAGE_FALLBACK_LABEL).then(|| label.to_owned());
        self
    }

    /// The `src` attribute value for this image.
    pub fn src(&self) -> &str {
        &self.src
    }

    /// The `alt` attribute value for this image, or `None` if `alt` should be omitted.
    pub fn alt_text(&self) -> Option<&str> {
        self.alt.as_deref()
    }
}

/// Default no-op image importer type parameter for [`HtmlOptions`].
pub type NoHtmlImportImage = fn(&str, Option<&str>) -> Option<HtmlPill>;

/// Default no-op image exporter type parameter for [`HtmlOptions`].
pub type NoHtmlExportImage = fn(&str, &str) -> Option<HtmlImage>;

/// Configuration for HTML import, paste, and export on [`TextEdit`](crate::TextEdit).
///
/// Built with chaining methods so fields can grow without breaking callers.
#[derive(Clone, Copy)]
pub struct HtmlOptions<I = NoHtmlImportImage, E = NoHtmlExportImage> {
    pub(crate) allow_color: bool,
    pub(crate) keep_pills: Option<bool>,
    pub(crate) import_image: Option<I>,
    pub(crate) export_image: Option<E>,
}

impl<I, E> std::fmt::Debug for HtmlOptions<I, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HtmlOptions")
            .field("allow_color", &self.allow_color)
            .field("keep_pills", &self.keep_pills)
            .field("has_import_image", &self.import_image.is_some())
            .field("has_export_image", &self.export_image.is_some())
            .finish()
    }
}

impl HtmlOptions {
    /// Creates default HTML options: text colour disabled, default `<span data-pill>` handling
    /// (kept by [`TextEdit::from_html_with`](crate::TextEdit::from_html_with), dropped by
    /// [`TextEdit::paste_html_with`](crate::TextEdit::paste_html_with)), and no `<img>` callbacks.
    pub const fn new() -> Self {
        Self {
            allow_color: false,
            keep_pills: None,
            import_image: None,
            export_image: None,
        }
    }
}

impl Default for HtmlOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl<I, E> HtmlOptions<I, E> {
    /// Keep or strip CSS `style="color:..."` and `<font color>` text colours when constructing a
    /// field with [`TextEdit::from_html_with`](crate::TextEdit::from_html_with).
    ///
    /// [`TextEdit::paste_html_with`](crate::TextEdit::paste_html_with) always respects the target
    /// field's own [`allow_color`](crate::TextEdit::allow_color) /
    /// [`allow_marks`](crate::TextEdit::allow_marks) policy.
    pub const fn allow_color(mut self, on: bool) -> Self {
        self.allow_color = on;
        self
    }

    /// Keep or strip `<span data-pill="...">` elements during HTML import or paste.
    ///
    /// When unset, [`TextEdit::from_html_with`](crate::TextEdit::from_html_with) defaults to
    /// `true` and [`TextEdit::paste_html_with`](crate::TextEdit::paste_html_with) defaults to
    /// `false`. Pills returned by [`Self::import_images`] are always kept regardless of this flag.
    pub const fn keep_pills(mut self, on: bool) -> Self {
        self.keep_pills = Some(on);
        self
    }

    /// Maps each `<img src="..." alt="...">` element encountered during import or paste to a
    /// [`Mark::Pill`](crate::Mark::Pill). Returning `None` skips the image.
    pub fn import_images<F>(self, f: F) -> HtmlOptions<F, E>
    where
        F: FnMut(&str, Option<&str>) -> Option<HtmlPill>,
    {
        HtmlOptions {
            allow_color: self.allow_color,
            keep_pills: self.keep_pills,
            import_image: Some(f),
            export_image: self.export_image,
        }
    }

    /// Maps each [`Mark::Pill`](crate::Mark::Pill) encountered during export to an
    /// `<img src="..." alt="...">` element. Returning `None` (or an image with an empty or unsafe
    /// `src`) falls back to `<span data-pill="...">`.
    pub fn export_images<G>(self, f: G) -> HtmlOptions<I, G>
    where
        G: FnMut(&str, &str) -> Option<HtmlImage>,
    {
        HtmlOptions {
            allow_color: self.allow_color,
            keep_pills: self.keep_pills,
            import_image: self.import_image,
            export_image: Some(f),
        }
    }
}
