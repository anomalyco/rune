//! Platform-independent iOS notification mapping, category cache, badge dispatch selection, and
//! cold-launch click queue. Compiled on iOS and in tests on every host so all formatting,
//! authorization/presentation flags, deduplication, and bounded buffering are verified without an
//! iOS device or simulator.

use std::borrow::Cow;
use std::collections::VecDeque;

use super::{ACTION, Action, Click, INPUT, Permission};

/// `UNAuthorizationOptionBadge` (`1 << 0`).
pub(crate) const AUTH_BADGE: usize = 1 << 0;
/// `UNAuthorizationOptionSound` (`1 << 1`).
pub(crate) const AUTH_SOUND: usize = 1 << 1;
/// `UNAuthorizationOptionAlert` (`1 << 2`).
pub(crate) const AUTH_ALERT: usize = 1 << 2;
/// Default silent authorization options requested on iOS (alert banners + app icon badge).
pub(crate) const AUTH_OPTIONS: usize = AUTH_BADGE | AUTH_ALERT;

/// `UNNotificationPresentationOptionBadge` (`1 << 0`).
pub(crate) const PRESENT_BADGE: usize = 1 << 0;
/// `UNNotificationPresentationOptionSound` (`1 << 1`).
pub(crate) const PRESENT_SOUND: usize = 1 << 1;
/// `UNNotificationPresentationOptionList` (`1 << 3`, iOS 14+).
pub(crate) const PRESENT_LIST: usize = 1 << 3;
/// `UNNotificationPresentationOptionBanner` (`1 << 4`, iOS 14+).
pub(crate) const PRESENT_BANNER: usize = 1 << 4;
/// Foreground presentation options that show a banner and keep the notification in Notification
/// Center (matches the macOS backend; deployment target is iOS 15.0+).
pub(crate) const PRESENT_LIST_BANNER: usize = PRESENT_LIST | PRESENT_BANNER;

/// `UIApplicationStateActive` (`0`).
pub(crate) const UI_APPLICATION_STATE_ACTIVE: isize = 0;

/// Maximum actions registered per `UNNotificationCategory`, matching macOS.
pub(crate) const ACTIONS_MAX: usize = 10;
/// Maximum `UNNotificationCategory` entries kept alive for the process before evicting the oldest.
pub(crate) const CATEGORIES_MAX: usize = 64;
/// Maximum notification taps buffered before `on_click` is installed (including cold-launch taps).
pub(crate) const PENDING_CLICKS_MAX: usize = 32;

/// Prefix shared by Apple's built-in `UNNotificationResponse.actionIdentifier` constants.
const SYSTEM_ACTION_PREFIX: &str = "com.apple.UNNotification";
/// Apple's explicit swipe-to-dismiss action identifier (not a user tap).
const DISMISS_ACTION: &str = "com.apple.UNNotificationDismissActionIdentifier";

/// Computes `UNAuthorizationOptions` for a post or explicit authorization request.
pub(crate) const fn auth_options(sound: bool) -> usize {
    if sound { AUTH_OPTIONS | AUTH_SOUND } else { AUTH_OPTIONS }
}

/// Computes `UNNotificationPresentationOptions` for a foreground notification.
pub(crate) const fn presentation_options(has_sound: bool, has_badge: bool) -> usize {
    let mut opts = PRESENT_LIST_BANNER;
    if has_sound {
        opts |= PRESENT_SOUND;
    }
    if has_badge {
        opts |= PRESENT_BADGE;
    }
    opts
}

/// Maps `requestAuthorizationWithOptions:completionHandler:`'s `granted` boolean to [`Permission`].
pub(crate) const fn permission_from_grant(granted: bool) -> Permission {
    if granted { Permission::Allowed } else { Permission::Denied }
}

/// Whether the running iOS process lives inside a `.app` bundle with a non-empty bundle identifier.
/// Bare test binaries lack one and would throw `NSInternalInconsistencyException` on
/// `UNUserNotificationCenter.currentNotificationCenter`.
pub(crate) fn is_bundled(bundle_id: Option<&str>, bundle_path: Option<&str>) -> bool {
    bundle_id.is_some_and(|id| !id.is_empty()) && bundle_path.is_some_and(|p| p.ends_with(".app"))
}

/// Whether `UIApplication.applicationState` is `UIApplicationStateActive`.
pub(crate) const fn is_app_active(application_state: isize) -> bool {
    application_state == UI_APPLICATION_STATE_ACTIVE
}

/// Converts a `u32` badge count into Apple's `NSInteger` (`isize`), saturating cleanly on 32-bit
/// targets while remaining exact on 64-bit iOS (`aarch64-apple-ios`).
pub(crate) fn badge_count_to_nsinteger(count: u32) -> isize {
    isize::try_from(count).unwrap_or(isize::MAX)
}

/// Which Apple API updates the app icon's badge count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BadgeStrategy {
    /// iOS 16+: thread-safe `UNUserNotificationCenter.setBadgeCount:withCompletionHandler:`.
    UserNotificationCenter,
    /// iOS 15 fallback when already executing on UIKit's main thread.
    UiApplicationMainThread,
    /// iOS 15 fallback when called from a background thread (dispatched to `_dispatch_main_q`).
    UiApplicationDispatchMain,
}

/// Chooses how to apply an iOS app icon badge update without violating UIKit main-thread rules.
pub(crate) const fn select_badge_strategy(
    supports_un_badge: bool,
    is_main_thread: bool,
) -> BadgeStrategy {
    if supports_un_badge {
        BadgeStrategy::UserNotificationCenter
    } else if is_main_thread {
        BadgeStrategy::UiApplicationMainThread
    } else {
        BadgeStrategy::UiApplicationDispatchMain
    }
}

/// Strips interior NUL bytes before handing a Rust `&str` to `CString::new` for `NSString`,
/// borrowing with zero allocation in the common NUL-free case.
pub(crate) fn strip_interior_nuls(s: &str) -> Cow<'_, str> {
    if s.contains('\0') {
        Cow::Owned(s.replace('\0', ""))
    } else {
        Cow::Borrowed(s)
    }
}

/// Deterministic 64-bit FNV-1a category identifier for the first [`ACTIONS_MAX`] actions, or `None`
/// when a notification defines no actions.
pub(crate) fn category_id(actions: &[Action]) -> Option<String> {
    if actions.is_empty() {
        return None;
    }
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(PRIME);
        }
        *h ^= 0xff;
        *h = h.wrapping_mul(PRIME);
    };
    for action in actions.iter().take(ACTIONS_MAX) {
        match action {
            Action::Button { id, label } => {
                feed(&mut hash, b"btn");
                feed(&mut hash, id.as_bytes());
                feed(&mut hash, label.as_bytes());
            }
            Action::Reply { id, placeholder, label } => {
                feed(&mut hash, b"rpl");
                feed(&mut hash, id.as_bytes());
                feed(&mut hash, placeholder.as_bytes());
                feed(&mut hash, label.as_bytes());
            }
        }
    }
    Some(format!("rune.{hash:016x}"))
}

/// Returns `true` when `action_identifier` identifies an app-defined button or text-input action
/// (as opposed to Apple's default-tap or dismiss identifiers, or an empty string).
pub(crate) fn is_custom_action(action_identifier: &str) -> bool {
    !action_identifier.is_empty() && !action_identifier.starts_with(SYSTEM_ACTION_PREFIX)
}

/// Builds a [`Click`] from an extracted `UNNotificationResponse`. Returns `None` for explicit
/// dismiss actions (`com.apple.UNNotificationDismissActionIdentifier`), which are not taps.
pub(crate) fn build_click(
    id: String,
    mut user_info: Vec<(String, String)>,
    action_identifier: Option<&str>,
    user_text: Option<String>,
) -> Option<Click> {
    if action_identifier == Some(DISMISS_ACTION) {
        return None;
    }
    rune_core::sort::small_sort_unstable_by(&mut user_info, |a, b| a < b);
    if let Some(action) = action_identifier.filter(|a| is_custom_action(a)) {
        if let Some(text) = user_text {
            user_info.push(([INPUT, action].concat(), text));
        }
        user_info.push((ACTION.to_owned(), action.to_owned()));
    }
    Some(Click { id, info: user_info })
}

/// Builds a canonical response deduplication key from notification `id`, optional custom `action`,
/// and `UNNotification.date.timeIntervalSinceReferenceDate`. Returns `None` when no finite
/// timestamp is available so distinct taps without timestamps are never suppressed.
pub(crate) fn response_dedup_key(
    id: &str,
    action: Option<&str>,
    date_secs: Option<f64>,
) -> Option<String> {
    let secs = date_secs.filter(|t| t.is_finite())?;
    let normalized = if secs == 0.0 { 0.0_f64 } else { secs };
    Some(format!("{id}\0{}\0{:016x}", action.unwrap_or(""), normalized.to_bits()))
}

/// Bounded FIFO ring cache of registered notification categories.
#[derive(Debug)]
pub(crate) struct CategoryRing<T> {
    cap: usize,
    entries: VecDeque<(String, T)>,
}

impl<T> CategoryRing<T> {
    pub(crate) fn new(cap: usize) -> Self {
        Self { cap, entries: VecDeque::new() }
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.entries.iter().any(|(k, _)| k == id)
    }

    /// Inserts `(id, value)` if `id` is not already present, evicting the oldest entry when full.
    /// Returns `true` when inserted.
    pub(crate) fn insert(&mut self, id: String, value: T) -> bool {
        if self.cap == 0 || self.contains(&id) {
            return false;
        }
        if self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back((id, value));
        true
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|(_, v)| v)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Bounded FIFO queue for notification taps arriving before [`super::on_click`] is installed
/// (such as cold-launch taps captured by an early delegate), paired with a bounded deduplication
/// window for identical notification responses.
#[derive(Debug)]
pub(crate) struct ClickInbox {
    max_pending: usize,
    max_seen: usize,
    pending: VecDeque<Click>,
    seen_keys: VecDeque<String>,
}

impl ClickInbox {
    pub(crate) fn new(max_pending: usize) -> Self {
        Self {
            max_pending,
            max_seen: max_pending.saturating_mul(2),
            pending: VecDeque::new(),
            seen_keys: VecDeque::new(),
        }
    }

    /// Records `key` in the bounded deduplication window. Returns `false` if `key` was already
    /// seen recently (meaning the response is a duplicate and should be skipped).
    pub(crate) fn record_seen(&mut self, key: String) -> bool {
        if self.max_seen == 0 {
            return true;
        }
        if self.seen_keys.iter().any(|existing| existing == &key) {
            return false;
        }
        if self.seen_keys.len() >= self.max_seen {
            self.seen_keys.pop_front();
        }
        self.seen_keys.push_back(key);
        true
    }

    /// Buffers `click` for delivery once `on_click` is installed, dropping the oldest buffered
    /// click when the queue reaches `max_pending`. Callers should check [`Self::record_seen`]
    /// first when a deduplication key is present.
    pub(crate) fn push_unchecked(&mut self, click: Click) {
        if self.max_pending == 0 {
            return;
        }
        if self.pending.len() >= self.max_pending {
            self.pending.pop_front();
        }
        self.pending.push_back(click);
    }

    /// Drains all buffered clicks in FIFO arrival order.
    pub(crate) fn drain(&mut self) -> Vec<Click> {
        self.pending.drain(..).collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pending.len()
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.seen_keys.clear();
    }
}

impl Default for ClickInbox {
    fn default() -> Self {
        Self::new(PENDING_CLICKS_MAX)
    }
}
