//! Feeds an attached [`Rewind`](crate::rewind::Rewind) each frame: every keyed or trace-named
//! element on screen, its drawn rect and opacity (ancestors included).

use super::*;

impl tracks::MotionState {
    pub(crate) fn record_rewind(&self, clock: f64, viewport: (f32, f32), nodes: &[Node], paint: &paint_state::PaintState) {
        let Some(rewind) = &self.rewind else { return };
        let mut tape = rewind.lock();
        if tape.paused { return; }
        tape.begin(clock, viewport);
        if paint.drawn.len() == nodes.len() && paint.inh_scratch.len() == nodes.len() {
            for (i, n) in nodes.iter().enumerate() {
                let secure = n.is_secure();
                if (n.key.is_none() && n.trace_name.is_none()) || !paint.was_seen(i, true) {
                    if secure {
                        tape.scrub_node_name(n.id.0);
                    }
                    continue;
                }
                let q = crate::rewind::quantize(paint.drawn[i], paint.inh_scratch[i].opacity);
                tape.sample_tagged(n.id.0, q, secure, n.trace_name, || {
                    n.key.as_deref().unwrap_or(n.path.as_str()).to_owned()
                });
            }
        }
        tape.end();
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
        if rewind.record_unchanged(clock, viewport) {
            return;
        }
        self.record_rewind(clock, viewport, nodes, paint);
    }

    /// The recorder attached with `Tx::record_rewind`, if any.
    #[inline]
    pub(crate) fn rewind(&self) -> Option<&crate::rewind::Rewind> { self.rewind.as_ref() }
}
