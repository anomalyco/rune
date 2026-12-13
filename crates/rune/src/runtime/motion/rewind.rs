//! Feeds an attached [`Rewind`](crate::rewind::Rewind) each frame: every keyed or trace-named
//! element on screen, its drawn rect and opacity (ancestors included).

use std::cell::RefCell;

use super::*;

const UNRESOLVED_SLOT: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct RewindTargetSlot {
    node_idx: u32,
    key: crate::rewind::StableKey,
    tape_slot: u32,
    last_drawn_bits: [u32; 4],
    last_opacity_bits: u32,
    was_seen: bool,
}

#[derive(Default)]
struct RewindTargetCache {
    writer_id: u64,
    valid: bool,
    tape_id: u64,
    nodes_ptr: usize,
    nodes_len: usize,
    nodes_gen: u64,
    compaction_epoch: u64,
    baseline_synced: bool,
    synced_serial: u32,
    synced_delta_epoch: u64,
    has_duplicate_keys: bool,
    slots: Vec<RewindTargetSlot>,
    pending_deltas: Vec<(u32, crate::rewind::Q)>,
    seen_keys: HashSet<crate::rewind::StableKey>,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    rebuilds: u64,
    #[cfg(test)]
    unchanged_fast_frames: u64,
    #[cfg(test)]
    delta_fast_frames: u64,
}

impl RewindTargetCache {
    #[inline]
    fn invalidate(&mut self) {
        self.valid = false;
        self.baseline_synced = false;
        self.has_duplicate_keys = false;
        self.slots.clear();
        self.pending_deltas.clear();
    }

    #[inline]
    fn matches(
        &self,
        tape_id: u64,
        nodes_ptr: usize,
        nodes_len: usize,
        nodes_gen: u64,
        compaction_epoch: u64,
    ) -> bool {
        self.valid
            && self.tape_id == tape_id
            && self.nodes_ptr == nodes_ptr
            && self.nodes_len == nodes_len
            && self.nodes_gen == nodes_gen
            && self.compaction_epoch == compaction_epoch
    }

    fn rebuild(
        &mut self,
        tape_id: u64,
        nodes: &[Node],
        nodes_gen: u64,
        compaction_epoch: u64,
        targets: &[usize],
        lookup_slot: impl Fn(crate::rewind::StableKey) -> Option<u32>,
    ) {
        self.slots.clear();
        self.slots
            .reserve(targets.len().saturating_sub(self.slots.len()));
        self.seen_keys.clear();
        let mut has_dup = false;
        for &i in targets {
            let n = &nodes[i];
            let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
            if !has_dup && !self.seen_keys.insert(key) {
                has_dup = true;
            }
            let tape_slot = lookup_slot(key).unwrap_or(UNRESOLVED_SLOT);
            self.slots.push(RewindTargetSlot {
                node_idx: i as u32,
                key,
                tape_slot,
                last_drawn_bits: [0; 4],
                last_opacity_bits: 0,
                was_seen: false,
            });
        }
        self.seen_keys.clear();
        self.valid = true;
        self.tape_id = tape_id;
        self.nodes_ptr = nodes.as_ptr() as usize;
        self.nodes_len = nodes.len();
        self.nodes_gen = nodes_gen;
        self.compaction_epoch = compaction_epoch;
        self.baseline_synced = false;
        self.has_duplicate_keys = has_dup;
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
    }
}

thread_local! {
    static REWIND_CACHES: RefCell<Vec<RewindTargetCache>> = const { RefCell::new(Vec::new()) };
}

fn with_writer_cache<R>(writer_id: u64, f: impl FnOnce(&mut RewindTargetCache) -> R) -> R {
    REWIND_CACHES.with(|cell| {
        let mut caches = cell.borrow_mut();
        let idx = if let Some(pos) = caches.iter().position(|c| c.writer_id == writer_id) {
            pos
        } else {
            if caches.len() >= 16 {
                caches.remove(0);
            }
            caches.push(RewindTargetCache {
                writer_id,
                ..RewindTargetCache::default()
            });
            caches.len() - 1
        };
        f(&mut caches[idx])
    })
}

fn invalidate_writer_cache(writer_id: u64) {
    let _ = REWIND_CACHES.try_with(|cell| {
        let mut caches = cell.borrow_mut();
        if let Some(cache) = caches.iter_mut().find(|c| c.writer_id == writer_id) {
            cache.invalidate();
        }
    });
}

#[cfg(test)]
pub(in crate::runtime) fn writer_cache_stats(writer_id: u64) -> (u64, u64, u64, u64) {
    REWIND_CACHES
        .try_with(|cell| {
            let caches = cell.borrow();
            caches
                .iter()
                .find(|c| c.writer_id == writer_id)
                .map_or((0, 0, 0, 0), |c| {
                    (c.hits, c.rebuilds, c.unchanged_fast_frames, c.delta_fast_frames)
                })
        })
        .unwrap_or((0, 0, 0, 0))
}

impl tracks::MotionState {
    pub(crate) fn record_rewind(
        &self,
        clock: f64,
        viewport: (f32, f32),
        nodes: &[Node],
        paint: &paint_state::PaintState,
    ) {
        let Some(rewind) = &self.rewind else { return };
        let mut tape = rewind.lock();
        if tape.is_paused() {
            return;
        }
        let writer_id = self.rewind_writer_id();
        if paint.drawn.len() == nodes.len() && paint.inh_scratch.len() == nodes.len() {
            if !self.has_secure_nodes {
                if let Some((lists, nodes_gen)) =
                    crate::runtime::node_lists::lookup_fresh_node_lists(nodes)
                {
                    with_writer_cache(writer_id, |cache| {
                        let epoch = tape.sync_compaction_epoch();
                        let tape_id = tape.tape_id();
                        let nodes_ptr = nodes.as_ptr() as usize;
                        let nodes_len = nodes.len();
                        if !cache.matches(tape_id, nodes_ptr, nodes_len, nodes_gen, epoch) {
                            cache.rebuild(
                                tape_id,
                                nodes,
                                nodes_gen,
                                epoch,
                                &lists.rewind_targets,
                                |key| tape.lookup_slot(key),
                            );
                        } else {
                            #[cfg(test)]
                            {
                                cache.hits += 1;
                            }
                        }

                        if cache.baseline_synced
                            && cache.synced_serial == tape.serial()
                            && cache.synced_delta_epoch == tape.delta_epoch()
                            && !cache.has_duplicate_keys
                            && tape.can_record_unchanged(writer_id, viewport)
                        {
                            cache.pending_deltas.clear();
                            let mut need_full = false;
                            for slot in &mut cache.slots {
                                let i = slot.node_idx as usize;
                                let seen_now = paint.was_seen(i, true);
                                if seen_now != slot.was_seen {
                                    need_full = true;
                                    break;
                                }
                                if !seen_now {
                                    continue;
                                }
                                let drawn = paint.drawn[i];
                                let opacity = paint.inh_scratch[i].opacity;
                                let drawn_bits = drawn.map(f32::to_bits);
                                let opacity_bits = opacity.to_bits();
                                if drawn_bits == slot.last_drawn_bits
                                    && opacity_bits == slot.last_opacity_bits
                                {
                                    continue;
                                }
                                let id = slot.tape_slot;
                                if !tape.is_present_slot_for_key(id, slot.key) {
                                    need_full = true;
                                    break;
                                }
                                let q = crate::rewind::quantize(drawn, opacity);
                                slot.last_drawn_bits = drawn_bits;
                                slot.last_opacity_bits = opacity_bits;
                                if q != tape.last_q(id) {
                                    cache.pending_deltas.push((id, q));
                                }
                            }
                            if !need_full {
                                let is_unchanged = cache.pending_deltas.is_empty();
                                let recorded = if is_unchanged {
                                    tape.record_unchanged(writer_id, clock, viewport)
                                } else {
                                    tape.record_slot_q_deltas(
                                        writer_id,
                                        clock,
                                        viewport,
                                        &cache.pending_deltas,
                                    )
                                };
                                cache.pending_deltas.clear();
                                let epoch_after = tape.sync_compaction_epoch();
                                if recorded && epoch_after == epoch {
                                    #[cfg(test)]
                                    if is_unchanged {
                                        cache.unchanged_fast_frames += 1;
                                    } else {
                                        cache.delta_fast_frames += 1;
                                    }
                                    return;
                                }
                                cache.invalidate();
                                if recorded {
                                    return;
                                }
                            } else {
                                cache.pending_deltas.clear();
                            }
                        }

                        let epoch_before = tape.sync_compaction_epoch();
                        if !cache.matches(tape_id, nodes_ptr, nodes_len, nodes_gen, epoch_before) {
                            cache.rebuild(
                                tape_id,
                                nodes,
                                nodes_gen,
                                epoch_before,
                                &lists.rewind_targets,
                                |key| tape.lookup_slot(key),
                            );
                        }
                        tape.begin(clock, viewport);
                        for slot in &mut cache.slots {
                            let i = slot.node_idx as usize;
                            let seen_now = paint.was_seen(i, true);
                            slot.was_seen = seen_now;
                            if !seen_now {
                                continue;
                            }
                            let drawn = paint.drawn[i];
                            let opacity = paint.inh_scratch[i].opacity;
                            slot.last_drawn_bits = drawn.map(f32::to_bits);
                            slot.last_opacity_bits = opacity.to_bits();
                            let q = crate::rewind::quantize(drawn, opacity);
                            let n = &nodes[i];
                            slot.tape_slot = tape.sample_cached_slot(
                                slot.tape_slot,
                                slot.key,
                                q,
                                false,
                                n.trace_name,
                                || n.key.as_deref().unwrap_or(n.path.as_str()),
                            );
                        }
                        tape.end_for(writer_id);
                        let epoch_after = tape.sync_compaction_epoch();
                        if epoch_after == epoch_before && tape.can_record_unchanged(writer_id, viewport)
                        {
                            cache.baseline_synced = true;
                            cache.synced_serial = tape.serial();
                            cache.synced_delta_epoch = tape.delta_epoch();
                        } else if epoch_after != epoch_before {
                            cache.invalidate();
                        } else {
                            cache.baseline_synced = false;
                        }
                    });
                    return;
                }
                invalidate_writer_cache(writer_id);
                tape.begin(clock, viewport);
                for (i, n) in nodes.iter().enumerate() {
                    if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                        continue;
                    }
                    let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                    let q = crate::rewind::quantize(paint.drawn[i], paint.inh_scratch[i].opacity);
                    tape.sample_tagged_str(key, q, false, n.trace_name, || {
                        n.key.as_deref().unwrap_or(n.path.as_str())
                    });
                }
                tape.end_for(writer_id);
                return;
            }
            invalidate_writer_cache(writer_id);
            tape.begin(clock, viewport);
            for (i, n) in nodes.iter().enumerate() {
                let secure = n.in_secure() || n.is_secure();
                if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                    if secure {
                        let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                        tape.scrub_key_name(key);
                    }
                    continue;
                }
                let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                let q = crate::rewind::quantize(paint.drawn[i], paint.inh_scratch[i].opacity);
                tape.sample_tagged_str(key, q, secure, n.trace_name, || {
                    n.key.as_deref().unwrap_or(n.path.as_str())
                });
            }
            tape.end_for(writer_id);
            return;
        }
        invalidate_writer_cache(writer_id);
        tape.begin(clock, viewport);
        tape.end_for(writer_id);
    }

    /// Whether the attached `Rewind` tape (if any) can append an unchanged frame for this
    /// window's writer ID and viewport without running a full sample pass.
    #[inline]
    pub(crate) fn rewind_can_record_unchanged(&self, viewport: (f32, f32)) -> bool {
        self.rewind
            .as_ref()
            .is_none_or(|r| r.can_record_unchanged(self.rewind_writer_id(), viewport))
    }

    /// Records an unchanged frame in O(1) when the attached `Rewind` tape is already synced,
    /// falling back to a full sample pass if another handle resumed or reset it concurrently.
    #[inline]
    pub(crate) fn record_rewind_unchanged(
        &self,
        clock: f64,
        viewport: (f32, f32),
        nodes: &[Node],
        paint: &paint_state::PaintState,
    ) {
        let Some(rewind) = &self.rewind else { return };
        if rewind.record_unchanged(self.rewind_writer_id(), clock, viewport) {
            return;
        }
        self.record_rewind(clock, viewport, nodes, paint);
    }

    /// Records an incremental O(slots) frame for `changed_nodes` (node indices in ascending
    /// preorder order), reusing `deltas` to avoid per-frame allocations when the attached `Rewind`
    /// tape is synced, falling back to a full sample pass if another handle resumed, reset, or
    /// desynced it concurrently.
    pub(crate) fn record_rewind_slot_deltas(
        &self,
        clock: f64,
        viewport: (f32, f32),
        nodes: &[Node],
        paint: &paint_state::PaintState,
        changed_nodes: &[usize],
        deltas: &mut Vec<(u64, crate::rewind::Q, bool)>,
    ) {
        let Some(rewind) = &self.rewind else { return };
        if changed_nodes.is_empty() {
            self.record_rewind_unchanged(clock, viewport, nodes, paint);
            return;
        }
        if paint.drawn.len() == nodes.len() && paint.inh_scratch.len() == nodes.len() {
            let mut tape = rewind.lock();
            if tape.is_paused() {
                return;
            }
            let writer_id = self.rewind_writer_id();
            if tape.can_record_unchanged(writer_id, viewport) {
                let epoch = tape.sync_compaction_epoch();
                let tape_id = tape.tape_id();
                let fresh_gen = crate::runtime::node_lists::lookup_fresh_node_lists(nodes)
                    .map(|(_, g)| g);
                deltas.clear();
                let has_secure = self.has_secure_nodes;
                let mut all_known = true;
                for &i in changed_nodes {
                    let n = &nodes[i];
                    if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                        continue;
                    }
                    let cached_slot = fresh_gen.and_then(|nodes_gen| {
                        with_writer_cache(writer_id, |cache| {
                            if !cache.matches(
                                tape_id,
                                nodes.as_ptr() as usize,
                                nodes.len(),
                                nodes_gen,
                                epoch,
                            ) {
                                return None;
                            }
                            let idx_u32 = u32::try_from(i).ok()?;
                            let pos = cache
                                .slots
                                .binary_search_by_key(&idx_u32, |s| s.node_idx)
                                .ok()?;
                            let slot = cache.slots[pos];
                            tape.is_present_slot_for_key(slot.tape_slot, slot.key)
                                .then_some(slot.tape_slot)
                        })
                    });
                    let slot_id = cached_slot.or_else(|| {
                        let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                        tape.lookup_present_slot(key)
                    });
                    let Some(slot_id) = slot_id else {
                        all_known = false;
                        break;
                    };
                    let slot_u64 = u64::from(slot_id);
                    if deltas.iter().any(|&(id, _, _)| id == slot_u64) {
                        all_known = false;
                        break;
                    }
                    let q = crate::rewind::quantize(paint.drawn[i], paint.inh_scratch[i].opacity);
                    let secure = has_secure && (n.in_secure() || n.is_secure());
                    deltas.push((slot_u64, q, secure));
                }
                if all_known && tape.record_resolved_slot_deltas(writer_id, clock, viewport, deltas)
                {
                    return;
                }
            }
        }
        self.record_rewind(clock, viewport, nodes, paint);
    }

    /// The recorder attached with `Tx::record_rewind`, if any.
    #[inline]
    pub(crate) fn rewind(&self) -> Option<&crate::rewind::Rewind> {
        self.rewind.as_ref()
    }
}

#[cfg(test)]
#[path = "rewind_tests.rs"]
mod tests;
