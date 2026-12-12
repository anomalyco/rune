//! Feeds an attached [`Rewind`](crate::rewind::Rewind) each frame: every keyed or trace-named
//! element on screen, its drawn rect and opacity (ancestors included).

use super::*;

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
        tape.begin(clock, viewport);
        if paint.drawn.len() == nodes.len() && paint.inh_scratch.len() == nodes.len() {
            if !self.has_secure_nodes {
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
            } else {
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
            }
        }
        tape.end_for(self.rewind_writer_id());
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
                deltas.clear();
                let has_secure = self.has_secure_nodes;
                let mut all_known = true;
                for &i in changed_nodes {
                    let n = &nodes[i];
                    if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                        continue;
                    }
                    let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
                    let Some(slot_id) = tape.lookup_present_slot(key) else {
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
