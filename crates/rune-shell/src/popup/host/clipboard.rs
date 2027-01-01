//! Per-popup clipboard wiring for [`PopupHost`]: connects each popup's lazy
//! [`crate::clipboard::Client`] to the bound parent window or overlay waker, and delivers
//! asynchronous clipboard replies and Linux primary-selection requests during `poll_events`.

use crate::time::Instant;
use crate::{Waker, WindowHandle};

use super::content::PopupContent;
use super::PopupHost;
#[cfg(any(test, feature = "test-hooks"))]
use super::PopupId;

/// Source of an optional in-memory clipboard attached to a [`PopupHost`].
#[derive(Default)]
enum MemoryClipboardSource {
    #[default]
    None,
    /// Inherited automatically from a parent runtime connected via `App::popup_host`.
    #[cfg(not(target_arch = "wasm32"))]
    Parent(crate::clipboard::MemoryClipboard),
    /// Installed explicitly via [`PopupHost::use_memory_clipboard`]; never overwritten by a parent.
    Explicit(crate::clipboard::MemoryClipboard),
}

impl MemoryClipboardSource {
    fn as_ref(&self) -> Option<&crate::clipboard::MemoryClipboard> {
        match self {
            Self::None => None,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Parent(cb) => Some(cb),
            Self::Explicit(cb) => Some(cb),
        }
    }
}

/// Host-level clipboard configuration copied onto each newly created [`PopupContent`].
#[derive(Default)]
pub(super) struct HostClipboard {
    wake: Option<Waker>,
    memory: MemoryClipboardSource,
}

impl HostClipboard {
    pub(super) fn set_window(&mut self, parent: &WindowHandle) {
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        ))]
        {
            let handle = parent.clone();
            self.wake = Some(std::sync::Arc::new(move || handle.wake_app()));
        }
        #[cfg(not(any(
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        )))]
        {
            let _ = parent;
            self.wake = None;
        }
    }

    pub(super) fn set_overlay<T: 'static>(&mut self, parent: &rune_host::overlay::OverlayHandle<T>) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let core = std::sync::Arc::clone(&parent.shared.core);
            self.wake = Some(std::sync::Arc::new(move || core.wake_poll()));
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            let _ = parent;
            self.wake = None;
        }
    }

    pub(super) fn waker(&self) -> Option<Waker> {
        self.wake.clone()
    }

    pub(super) fn configure(&self, content: &mut PopupContent) {
        if let Some(wake) = &self.wake {
            content.connect_clipboard(wake.clone());
        }
        if let Some(memory) = self.memory.as_ref() {
            content.use_memory_clipboard(memory);
        }
    }
}

impl PopupHost {
    /// Drains completed clipboard replies (and serves Linux primary-selection requests) for every
    /// live popup, stepping mapped popups that received work before `flush_dirty_popups`.
    pub(super) fn poll_clipboard(&mut self, now: Instant) {
        let mut ready = Vec::new();
        for &id in &self.order {
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            let Some(content) = entry.content.as_deref_mut() else {
                continue;
            };
            let received = content.receive_clipboard();
            if received || (entry.state.is_mapped() && content.has_pending_input()) {
                ready.push(id);
            }
        }
        for id in ready {
            if let Some((rect, scale)) = self.mapped_geometry(id) {
                self.finish_content_input(id, rect, scale, now);
            } else if let Some(entry) = self.entries.get_mut(&id)
                && let Some(content) = entry.content.as_deref_mut()
            {
                content.mark_deferred_dirty();
                entry.frame_wait.on_new_work();
                self.reset_frame_retry();
            }
        }
    }

    /// Routes every existing and future popup's clipboard reads and writes to `clipboard`
    /// (`clipboard::memory()`) instead of the OS clipboard.
    ///
    /// Overrides any in-memory clipboard inherited from a parent runtime via `App::popup_host`.
    /// On native targets, requests remain queued on each popup's clipboard client until
    /// `PopupHost` flushes them.
    pub fn use_memory_clipboard(&mut self, clipboard: &crate::clipboard::MemoryClipboard) {
        self.clipboard.memory = MemoryClipboardSource::Explicit(clipboard.clone());
        self.apply_memory_clipboard(clipboard);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn sync_parent_memory_clipboard(
        &mut self,
        clipboard: Option<&crate::clipboard::MemoryClipboard>,
    ) {
        let Some(clipboard) = clipboard else {
            return;
        };
        match &self.clipboard.memory {
            MemoryClipboardSource::Explicit(_) => return,
            MemoryClipboardSource::Parent(prev) if prev.same_store(clipboard) => return,
            MemoryClipboardSource::None | MemoryClipboardSource::Parent(_) => {}
        }
        self.clipboard.memory = MemoryClipboardSource::Parent(clipboard.clone());
        self.apply_memory_clipboard(clipboard);
    }

    fn apply_memory_clipboard(&mut self, clipboard: &crate::clipboard::MemoryClipboard) {
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut() {
                content.use_memory_clipboard(clipboard);
            }
        }
    }

    /// Overrides the cross-thread clipboard reply waker for tests without a live event loop.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn set_clipboard_waker_for_test(&mut self, wake: Waker) {
        self.clipboard.wake = Some(wake.clone());
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut() {
                content.connect_clipboard(wake.clone());
            }
        }
    }

    /// Enqueues an asynchronous clipboard read reply onto `id`'s clipboard client channel.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn trigger_clipboard_read_for_test(&self, id: PopupId) -> bool {
        let Some(content) = self.entries.get(&id).and_then(|e| e.content.as_deref()) else {
            return false;
        };
        content.read_clipboard_for_test();
        true
    }
}
