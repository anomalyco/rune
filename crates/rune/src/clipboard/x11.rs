//! X11 multi-MIME clipboard protocol helpers (`TARGETS`, `SAVE_TARGETS`, `INCR`,
//! `SelectionClear`) and live `x11rb` clipboard owner/reader under `#[cfg(x11)]`.

use std::collections::{HashMap, HashSet, VecDeque};

use super::offer::{
    MIME_PASSWORD_HINT, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, SelectionKind, is_plain_text_mime,
    normalize_offered_types,
};

/// Maximum foreign X11 target atoms cached dynamically beyond the pinned core protocol atoms.
pub(crate) const MAX_DYNAMIC_ATOMS: usize = 512;

/// Bounded bidirectional X11 atom cache whose pinned core protocol atoms are never evicted.
#[derive(Debug, Default)]
pub(crate) struct AtomCache {
    core_atoms: HashSet<u32>,
    name_to_atom: HashMap<String, u32>,
    atom_to_name: HashMap<u32, String>,
    dynamic: VecDeque<(String, u32)>,
}

impl AtomCache {
    pub(crate) fn with_core(core: impl IntoIterator<Item = (&'static str, u32)>) -> Self {
        let mut cache = Self::default();
        for (name, atom) in core {
            if atom != 0 {
                cache.core_atoms.insert(atom);
                cache.name_to_atom.insert(name.to_owned(), atom);
                cache.atom_to_name.insert(atom, name.to_owned());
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
        self.atom_to_name.get(&atom).map(String::as_str)
    }

    pub(crate) fn insert(&mut self, name: String, atom: u32) {
        if atom == 0 || self.core_atoms.contains(&atom) {
            return;
        }
        if self.atom_to_name.get(&atom).is_some_and(|n| n == &name)
            && self.name_to_atom.get(&name) == Some(&atom)
        {
            return;
        }
        if self.name_to_atom.get(&name).is_some_and(|a| self.core_atoms.contains(a)) {
            return;
        }
        if let Some(prev_atom) = self.name_to_atom.remove(&name) {
            self.atom_to_name.remove(&prev_atom);
            self.dynamic.retain(|(_, a)| *a != prev_atom);
        }
        if let Some(prev_name) = self.atom_to_name.remove(&atom) {
            self.name_to_atom.remove(&prev_name);
            self.dynamic.retain(|(n, _)| n != &prev_name);
        }
        while self.dynamic.len() >= MAX_DYNAMIC_ATOMS {
            if let Some((ev_name, ev_atom)) = self.dynamic.pop_front() {
                self.name_to_atom.remove(&ev_name);
                self.atom_to_name.remove(&ev_atom);
            }
        }
        self.name_to_atom.insert(name.clone(), atom);
        self.atom_to_name.insert(atom, name.clone());
        self.dynamic.push_back((name, atom));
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
    let mut out = Vec::new();
    let mut has_plain = false;
    for &mime in offer_mimes {
        if !mime.is_empty() && !out.iter().any(|m: &String| m == mime) {
            out.push(mime.to_owned());
        }
        if is_plain_text_mime(mime) {
            has_plain = true;
        }
    }
    if has_plain {
        for alias in [MIME_TEXT_UTF8, "UTF8_STRING", MIME_TEXT_PLAIN, "STRING", "TEXT"] {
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
    x11_offered_target_names(offer_mimes, false)
        .into_iter()
        .filter(|name| {
            name != MIME_PASSWORD_HINT
                && !X11_METADATA_ATOMS.iter().any(|&meta| meta == name)
        })
        .collect()
}

/// Resolves an incoming X11 `SelectionRequest` target name to the matching MIME in `offer_mimes`.
pub(crate) fn x11_resolve_target_mime<'a>(
    requested: &str,
    offer_mimes: &'a [&'a str],
) -> Option<&'a str> {
    if let Some(&exact) = offer_mimes.iter().find(|&&m| m == requested) {
        return Some(exact);
    }
    if is_plain_text_mime(requested) {
        for pref in [MIME_TEXT_UTF8, MIME_TEXT_PLAIN] {
            if let Some(&found) = offer_mimes.iter().find(|&&m| m.eq_ignore_ascii_case(pref)) {
                return Some(found);
            }
        }
    }
    None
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

/// Returns whether an X11 `SelectionClear` event revokes our window's `CLIPBOARD` ownership.
pub(crate) const fn x11_should_clear_ownership(
    selection: u32,
    clipboard_atom: u32,
    owner: u32,
    our_window: u32,
) -> bool {
    selection == clipboard_atom && owner == our_window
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

#[cfg(x11)]
mod protocol;
#[cfg(x11)]
pub(super) mod wire;
