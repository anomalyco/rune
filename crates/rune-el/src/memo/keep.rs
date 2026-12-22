//! Keeping live memo entries across reused subtrees and mounted virtual rows.

use super::key::EntryKey;
use super::{MemoCache, SCOPES, retention, revive_matching};

/// Marks the memos built inside a reused one as used, so they survive to its next build.
pub(super) fn keep_nested_rows(cache: &mut MemoCache, ids: &mut Vec<(EntryKey, u64)>, pass: u64, keep_epoch: u32, promote: bool) {
    while let Some((id, virtual_row)) = ids.pop() {
        let entry = match &id {
            EntryKey::Named(name) => cache.entries.get_mut(name),
            EntryKey::Digest(dk) => cache.digest_entries.get_mut(dk),
        };
        if let Some(e) = entry
            && e.pass != pass
        {
            if promote && e.commit != keep_epoch {
                e.promoted = true;
                e.commit = keep_epoch;
            }
            retention::touch_and_revive(&mut cache.gauges, &mut cache.retention, e, pass);
            let eff_vrow = if e.virtual_row != 0 { e.virtual_row } else { virtual_row };
            e.virtual_row = eff_vrow;
            if let Some(c) = e.cold.get()
                && !c.nested.is_empty()
            {
                ids.extend(c.nested.iter().map(|nested| (nested.clone(), eff_vrow)));
            }
        }
    }
}

/// Whether `id` was superseded by a replacement in the innermost active memo scope.
#[inline]
#[doc(hidden)] pub fn is_dead_built_id(id: u64) -> bool {
    SCOPES.with_borrow(|scopes| {
        scopes
            .last()
            .is_some_and(|s| !s.cache.dead_built_ids.is_empty() && s.cache.dead_built_ids.contains(&id))
    })
}

/// Marks the memos `virtual_rows` rows tagged `tags` built as used this pass, with the memos
/// built inside them: a list kept whole builds none of its rows, and they stay for when it does.
#[doc(hidden)] pub fn keep_rows(tags: impl Iterator<Item = u64>) {
    SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut() else { return };
        let tags: rune_core::HashSet<u64> = tags.collect();
        let pass = s.cache.pass;
        revive_matching(&mut s.cache, pass, |e| tags.contains(&e.virtual_row));
    });
}
