//! Offered MIME assembly and RFC 2483 `text/uri-list` encoding for Wayland drag sources.

use std::path::PathBuf;
use std::sync::Arc;

/// Standard MIME types emitted for built-in `DragItem` payloads, shared with the clipboard.
#[doc(hidden)] pub use rune_transfer::clipboard::mime::{MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST};
#[doc(hidden)] pub use super::file_transfer::MIME_PORTAL_FILETRANSFER;

/// `wl_data_device_manager::dnd_action` bit constants (from `wayland.xml`).
#[doc(hidden)] pub const DND_ACTION_NONE: u32 = 0;
#[doc(hidden)] pub const DND_ACTION_COPY: u32 = 1;
#[doc(hidden)] pub const DND_ACTION_MOVE: u32 = 2;
#[doc(hidden)] pub const DND_ACTION_ASK: u32 = 4;

#[doc(hidden)] pub type LazyFn = Arc<dyn Fn() -> Option<Arc<[u8]>> + Send + Sync>;

/// Shared on-demand payload producer used for promised files (`text/uri-list`); compares equal
/// by pointer identity.
#[derive(Clone)]
#[doc(hidden)] pub struct LazyPayload(LazyFn);

impl LazyPayload {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn new(f: impl Fn() -> Option<Arc<[u8]>> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// Invokes the lazy producer and returns its encoded bytes, or `None` if production failed.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn resolve(&self) -> Option<Arc<[u8]>> {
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

/// Payload handed to a Wayland background pipe writer: eager bytes, a buffered lazy producer
/// (promised files / portal), or a bounded streaming custom MIME producer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OfferedPayload {
    Bytes(Arc<[u8]>),
    Lazy(LazyPayload),
    Stream(rune_transfer::drag_out::LazyDragData),
}

impl OfferedPayload {
    /// Returns the eager byte slice when already materialized, or `None` for a lazy/streaming offer.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_ref()),
            Self::Lazy(_) | Self::Stream(_) => None,
        }
    }

    /// Returns the payload bytes, invoking the lazy producer if needed.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn resolve(&self) -> Option<Arc<[u8]>> {
        match self {
            Self::Bytes(b) => Some(Arc::clone(b)),
            Self::Lazy(producer) => producer.resolve(),
            Self::Stream(producer) => producer.materialize_bounded(producer.byte_limit()),
        }
    }

    /// Spawns a bounded background pipe writer for this payload.
    ///
    /// For [`Self::Stream`], `on_finished(failed)` runs before `fd` is closed so a failure is
    /// recorded before the peer observes EOF and sends `wl_data_offer.finish`.
    #[cfg(unix)]
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn spawn_writer(
        self,
        name: &str,
        fd: std::os::fd::OwnedFd,
        on_finished: impl FnOnce(bool) + Send + 'static,
        on_wake: impl FnOnce() + Send + 'static,
    ) -> Option<rune_transfer::pipe_write::unix::ActiveWriter> {
        use rune_transfer::pipe_write::{
            MAX_PIPE_WRITE_BYTES, PIPE_WRITE_TIMEOUT, WriteOutcome, unix::ActiveWriter,
        };
        match self {
            Self::Stream(producer) => {
                let max_bytes = producer.byte_limit().min(MAX_PIPE_WRITE_BYTES);
                let err_producer = producer.clone();
                ActiveWriter::spawn_stream(
                    name,
                    fd,
                    max_bytes,
                    PIPE_WRITE_TIMEOUT,
                    move |out| producer.write_to(out),
                    move |outcome, err| {
                        if let Some(err) = &err {
                            err_producer.report_error(err);
                        }
                        let failed = matches!(
                            outcome,
                            WriteOutcome::TooLarge | WriteOutcome::TimedOut | WriteOutcome::Error
                        );
                        on_finished(failed);
                    },
                    on_wake,
                )
            }
            other => ActiveWriter::spawn_lazy(
                name,
                fd,
                move || other.resolve(),
                MAX_PIPE_WRITE_BYTES,
                PIPE_WRITE_TIMEOUT,
                move || {
                    on_finished(false);
                    on_wake();
                },
            ),
        }
    }
}

/// One offered MIME type and its shared immutable byte payload (or lazy/streaming producer).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct OfferedMime {
    pub mime: String,
    pub bytes: Arc<[u8]>,
    pub lazy: Option<LazyPayload>,
    pub stream: Option<rune_transfer::drag_out::LazyDragData>,
    pub(crate) promised_guard: Option<Arc<super::promised::PromisedDragGuard>>,
}

impl OfferedMime {
    #[doc(hidden)] pub fn eager(mime: String, bytes: Arc<[u8]>) -> Self {
        Self { mime, bytes, lazy: None, stream: None, promised_guard: None }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn lazy(mime: String, producer: LazyPayload) -> Self {
        Self { mime, bytes: Arc::from([]), lazy: Some(producer), stream: None, promised_guard: None }
    }

    #[doc(hidden)] pub fn stream(
        mime: String,
        producer: rune_transfer::drag_out::LazyDragData,
    ) -> Self {
        Self { mime, bytes: Arc::from([]), lazy: None, stream: Some(producer), promised_guard: None }
    }

    /// Clones this offer's payload under a different MIME/target name (without copying bytes or
    /// duplicating any in-process promised-drag guard).
    #[doc(hidden)] pub fn with_mime(&self, mime: String) -> Self {
        Self {
            mime,
            bytes: Arc::clone(&self.bytes),
            lazy: self.lazy.clone(),
            stream: self.stream.clone(),
            promised_guard: None,
        }
    }

    #[doc(hidden)] pub fn to_payload(&self) -> OfferedPayload {
        if let Some(producer) = &self.stream {
            OfferedPayload::Stream(producer.clone())
        } else if let Some(producer) = &self.lazy {
            OfferedPayload::Lazy(producer.clone())
        } else {
            OfferedPayload::Bytes(Arc::clone(&self.bytes))
        }
    }
}

/// Maps [`rune_transfer::drag_out::DragOperations`] to the Wayland `wl_data_device_manager::dnd_action`
/// bitmask (`copy`, `move`, and `ask`). Wayland's `wl_data_device` protocol has no Link action.
#[inline]
#[doc(hidden)] pub const fn dnd_action_mask(ops: rune_transfer::drag_out::DragOperations) -> u32 {
    let mut mask = DND_ACTION_NONE;
    if ops.contains(rune_transfer::drag_out::DragOperation::Copy) {
        mask |= DND_ACTION_COPY;
    }
    if ops.contains(rune_transfer::drag_out::DragOperation::Move) {
        mask |= DND_ACTION_MOVE;
    }
    if ops.contains(rune_transfer::drag_out::DragOperation::Ask) {
        mask |= DND_ACTION_ASK;
    }
    mask
}

/// Encodes local absolute paths as an RFC 2483 `text/uri-list` payload (`file://...\r\n`),
/// percent-encoding raw path bytes on Unix (UTF-8 bytes elsewhere). Skips empty, non-absolute,
/// or NUL-containing paths. Shared with the clipboard and X11 drag sources (`clipboard::uri_list`).
#[doc(hidden)] pub use rune_transfer::clipboard::uri_list::encode as encode_uri_list;

/// Assembles the ordered, deduplicated list of offered MIME entries for a Wayland drag source.
///
/// - Preserves explicit `custom` entries in insertion order (later duplicates replace in place).
/// - Appends built-in `text/uri-list` (from `paths`), `image/png` (from `png`), and
///   `text/plain;charset=utf-8` + `text/plain` (from `plain_text`, or path fallback) only when
///   not already supplied by an explicit custom entry, so no duplicate `wl_data_source.offer` is
///   ever emitted.
#[doc(hidden)] pub fn assemble_offers<'a>(
    custom: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    paths: &[PathBuf],
    png: Option<&[u8]>,
    plain_text: Option<&str>,
) -> Vec<OfferedMime> {
    use rune_transfer::drag_out::CustomDataRef;
    assemble_offers_inner(
        custom.into_iter().map(|(m, b)| (m, CustomDataRef::Eager(b))),
        paths,
        png,
        plain_text,
        true,
    )
}

fn assemble_offers_inner<'a>(
    custom: impl IntoIterator<Item = (&'a str, rune_transfer::drag_out::CustomDataRef<'a>)>,
    paths: &[PathBuf],
    png: Option<&[u8]>,
    plain_text: Option<&str>,
    path_text_fallback: bool,
) -> Vec<OfferedMime> {
    use rune_transfer::drag_out::CustomDataRef;
    let mut offers: Vec<OfferedMime> = Vec::new();
    for (mime, entry) in custom {
        let next = match entry {
            CustomDataRef::Eager(bytes) => OfferedMime::eager(mime.to_owned(), Arc::from(bytes)),
            CustomDataRef::Lazy(producer) => OfferedMime::stream(mime.to_owned(), producer.clone()),
        };
        if let Some(existing) = offers.iter_mut().find(|o| o.mime == mime) {
            *existing = next;
        } else {
            offers.push(next);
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
        let fallback_text = if path_text_fallback && plain_text.is_none() && !paths.is_empty() {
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

#[cfg(not(target_arch = "wasm32"))]
struct StagedSelection {
    all_paths: Vec<PathBuf>,
    complete: bool,
}

#[cfg(not(target_arch = "wasm32"))]
fn stage_selection(
    existing: &[PathBuf],
    promises: &[rune_transfer::drag_out::PromisedFile],
) -> Option<StagedSelection> {
    let mut all_paths = existing.to_vec();
    let mut staged_count = 0usize;
    if !promises.is_empty()
        && let Ok(dir) = rune_transfer::drag_out::promise::create_staging_dir()
    {
        let staged = rune_transfer::drag_out::promise::stage_promises_in(&dir, promises);
        staged_count = staged.len();
        if staged.is_empty() {
            std::fs::remove_dir_all(&dir).ok();
        } else {
            all_paths.extend(staged);
        }
    }
    if all_paths.is_empty() {
        return None;
    }
    let complete = staged_count == promises.len();
    Some(StagedSelection { all_paths, complete })
}

/// Assembles offered Wayland MIME entries from a `DragItem`, including
/// `application/vnd.portal.filetransfer` when the Documents portal is available on this session.
#[doc(hidden)] pub fn offers_from_item(item: &rune_transfer::drag_out::DragItem) -> Vec<OfferedMime> {
    offers_from_item_with_portal(item, super::file_transfer::is_available())
}

/// Assembles offered Wayland MIME entries for a live drag session, appending a process-scoped
/// private hover-preview token when `item` is a `within_app()` promised-file drag without an
/// explicit custom `text/uri-list` override. Dropping the returned list unregisters the token.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn session_offers_from_item(item: &rune_transfer::drag_out::DragItem) -> Vec<OfferedMime> {
    let mut offers = offers_from_item(item);
    if offers.iter().any(|o| o.mime == MIME_URI_LIST)
        && let Some(paths) = super::promised::promised_hover_paths(item)
    {
        let guard = Arc::new(super::promised::PromisedDragGuard::register(paths));
        offers.push(OfferedMime {
            mime: guard.mime().to_owned(),
            bytes: Arc::from([]),
            lazy: None,
            stream: None,
            promised_guard: Some(guard),
        });
    }
    offers
}

/// Assembles offered MIME entries from a `DragItem` without `application/vnd.portal.filetransfer`
/// (used by X11 XDND, which must never advertise the Wayland portal MIME type even when supplied
/// explicitly via `DragItem::data`).
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
#[doc(hidden)] pub fn offers_from_item_without_portal(item: &rune_transfer::drag_out::DragItem) -> Vec<OfferedMime> {
    let mut offers = offers_from_item_with_portal(item, false);
    offers.retain(|o| o.mime != MIME_PORTAL_FILETRANSFER);
    offers
}

/// Assembles offered Wayland MIME entries from a `DragItem` with explicit portal availability.
///
/// Explicit `DragItem::data` entries keep their insertion order and take precedence over colliding
/// built-in MIME types (`text/uri-list`, `application/vnd.portal.filetransfer`, `image/png`,
/// `text/plain;charset=utf-8`, `text/plain`), matching macOS and Windows with zero duplicate
/// offers. When eligible and `portal_available` is `true`, `application/vnd.portal.filetransfer`
/// is placed lazily immediately after `text/uri-list` and ahead of `image/png` and `text/plain*`.
/// When promised files are attached, `text/uri-list` and `application/vnd.portal.filetransfer`
/// share one staging cell so promise writers run at most once across both MIME reads.
#[doc(hidden)] pub fn offers_from_item_with_portal(
    item: &rune_transfer::drag_out::DragItem,
    portal_available: bool,
) -> Vec<OfferedMime> {
    let has_custom_uri_list = item.has_custom_mime(MIME_URI_LIST);
    let has_custom_portal = item.has_custom_mime(MIME_PORTAL_FILETRANSFER);
    let offer_portal = portal_available
        && super::file_transfer::paths_eligible_for_portal(
            item.paths(),
            !item.promises().is_empty(),
            has_custom_uri_list,
            has_custom_portal,
        );

    let url = item.paths().is_empty().then(|| item.url_str()).flatten();
    let effective_text = item.plain_text().or(url);
    let path_text_fallback = !item.is_files_only();
    if item.promises().is_empty() {
        let mut offers = assemble_offers_inner(
            item.custom_entries(),
            item.paths(),
            item.png_data(),
            effective_text,
            path_text_fallback,
        );
        if let Some(url) = url
            && !offers.iter().any(|o| o.mime == MIME_URI_LIST)
            && let Some(uri_list) = rune_transfer::clipboard::uri_list::encode_url(url)
        {
            let insert_at = item.custom_mimes().len().min(offers.len());
            offers.insert(
                insert_at,
                OfferedMime::eager(MIME_URI_LIST.to_owned(), Arc::from(uri_list)),
            );
        } else if offer_portal
            && let Some(uri_pos) = offers.iter().position(|o| o.mime == MIME_URI_LIST)
        {
            let lazy = super::file_transfer::lazy_portal_offer_for_paths(item.paths().to_vec());
            offers.insert(
                uri_pos + 1,
                OfferedMime::lazy(MIME_PORTAL_FILETRANSFER.to_owned(), lazy),
            );
        }
        return offers;
    }

    let mut offers = assemble_offers_inner(
        item.custom_entries(),
        if has_custom_uri_list { item.paths() } else { &[] },
        item.png_data(),
        item.plain_text(),
        path_text_fallback,
    );
    #[cfg(not(target_arch = "wasm32"))]
    if !has_custom_uri_list {
        let existing = Arc::new(item.paths().to_vec());
        let promises = Arc::new(item.promises().to_vec());
        let staged: Arc<std::sync::OnceLock<Option<StagedSelection>>> =
            Arc::new(std::sync::OnceLock::new());

        let existing_uri = Arc::clone(&existing);
        let promises_uri = Arc::clone(&promises);
        let staged_uri = Arc::clone(&staged);
        let lazy_uri = LazyPayload::new(move || {
            let selection = staged_uri
                .get_or_init(|| stage_selection(&existing_uri, &promises_uri))
                .as_ref()?;
            let encoded = encode_uri_list(&selection.all_paths);
            (!encoded.is_empty()).then(|| Arc::from(encoded))
        });

        let insert_at = item.custom_mimes().len().min(offers.len());
        offers.insert(insert_at, OfferedMime::lazy(MIME_URI_LIST.to_owned(), lazy_uri));

        if offer_portal {
            #[cfg(all(target_os = "linux", feature = "dbus"))]
            let hold = super::file_transfer::PortalSessionHold::new();
            let lazy_portal = LazyPayload::new(move || {
                let selection = staged
                    .get_or_init(|| stage_selection(&existing, &promises))
                    .as_ref()?;
                if !selection.complete {
                    return None;
                }
                #[cfg(all(target_os = "linux", feature = "dbus"))]
                {
                    hold.key_for_paths(&selection.all_paths)
                }
                #[cfg(not(all(target_os = "linux", feature = "dbus")))]
                {
                    let _ = selection;
                    None
                }
            });
            offers.insert(
                insert_at + 1,
                OfferedMime::lazy(MIME_PORTAL_FILETRANSFER.to_owned(), lazy_portal),
            );
        }
    }
    if path_text_fallback && item.plain_text().is_none() && !item.paths().is_empty() {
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