//! Offered MIME assembly and RFC 2483 `text/uri-list` encoding for Wayland drag sources.

use std::path::PathBuf;
use std::sync::Arc;

/// Standard MIME types emitted for built-in `DragItem` payloads, shared with the clipboard.
pub(crate) use crate::clipboard::mime::{MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST};

/// `wl_data_device_manager::dnd_action` bit constants (from `wayland.xml`).
pub(crate) const DND_ACTION_NONE: u32 = 0;
pub(crate) const DND_ACTION_COPY: u32 = 1;
pub(crate) const DND_ACTION_MOVE: u32 = 2;
pub(crate) const DND_ACTION_ASK: u32 = 4;

type LazyFn = Arc<dyn Fn() -> Option<Arc<[u8]>> + Send + Sync>;

/// Shared on-demand payload producer used for promised files (`text/uri-list`); compares equal
/// by pointer identity.
#[derive(Clone)]
pub(crate) struct LazyPayload(LazyFn);

impl LazyPayload {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn new(f: impl Fn() -> Option<Arc<[u8]>> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// Invokes the lazy producer and returns its encoded bytes, or `None` if production failed.
    #[cfg_attr(not(any(test, x11, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn resolve(&self) -> Option<Arc<[u8]>> {
        (self.0)()
    }
}

impl std::fmt::Debug for LazyPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LazyPayload(..)")
    }
}

impl PartialEq for LazyPayload {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for LazyPayload {}

/// Payload handed to a Wayland background pipe writer: either eager bytes or a lazy producer
/// resolved on the writer thread once the drop target actually asks for the MIME type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OfferedPayload {
    Bytes(Arc<[u8]>),
    Lazy(LazyPayload),
}

impl OfferedPayload {
    /// Returns the eager byte slice when already materialized, or `None` for a lazy offer.
    #[cfg(test)]
    pub(crate) fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_ref()),
            Self::Lazy(_) => None,
        }
    }

    /// Returns the payload bytes, invoking the lazy producer if needed.
    #[cfg_attr(not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn resolve(&self) -> Option<Arc<[u8]>> {
        match self {
            Self::Bytes(b) => Some(Arc::clone(b)),
            Self::Lazy(producer) => producer.resolve(),
        }
    }
}

/// One offered MIME type and its shared immutable byte payload (or lazy promise producer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfferedMime {
    pub mime: String,
    pub bytes: Arc<[u8]>,
    pub lazy: Option<LazyPayload>,
}

impl OfferedMime {
    pub(crate) fn eager(mime: String, bytes: Arc<[u8]>) -> Self {
        Self { mime, bytes, lazy: None }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn lazy(mime: String, producer: LazyPayload) -> Self {
        Self { mime, bytes: Arc::from([]), lazy: Some(producer) }
    }

    pub(crate) fn to_payload(&self) -> OfferedPayload {
        match &self.lazy {
            Some(producer) => OfferedPayload::Lazy(producer.clone()),
            None => OfferedPayload::Bytes(Arc::clone(&self.bytes)),
        }
    }
}

/// Maps [`crate::drag_out::DragOperations`] to the Wayland `wl_data_device_manager::dnd_action`
/// bitmask (`copy`, `move`, and `ask`). Wayland's `wl_data_device` protocol has no Link action.
#[inline]
pub(crate) const fn dnd_action_mask(ops: crate::drag_out::DragOperations) -> u32 {
    let mut mask = DND_ACTION_NONE;
    if ops.contains(crate::drag_out::DragOperation::Copy) {
        mask |= DND_ACTION_COPY;
    }
    if ops.contains(crate::drag_out::DragOperation::Move) {
        mask |= DND_ACTION_MOVE;
    }
    if ops.contains(crate::drag_out::DragOperation::Ask) {
        mask |= DND_ACTION_ASK;
    }
    mask
}

/// Encodes local absolute paths as an RFC 2483 `text/uri-list` payload (`file://...\r\n`),
/// percent-encoding raw path bytes on Unix (UTF-8 bytes elsewhere). Skips empty, non-absolute,
/// or NUL-containing paths. Shared with the clipboard and X11 drag sources (`clipboard::uri_list`).
pub(crate) use crate::clipboard::uri_list::encode as encode_uri_list;

/// Assembles the ordered, deduplicated list of offered MIME entries for a Wayland drag source.
///
/// - Preserves explicit `custom` entries in insertion order (later duplicates replace in place).
/// - Appends built-in `text/uri-list` (from `paths`), `image/png` (from `png`), and
///   `text/plain;charset=utf-8` + `text/plain` (from `plain_text`, or path fallback) only when
///   not already supplied by an explicit custom entry, so no duplicate `wl_data_source.offer` is
///   ever emitted.
pub(crate) fn assemble_offers<'a>(
    custom: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    paths: &[PathBuf],
    png: Option<&[u8]>,
    plain_text: Option<&str>,
) -> Vec<OfferedMime> {
    let mut offers: Vec<OfferedMime> = Vec::new();
    for (mime, bytes) in custom {
        if let Some(existing) = offers.iter_mut().find(|o| o.mime == mime) {
            existing.bytes = Arc::from(bytes);
            existing.lazy = None;
        } else {
            offers.push(OfferedMime::eager(mime.to_owned(), Arc::from(bytes)));
        }
    }
    let has = |offers: &[OfferedMime], mime: &str| offers.iter().any(|o| o.mime == mime);

    if !paths.is_empty() && !has(&offers, MIME_URI_LIST) {
        let uri_list = encode_uri_list(paths);
        if !uri_list.is_empty() {
            offers.push(OfferedMime::eager(MIME_URI_LIST.to_owned(), Arc::from(uri_list)));
        }
    }
    if let Some(png_bytes) = png
        && !png_bytes.is_empty()
        && !has(&offers, MIME_PNG)
    {
        offers.push(OfferedMime::eager(MIME_PNG.to_owned(), Arc::from(png_bytes)));
    }

    let needs_utf8 = !has(&offers, MIME_TEXT_UTF8);
    let needs_plain = !has(&offers, MIME_TEXT_PLAIN);
    if needs_utf8 || needs_plain {
        let fallback_text = if plain_text.is_none() && !paths.is_empty() {
            Some(join_paths_newline(paths))
        } else {
            None
        };
        if let Some(text) = plain_text.or(fallback_text.as_deref()) {
            let shared: Arc<[u8]> = Arc::from(text.as_bytes());
            match (needs_utf8, needs_plain) {
                (true, true) => {
                    offers.push(OfferedMime::eager(MIME_TEXT_UTF8.to_owned(), Arc::clone(&shared)));
                    offers.push(OfferedMime::eager(MIME_TEXT_PLAIN.to_owned(), shared));
                }
                (true, false) => {
                    offers.push(OfferedMime::eager(MIME_TEXT_UTF8.to_owned(), shared));
                }
                (false, true) => {
                    offers.push(OfferedMime::eager(MIME_TEXT_PLAIN.to_owned(), shared));
                }
                (false, false) => {}
            }
        }
    }

    offers
}

fn join_paths_newline(paths: &[PathBuf]) -> String {
    let cap = paths.iter().map(|p| p.as_os_str().len()).sum::<usize>()
        + paths.len().saturating_sub(1);
    let mut out = String::with_capacity(cap);
    for (i, path) in paths.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&path.to_string_lossy());
    }
    out
}

/// Assembles offered Wayland MIME entries from a `DragItem`.
///
/// Explicit `DragItem::data` entries keep their insertion order and take precedence over colliding
/// built-in MIME types (`text/uri-list`, `image/png`, `text/plain;charset=utf-8`, `text/plain`),
/// matching macOS and Windows with zero duplicate offers. When promised files are attached,
/// `text/uri-list` is offered lazily so promise writers run only when a receiver reads the drop.
pub(crate) fn offers_from_item(item: &crate::drag_out::DragItem) -> Vec<OfferedMime> {
    let url = item.paths().is_empty().then(|| item.url_str()).flatten();
    let effective_text = item.plain_text().or(url);
    if item.promises().is_empty() {
        let mut offers = assemble_offers(item.custom_data(), item.paths(), item.png_data(), effective_text);
        if let Some(url) = url
            && !offers.iter().any(|o| o.mime == MIME_URI_LIST)
            && let Some(uri_list) = crate::clipboard::uri_list::encode_url(url)
        {
            let insert_at = item.custom_data().len().min(offers.len());
            offers.insert(
                insert_at,
                OfferedMime::eager(MIME_URI_LIST.to_owned(), Arc::from(uri_list)),
            );
        }
        return offers;
    }
    let has_custom_uri_list = item.custom_data().any(|(m, _)| m == MIME_URI_LIST);
    let mut offers = assemble_offers(
        item.custom_data(),
        if has_custom_uri_list { item.paths() } else { &[] },
        item.png_data(),
        item.plain_text(),
    );
    #[cfg(not(target_arch = "wasm32"))]
    if !has_custom_uri_list {
        let existing = item.paths().to_vec();
        let promises = item.promises().to_vec();
        let cached: Arc<std::sync::OnceLock<Option<Arc<[u8]>>>> = Arc::new(std::sync::OnceLock::new());
        let lazy = LazyPayload::new(move || {
            cached
                .get_or_init(|| crate::drag_out::promise::stage_for_uri_list(&existing, &promises))
                .clone()
        });
        let insert_at = item.custom_data().len().min(offers.len());
        offers.insert(insert_at, OfferedMime::lazy(MIME_URI_LIST.to_owned(), lazy));
    }
    if item.plain_text().is_none() && !item.paths().is_empty() {
        let needs_utf8 = !offers.iter().any(|o| o.mime == MIME_TEXT_UTF8);
        let needs_plain = !offers.iter().any(|o| o.mime == MIME_TEXT_PLAIN);
        if needs_utf8 || needs_plain {
            let shared: Arc<[u8]> = Arc::from(join_paths_newline(item.paths()).into_bytes());
            match (needs_utf8, needs_plain) {
                (true, true) => {
                    offers.push(OfferedMime::eager(MIME_TEXT_UTF8.to_owned(), Arc::clone(&shared)));
                    offers.push(OfferedMime::eager(MIME_TEXT_PLAIN.to_owned(), shared));
                }
                (true, false) => {
                    offers.push(OfferedMime::eager(MIME_TEXT_UTF8.to_owned(), shared));
                }
                (false, true) => {
                    offers.push(OfferedMime::eager(MIME_TEXT_PLAIN.to_owned(), shared));
                }
                (false, false) => {}
            }
        }
    }
    offers
}