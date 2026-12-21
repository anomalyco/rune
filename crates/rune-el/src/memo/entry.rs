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
#[doc(hidden)] pub struct EntryCold {
    /// Nearest enclosing named memo/region full path for `EntryKey::Digest` entries (`None` for
    /// top-level `cached()` and for `EntryKey::Named`), so `evict_prefix` drops nested `cached()`
    /// entries without allocating any string.
    #[doc(hidden)] pub owner_path: Option<Rc<str>>,
    /// Exact chain of active `Provided::id`s when built (no strong refs to values).
    #[doc(hidden)] pub provided: Option<Rc<provided::IdNode>>,
    /// Memos built inside this one's closure, kept while this one is reused.
    #[doc(hidden)] pub nested: Vec<EntryKey>,
    /// `0` while live; otherwise the `keep_epoch` when this entry first went unmounted.
    #[doc(hidden)] pub cold_since: u64,
    /// `NaN` while live; otherwise the clock seconds (`RuntimeCore::now_clock`) when this entry
    /// first went unmounted, for native age expiry on `TrimUnused` (see `cold_age`).
    #[doc(hidden)] pub cold_at_s: f64,
    /// `0` outside a [`RetainedRegion`](super::RetainedRegion), else the owning region's id.
    #[doc(hidden)] pub retained_region: u64,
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

    #[inline(never)]
    fn empty_ref() -> &'static Self {
        Self::EMPTY
    }
}

impl EntryCold {
    #[inline]
    #[doc(hidden)] pub fn is_default(&self) -> bool {
        self.owner_path.is_none()
            && self.provided.is_none()
            && self.nested.is_empty()
            && self.cold_since == 0
            && self.cold_at_s.is_nan()
            && self.retained_region == 0
    }
}

#[doc(hidden)] pub struct Entry {
    pub id: EntryKey,
    #[doc(hidden)] pub version: u64,
    pub built: BuiltRc,
    #[doc(hidden)] pub key: Option<Rc<str>>,
    /// The `Cx` and `Tracked` reads its build made, its nested memos' included (`Cold::NONE` when
    /// empty so leaf row memos pay one pointer instead of four `Vec` headers).
    #[doc(hidden)] pub reads: crate::cold::Cold<Reads>,
    /// Cold/nested/eviction tail (`Cold::NONE` for live leaf memos).
    #[doc(hidden)] pub cold: crate::cold::Cold<EntryCold>,
    /// The view build that last used it.
    #[doc(hidden)] pub pass: u64,
    /// `0` when built in `view`, else [`virtual_row_tag`](super::virtual_row_tag) of the
    /// `virtual_rows` row that built it.
    #[doc(hidden)] pub virtual_row: u64,
    /// Nesting depth when built, used to evict enclosing parents before nested children on ties.
    #[doc(hidden)] pub depth: u16,
    /// `true` once reused in a later commit or re-inserted from the recently-evicted ghost ring.
    #[doc(hidden)] pub promoted: bool,
    /// Low 32 bits of `keep_epoch` when built/promoted (ignores same-commit retry passes).
    #[doc(hidden)] pub commit: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Entry>() <= 128);

impl Entry {
    #[inline]
    #[doc(hidden)] pub fn clear_cold_state(&mut self) {
        if let Some(c) = self.cold.get_mut_if_some() {
            c.cold_since = 0;
            c.cold_at_s = cold_age::UNSET;
            if c.is_default() {
                self.cold = crate::cold::Cold::NONE;
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_retained_region(&mut self, region: u64) {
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

#[doc(hidden)] pub struct ColdEvictItem {
    pub cold_since: u64,
    #[doc(hidden)] pub pass: u64,
    pub depth: u16,
    #[doc(hidden)] pub sort_len: usize,
    pub id: EntryKey,
}