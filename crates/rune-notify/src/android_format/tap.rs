//! Tap-activation intent filtering, deduplication keys, and the bounded pre-handler click inbox.

use std::collections::VecDeque;

use super::payload::decode_payload;
use super::{FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY, PENDING_CLICKS_MAX};
use crate::{ACTION, Click};

/// Raw fields extracted from an Android `Intent` for notification tap activation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IntentTapInput<'a> {
    /// `true` during `Activity.onCreate` when `savedInstanceState != null` (rotation/recreation).
    pub recreated: bool,
    /// Raw `Intent.getFlags()` bitmask.
    pub flags: u32,
    /// `EXTRA_NOTIFICATION_PAYLOAD` string extra, if present.
    pub payload: Option<&'a str>,
    /// `EXTRA_NOTIFICATION_ID` string extra fallback for custom hosts omitting the full payload.
    pub fallback_id: Option<&'a str>,
    /// Optional `EXTRA_NOTIFICATION_ACTION` button ID.
    pub action: Option<&'a str>,
    /// Optional `EXTRA_NOTIFICATION_NONCE` per-post deduplication token.
    pub nonce: Option<&'a str>,
}

/// Builds a canonical deduplication key when a non-empty tap nonce is present.
pub(crate) fn tap_dedup_key(id: &str, action: Option<&str>, nonce: Option<&str>) -> Option<String> {
    let nonce = nonce.filter(|n| !n.is_empty())?;
    Some(format!("{id}\0{}\0{nonce}", action.unwrap_or("")))
}

/// Validates and converts Android `Intent` tap fields into a `(Click, Option<dedup_key>)`.
///
/// Rejects recreated activities (`savedInstanceState != null`) and Recents relaunches
/// (`FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`) so stale notification taps are never replayed.
pub(crate) fn extract_tap(input: IntentTapInput<'_>) -> Option<(Click, Option<String>)> {
    if input.recreated || (input.flags & FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0 {
        return None;
    }
    let mut click = match input.payload {
        Some(raw) => decode_payload(raw)?,
        None => {
            let id = input.fallback_id.filter(|s| !s.is_empty())?;
            Click { id: id.to_owned(), info: Vec::new() }
        }
    };
    if let Some(action) = input.action.filter(|a| !a.is_empty())
        && click.action().is_none()
    {
        click.info.push((ACTION.to_owned(), action.to_owned()));
    }
    let dedup = tap_dedup_key(&click.id, click.action(), input.nonce);
    Some((click, dedup))
}

/// Bounded FIFO inbox for Android notification taps arriving before [`crate::on_click`] is
/// installed (including cold-launch taps), paired with a bounded deduplication window.
#[derive(Debug)]
pub(crate) struct TapInbox {
    max_pending: usize,
    max_seen: usize,
    pending: VecDeque<Click>,
    seen_keys: VecDeque<String>,
}

impl TapInbox {
    pub(crate) fn new(max_pending: usize) -> Self {
        Self {
            max_pending,
            max_seen: max_pending.saturating_mul(2),
            pending: VecDeque::new(),
            seen_keys: VecDeque::new(),
        }
    }

    /// Records `key` in the deduplication window. Returns `false` if already seen recently.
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

    /// Buffers `click` for delivery once `on_click` is installed, evicting the oldest entry if full.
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
}

impl Default for TapInbox {
    fn default() -> Self {
        Self::new(PENDING_CLICKS_MAX)
    }
}
