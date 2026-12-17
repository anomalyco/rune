//! System search indexing (CoreSpotlight on macOS) and routing opened search results back into
//! the app through [`App::on_spotlight_open`](crate::App::on_spotlight_open).
//!
//! Apps build searchable entries with [`SpotlightItem`] and publish or remove them with
//! [`spotlight_index`], [`spotlight_delete`], [`spotlight_delete_domain`],
//! [`spotlight_delete_all`], [`spotlight_replace_domain`], and
//! [`spotlight_replace_domain_then`]. Indexing dispatches asynchronously to macOS
//! `CSSearchableIndex` without blocking the UI thread.
//!
//! When the person opens an indexed result from Spotlight, macOS delivers an `NSUserActivity` of
//! type `CSSearchableItemActionType` (`"com.apple.corespotlightitem"`) to the application
//! delegate's `application:continueUserActivity:restorationHandler:`; Rune extracts
//! `CSSearchableItemActivityIdentifier` and delivers the item's identifier to the app's
//! [`App::on_spotlight_open`](crate::App::on_spotlight_open) hook, buffering launch-time opens
//! until the first listening window starts.
//!
//! On non-macOS targets (Windows, Linux, web, Android, iOS) [`spotlight_available`] returns
//! `false` and indexing/deletion calls validate arguments then return
//! [`SpotlightError::Unsupported`] with zero native overhead. Headless runs validate arguments
//! and succeed as a no-op without touching the system index.

use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod queue;

/// Default Uniform Type Identifier used when [`SpotlightItem::content_type`] is not set
/// (`UTTypeContent` / `"public.content"`).
pub const DEFAULT_CONTENT_TYPE: &str = "public.content";

/// Apple CoreSpotlight `CSSearchableItemActionType` string fallback.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const SPOTLIGHT_ACTION_TYPE: &str = "com.apple.corespotlightitem";

/// Apple CoreSpotlight `CSSearchableItemActivityIdentifier` `userInfo` key fallback.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub const SPOTLIGHT_ACTIVITY_ID_KEY: &str = "kCSSearchableItemActivityIdentifier";

/// PNG 8-byte magic signature checked by [`SpotlightItem::validate`] when
/// [`SpotlightItem::thumbnail_png`] is set.
#[doc(hidden)] pub const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::OnSpotlightOpen;

/// Why a Spotlight indexing or deletion call could not be performed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpotlightError {
    /// Spotlight indexing is unsupported on this platform (non-macOS) or unavailable on this
    /// machine (`CSSearchableIndex.isIndexingAvailable` is false or `CoreSpotlight.framework`
    /// could not be loaded).
    Unsupported,
    /// An item, identifier, or domain failed validation before reaching the system index.
    Invalid(String),
    /// The platform Spotlight backend rejected or could not build the request.
    Failed(String),
}

impl std::fmt::Display for SpotlightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("Spotlight indexing is unavailable on this platform"),
            Self::Invalid(why) => write!(f, "invalid Spotlight input: {why}"),
            Self::Failed(why) => write!(f, "Spotlight operation failed: {why}"),
        }
    }
}

impl std::error::Error for SpotlightError {}

/// One searchable item submitted to the system search index (macOS CoreSpotlight).
///
/// Build with [`SpotlightItem::new`] and chain optional metadata builders. Strings are
/// normalized on set: NUL bytes are stripped, surrounding whitespace is trimmed, empty optional
/// fields are cleared, and keywords are trimmed, filtered, and deduplicated in insertion order.
///
/// ```
/// use rune::SpotlightItem;
///
/// let item = SpotlightItem::new("doc:42", "Quarterly Plan")
///     .domain("com.example.notes.docs")
///     .description("Q4 roadmap and deliverables")
///     .keywords(["roadmap", "q4", "plan"]);
/// assert_eq!(item.id(), "doc:42");
/// assert_eq!(item.title(), "Quarterly Plan");
/// assert!(item.validate().is_ok());
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpotlightItem {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub title: String,
    #[doc(hidden)] pub domain: Option<String>,
    #[doc(hidden)] pub description: Option<String>,
    #[doc(hidden)] pub keywords: Vec<String>,
    #[doc(hidden)] pub content_type: String,
    #[doc(hidden)] pub thumbnail_png: Option<Vec<u8>>,
    #[doc(hidden)] pub thumbnail_url: Option<String>,
    #[doc(hidden)] pub expiration_unix_secs: Option<i64>,
}

impl SpotlightItem {
    /// Creates a searchable item with its unique identifier (`uniqueIdentifier`) and display
    /// title (`title`).
    ///
    /// Both values are trimmed and stripped of NUL bytes; [`spotlight_index`] rejects items whose
    /// normalized `id` or `title` is empty.
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: normalize_text(&id.into()),
            title: normalize_text(&title.into()),
            domain: None,
            description: None,
            keywords: Vec::new(),
            content_type: DEFAULT_CONTENT_TYPE.to_owned(),
            thumbnail_png: None,
            thumbnail_url: None,
            expiration_unix_secs: None,
        }
    }

    /// Sets the item's grouping domain (`domainIdentifier`), enabling bulk removal with
    /// [`spotlight_delete_domain`]. Empty or whitespace-only values clear the domain.
    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = normalize_optional(&domain.into());
        self
    }

    /// Sets the item's summary text shown below the title in Spotlight (`contentDescription`).
    /// Empty or whitespace-only values clear the description.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = normalize_optional(&description.into());
        self
    }

    /// Appends one search keyword (`keywords`). Empty, whitespace-only, or duplicate keywords
    /// are ignored while preserving insertion order.
    pub fn keyword(mut self, keyword: impl Into<String>) -> Self {
        if let Some(word) = normalize_optional(&keyword.into())
            && !self.keywords.iter().any(|existing| existing == &word)
        {
            self.keywords.push(word);
        }
        self
    }

    /// Appends search keywords (`keywords`). Empty, whitespace-only, or duplicate entries are
    /// ignored while preserving insertion order.
    pub fn keywords<I, S>(mut self, keywords: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for kw in keywords {
            self = self.keyword(kw);
        }
        self
    }

    /// Sets the Uniform Type Identifier (`UTType` / `contentType`), such as `"public.text"` or
    /// `"public.image"`. Empty or whitespace-only values reset to [`DEFAULT_CONTENT_TYPE`]
    /// (`"public.content"`).
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = normalize_optional(&content_type.into())
            .unwrap_or_else(|| DEFAULT_CONTENT_TYPE.to_owned());
        self
    }

    /// Attaches inline PNG bytes for the item's Spotlight preview (`thumbnailData`). An empty
    /// buffer clears the thumbnail.
    pub fn thumbnail_png(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        let bytes = bytes.into();
        self.thumbnail_png = (!bytes.is_empty()).then_some(bytes);
        self
    }

    /// Sets a local `file://` URL or absolute POSIX path for the item's Spotlight thumbnail
    /// (`thumbnailURL`). Empty or whitespace-only values clear the URL.
    pub fn thumbnail_url(mut self, url: impl Into<String>) -> Self {
        self.thumbnail_url = normalize_optional(&url.into());
        self
    }

    /// Sets when Spotlight should expire and remove this item (`expirationDate`).
    pub fn expiration(mut self, at: SystemTime) -> Self {
        self.expiration_unix_secs = Some(system_time_to_unix_secs(at));
        self
    }

    /// The normalized unique identifier (`uniqueIdentifier`).
    pub fn id(&self) -> &str { &self.id }

    /// The normalized display title (`title`).
    pub fn title(&self) -> &str { &self.title }

    /// The optional normalized domain identifier (`domainIdentifier`).
    pub fn domain_id(&self) -> Option<&str> { self.domain.as_deref() }

    /// The optional normalized description (`contentDescription`).
    pub fn description_text(&self) -> Option<&str> { self.description.as_deref() }

    /// The normalized, deduplicated keyword list.
    pub fn keyword_list(&self) -> &[String] { &self.keywords }

    /// The normalized Uniform Type Identifier (defaults to [`DEFAULT_CONTENT_TYPE`]).
    pub fn content_type_id(&self) -> &str { &self.content_type }

    /// The optional inline PNG thumbnail bytes.
    pub fn thumbnail_png_bytes(&self) -> Option<&[u8]> { self.thumbnail_png.as_deref() }

    /// The optional local thumbnail URL or path.
    pub fn thumbnail_url_str(&self) -> Option<&str> { self.thumbnail_url.as_deref() }

    /// The optional expiration timestamp as seconds relative to the Unix epoch.
    pub fn expiration_unix_secs(&self) -> Option<i64> { self.expiration_unix_secs }

    /// Validates this item before indexing.
    ///
    /// Checks that `id` and `title` are non-empty, `content_type` contains no whitespace or
    /// control characters, `thumbnail_png` (when present) starts with a PNG signature, and
    /// `thumbnail_url` (when present) is a local `file://` URL or absolute path.
    pub fn validate(&self) -> Result<(), SpotlightError> {
        if self.id.is_empty() {
            return Err(SpotlightError::Invalid("spotlight item id must not be empty".into()));
        }
        if self.title.is_empty() {
            return Err(SpotlightError::Invalid("spotlight item title must not be empty".into()));
        }
        if self.content_type.is_empty()
            || self.content_type.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(SpotlightError::Invalid(
                "spotlight content_type must be a valid Uniform Type Identifier".into(),
            ));
        }
        if let Some(png) = &self.thumbnail_png
            && !is_valid_png_header(png)
        {
            return Err(SpotlightError::Invalid(
                "spotlight thumbnail_png must be PNG-encoded bytes".into(),
            ));
        }
        if let Some(url) = &self.thumbnail_url
            && !is_valid_thumbnail_url(url)
        {
            return Err(SpotlightError::Invalid(
                "spotlight thumbnail_url must be a local file:// URL or absolute path".into(),
            ));
        }
        Ok(())
    }
}

/// Whether Spotlight indexing is available in this process now.
///
/// Returns `true` on macOS when not running headless, `CoreSpotlight.framework` is loaded, and
/// `CSSearchableIndex.isIndexingAvailable` reports `YES`. Returns `false` on headless runs and
/// all other platforms.
pub fn spotlight_available() -> bool {
    if crate::app::is_headless() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        macos::is_available()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Adds or updates `items` in the system Spotlight index.
///
/// Validates every item first (on every platform). On macOS, dispatches asynchronously to
/// `CSSearchableIndex.defaultSearchableIndex` without blocking the UI thread; returns
/// [`SpotlightError::Unsupported`] if indexing is unavailable on the current machine or on
/// non-macOS platforms. Headless runs validate inputs and return `Ok(())` without touching the
/// system index.
pub fn spotlight_index(items: &[SpotlightItem]) -> Result<(), SpotlightError> {
    for item in items {
        item.validate()?;
    }
    if crate::app::is_headless() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        macos::index(items)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = items;
        Err(SpotlightError::Unsupported)
    }
}

/// Removes indexed Spotlight items matching `ids`.
///
/// Validates that every identifier is non-empty after normalization. Dispatches asynchronously to
/// `CSSearchableIndex.deleteSearchableItemsWithIdentifiers:completionHandler:` on macOS;
/// returns [`SpotlightError::Unsupported`] when unavailable or on non-macOS platforms.
pub fn spotlight_delete<I, S>(ids: I) -> Result<(), SpotlightError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let normalized = validate_ids(ids)?;
    if crate::app::is_headless() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        macos::delete(&normalized)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = normalized;
        Err(SpotlightError::Unsupported)
    }
}

/// Removes all indexed Spotlight items belonging to `domain`.
///
/// Validates that `domain` is non-empty after normalization. Dispatches asynchronously to
/// `CSSearchableIndex.deleteSearchableItemsWithDomainIdentifiers:completionHandler:` on macOS;
/// returns [`SpotlightError::Unsupported`] when unavailable or on non-macOS platforms.
pub fn spotlight_delete_domain(domain: &str) -> Result<(), SpotlightError> {
    let domain = validate_domain(domain)?;
    if crate::app::is_headless() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        macos::delete_domain(&domain)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = domain;
        Err(SpotlightError::Unsupported)
    }
}

/// Removes every Spotlight item indexed by this app.
///
/// Dispatches asynchronously to `CSSearchableIndex.deleteAllSearchableItemsWithCompletionHandler:`
/// on macOS; returns [`SpotlightError::Unsupported`] when unavailable or on non-macOS platforms.
pub fn spotlight_delete_all() -> Result<(), SpotlightError> {
    if crate::app::is_headless() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        macos::delete_all()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(SpotlightError::Unsupported)
    }
}

/// Replaces all indexed Spotlight items in `domain` with `items`, serializing domain deletion
/// before item indexing.
///
/// Validates `domain` and every item in `items` before dispatching. Items without an explicit
/// [`SpotlightItem::domain`] inherit `domain`; items that already set a domain (such as a
/// hierarchical CoreSpotlight subdomain under `domain`) keep it. On macOS, domain deletion
/// completes on `CSSearchableIndex` before `items` are indexed, and consecutive calls execute
/// in FIFO order; if deletion fails, `items` are not indexed and the error is logged to stderr.
///
/// Use [`spotlight_replace_domain_then`] to receive the asynchronous completion
/// `Result<(), SpotlightError>`. Headless runs validate inputs and succeed as a no-op; non-macOS
/// targets validate inputs and return [`SpotlightError::Unsupported`].
pub fn spotlight_replace_domain(
    domain: impl AsRef<str>,
    items: &[SpotlightItem],
) -> Result<(), SpotlightError> {
    spotlight_replace_domain_then(domain, items, |result| {
        if let Err(err) = result {
            eprintln!("rune: spotlight replace_domain failed: {err}");
        }
    })
}

/// Replaces all indexed Spotlight items in `domain` with `items`, invoking `on_done` once the
/// serialized delete-then-index sequence finishes.
///
/// Validates `domain` and every item in `items` synchronously before touching the system index.
/// If synchronous validation fails, a platform item cannot be constructed, Spotlight is
/// unavailable, or the target platform is not macOS, returns `Err(...)` without invoking
/// `on_done`. When `Ok(())` is returned, `on_done`
/// is invoked exactly once with the final outcome:
///
/// - In headless runs, `on_done(Ok(()))` is invoked synchronously without touching the system
///   index.
/// - On macOS, `CSSearchableIndex` deletes `domain` first and indexes `items` only after
///   deletion succeeds (skipping the index step when `items` is empty). `on_done` runs on
///   CoreSpotlight's completion thread with `Ok(())` or `Err(SpotlightError::Failed(_))`.
///   Items without an explicit [`SpotlightItem::domain`] inherit `domain`, while items with an
///   explicit domain (including hierarchical subdomains) keep it.
pub fn spotlight_replace_domain_then(
    domain: impl AsRef<str>,
    items: &[SpotlightItem],
    on_done: impl FnOnce(Result<(), SpotlightError>) + Send + 'static,
) -> Result<(), SpotlightError> {
    replace_domain_with_headless(domain.as_ref(), items, crate::app::is_headless(), on_done)
}

#[doc(hidden)] pub fn replace_domain_with_headless(
    domain: &str,
    items: &[SpotlightItem],
    headless: bool,
    on_done: impl FnOnce(Result<(), SpotlightError>) + Send + 'static,
) -> Result<(), SpotlightError> {
    let domain = validate_domain(domain)?;
    for item in items {
        item.validate()?;
    }
    if headless {
        on_done(Ok(()));
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        macos::replace_domain(domain, items, Box::new(on_done))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (domain, on_done);
        Err(SpotlightError::Unsupported)
    }
}

/// Resolves the `domainIdentifier` used when indexing `item`, falling back to `default_domain`
/// when `item` has no explicit domain set.
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn effective_domain<'a>(
    item: &'a SpotlightItem,
    default_domain: Option<&'a str>,
) -> Option<&'a str> {
    item.domain.as_deref().or(default_domain)
}

#[doc(hidden)] pub fn normalize_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.as_bytes().contains(&0) {
        trimmed.replace('\0', "").trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[doc(hidden)] pub fn normalize_optional(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.as_bytes().contains(&0) {
        let cleaned = trimmed.replace('\0', "");
        let cleaned = cleaned.trim();
        (!cleaned.is_empty()).then(|| cleaned.to_owned())
    } else {
        Some(trimmed.to_owned())
    }
}

#[doc(hidden)] pub fn is_valid_png_header(bytes: &[u8]) -> bool {
    bytes.len() >= PNG_SIGNATURE.len() && bytes[..PNG_SIGNATURE.len()] == PNG_SIGNATURE
}

#[doc(hidden)] pub fn is_valid_thumbnail_url(url: &str) -> bool {
    if url.chars().any(char::is_control) {
        return false;
    }
    if let Some(rest) = url.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        return rest.starts_with('/') && rest.len() > 1;
    }
    url.starts_with('/') && url.len() > 1
}

#[doc(hidden)] pub fn system_time_to_unix_secs(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_secs()).unwrap_or(i64::MAX),
        Err(err) => {
            let secs = err.duration().as_secs();
            i64::try_from(secs).map_or(i64::MIN, |v| -v)
        }
    }
}

#[doc(hidden)] pub fn validate_ids<I, S>(ids: I) -> Result<Vec<String>, SpotlightError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let ids = ids.into_iter();
    let mut out = Vec::with_capacity(ids.size_hint().0);
    for raw in ids {
        out.push(validate_id(raw.as_ref())?);
    }
    Ok(out)
}

/// Non-generic per-item body of `validate_ids`.
#[doc(hidden)] pub fn validate_id(raw: &str) -> Result<String, SpotlightError> {
    let id = normalize_text(raw);
    if id.is_empty() {
        return Err(invalid("spotlight item id must not be empty"));
    }
    Ok(id)
}

#[doc(hidden)] pub fn validate_domain(domain: &str) -> Result<String, SpotlightError> {
    let domain = normalize_text(domain);
    if domain.is_empty() {
        return Err(invalid("spotlight domain must not be empty"));
    }
    Ok(domain)
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn invalid(message: &'static str) -> SpotlightError {
    SpotlightError::Invalid(message.to_owned())
}
