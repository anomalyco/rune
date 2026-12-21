//! Internal runtime backing stores for packed catalog plural names and per-locale message blobs.

#![forbid(unsafe_code)]

use super::spans::Messages;

/// Runtime string list backed by a `&[&str]` slice or a contiguous UTF-8 pool with `u32` offsets.
#[derive(Clone, Copy, Debug)]
pub(super) enum StrTable {
    Slice(&'static [&'static str]),
    Packed {
        pool: &'static str,
        offs: &'static [u32],
    },
}

impl StrTable {
    pub(super) fn get(self, index: usize) -> Option<&'static str> {
        match self {
            Self::Slice(items) => items.get(index).copied(),
            Self::Packed { pool, offs } => {
                let start = usize::try_from(*offs.get(index)?).ok()?;
                let end = usize::try_from(*offs.get(index.checked_add(1)?)?).ok()?;
                pool.get(start..end)
            }
        }
    }
}

/// Per-locale message storage: a direct slice, a split source/deferred table with pooled web
/// asset paths, or concatenated embedded blobs paired with zero-initialized isolation slots.
#[derive(Clone, Copy, Debug)]
pub(super) enum MessageStore {
    Slice(&'static [Messages]),
    Split {
        source: &'static Messages,
        rest: &'static [Messages],
        web_assets: StrTable,
    },
    PackedEmbedded {
        text: &'static str,
        text_offs: &'static [u32],
        spans: &'static [u8],
        spans_offs: &'static [u32],
        slots: &'static [Messages],
    },
}

impl MessageStore {
    pub(super) fn slot(self, locale: usize) -> Option<&'static Messages> {
        match self {
            Self::Slice(messages) | Self::PackedEmbedded { slots: messages, .. } => {
                messages.get(locale)
            }
            Self::Split { source, rest, .. } => {
                if locale == 0 {
                    Some(source)
                } else {
                    rest.get(locale - 1)
                }
            }
        }
    }

    fn embedded_raw(self, locale: usize) -> Option<(&'static str, &'static [u8])> {
        let Self::PackedEmbedded {
            text,
            text_offs,
            spans,
            spans_offs,
            ..
        } = self
        else {
            return None;
        };
        let next = locale.checked_add(1)?;
        let t_start = usize::try_from(*text_offs.get(locale)?).ok()?;
        let t_end = usize::try_from(*text_offs.get(next)?).ok()?;
        let s_start = usize::try_from(*spans_offs.get(locale)?).ok()?;
        let s_end = usize::try_from(*spans_offs.get(next)?).ok()?;
        Some((text.get(t_start..t_end)?, spans.get(s_start..s_end)?))
    }

    pub(super) fn present(self, locale: usize) -> bool {
        match self {
            Self::Slice(_) | Self::Split { .. } => self.slot(locale).is_some_and(Messages::present),
            Self::PackedEmbedded { slots, .. } => locale < slots.len(),
        }
    }

    pub(super) fn web_assets(self, locale: usize) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Slice(messages) => messages.get(locale).and_then(Messages::web_assets),
            Self::Split {
                source,
                rest,
                web_assets,
            } => {
                let Some(idx) = locale.checked_sub(1) else {
                    return source.web_assets();
                };
                if idx >= rest.len() {
                    return None;
                }
                let base = idx.checked_mul(2)?;
                Some((web_assets.get(base)?, web_assets.get(base.checked_add(1)?)?))
            }
            Self::PackedEmbedded { .. } => None,
        }
    }

    pub(super) fn get_message(self, locale: usize, key: usize) -> Option<&'static str> {
        match self {
            Self::Slice(_) | Self::Split { .. } => self.slot(locale)?.get(key),
            Self::PackedEmbedded { .. } => Messages::slice_in(self.embedded_raw(locale)?, key),
        }
    }

    pub(super) fn get_message_isolated(self, locale: usize, key: usize) -> Option<&'static str> {
        match self {
            Self::Slice(_) | Self::Split { .. } => self.slot(locale)?.get_isolated(key),
            Self::PackedEmbedded { .. } => {
                let raw = self.embedded_raw(locale)?;
                self.slot(locale)?.get_isolated_in(raw, key)
            }
        }
    }
}
