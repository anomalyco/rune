//! `El::on_mount` and `El::on_unmount`: firing lifecycle handlers in the same frame before
//! drawing, with bounded follow-up commits so state changes render without a one-frame lag.

use super::*;

/// Maximum chained `El::on_mount` / `El::on_unmount` follow-up rounds in a single frame.
pub(in crate::runtime) const MAX_MOUNT_ROUNDS: usize = 4;

struct LifecycleCall {
    handler: crate::el::PressFn,
    local_only: bool,
    key: types::NodeKey,
    path: types::NodePath,
}

impl RuntimeCore {
    #[inline]
    fn is_node_id_live(&self, id: NodeId) -> bool {
        self.tree
            .node_index
            .get(&id)
            .is_some_and(|&i| !self.subtree_exiting(i) && !self.subtree_unmounted(i))
    }

    /// Whether any live, non-exiting, non-unmounted element with `El::on_mount` has not fired yet,
    /// or any armed `El::on_unmount` element has left the live tree and is waiting to fire
    /// (for example after hitting [`MAX_MOUNT_ROUNDS`] in a chained lifecycle round).
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test)), allow(dead_code))]
    pub(in crate::runtime) fn mounts_pending(&self) -> bool {
        if (!self.tree.has_mount && self.commit.unmount_armed_empty())
            || self.commit.mounted_gen() == self.commit.commit_gen()
        {
            return false;
        }
        let mount_pending = self.tree.has_mount
            && self.tree.nodes.iter().enumerate().any(|(i, n)| {
                n.handlers.get().is_some_and(|h| h.on_mount.is_some())
                    && !self.subtree_exiting(i)
                    && !self.subtree_unmounted(i)
                    && !self.commit.is_mount_seen(n.id)
            });
        mount_pending
            || (!self.commit.panic.is_panicked()
                && self.commit.any_unmount_armed(|&id| !self.is_node_id_live(id)))
    }

    /// Fires `El::on_unmount` (in reverse tree order) for previously live elements that left the
    /// live tree or entered `Exiting`/`Unmounted`, followed by `El::on_mount` (in tree order) for
    /// newly mounted live elements, re-committing state changes in the same frame before scrolling
    /// and painting, bounded to `max_rounds` (at most [`MAX_MOUNT_ROUNDS`] across a frame).
    /// Returns the number of rounds used and whether any non-local-only change committed.
    pub(in crate::runtime) fn deliver_mounts(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        commits0: u64,
        end_of_frame: &mut super::EndOfFrameRequests,
        max_rounds: usize,
    ) -> (usize, bool) {
        if max_rounds == 0
            || (!self.tree.has_mount
                && !self.tree.has_unmount
                && self.commit.mounted_seen_empty()
                && self.commit.unmount_armed_empty())
        {
            return (0, false);
        }
        if self.commit.mounted_gen() == self.commit.commit_gen() {
            return (0, false);
        }
        let mut rounds_used = 0usize;
        let mut any_shared = false;
        for _ in 0..max_rounds {
            let (prev_seen, mut live_seen) = self.commit.take_mounted_seen();
            let (mut prev_armed, mut next_armed) = self.commit.take_unmount_armed();
            let mut mounts_to_fire = Vec::new();
            if self.tree.has_mount || self.tree.has_unmount {
                for (i, n) in self.tree.nodes.iter().enumerate() {
                    let Some(h) = n.handlers.get() else {
                        continue;
                    };
                    let has_mount = h.on_mount.is_some();
                    let has_unmount = h.on_unmount.is_some();
                    if !has_mount && !has_unmount {
                        continue;
                    }
                    if self.subtree_exiting(i) || self.subtree_unmounted(i) {
                        continue;
                    }
                    let node_local = self.is_node_local_only(i);
                    if let Some(f) = h.on_mount.clone() {
                        live_seen.insert(n.id);
                        if !prev_seen.contains(&n.id) {
                            mounts_to_fire.push(LifecycleCall {
                                handler: f,
                                local_only: node_local,
                                key: n.key.clone(),
                                path: n.path.clone(),
                            });
                        }
                    }
                    if let Some(f) = h.on_unmount.clone() {
                        prev_armed.remove(&n.id);
                        next_armed.insert(
                            n.id,
                            commit::ArmedUnmount {
                                handler: f,
                                local_only: node_local,
                                order: i,
                                key: n.key.clone(),
                                path: n.path.clone(),
                            },
                        );
                    }
                }
            }
            let mut unmounts_to_fire = Vec::new();
            if !prev_armed.is_empty() && !self.commit.panic.is_panicked() {
                for (id, armed) in prev_armed.drain() {
                    if !self.is_node_id_live(id) {
                        unmounts_to_fire.push(armed);
                    }
                }
                if unmounts_to_fire.len() > 1 {
                    unmounts_to_fire.sort_unstable_by(|a, b| b.order.cmp(&a.order));
                }
            }
            self.commit.set_mounted_seen(live_seen, prev_seen);
            self.commit.set_unmount_armed(next_armed, prev_armed);
            if unmounts_to_fire.is_empty() && mounts_to_fire.is_empty() {
                self.commit.set_mounted_gen(self.commit.commit_gen());
                return (rounds_used, any_shared);
            }
            rounds_used += 1;
            let mut round_tx = Tx::default();
            let mut dirty = false;
            let calls = unmounts_to_fire
                .into_iter()
                .map(|a| LifecycleCall {
                    handler: a.handler,
                    local_only: a.local_only,
                    key: a.key,
                    path: a.path,
                })
                .chain(mounts_to_fire);
            for call in calls {
                let mut one = self.transaction(app);
                let f = call.handler;
                if self.panic_recovery_enabled() {
                    let _loc = panic_recovery::LocationScopeGuard::enter(
                        self.panic_location_capture_enabled(),
                    );
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            f(app.states(), &mut one)
                        }))
                    {
                        drop(one);
                        let el_ctx = call.key.as_deref().unwrap_or(call.path.as_str());
                        self.handle_caught_panic_in(
                            app,
                            panic_recovery::PanicPhase::Handler,
                            Some(el_ctx),
                            payload,
                        );
                        dirty = true;
                        any_shared = true;
                        break;
                    }
                } else {
                    f(app.states(), &mut one);
                }
                if call.local_only {
                    one.local_only = true;
                }
                if std::mem::take(&mut one.live_only) {
                    one.strip_live_only_motion();
                } else {
                    dirty = true;
                    if !one.local_only {
                        any_shared = true;
                    }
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
            let follow_cold = round_tx
                .cold
                .as_deref_mut()
                .and_then(|cold| cold.take_follow());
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
                || (commit == Commit::Instant
                    && !tx.commit.lands()
                    && tx.commit != Commit::Instant
                    && commit_mode != Commit::Instant);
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
            if self.tree.built
                && follow_tx
                    .cold()
                    .is_some_and(|cold| !cold.text_flights.is_empty() || !cold.launches.is_empty())
            {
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
    /// `El::on_mount` without marking newly mounted (un-fired) nodes as seen, refreshes live
    /// armed `El::on_unmount` entries, and retains any armed entries that left the live tree so
    /// their `El::on_unmount` still fires on the next frame. If no un-fired live mounts or
    /// pending unmounts remain, marks the current commit generation synchronized.
    fn prune_mounted_seen_after_cap(&mut self) {
        let (prev_seen, mut kept_seen) = self.commit.take_mounted_seen();
        let (mut prev_armed, mut kept_armed) = self.commit.take_unmount_armed();
        let mut any_pending = false;
        if self.tree.has_mount || self.tree.has_unmount {
            for (i, n) in self.tree.nodes.iter().enumerate() {
                let Some(h) = n.handlers.get() else {
                    continue;
                };
                let has_mount = h.on_mount.is_some();
                let has_unmount = h.on_unmount.is_some();
                if !has_mount && !has_unmount {
                    continue;
                }
                if self.subtree_exiting(i) || self.subtree_unmounted(i) {
                    continue;
                }
                let mut unfired_mount = false;
                if has_mount {
                    if prev_seen.contains(&n.id) {
                        kept_seen.insert(n.id);
                    } else {
                        unfired_mount = true;
                        any_pending = true;
                    }
                }
                if let Some(f) = h.on_unmount.clone() {
                    let was_armed = prev_armed.remove(&n.id).is_some();
                    if was_armed || !unfired_mount {
                        kept_armed.insert(
                            n.id,
                            commit::ArmedUnmount {
                                handler: f,
                                local_only: self.is_node_local_only(i),
                                order: i,
                                key: n.key.clone(),
                                path: n.path.clone(),
                            },
                        );
                    }
                }
            }
        }
        if !prev_armed.is_empty() && !self.commit.panic.is_panicked() {
            for (id, armed) in prev_armed.drain() {
                if !self.is_node_id_live(id) {
                    kept_armed.insert(id, armed);
                    any_pending = true;
                }
            }
        }
        self.commit.set_mounted_seen(kept_seen, prev_seen);
        self.commit.set_unmount_armed(kept_armed, prev_armed);
        if !any_pending {
            self.commit.set_mounted_gen(self.commit.commit_gen());
        }
    }
}

#[cfg(test)]
#[path = "mount_tests.rs"]
mod tests;
