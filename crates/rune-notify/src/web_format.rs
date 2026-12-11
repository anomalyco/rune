//! Platform-independent browser notification mapping, availability checks, focus checks, and
//! bounded active-notification tracking. Compiled on browser `wasm32` (`target_os = "unknown"`)
//! and in tests on every host so all permission/option/tracking logic is verified without a live
//! browser runtime.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::time::Duration;

use super::{Click, DeliveredNotification, Notification, Permission, Urgency};

/// Maximum number of active browser `Notification` handles kept alive for `onclick` dispatch and
/// `remove` lookup before evicting, detaching, and closing the oldest entry.
pub(crate) const MAX_TRACKED_NOTIFICATIONS: usize = 256;

/// Returns whether the browser environment supports page-level `new Notification(...)`:
/// requires a `Window` context (excluding Web Workers), a secure context (`isSecureContext === true`),
/// and a `Notification` constructor function on `globalThis`.
pub(crate) const fn is_available(
    has_window: bool,
    is_secure_context: Option<bool>,
    has_notification_ctor: bool,
) -> bool {
    has_window && matches!(is_secure_context, Some(true)) && has_notification_ctor
}

/// Maps the browser `Notification.permission` string (`"granted"`, `"denied"`, `"default"`) to
/// [`Permission`]. Any absent or unrecognized value maps to [`Permission::Unavailable`].
pub(crate) fn permission_from_str(raw: Option<&str>) -> Permission {
    match raw {
        Some("granted") => Permission::Allowed,
        Some("denied") => Permission::Denied,
        Some("default") => Permission::NotDetermined,
        _ => Permission::Unavailable,
    }
}

/// Returns whether [`crate::post`] may construct a browser `Notification` for `permission`.
///
/// Only `Allowed` (`"granted"`) proceeds; `"default"` (`NotDetermined`), `"denied"`, and
/// `Unavailable` return `false` so `post` never prompts outside a user gesture or claims success
/// for a blocked notification.
pub(crate) const fn should_post_for_permission(permission: Permission) -> bool {
    permission.is_allowed()
}

/// Returns whether the browser tab is both visible (`document.visibilityState === "visible"`) and
/// focused (`document.hasFocus() === true`).
pub(crate) fn is_app_focused(visibility_state: Option<&str>, has_focus: Option<bool>) -> bool {
    visibility_state == Some("visible") && has_focus == Some(true)
}

/// Structured browser `Notification` constructor arguments derived from a [`Notification`].
///
/// Page-level `new Notification(title, options)` does not support `actions` (Chromium throws
/// `TypeError` if `actions` is passed outside a Service Worker), so only `body`, `tag`, and
/// `silent` are populated here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebNotificationOptions<'a> {
    pub(crate) title: &'a str,
    pub(crate) body: Option<&'a str>,
    pub(crate) tag: Option<&'a str>,
    pub(crate) silent: bool,
    pub(crate) require_interaction: bool,
}

impl<'a> WebNotificationOptions<'a> {
    pub(crate) fn from_notification(n: &'a Notification) -> Self {
        let tag = n
            .group
            .as_deref()
            .filter(|g| !g.is_empty())
            .or_else(|| (!n.id.is_empty()).then_some(n.id.as_str()));
        Self {
            title: n.title.as_str(),
            body: (!n.body.is_empty()).then_some(n.body.as_str()),
            tag,
            silent: matches!(n.urgency, Urgency::Low) || !n.sound,
            require_interaction: matches!(n.urgency, Urgency::TimeSensitive | Urgency::Critical),
        }
    }
}

/// Clamps `Notification::expires_after` into positive milliseconds capped at `i32::MAX` so JS
/// `setTimeout` never wraps negative. Returns `None` when omitted or zero.
pub(crate) fn expiry_timeout_ms(expires_after: Option<Duration>) -> Option<u32> {
    crate::image::expiry_millis_u32(expires_after)
}

/// Builds the [`Click`] payload captured for a browser notification's `onclick` callback.
pub(crate) fn click_from_notification(n: &Notification) -> Click {
    Click {
        id: n.id.clone(),
        info: n.info.clone(),
    }
}

struct TrackedEntry<H> {
    seq: u64,
    id: String,
    group: Option<String>,
    title: String,
    tag: Option<String>,
    handle: H,
}

/// Handles displaced when inserting a newly posted notification into [`WebTracker`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InsertOutcome<H> {
    /// Earlier handles sharing the same non-empty `id` (replaced in place by the browser's `tag`).
    pub(crate) replaced: Vec<H>,
    /// Oldest handles evicted to enforce the tracker's retention cap.
    pub(crate) evicted: Vec<H>,
}

impl<H> InsertOutcome<H> {
    /// Retires handles displaced by [`WebTracker::insert`], passing `(handle, close)` to `retire`.
    ///
    /// - `replaced` handles were superseded in place by a new browser `Notification` sharing the
    ///   same `tag`, so callers detach their JS closures without calling `close()` (`close = false`).
    /// - `evicted` handles exceeded the tracker's retention cap, so callers detach their JS
    ///   closures and call `close()` (`close = true`) so they do not remain orphaned and unclosable
    ///   on screen.
    pub(crate) fn retire_with(self, mut retire: impl FnMut(H, bool)) {
        for replaced in self.replaced {
            retire(replaced, false);
        }
        for evicted in self.evicted {
            retire(evicted, true);
        }
    }
}

/// Bounded FIFO tracker for live browser `Notification` handles and their JS event closures.
pub(crate) struct WebTracker<H> {
    cap: usize,
    next_seq: u64,
    entries: VecDeque<TrackedEntry<H>>,
}

impl<H> WebTracker<H> {
    pub(crate) const fn new(cap: usize) -> Self {
        Self {
            cap,
            next_seq: 1,
            entries: VecDeque::new(),
        }
    }

    /// Allocates a strictly non-zero sequence number identifying one posted notification instance.
    pub(crate) fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.next_seq == 0 {
            self.next_seq = 1;
        }
        seq
    }

    /// Tracks `(seq, id, handle)`, returning any earlier handles with the same non-empty `id`
    /// under `replaced` and any oldest handles evicted over capacity under `evicted`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn insert(&mut self, seq: u64, id: String, handle: H) -> InsertOutcome<H> {
        let tag = (!id.is_empty()).then(|| id.clone());
        self.insert_with_meta(seq, id, None, String::new(), tag, handle)
    }

    /// Tracks a posted notification with its `group`, `title`, and browser `tag`, displacing any
    /// earlier entry with the same non-empty `id` or `tag` (which the browser replaced in place).
    pub(crate) fn insert_with_meta(
        &mut self,
        seq: u64,
        id: String,
        group: Option<String>,
        title: String,
        tag: Option<String>,
        handle: H,
    ) -> InsertOutcome<H> {
        if self.cap == 0 {
            return InsertOutcome {
                replaced: Vec::new(),
                evicted: vec![handle],
            };
        }
        let mut replaced = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            let same_id = !id.is_empty() && self.entries[i].id == id;
            let same_tag = tag
                .as_deref()
                .filter(|t| !t.is_empty())
                .is_some_and(|t| self.entries[i].tag.as_deref() == Some(t));
            if same_id || same_tag {
                if let Some(old) = self.entries.remove(i) {
                    replaced.push(old.handle);
                }
            } else {
                i += 1;
            }
        }
        self.entries.push_back(TrackedEntry { seq, id, group, title, tag, handle });
        let mut evicted = Vec::new();
        while self.entries.len() > self.cap {
            if let Some(old) = self.entries.pop_front() {
                evicted.push(old.handle);
            }
        }
        InsertOutcome { replaced, evicted }
    }

    /// Removes and returns all tracked handles whose `id` matches any entry in `ids`.
    pub(crate) fn remove_ids(&mut self, ids: &[&str]) -> Vec<H> {
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if ids.iter().any(|target| *target == self.entries[i].id) {
                if let Some(entry) = self.entries.remove(i) {
                    removed.push(entry.handle);
                }
            } else {
                i += 1;
            }
        }
        removed
    }

    /// Removes and returns all tracked handles whose `group` matches `group`.
    pub(crate) fn remove_group(&mut self, group: &str) -> Vec<H> {
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if self.entries[i].group.as_deref() == Some(group) {
                if let Some(entry) = self.entries.remove(i) {
                    removed.push(entry.handle);
                }
            } else {
                i += 1;
            }
        }
        removed
    }

    /// Lists currently tracked active browser notifications.
    pub(crate) fn delivered(&self) -> Vec<DeliveredNotification> {
        self.entries
            .iter()
            .map(|e| DeliveredNotification {
                id: e.id.clone(),
                group: e.group.clone(),
                title: e.title.clone(),
            })
            .collect()
    }

    /// Removes and returns the handle for exact generation `seq`, if still tracked.
    pub(crate) fn remove_seq(&mut self, seq: u64) -> Option<H> {
        let pos = self.entries.iter().position(|e| e.seq == seq)?;
        self.entries.remove(pos).map(|e| e.handle)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn contains_seq(&self, seq: u64) -> bool {
        self.entries.iter().any(|e| e.seq == seq)
    }

    #[cfg(test)]
    pub(crate) fn contains_id(&self, id: &str) -> bool {
        self.entries.iter().any(|e| e.id == id)
    }
}
