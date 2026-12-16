//! Compact cached memo entry (`Entry`), boxed cold tail (`EntryCold`), and eviction sort item.

use std::rc::Rc;

use super::built::BuiltRc;
use super::key::EntryKey;
use super::reads::Reads;
use super::{cold_age, provided};

/// Cold/nested/eviction tail of a cached memo entry, allocated behind `Cold<EntryCold>` only
/// when non-default (nested memos, active `Provided` chain, `Digest` owner path, `RetainedRegion`,
/// or unmounted cold grace state) so live leaf row memos stay compact.
#[derive(Clone)]
pub(super) struct EntryCold {
    /// Nearest enclosing named memo/region full path for `EntryKey::Digest` entries (`None` for
    /// top-level `cached()` and for `EntryKey::Named`), so `evict_prefix` drops nested `cached()`
    /// entries without allocating any string.
    pub(super) owner_path: Option<Rc<str>>,
    /// Exact chain of active `Provided::id`s when built (no strong refs to values).
    pub(super) provided: Option<Rc<provided::IdNode>>,
    /// Memos built inside this one's closure, kept while this one is reused.
    pub(super) nested: Vec<EntryKey>,
    /// `0` while live; otherwise the `keep_epoch` when this entry first went unmounted.
    pub(super) cold_since: u64,
    /// `NaN` while live; otherwise the clock seconds (`RuntimeCore::now_clock`) when this entry
    /// first went unmounted, for native age expiry on `TrimUnused` (see `cold_age`).
    pub(super) cold_at_s: f64,
    /// `0` outside a [`RetainedRegion`](super::RetainedRegion), else the owning region's id.
    pub(super) retained_region: u64,
}

impl crate::cold::Empty for EntryCold {
    const EMPTY: &'static Self = &EntryCold {
        owner_path: None,
        provided: None,
        nested: Vec::new(),
        cold_since: 0,
        cold_at_s: cold_age::UNSET,
        retained_region: 0,
    };
}

impl EntryCold {
    #[inline]
    pub(super) fn is_default(&self) -> bool {
        self.owner_path.is_none()
            && self.provided.is_none()
            && self.nested.is_empty()
            && self.cold_since == 0
            && self.cold_at_s.is_nan()
            && self.retained_region == 0
    }
}

pub(super) struct Entry {
    pub(super) id: EntryKey,
    pub(super) version: u64,
    pub(super) built: BuiltRc,
    pub(super) key: Option<Rc<str>>,
    /// The `Cx` and `Tracked` reads its build made, its nested memos' included (`Cold::NONE` when
    /// empty so leaf row memos pay one pointer instead of four `Vec` headers).
    pub(super) reads: crate::cold::Cold<Reads>,
    /// Cold/nested/eviction tail (`Cold::NONE` for live leaf memos).
    pub(super) cold: crate::cold::Cold<EntryCold>,
    /// The view build that last used it.
    pub(super) pass: u64,
    /// `0` when built in `view`, else [`virtual_row_tag`](super::virtual_row_tag) of the
    /// `virtual_rows` row that built it.
    pub(super) virtual_row: u64,
    /// Nesting depth when built, used to evict enclosing parents before nested children on ties.
    pub(super) depth: u16,
    /// `true` once reused in a later commit or re-inserted from the recently-evicted ghost ring.
    pub(super) promoted: bool,
    /// Low 32 bits of `keep_epoch` when built/promoted (ignores same-commit retry passes).
    pub(super) commit: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Entry>() <= 128);

impl Entry {
    #[inline]
    pub(super) fn clear_cold_state(&mut self) {
        if let Some(c) = self.cold.get_mut_if_some() {
            c.cold_since = 0;
            c.cold_at_s = cold_age::UNSET;
            if c.is_default() {
                self.cold = crate::cold::Cold::NONE;
            }
        }
    }

    #[inline]
    pub(super) fn set_retained_region(&mut self, region: u64) {
        if self.cold.retained_region == region {
            return;
        }
        if region != 0 {
            self.cold.retained_region = region;
        } else if let Some(c) = self.cold.get_mut_if_some() {
            c.retained_region = 0;
            if c.is_default() {
                self.cold = crate::cold::Cold::NONE;
            }
        }
    }
}

pub(super) struct ColdEvictItem {
    pub(super) cold_since: u64,
    pub(super) pass: u64,
    pub(super) depth: u16,
    pub(super) sort_len: usize,
    pub(super) id: EntryKey,
}