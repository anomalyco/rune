//! `El::on_mount`: firing mount handlers in the same frame before drawing, with bounded
//! follow-up commits so state changes made on mount render without a one-frame lag.

use super::*;

/// Maximum chained `El::on_mount` follow-up rounds in a single frame.
pub(in crate::runtime) const MAX_MOUNT_ROUNDS: usize = 4;

impl RuntimeCore {
    /// Whether any live, non-exiting, non-unmounted element with `El::on_mount` has not fired yet
    /// (for example after hitting [`MAX_MOUNT_ROUNDS`] in a chained mount).
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    pub(in crate::runtime) fn mounts_pending(&self) -> bool {
        if !self.tree.has_mount || self.commit.mounted_gen() == self.commit.commit_gen() {
            return false;
        }
        self.tree.nodes.iter().enumerate().any(|(i, n)| {
            n.handlers.get().is_some_and(|h| h.on_mount.is_some())
                && !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
                && !self.commit.is_mount_seen(n.id)
        })
    }

    /// Fires `El::on_mount` for newly mounted live elements in tree order and re-commits their
    /// state changes in the same frame before scrolling and painting, bounded to `max_rounds`
    /// (at most [`MAX_MOUNT_ROUNDS`] across a frame). Returns the number of rounds used.
    pub(in crate::runtime) fn deliver_mounts(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        commits0: u64,
        end_of_frame: &mut super::EndOfFrameRequests,
        max_rounds: usize,
    ) -> (usize, bool) {
        if max_rounds == 0 || (!self.tree.has_mount && self.commit.mounted_seen_empty()) {
            return (0, false);
        }
        if self.commit.mounted_gen() == self.commit.commit_gen() {
            return (0, false);
        }
        let mut rounds_used = 0usize;
        let mut any_shared = false;
        for _ in 0..max_rounds {
            let (prev, mut live_seen) = self.commit.take_mounted_seen();
            let mut to_fire = Vec::new();
            if self.tree.has_mount {
                for (i, n) in self.tree.nodes.iter().enumerate() {
                    let Some(f) = n.handlers.get().and_then(|h| h.on_mount.clone()) else {
                        continue;
                    };
                    if self.subtree_exiting(i) || self.subtree_unmounted(i) {
                        continue;
                    }
                    live_seen.insert(n.id);
                    if !prev.contains(&n.id) {
                        to_fire.push((f, self.is_node_local_only(i), n.id));
                    }
                }
            }
            self.commit.set_mounted_seen(live_seen, prev);
            if to_fire.is_empty() {
                self.commit.set_mounted_gen(self.commit.commit_gen());
                return (rounds_used, any_shared);
            }
            rounds_used += 1;
            let mut round_tx = Tx::default();
            let mut dirty = false;
            for (f, node_local, node_id) in to_fire {
                let mut one = self.transaction(app);
                if self.panic_recovery_enabled() {
                    let _loc = panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
                    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.states(), &mut one))) {
                        drop(one);
                        let el_ctx = self.tree.nodes.iter().find(|n| n.id == node_id).map(|n| n.key.as_deref().unwrap_or(n.path.as_str()).to_owned());
                        self.handle_caught_panic_in(app, panic_recovery::PanicPhase::Handler, el_ctx.as_deref(), payload);
                        dirty = true;
                        any_shared = true;
                        break;
                    }
                } else {
                    f(app.states(), &mut one);
                }
                if node_local { one.local_only = true; }
                if std::mem::take(&mut one.live_only) {
                    one.commit = Commit::Animate;
                    one.motion = None;
                    one.follow_edge = false;
                    one.color_motion = None;
                } else {
                    dirty = true;
                    if !one.local_only { any_shared = true; }
                }
                merge(&mut round_tx, one);
            }
            end_of_frame.extend_from(&mut round_tx);
            self.latch_requests(app, &mut round_tx);
            self.schedule_tx_wakes(&mut round_tx);

            let needs_commit = dirty
                || self.commit.dirty
                || self.commit.relayout
                || self.kbd.focus_request.is_some();
            if needs_commit {
                self.capture_keeps(&mut round_tx);
            }
            let commit_mode = round_tx.commit;
            let asked_motion = std::mem::take(&mut round_tx.asked_motion);
            let motion = round_tx.motion.take();
            let color_motion = round_tx.color_motion.take();
            let follow_edge = std::mem::take(&mut round_tx.follow_edge);
            let follow_cold = round_tx.cold.as_deref_mut().and_then(|cold| cold.take_follow());
            merge(tx, round_tx);

            if !needs_commit {
                self.commit.set_mounted_gen(self.commit.commit_gen());
                return (rounds_used, any_shared);
            }

            let commit = if self.settled {
                Commit::SettleKeepScroll.merge(commit_mode)
            } else if commits0 == 0 || tx.commit.snaps() || tx.unprompted || !asked_motion {
                Commit::Instant.merge(commit_mode)
            } else {
                tx.commit.merge(commit_mode)
            };
            self.settled |= commit.lands();
            let preserve_scroll_slack = tx.preserve_scroll_slack
                || (commit == Commit::Instant && !tx.commit.lands() && tx.commit != Commit::Instant && commit_mode != Commit::Instant);
            let mut follow_tx = Tx {
                commit,
                preserve_scroll_slack,
                unprompted: tx.unprompted && !asked_motion,
                asked_motion,
                motion,
                color_motion,
                follow_edge,
                cold: follow_cold,
                ..Tx::default()
            };
            if self.tree.built && follow_tx.cold().is_some_and(|cold| !cold.text_flights.is_empty() || !cold.launches.is_empty()) {
                let tracing = self.tracing();
                self.motion.capture_flights(
                    &self.tree,
                    &mut self.paint,
                    &mut self.text,
                    self.env.scale,
                    self.viewport,
                    self.t,
                    tracing,
                    &mut follow_tx,
                );
            }
            self.commit.set_state_unchanged(false);
            let why = CommitWhy::DIRTY | if self.settled { CommitWhy::SETTLE } else { 0 };
            self.commit_for(app, &follow_tx, why);
            self.apply_keeps(app);
        }
        self.prune_mounted_seen_after_cap();
        (rounds_used, any_shared)
    }

    /// After exhausting `max_rounds`, removes any node ids that are no longer live with
    /// `El::on_mount` without marking newly mounted (un-fired) nodes as seen. If no un-fired
    /// live mounts remain, marks the current commit generation synchronized.
    fn prune_mounted_seen_after_cap(&mut self) {
        let (prev, mut kept) = self.commit.take_mounted_seen();
        let mut any_unfired = false;
        if self.tree.has_mount {
            for (i, n) in self.tree.nodes.iter().enumerate() {
                if n.handlers.get().is_none_or(|h| h.on_mount.is_none()) {
                    continue;
                }
                if self.subtree_exiting(i) || self.subtree_unmounted(i) {
                    continue;
                }
                if prev.contains(&n.id) {
                    kept.insert(n.id);
                } else {
                    any_unfired = true;
                }
            }
        }
        self.commit.set_mounted_seen(kept, prev);
        if !any_unfired {
            self.commit.set_mounted_gen(self.commit.commit_gen());
        }
    }
}

#[cfg(test)]
#[path = "mount_tests.rs"]
mod tests;
