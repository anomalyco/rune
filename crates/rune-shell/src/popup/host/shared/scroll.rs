//! Cross-surface `Tx::scroll_*` routing for shared-state [`PopupHost`] popups (#13869).

use crate::runtime::api::shared_popup::UnresolvedScroll;
use crate::time::Instant;

use super::super::super::types::PopupId;
use super::super::PopupHost;
use super::dispatch::{finish_shared_input, mapped_surface_geom};
use super::with_taken_content;

/// Routes each unresolved scroll request to the topmost open, mapped shared popup whose tree
/// contains its target (skipping `exclude`), preserving per-popup order and leaving logical focus
/// untouched. Returns `(unmatched, mutated)`.
pub(super) fn route_scrolls_to_popups<S: 'static>(
    state: &mut S,
    get_host: &dyn Fn(&mut S) -> &mut PopupHost,
    reqs: Vec<UnresolvedScroll>,
    exclude: Option<PopupId>,
    now: Instant,
) -> (Vec<UnresolvedScroll>, bool) {
    if reqs.is_empty() {
        return (Vec::new(), false);
    }

    let mut grouped: Vec<(PopupId, Vec<UnresolvedScroll>)> = Vec::new();
    let mut unmatched = Vec::new();
    {
        let h = get_host(state);
        let candidates: Vec<PopupId> = h
            .order
            .iter()
            .copied()
            .rev()
            .filter(|&id| {
                Some(id) != exclude
                    && h.entries.get(&id).is_some_and(|e| {
                        e.state.is_mapped()
                            && e.content.as_deref().is_some_and(|c| c.is_shared())
                    })
            })
            .collect();

        for req in reqs {
            let mut target = None;
            for &id in &candidates {
                let matches = h
                    .entries
                    .get_mut(&id)
                    .and_then(|e| e.content.as_deref_mut())
                    .is_some_and(|c| c.core_mut().can_resolve_shared_scroll(&req));
                if matches {
                    target = Some(id);
                    break;
                }
            }
            match target {
                Some(id) => {
                    if let Some((_, list)) = grouped.iter_mut().find(|(pid, _)| *pid == id) {
                        list.push(req);
                    } else {
                        grouped.push((id, vec![req]));
                    }
                }
                None => unmatched.push(req),
            }
        }
    }

    let mut mutated = false;
    for (id, list) in grouped {
        let Some((rect, scale)) = mapped_surface_geom(get_host(state), id) else {
            unmatched.extend(list);
            continue;
        };
        let queued = with_taken_content(state, get_host, id, |_, content| {
            content.core_mut().queue_shared_scroll_requests(list);
        })
        .is_some();
        if queued {
            mutated |= finish_shared_input(state, get_host, id, rect, scale, now, false);
        }
    }

    (unmatched, mutated)
}
