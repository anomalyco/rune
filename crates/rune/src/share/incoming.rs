//! Receiving content shared into the app from another app (`App::on_share`).
//!
//! On Android, `dev.rune.RuneActivity` and `dev.rune.RuneView` forward `Intent.ACTION_SEND` and
//! `Intent.ACTION_SEND_MULTIPLE` (`EXTRA_TEXT`, `EXTRA_SUBJECT`, `EXTRA_HTML_TEXT`, `EXTRA_STREAM`,
//! and `ClipData` `content://` URIs) here. Cold-launch shares arriving before the first window
//! starts are buffered in FIFO order in [`SHARE_INBOX`] and delivered before its first frame; warm
//! shares arriving while running wake the host and run in a normal update transaction.
//!
//! Headless scripts can also exercise [`App::on_share`] via `{"share": ...}`
//! ([`crate::tooling::ScriptEvent::Share`]).

use std::sync::Arc;

use crate::FileHandle;
use crate::app::App;
use crate::el::Tx;
use crate::open_url::incoming::{Glue, Inbox, Listening};

/// Content shared into the app from another app (for example via Android's `Intent.ACTION_SEND` or
/// `Intent.ACTION_SEND_MULTIPLE`), delivered to [`App::on_share`](crate::App::on_share).
///
/// Incoming payloads come from outside the app; validate text, MIME types, and files before acting.
/// Read [`files`](Self::files) on a worker thread or with async
/// [`FileHandle::read`](crate::FileHandle::read) /
/// [`FileHandle::read_range`](crate::FileHandle::read_range), never blocking the UI thread.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct SharedContent {
    /// Plain text shared with the app (`Intent.EXTRA_TEXT` on Android).
    pub text: Option<String>,
    /// Optional subject or title (`Intent.EXTRA_SUBJECT` on Android).
    pub subject: Option<String>,
    /// Optional HTML representation (`Intent.EXTRA_HTML_TEXT` on Android).
    pub html: Option<String>,
    /// Shared files or streams (`Intent.EXTRA_STREAM` and `ClipData` URIs on Android), backed on
    /// Android by read-only `content://` [`FileHandle`]s.
    pub files: Vec<FileHandle>,
    /// Top-level MIME type reported by the platform (`Intent.type` on Android), when known.
    pub mime: Option<String>,
}

impl SharedContent {
    /// Creates an empty [`SharedContent`] payload.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the shared plain text (empty strings clear it to `None`).
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = non_empty(text.into());
        self
    }

    /// Sets the optional subject or title (empty strings clear it to `None`).
    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = non_empty(subject.into());
        self
    }

    /// Sets the optional HTML representation (empty strings clear it to `None`).
    pub fn with_html(mut self, html: impl Into<String>) -> Self {
        self.html = non_empty(html.into());
        self
    }

    /// Sets the top-level MIME type (empty strings clear it to `None`).
    pub fn with_mime(mut self, mime: impl Into<String>) -> Self {
        self.mime = non_empty(mime.into());
        self
    }

    /// Appends one shared [`FileHandle`].
    pub fn with_file(mut self, file: FileHandle) -> Self {
        self.files.push(file);
        self
    }

    /// Appends multiple shared [`FileHandle`]s.
    pub fn with_files(mut self, files: impl IntoIterator<Item = FileHandle>) -> Self {
        self.files.extend(files);
        self
    }

    /// Returns `true` when no non-empty text, subject, HTML, or file is present.
    pub fn is_empty(&self) -> bool {
        self.text.as_deref().is_none_or(str::is_empty)
            && self.subject.as_deref().is_none_or(str::is_empty)
            && self.html.as_deref().is_none_or(str::is_empty)
            && self.files.is_empty()
    }
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

const _: fn() = || {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<SharedContent>();
};

/// [`App::on_share`](crate::App::on_share)'s hook.
pub(crate) type OnShare<S> = Box<dyn Fn(&mut S, SharedContent, &mut Tx)>;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
static SHARE_INBOX: Inbox<SharedContent> = Inbox::new();

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct NativeShare;

impl Glue for NativeShare {
    fn handled_elsewhere(&self) -> bool {
        false
    }

    fn install(&self) -> bool {
        cfg!(any(
            target_os = "android",
            target_os = "ios",
            target_os = "macos",
            target_os = "windows",
            target_os = "linux"
        ))
    }

    fn remove(&self) {}
}

/// Sends incoming shared content from `inbox` to `app`'s [`App::on_share`] queue while the
/// returned guard lives, flushing any shares buffered before the window started.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn listen_with_inbox<S: 'static>(
    inbox: &'static Inbox<SharedContent>,
    app: &App<S>,
    glue: &dyn Glue,
) -> Option<Listening<SharedContent>> {
    app.on_share.as_ref()?;
    let core = app.shared.core.clone();
    inbox.listen_sink(
        glue,
        Arc::new(move |content: SharedContent| {
            core.push_share(content);
        }),
    )
}

/// Before the host event loop starts: keep incoming shares until a window with `App::on_share`
/// attaches or startup settles.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn prepare() {
    SHARE_INBOX.prepare(&NativeShare);
}

/// Registers `app` as a listener for incoming shared content while the returned guard lives.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn listen<S: 'static>(app: &App<S>) -> Option<Listening<SharedContent>> {
    listen_with_inbox(&SHARE_INBOX, app, &NativeShare)
}

/// Ends startup buffering once every initial window has started; closes the inbox when no window
/// listens.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn settle() {
    SHARE_INBOX.settle(&NativeShare);
}

/// Delivers an incoming [`SharedContent`] payload to the first listening window, or buffers it
/// before startup settles. Returns `true` if delivered or buffered, or `false` if dropped.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn try_receive(content: SharedContent) -> bool {
    SHARE_INBOX.try_receive(content)
}

#[cfg(test)]
#[path = "incoming_tests.rs"]
mod tests;
