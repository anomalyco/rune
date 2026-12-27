//! Opt-in, reference-counted clipboard change watcher backing [`on_changed`],
//! `App::on_clipboard_change`, and
//! `WindowSpec::on_clipboard_change`.
//!
//! No OS listener, socket, window, or background thread runs while zero subscribers are active.
//! When the first subscriber registers, the platform backend starts lazily; when the last
//! [`ClipboardSubscription`] drops, it stops cleanly.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::lock;

#[cfg(target_os = "ios")]
mod ios;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod win32;

/// Who owns the clipboard contents reported by [`ClipboardChange`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClipboardOwner {
    /// The clipboard is empty (no active offer).
    #[default]
    Empty,
    /// The clipboard holds an offer written by this process.
    Own,
    /// The clipboard holds an offer written by another client or process.
    Foreign,
}

/// Metadata-only description of a clipboard change delivered to [`on_changed_detail`] and
/// [`MemoryClipboard::on_changed_detail`](super::MemoryClipboard::on_changed_detail).
///
/// Never reads clipboard payloads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClipboardChange {
    /// Whether the clipboard is empty, owned by this process, or owned by another client.
    pub owner: ClipboardOwner,
    /// Offered MIME / format names (empty when [`ClipboardOwner::Empty`] or when a platform or
    /// peer does not expose them).
    pub formats: Vec<String>,
}

impl ClipboardChange {
    /// Constructs a [`ClipboardChange`] from an owner classification and format list.
    pub fn new(owner: ClipboardOwner, formats: Vec<String>) -> Self {
        Self { owner, formats }
    }
}

pub(super) type Callback = Arc<dyn Fn() + Send + Sync>;
pub(super) type DetailCallback = Arc<dyn Fn(&ClipboardChange) + Send + Sync>;

static OWN_REVISION: Mutex<Option<u64>> = Mutex::new(None);

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
static OWN_WL_DATA_CONTROL: AtomicBool = AtomicBool::new(false);

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
static OWN_X11_WINDOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
static OWN_FORMATS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
static PENDING_DETAIL: Mutex<Option<(u64, ClipboardChange)>> = Mutex::new(None);

#[allow(dead_code)]
pub(crate) fn note_own_revision(revision: Option<u64>) {
    *lock(&OWN_REVISION) = revision;
}

#[allow(dead_code)]
fn is_own_revision(revision: Option<u64>) -> bool {
    revision.is_some() && *lock(&OWN_REVISION) == revision
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(crate) fn set_own_wayland_data_control(owned: bool) {
    OWN_WL_DATA_CONTROL.store(owned, Ordering::Release);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(super) fn is_own_wayland_data_control() -> bool {
    OWN_WL_DATA_CONTROL.load(Ordering::Acquire)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(crate) fn set_own_x11_window(window: u32) {
    OWN_X11_WINDOW.store(window, Ordering::Release);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(super) fn is_own_x11_window(owner: u32) -> bool {
    owner != 0 && OWN_X11_WINDOW.load(Ordering::Acquire) == owner
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(crate) fn note_own_formats(formats: Vec<String>) {
    *lock(&OWN_FORMATS) = formats;
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(super) fn own_formats() -> Vec<String> {
    lock(&OWN_FORMATS).clone()
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(super) fn stage_pending_detail(revision: u64, change: ClipboardChange) {
    *lock(&PENDING_DETAIL) = Some((revision, change));
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn take_pending_detail(revision: Option<u64>) -> Option<ClipboardChange> {
    let mut guard = lock(&PENDING_DETAIL);
    if guard.as_ref().is_some_and(|(r, _)| Some(*r) == revision) {
        return guard.take().map(|(_, c)| c);
    }
    None
}

#[allow(dead_code)]
fn resolve_detail(revision: Option<u64>) -> ClipboardChange {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        if let Some(detail) = take_pending_detail(revision) {
            return detail;
        }
        let formats = super::native::clipboard_available_formats();
        let owner = if formats.is_empty() { ClipboardOwner::Empty } else { ClipboardOwner::Foreign };
        return ClipboardChange::new(owner, formats);
    }
    #[cfg(target_os = "windows")]
    {
        let formats = super::windows::win32::available_formats();
        let owner = if formats.is_empty() {
            ClipboardOwner::Empty
        } else if is_own_revision(revision) {
            ClipboardOwner::Own
        } else {
            ClipboardOwner::Foreign
        };
        return ClipboardChange::new(owner, formats);
    }
    #[cfg(target_os = "macos")]
    {
        let formats = super::native::general_pasteboard()
            .map(|pb| super::macos::available_formats(&pb))
            .unwrap_or_default();
        let owner = if formats.is_empty() {
            ClipboardOwner::Empty
        } else if is_own_revision(revision) {
            ClipboardOwner::Own
        } else {
            ClipboardOwner::Foreign
        };
        return ClipboardChange::new(owner, formats);
    }
    #[allow(unreachable_code)]
    {
        let owner = if is_own_revision(revision) { ClipboardOwner::Own } else { ClipboardOwner::Foreign };
        ClipboardChange::new(owner, Vec::new())
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(super) type EmitFn = Arc<dyn Fn(Option<u64>) + Send + Sync>;

/// Active subscription returned by [`on_changed`] or
/// [`MemoryClipboard::on_changed`](super::MemoryClipboard::on_changed).
///
/// Dropping the guard unregisters its callback. When the last live subscription drops, the
/// underlying platform clipboard watcher stops immediately.
#[must_use = "dropping the subscription stops watching clipboard changes"]
pub struct ClipboardSubscription {
    unsubscribe: Option<Box<dyn FnOnce() + Send>>,
}

impl ClipboardSubscription {
    pub(super) fn new(unsubscribe: impl FnOnce() + Send + 'static) -> Self {
        Self { unsubscribe: Some(Box::new(unsubscribe)) }
    }
}

impl Drop for ClipboardSubscription {
    fn drop(&mut self) {
        if let Some(unsubscribe) = self.unsubscribe.take() {
            unsubscribe();
        }
    }
}

impl std::fmt::Debug for ClipboardSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardSubscription")
            .field("active", &self.unsubscribe.is_some())
            .finish()
    }
}

/// Deduplicates clipboard change notifications against the last observed revision counter.
///
/// Revisions are compared for inequality (`!=`) rather than ordering so wrapping counters (such as
/// Windows' 32-bit `GetClipboardSequenceNumber`) still trigger on wrap-around.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RevisionTracker {
    seeded: bool,
    last: Option<u64>,
}

impl RevisionTracker {
    /// Seeds the baseline revision when a watcher starts so pre-existing clipboard contents do not
    /// trigger a spurious change callback.
    pub(crate) fn seed(&mut self, initial: Option<u64>) {
        self.seeded = true;
        self.last = initial;
    }

    /// Clears recorded state when the last subscriber drops.
    pub(crate) fn reset(&mut self) {
        self.seeded = false;
        self.last = None;
    }

    /// Evaluates a push notification carrying `revision` (`None` for event-only backends).
    ///
    /// Returns `false` when `revision` matches the last observed `Some(rev)`, deduplicating burst
    /// notifications for the same clipboard write.
    #[cfg_attr(all(not(test), any(target_os = "macos", target_arch = "wasm32")), allow(dead_code))]
    pub(crate) fn observe_push(&mut self, revision: Option<u64>) -> bool {
        match revision {
            Some(rev) => {
                if self.last == Some(rev) {
                    return false;
                }
                self.seeded = true;
                self.last = Some(rev);
                true
            }
            None => {
                self.seeded = true;
                self.last = None;
                true
            }
        }
    }

    /// Evaluates a polled revision sample (macOS `NSPasteboard.changeCount`).
    ///
    /// The first `Some(rev)` on an unseeded tracker establishes the baseline without firing, and
    /// `None` (unavailable pasteboard) never fires or clears the previous baseline.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn observe_poll(&mut self, revision: Option<u64>) -> bool {
        let Some(rev) = revision else {
            return false;
        };
        if !self.seeded {
            self.seeded = true;
            self.last = Some(rev);
            return false;
        }
        if self.last == Some(rev) {
            return false;
        }
        self.last = Some(rev);
        true
    }
}

/// Monotonic revision tracker exposed via [`crate::clipboard::revision`] on Linux/BSD strictly
/// while a push watcher is active.
///
/// The numeric counter never resets to zero across stop/restart cycles so revisions stay strictly
/// monotonic for the lifetime of the process and resubscribing never collides with a stale
/// revision cached before unsubscribing.
#[cfg_attr(
    not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
    allow(dead_code)
)]
#[derive(Default)]
pub(crate) struct LinuxRevision {
    active_count: AtomicUsize,
    counter: AtomicU64,
}

#[cfg_attr(
    not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
    allow(dead_code)
)]
impl LinuxRevision {
    pub(crate) const fn new() -> Self {
        Self { active_count: AtomicUsize::new(0), counter: AtomicU64::new(0) }
    }

    /// Marks the tracker active and advances the counter to a fresh non-zero baseline revision.
    pub(crate) fn activate(&self) -> u64 {
        let rev = self.counter.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.active_count.fetch_add(1, Ordering::AcqRel);
        rev
    }

    /// Records a new clipboard change and returns the updated revision.
    pub(crate) fn bump(&self) -> u64 {
        self.counter.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    /// Marks one active watcher session stopped.
    pub(crate) fn deactivate(&self) {
        self.active_count.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).ok();
    }

    /// Returns `Some(rev)` while at least one watcher session is active, otherwise `None`.
    pub(crate) fn get(&self) -> Option<u64> {
        (self.active_count.load(Ordering::Acquire) > 0).then(|| self.counter.load(Ordering::Acquire))
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
static LINUX_REVISION: LinuxRevision = LinuxRevision::new();

/// Current Linux/BSD clipboard revision (`Some(n)` only while a watcher is active).
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
pub(super) fn linux_revision() -> Option<u64> {
    LINUX_REVISION.get()
}

/// RAII lease keeping [`LINUX_REVISION`] active while a Linux watcher is alive.
///
/// Cloning shares a single release flag so calling [`deactivate_now`](Self::deactivate_now) on
/// handle drop *and* dropping the worker thread's clone decrements `active_count` exactly once.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[derive(Clone)]
pub(super) struct LinuxRevisionGuard {
    released: Arc<AtomicBool>,
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
impl LinuxRevisionGuard {
    pub(super) fn acquire() -> (Self, u64) {
        let rev = LINUX_REVISION.activate();
        (Self { released: Arc::new(AtomicBool::new(false)) }, rev)
    }

    pub(super) fn bump(&self) -> u64 {
        LINUX_REVISION.bump()
    }

    pub(super) fn deactivate_now(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            LINUX_REVISION.deactivate();
        }
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
impl Drop for LinuxRevisionGuard {
    fn drop(&mut self) {
        self.deactivate_now();
    }
}

/// Per-seat clipboard selection presence tracker for Wayland data-control and focused
/// `wl_data_device` watchers.
///
/// Every non-empty selection (`has_offer == true`) reports a change because Wayland mints a fresh
/// offer per copy, even when bytes match. Clearing a seat that held an offer (`true -> false`)
/// also reports a change; redundant empty events (`false -> false`) are deduplicated.
#[cfg_attr(
    not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
    allow(dead_code)
)]
#[derive(Debug, Default)]
pub(crate) struct SelectionTracker {
    seats: HashMap<u32, bool>,
}

#[cfg_attr(
    not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
    allow(dead_code)
)]
impl SelectionTracker {
    pub(crate) fn step(&mut self, seat_id: u32, has_offer: bool) -> bool {
        let prev = self.seats.insert(seat_id, has_offer).unwrap_or(false);
        has_offer || prev
    }

    pub(crate) fn remove_seat(&mut self, seat_id: u32) {
        self.seats.remove(&seat_id);
    }

    #[cfg_attr(
        not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))),
        allow(dead_code)
    )]
    pub(crate) fn clear(&mut self) {
        self.seats.clear();
    }
}

/// Pure transition function for X11 `XFixesSelectionNotify` events on `CLIPBOARD`.
///
/// Ignores other selections (such as `PRIMARY`). Non-zero owners always report a change (matching
/// repeated `SetSelectionOwner` calls by the same client window); owner-cleared events
/// (`owner == 0`) report a change only when an owner was previously tracked.
#[cfg_attr(not(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]
pub(crate) fn step_xfixes_selection(
    had_owner: &mut bool,
    selection: u32,
    clipboard_atom: u32,
    owner: u32,
) -> bool {
    if selection != clipboard_atom {
        return false;
    }
    let has_owner = owner != 0;
    let changed = has_owner || *had_owner;
    *had_owner = has_owner;
    changed
}

/// Lock-free-callback fan-out hub managing a lazily started, reference-counted watcher backend.
///
/// Lock ordering invariant: always lock `backend` before `slots` (never `slots` before `backend`).
/// Callbacks and backend teardown (`Drop`) always run with zero hub locks held so subscribers
/// can safely inspect the clipboard or drop their own [`ClipboardSubscription`] inside a callback.
struct SlotTable {
    next_id: u64,
    entries: Vec<(u64, Callback)>,
    detail_entries: Vec<(u64, DetailCallback)>,
    tracker: RevisionTracker,
}

impl SlotTable {
    #[inline]
    fn total(&self) -> usize {
        self.entries.len() + self.detail_entries.len()
    }
}

pub(crate) struct WatchHub<B> {
    slots: Mutex<SlotTable>,
    backend: Mutex<Option<B>>,
    started: AtomicBool,
    subscriber_count: AtomicUsize,
    detail_count: AtomicUsize,
}

impl<B> Default for WatchHub<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B> WatchHub<B> {
    pub(crate) fn new() -> Self {
        Self {
            slots: Mutex::new(SlotTable {
                next_id: 1,
                entries: Vec::new(),
                detail_entries: Vec::new(),
                tracker: RevisionTracker::default(),
            }),
            backend: Mutex::new(None),
            started: AtomicBool::new(false),
            subscriber_count: AtomicUsize::new(0),
            detail_count: AtomicUsize::new(0),
        }
    }

    /// Number of currently live subscriptions (lock-free fast path).
    #[inline]
    pub(crate) fn subscriber_count(&self) -> usize {
        self.subscriber_count.load(Ordering::Acquire)
    }

    /// Registers `callback`, calling `start()` on the `0 -> 1` transition if no backend is active.
    pub(crate) fn subscribe(
        self: &Arc<Self>,
        callback: Callback,
        start: impl FnOnce(&Arc<Self>) -> Option<(B, Option<u64>)>,
    ) -> ClipboardSubscription
    where
        B: Send + 'static,
    {
        let (id, first) = {
            let mut slots = lock(&self.slots);
            let id = slots.next_id;
            slots.next_id = slots.next_id.wrapping_add(1);
            slots.entries.push((id, callback));
            let total = slots.total();
            self.subscriber_count.store(total, Ordering::Release);
            (id, total == 1)
        };
        self.ensure_started(first, start);
        let hub = Arc::clone(self);
        ClipboardSubscription::new(move || hub.unsubscribe(id))
    }

    /// Registers a detailed `callback`, sharing the same lazily started platform backend.
    pub(crate) fn subscribe_detail(
        self: &Arc<Self>,
        callback: DetailCallback,
        start: impl FnOnce(&Arc<Self>) -> Option<(B, Option<u64>)>,
    ) -> ClipboardSubscription
    where
        B: Send + 'static,
    {
        let (id, first) = {
            let mut slots = lock(&self.slots);
            let id = slots.next_id;
            slots.next_id = slots.next_id.wrapping_add(1);
            slots.detail_entries.push((id, callback));
            let total = slots.total();
            self.detail_count.store(slots.detail_entries.len(), Ordering::Release);
            self.subscriber_count.store(total, Ordering::Release);
            (id, total == 1)
        };
        self.ensure_started(first, start);
        let hub = Arc::clone(self);
        ClipboardSubscription::new(move || hub.unsubscribe(id))
    }

    fn ensure_started(
        self: &Arc<Self>,
        first: bool,
        start: impl FnOnce(&Arc<Self>) -> Option<(B, Option<u64>)>,
    ) {
        if first || !self.started.load(Ordering::Acquire) {
            let mut backend = lock(&self.backend);
            let still_needed = lock(&self.slots).total() > 0;
            if still_needed && backend.is_none() {
                if let Some((handle, initial_rev)) = start(self) {
                    lock(&self.slots).tracker.seed(initial_rev);
                    *backend = Some(handle);
                }
                self.started.store(true, Ordering::Release);
            }
        }
    }

    fn unsubscribe(&self, id: u64) {
        let empty = {
            let mut slots = lock(&self.slots);
            slots.entries.retain(|(entry_id, _)| *entry_id != id);
            slots.detail_entries.retain(|(entry_id, _)| *entry_id != id);
            let total = slots.total();
            self.detail_count.store(slots.detail_entries.len(), Ordering::Release);
            self.subscriber_count.store(total, Ordering::Release);
            total == 0
        };
        if empty {
            let stopped = {
                let mut backend = lock(&self.backend);
                let mut slots = lock(&self.slots);
                if slots.total() == 0 {
                    slots.tracker.reset();
                    self.started.store(false, Ordering::Release);
                    backend.take()
                } else {
                    None
                }
            };
            drop(stopped);
        }
    }

    /// Delivers a push change notification, deduplicating against the last seen revision.
    #[cfg_attr(all(not(test), any(target_os = "macos", target_arch = "wasm32")), allow(dead_code))]
    pub(crate) fn emit_push(&self, revision: Option<u64>) {
        if self.subscriber_count() == 0 {
            return;
        }
        let (callbacks, details) = {
            let mut slots = lock(&self.slots);
            if slots.total() == 0 || !slots.tracker.observe_push(revision) {
                return;
            }
            (
                slots.entries.iter().map(|(_, cb)| Arc::clone(cb)).collect::<Vec<_>>(),
                slots.detail_entries.iter().map(|(_, cb)| Arc::clone(cb)).collect::<Vec<_>>(),
            )
        };
        fan_out(&callbacks);
        if !details.is_empty() {
            let change = resolve_detail(revision);
            fan_out_detail(&details, &change);
        }
    }

    /// Delivers a polled revision sample, seeding on first sample and suppressing duplicates.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn emit_poll(&self, revision: Option<u64>) {
        if self.subscriber_count() == 0 {
            return;
        }
        let (callbacks, details) = {
            let mut slots = lock(&self.slots);
            if slots.total() == 0 || !slots.tracker.observe_poll(revision) {
                return;
            }
            (
                slots.entries.iter().map(|(_, cb)| Arc::clone(cb)).collect::<Vec<_>>(),
                slots.detail_entries.iter().map(|(_, cb)| Arc::clone(cb)).collect::<Vec<_>>(),
            )
        };
        fan_out(&callbacks);
        if !details.is_empty() {
            let change = resolve_detail(revision);
            fan_out_detail(&details, &change);
        }
    }
}

pub(super) fn fan_out(callbacks: &[Callback]) {
    for cb in callbacks {
        if catch_unwind(AssertUnwindSafe(|| cb())).is_err() {
            eprintln!("rune: clipboard change callback panicked");
        }
    }
}

pub(super) fn fan_out_detail(callbacks: &[DetailCallback], change: &ClipboardChange) {
    for cb in callbacks {
        if catch_unwind(AssertUnwindSafe(|| cb(change))).is_err() {
            eprintln!("rune: clipboard change callback panicked");
        }
    }
}

#[allow(dead_code)] // Variants hold RAII platform watchers for their Drop impls.
enum PlatformWatch {
    #[cfg(target_os = "windows")]
    Win32(win32::Win32ClipboardWatch),
    #[cfg(target_os = "macos")]
    MacOS(macos::MacClipboardWatch),
    #[cfg(target_os = "ios")]
    Ios(ios::IosClipboardWatch),
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    Linux(linux::LinuxClipboardWatch),
    #[cfg(target_os = "android")]
    Android,
    #[cfg(target_arch = "wasm32")]
    None,
}

static SYSTEM_HUB: OnceLock<Arc<WatchHub<PlatformWatch>>> = OnceLock::new();

fn system_hub() -> &'static Arc<WatchHub<PlatformWatch>> {
    SYSTEM_HUB.get_or_init(|| Arc::new(WatchHub::new()))
}

#[cfg(not(target_arch = "wasm32"))]
fn start_platform(hub: &Arc<WatchHub<PlatformWatch>>) -> Option<(PlatformWatch, Option<u64>)> {
    #[cfg(target_os = "windows")]
    {
        let emit_hub = Arc::clone(hub);
        let emit: EmitFn = Arc::new(move |rev| emit_hub.emit_push(rev));
        let (watch, initial) = win32::Win32ClipboardWatch::start(emit)?;
        return Some((PlatformWatch::Win32(watch), Some(initial)));
    }
    #[cfg(target_os = "macos")]
    {
        let emit_hub = Arc::clone(hub);
        let emit: EmitFn = Arc::new(move |rev| emit_hub.emit_poll(rev));
        let (watch, initial) = macos::MacClipboardWatch::start(emit)?;
        return Some((PlatformWatch::MacOS(watch), Some(initial)));
    }
    #[cfg(target_os = "ios")]
    {
        let emit_hub = Arc::clone(hub);
        let emit: EmitFn = Arc::new(move |rev| emit_hub.emit_push(rev));
        let (watch, initial) = ios::IosClipboardWatch::start(emit)?;
        return Some((PlatformWatch::Ios(watch), initial));
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        let emit_hub = Arc::clone(hub);
        let emit: EmitFn = Arc::new(move |rev| emit_hub.emit_push(rev));
        let (watch, initial) = linux::LinuxClipboardWatch::start(emit)?;
        return Some((PlatformWatch::Linux(watch), Some(initial)));
    }
    #[cfg(target_os = "android")]
    {
        let _ = hub;
        return Some((PlatformWatch::Android, super::android::revision()));
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(target_arch = "wasm32")]
fn start_platform(_hub: &Arc<WatchHub<PlatformWatch>>) -> Option<(PlatformWatch, Option<u64>)> {
    Some((PlatformWatch::None, None))
}

/// Subscribes to OS clipboard change notifications.
///
/// The watcher is strictly opt-in and reference-counted: no platform listener or background
/// thread runs while zero subscriptions are live, and the watcher stops as soon as the last
/// [`ClipboardSubscription`] drops.
///
/// Platform backends:
/// - **Windows:** hidden message-only window (`AddClipboardFormatListener` / `WM_CLIPBOARDUPDATE`).
/// - **macOS:** background watcher polling `NSPasteboard.changeCount` every 250 ms while at least
///   one subscription is live (zero idle wakeups otherwise).
/// - **Linux / BSD:** Wayland `ext_data_control_v1` / `zwlr_data_control_v1` selection events,
///   focused-window `wl_data_device.selection` events on Wayland compositors without data-control
///   (such as GNOME), or X11 `XFixesSelectSelectionInput` on `CLIPBOARD`. While active,
///   [`revision()`](super::revision) returns `Some(n)` and advances on every observed change.
/// - **iOS:** `UIPasteboardChangedNotification` / `UIPasteboardRemovedNotification` (metadata-only;
///   never triggers the iOS 16+ paste banner).
/// - **Android:** forwards the existing `ClipboardManager.OnPrimaryClipChangedListener` revisions.
/// - **Web:** no-op (browsers do not expose background clipboard change push events).
///
/// Callbacks may run on a background watcher thread and should avoid blocking inline; prefer
/// `App::on_clipboard_change` or
/// `WindowSpec::on_clipboard_change` for UI-thread
/// state updates.
#[must_use = "dropping the subscription stops watching clipboard changes"]
pub fn on_changed(callback: impl Fn() + Send + Sync + 'static) -> ClipboardSubscription {
    system_hub().subscribe(Arc::new(callback), start_platform)
}

/// Like [`on_changed`], but delivers a metadata-only [`ClipboardChange`] reporting whether the
/// clipboard is empty, owned by this process, or owned by another client, together with its
/// offered format names (never reading payloads).
#[must_use = "dropping the subscription stops watching clipboard changes"]
pub fn on_changed_detail(
    callback: impl Fn(&ClipboardChange) + Send + Sync + 'static,
) -> ClipboardSubscription {
    system_hub().subscribe_detail(Arc::new(callback), start_platform)
}

/// Whether at least one [`on_changed_detail`] subscriber is currently live.
#[inline]
#[doc(hidden)]
pub fn has_detail_subscribers() -> bool {
    SYSTEM_HUB.get().is_some_and(|h| h.detail_count.load(Ordering::Acquire) > 0)
}

/// Called from Android's `native_on_revision_changed` JNI callback. Zero-cost single atomic load
/// when no subscriber is registered.
#[cfg(target_os = "android")]
#[doc(hidden)]
pub fn notify_external_revision(revision: u64) {
    if let Some(hub) = SYSTEM_HUB.get() {
        hub.emit_push(Some(revision));
    }
}

/// True while the Linux watcher is active in focused-only `wl_data_device` fallback mode (Wayland
/// compositors without `ext_data_control_v1` / `zwlr_data_control_v1`, such as GNOME).
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub fn is_wayland_focused_active() -> bool {
    linux::is_focused_active()
}

/// Called by `platform::wayland::drop`'s `wl_data_device.selection` handler. Single atomic load
/// fast path when focused-only watching is inactive.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub fn notify_wayland_focused_selection(seat_id: u32, has_offer: bool) {
    linux::notify_focused_selection_detail(seat_id, has_offer, false, Vec::new());
}

/// Like [`notify_wayland_focused_selection`], also supplying ownership and offered MIME types for
/// [`on_changed_detail`] subscribers.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[doc(hidden)]
pub fn notify_wayland_focused_selection_detail(
    seat_id: u32,
    has_offer: bool,
    is_own: bool,
    formats: Vec<String>,
) {
    linux::notify_focused_selection_detail(seat_id, has_offer, is_own, formats);
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
