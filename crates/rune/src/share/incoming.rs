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

use crate::app::App;
pub(crate) use crate::app::shell_hooks::OnShare;
pub use crate::app::shell_hooks::SharedContent;
use crate::open_url::incoming::{Glue, Inbox, Listening};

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
#[cfg_attr(not(any(test, target_os = "ios", target_os = "android")), allow(dead_code))]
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
#[cfg_attr(not(any(test, target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn listen<S: 'static>(app: &App<S>) -> Option<Listening<SharedContent>> {
    listen_with_inbox(&SHARE_INBOX, app, &NativeShare)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn listen_core(core: Arc<crate::app::SharedCore>) -> Option<Listening<SharedContent>> {
    SHARE_INBOX.listen_sink(
        &NativeShare,
        Arc::new(move |content: SharedContent| {
            core.push_share(content);
        }),
    )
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
