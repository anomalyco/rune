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
                    let key = crate::rewind::stable_element_key(n.path.as_str(), n.id.0);
                    let q = crate::rewind::quantize(paint.drawn[i], paint.inh_scratch[i].opacity);
                    tape.sample_tagged_str(key, n.id.0, q, false, n.trace_name, || {
                        n.key.as_deref().unwrap_or(n.path.as_str())
                    });
                }
            } else {
                for (i, n) in nodes.iter().enumerate() {
                    let secure = n.in_secure() || n.is_secure();
                    if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                        if secure {
                            let key = crate::rewind::stable_element_key(n.path.as_str(), n.id.0);
                            tape.scrub_node_name(key);
                        }
                        continue;
                    }
                    let key = crate::rewind::stable_element_key(n.path.as_str(), n.id.0);
                    let q = crate::rewind::quantize(paint.drawn[i], paint.inh_scratch[i].opacity);
                    tape.sample_tagged_str(key, n.id.0, q, secure, n.trace_name, || {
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
        if rewind.is_paused() {
            return;
        }
        if changed_nodes.is_empty() {
            self.record_rewind_unchanged(clock, viewport, nodes, paint);
            return;
        }
        if paint.drawn.len() == nodes.len() && paint.inh_scratch.len() == nodes.len() {
            deltas.clear();
            let has_secure = self.has_secure_nodes;
            let mut duplicate_key = false;
            for &i in changed_nodes {
                let n = &nodes[i];
                if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                    continue;
                }
                let key = crate::rewind::stable_element_key(n.path.as_str(), n.id.0);
                if deltas.len() <= 64 && deltas.iter().any(|&(k, _, _)| k == key) {
                    duplicate_key = true;
                    break;
                }
                let q = crate::rewind::quantize(paint.drawn[i], paint.inh_scratch[i].opacity);
                let secure = has_secure && (n.in_secure() || n.is_secure());
                deltas.push((key, q, secure));
            }
            if !duplicate_key
                && rewind.record_slot_deltas(self.rewind_writer_id(), clock, viewport, deltas)
            {
                return;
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
