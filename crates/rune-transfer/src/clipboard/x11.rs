//! X11 multi-MIME clipboard protocol helpers (`TARGETS`, `SAVE_TARGETS`, `INCR`,
//! `SelectionClear`) and live `libxcb` clipboard owner/reader under `#[cfg(x11)]`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::mime::{self, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, TEXT_ALIASES};
use super::offer::{MIME_PASSWORD_HINT, SelectionKind, normalize_offered_types};

/// Maximum foreign X11 target atoms cached dynamically beyond the pinned core protocol atoms.
pub(crate) const MAX_DYNAMIC_ATOMS: usize = 512;

/// Bounded bidirectional X11 atom cache whose pinned core protocol atoms are never evicted.
#[derive(Debug, Default)]
pub(crate) struct AtomCache {
    core_atoms: HashSet<u32>,
    name_to_atom: HashMap<Arc<str>, u32>,
    atom_to_name: HashMap<u32, Arc<str>>,
    dynamic: VecDeque<(Arc<str>, u32)>,
}

impl AtomCache {
    pub(crate) fn with_core(core: impl IntoIterator<Item = (&'static str, u32)>) -> Self {
        let mut cache = Self::default();
        for (name, atom) in core {
            if atom != 0 {
                let shared: Arc<str> = Arc::from(name);
                cache.core_atoms.insert(atom);
                cache.name_to_atom.insert(Arc::clone(&shared), atom);
                cache.atom_to_name.insert(atom, shared);
            }
        }
        cache
    }

    #[inline]
    pub(crate) fn get_atom(&self, name: &str) -> Option<u32> {
        self.name_to_atom.get(name).copied()
    }

    #[inline]
    pub(crate) fn get_name(&self, atom: u32) -> Option<&str> {
        self.atom_to_name.get(&atom).map(AsRef::as_ref)
    }

    pub(crate) fn insert(&mut self, name: String, atom: u32) {
        if atom == 0 || self.core_atoms.contains(&atom) {
            return;
        }
        // One SipHash probe of the foreign name serves the no-op, pinned-core and rebind checks.
        let prev_atom = self.name_to_atom.get(name.as_str()).copied();
        if prev_atom == Some(atom)
            && self.atom_to_name.get(&atom).is_some_and(|n| n.as_ref() == name.as_str())
        {
            return;
        }
        if prev_atom.is_some_and(|a| self.core_atoms.contains(&a)) {
            return;
        }
        if let Some(prev_atom) = prev_atom {
            self.name_to_atom.remove(name.as_str());
            self.atom_to_name.remove(&prev_atom);
            self.dynamic.retain(|(_, a)| *a != prev_atom);
        }
        if let Some(prev_name) = self.atom_to_name.remove(&atom) {
            self.name_to_atom.remove(&prev_name);
            // `dynamic` mirrors both maps pair for pair, so `prev_name`'s entry is the one holding
            // `atom`: compare the `u32` rather than every cached name's bytes.
            self.dynamic.retain(|&(_, a)| a != atom);
        }
        while self.dynamic.len() >= MAX_DYNAMIC_ATOMS {
            if let Some((ev_name, ev_atom)) = self.dynamic.pop_front() {
                self.name_to_atom.remove(&ev_name);
                self.atom_to_name.remove(&ev_atom);
            }
        }
        let shared: Arc<str> = Arc::from(name);
        self.name_to_atom.insert(Arc::clone(&shared), atom);
        self.atom_to_name.insert(atom, Arc::clone(&shared));
        self.dynamic.push_back((shared, atom));
    }

    #[cfg(test)]
    pub(crate) fn dynamic_len(&self) -> usize {
        self.dynamic.len()
    }
}

/// X11 selection metadata target names filtered out when reporting available MIME formats.
pub(crate) const X11_METADATA_ATOMS: &[&str] = &[
    "TARGETS",
    "TIMESTAMP",
    "MULTIPLE",
    "SAVE_TARGETS",
    "DELETE",
    "INSERT_SELECTION",
    "INSERT_PROPERTY",
    "ATOM_PAIR",
];

/// Builds the ordered, deduplicated X11 target names offered for a clipboard selection.
///
/// Adds `UTF8_STRING`, `STRING`, and `TEXT` aliases whenever a plain-text MIME type is present,
/// and appends `x-kde-passwordManagerHint` for secret copies.
pub(crate) fn x11_offered_target_names(offer_mimes: &[&str], secret: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(offer_mimes.len() + TEXT_ALIASES.len() + usize::from(secret));
    let mut has_plain = false;
    for &name in offer_mimes {
        if !name.is_empty() && !out.iter().any(|m: &String| m == name) {
            out.push(name.to_owned());
        }
        if mime::is_plain_text(name) {
            has_plain = true;
        }
    }
    if has_plain {
        for alias in TEXT_ALIASES {
            if !out.iter().any(|m| m == alias) {
                out.push(alias.to_owned());
            }
        }
    }
    if secret && !out.iter().any(|m| m == MIME_PASSWORD_HINT) {
        out.push(MIME_PASSWORD_HINT.to_owned());
    }
    out
}

/// Builds the X11 target list handed to `CLIPBOARD_MANAGER` via `SAVE_TARGETS` at exit.
///
/// Includes every data format (custom MIMEs, `text/uri-list`, `text/html`, `image/png`, text
/// aliases) and excludes selection metadata targets and password-manager hints.
pub(crate) fn x11_save_targets_names(offer_mimes: &[&str]) -> Vec<String> {
    let mut names = x11_offered_target_names(offer_mimes, false);
    names.retain(|name| {
        name != MIME_PASSWORD_HINT && !X11_METADATA_ATOMS.iter().any(|&meta| meta == name)
    });
    names
}

/// Resolves an incoming X11 `SelectionRequest` target name to the matching MIME in `offer_mimes`.
pub(crate) fn x11_resolve_target_mime<'a>(
    requested: &str,
    offer_mimes: &'a [&'a str],
) -> Option<&'a str> {
    mime::match_offered(offer_mimes.iter().copied(), requested)
}

/// Filters X11 `TARGETS` atom names into deduplicated data format names for callers.
pub(crate) fn x11_filter_advertised_targets(names: Vec<String>) -> Vec<String> {
    normalize_offered_types(
        names
            .into_iter()
            .filter(|name| !X11_METADATA_ATOMS.iter().any(|&meta| meta == name)),
    )
}

/// Selects the X11 selection atom (`CLIPBOARD` or `PRIMARY`) for a read request.
pub(crate) const fn x11_selection_atom(
    kind: SelectionKind,
    clipboard_atom: u32,
    primary_atom: u32,
) -> u32 {
    match kind {
        SelectionKind::Clipboard => clipboard_atom,
        SelectionKind::Primary => primary_atom,
    }
}

/// Ordered plain-text targets probed directly when a legacy X11 owner rejects `TARGETS`.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) const X11_TEXT_PROBE_ORDER: [&str; 5] =
    ["UTF8_STRING", MIME_TEXT_UTF8, MIME_TEXT_PLAIN, "STRING", "TEXT"];

/// Whether the X11 `DISPLAY` environment value is present and non-empty.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) fn x11_display_available(display: Option<&std::ffi::OsStr>) -> bool {
    display.is_some_and(|value| !value.is_empty())
}

/// Classifies an incoming X11 `SelectionNotify` event against an active `CLIPBOARD_MANAGER`
/// `SAVE_TARGETS` handoff.
///
/// Returns `None` when the event belongs to another requestor, selection, or target;
/// `Some(Rejected)` when `property == none_atom`; and `Some(Saved)` otherwise.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) const fn x11_classify_save_targets_notify(
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
    our_window: u32,
    clipboard_manager: u32,
    save_targets: u32,
    none_atom: u32,
) -> Option<super::ClipboardHandoffOutcome> {
    if requestor != our_window || selection != clipboard_manager || target != save_targets {
        return None;
    }
    if property == none_atom {
        Some(super::ClipboardHandoffOutcome::Rejected)
    } else {
        Some(super::ClipboardHandoffOutcome::Saved)
    }
}

/// Outcome of one `poll(2)` wait step inside [`x11_wait_save_targets`].
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveTargetsPoll {
    Ready,
    Interrupted,
    Timeout,
    Error,
}

/// Drives the bounded `SAVE_TARGETS` wait loop until `drain` observes a matching `SelectionNotify`,
/// `timeout` elapses, or `wait` fails.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) fn x11_wait_save_targets(
    timeout: std::time::Duration,
    mut now: impl FnMut() -> rune_core::time::Instant,
    mut drain: impl FnMut() -> Option<super::ClipboardHandoffOutcome>,
    mut wait: impl FnMut(std::time::Duration) -> SaveTargetsPoll,
) -> super::ClipboardHandoffOutcome {
    if timeout.is_zero() {
        return super::ClipboardHandoffOutcome::Skipped;
    }
    let clamped = super::process::clamp_handoff_timeout(timeout);
    let start = now();
    let deadline = start.checked_add(clamped).unwrap_or(start);
    loop {
        if let Some(outcome) = drain() {
            return outcome;
        }
        let rem = deadline.saturating_duration_since(now());
        if rem.is_zero() {
            return super::ClipboardHandoffOutcome::TimedOut;
        }
        match wait(rem) {
            SaveTargetsPoll::Ready | SaveTargetsPoll::Interrupted => continue,
            SaveTargetsPoll::Timeout => {
                return drain().unwrap_or(super::ClipboardHandoffOutcome::TimedOut);
            }
            SaveTargetsPoll::Error => return super::ClipboardHandoffOutcome::Rejected,
        }
    }
}

/// Computes the `X11Board::drop` thread-join bound so raising the configured `SAVE_TARGETS`
/// deadline past `base_bound` lets the handoff finish before detaching.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) fn x11_handoff_join_bound(
    handoff_timeout: std::time::Duration,
    base_bound: std::time::Duration,
) -> std::time::Duration {
    let clamped = super::process::clamp_handoff_timeout(handoff_timeout);
    base_bound.max(clamped.saturating_add(std::time::Duration::from_millis(100)))
}

/// Returns whether `SAVE_TARGETS` should be advertised and handed off to `CLIPBOARD_MANAGER`
/// on exit. Only non-secret `CLIPBOARD` selections participate; `PRIMARY` never does.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) const fn x11_should_save_targets(kind: SelectionKind, secret: bool) -> bool {
    matches!(kind, SelectionKind::Clipboard) && !secret
}

/// Builds the X11 metadata atom list advertised in a `TARGETS` reply. Includes `SAVE_TARGETS`
/// strictly when [`x11_should_save_targets`] allows it (non-secret `CLIPBOARD` only).
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) fn x11_advertised_metadata_atoms(
    kind: SelectionKind,
    secret: bool,
    targets: u32,
    timestamp: u32,
    multiple: u32,
    save_targets: u32,
) -> Vec<u32> {
    let mut atoms = Vec::with_capacity(4);
    atoms.extend_from_slice(&[targets, timestamp, multiple]);
    if x11_should_save_targets(kind, secret) {
        atoms.push(save_targets);
    }
    atoms
}

/// Returns the ICCCM property type atom for a `SelectionRequest` reply: `TEXT` replies advertise
/// the concrete `UTF8_STRING` encoding atom, while all other targets echo themselves.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) const fn x11_reply_type_atom(
    requested_target: u32,
    text_atom: u32,
    utf8_string_atom: u32,
) -> u32 {
    if requested_target == text_atom { utf8_string_atom } else { requested_target }
}

/// Encodes outgoing UTF-8 plain text into ISO-8859-1 bytes for an X11 `STRING` conversion.
/// Returns `None` if the input is not valid UTF-8 or contains characters outside `U+0000..=U+00FF`
/// so the owner cleanly declines `STRING` instead of labeling UTF-8 bytes as `STRING`.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) fn x11_encode_string_target(utf8_bytes: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(utf8_bytes).ok()?;
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let code = u32::from(ch);
        if code > 0xFF {
            return None;
        }
        out.push(code as u8);
    }
    Some(out)
}

/// Waits for an X11 worker write reply with atomic cancellation so a timed-out unclaimed write
/// never executes late, while an already-claimed write finishes and returns its definitive result.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) fn x11_wait_write_reply(
    offer: &super::offer::ClipboardOffer,
    cancelled: &std::sync::atomic::AtomicBool,
    rx: &std::sync::mpsc::Receiver<Result<(), String>>,
    timeout: std::time::Duration,
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            if cancelled.swap(true, Ordering::AcqRel) {
                return rx.recv().unwrap_or_else(|_| {
                    offer.fire_lost();
                    Err("X11 clipboard write channel closed".into())
                });
            }
            offer.fire_lost();
            Err("X11 clipboard write timed out".into())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            cancelled.store(true, Ordering::Release);
            offer.fire_lost();
            Err("X11 clipboard write channel closed".into())
        }
    }
}

/// Normalizes legacy X11 `STRING` / `TEXT` ISO-8859-1 bytes to UTF-8 when a UTF-8 plain-text
/// request falls back to a non-UTF-8 `STRING` or `TEXT` target. Explicit `"STRING"` format reads,
/// valid UTF-8 payloads, and non-text targets are returned untouched.
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test)), allow(dead_code))]
pub(crate) fn x11_normalize_text_bytes(
    requested: &str,
    matched_target: &str,
    reply_is_string: bool,
    bytes: Vec<u8>,
) -> Vec<u8> {
    if !mime::is_plain_text(requested) || requested.eq_ignore_ascii_case("STRING") {
        return bytes;
    }
    if std::str::from_utf8(&bytes).is_ok() {
        return bytes;
    }
    if matched_target.eq_ignore_ascii_case("STRING")
        || matched_target.eq_ignore_ascii_case("TEXT")
        || reply_is_string
    {
        return bytes.into_iter().map(char::from).collect::<String>().into_bytes();
    }
    bytes
}

/// Returns whether an X11 `SelectionClear` event revokes our window's owned selection.
pub(crate) const fn x11_should_clear_ownership(
    selection: u32,
    owned_selection: u32,
    owner: u32,
    our_window: u32,
) -> bool {
    selection == owned_selection && owner == our_window
}

/// Classifies an incoming X11 `SelectionNotify` event against an active `ConvertSelection` read.
///
/// Returns `None` when the event belongs to another requestor, selection, target, or property slot
/// (such as a late reply to an earlier timed-out conversion), `Some(false)` when the owner rejected
/// the matching conversion (`property == none_atom`), and `Some(true)` when `expected_property` was
/// populated and is ready to read.
pub(crate) const fn x11_matches_selection_notify(
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
    expected_requestor: u32,
    expected_selection: u32,
    expected_target: u32,
    expected_property: u32,
    none_atom: u32,
) -> Option<bool> {
    if requestor != expected_requestor
        || selection != expected_selection
        || target != expected_target
    {
        return None;
    }
    if property == none_atom {
        Some(false)
    } else if property == expected_property {
        Some(true)
    } else {
        None
    }
}

/// Returns deduplicated requestor windows from `removed_windows` that no longer have an active
/// outgoing `INCR` transfer and therefore should have their event mask reset, excluding
/// `our_window`.
pub(crate) fn x11_unwatched_incr_windows(
    our_window: u32,
    removed_windows: impl IntoIterator<Item = u32>,
    remaining_windows: impl IntoIterator<Item = u32>,
) -> Vec<u32> {
    let mut out = Vec::new();
    for window in removed_windows {
        if window != our_window && !out.contains(&window) {
            out.push(window);
        }
    }
    if out.is_empty() {
        return out;
    }
    let still_active: HashSet<u32> = remaining_windows.into_iter().collect();
    out.retain(|window| !still_active.contains(window));
    out.sort_unstable();
    out
}

/// Incremental (`INCR`) chunk sender for large X11 `SelectionRequest` replies.
#[derive(Debug, Clone)]
pub(crate) struct IncrSender {
    bytes: Vec<u8>,
    offset: usize,
    chunk_size: usize,
    sent_terminator: bool,
}

impl IncrSender {
    pub(crate) fn new(bytes: Vec<u8>, chunk_size: usize) -> Self {
        Self {
            bytes,
            offset: 0,
            chunk_size: chunk_size.max(1),
            sent_terminator: false,
        }
    }

    /// Returns the next chunk to write to the requestor property (`&[]` is the final EOF chunk).
    pub(crate) fn next_chunk(&mut self) -> &[u8] {
        if self.offset >= self.bytes.len() {
            self.sent_terminator = true;
            return &[];
        }
        let end = self.offset.saturating_add(self.chunk_size).min(self.bytes.len());
        let chunk = &self.bytes[self.offset..end];
        self.offset = end;
        chunk
    }

    /// Returns whether the final 0-byte `INCR` terminator chunk has been yielded.
    pub(crate) fn is_done(&self) -> bool {
        self.sent_terminator
    }
}

/// Result of feeding one X11 `INCR` chunk into [`IncrReceiver`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IncrReceiveStep {
    NeedMore,
    Complete,
    TooLarge,
}

/// Bounded incremental (`INCR`) receiver for large X11 `ConvertSelection` reads.
#[derive(Debug)]
pub(crate) struct IncrReceiver {
    buf: Vec<u8>,
    max_bytes: usize,
}

impl IncrReceiver {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self { buf: Vec::new(), max_bytes }
    }

    /// Appends one chunk from a `PropertyNotify(NEW_VALUE)` read.
    pub(crate) fn push_chunk(&mut self, chunk: &[u8]) -> IncrReceiveStep {
        if chunk.is_empty() {
            return IncrReceiveStep::Complete;
        }
        if self.buf.len().saturating_add(chunk.len()) > self.max_bytes {
            return IncrReceiveStep::TooLarge;
        }
        self.buf.extend_from_slice(chunk);
        IncrReceiveStep::NeedMore
    }

    /// Consumes the receiver and returns the reassembled bytes.
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod protocol;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
pub(super) mod wire;
#[cfg(test)]
#[path = "x11_tests.rs"]
mod tests;
