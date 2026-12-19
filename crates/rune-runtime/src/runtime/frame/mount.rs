//! `El::on_mount` and `El::on_unmount`: firing lifecycle handlers in the same frame before
//! drawing, with bounded follow-up commits so state changes render without a one-frame lag.

use super::*;

/// Maximum chained `El::on_mount` / `El::on_unmount` follow-up rounds in a single frame.
#[doc(hidden)] pub const MAX_MOUNT_ROUNDS: usize = 4;

struct LifecycleCall {
    #[doc(hidden)] pub handler: crate::el::PressFn,
    #[doc(hidden)] pub local_only: bool,
    #[doc(hidden)] pub key: types::NodeKey,
    path: types::NodePath,
    arm_unmount: Option<(NodeId, commit::ArmedUnmount)>,
}

impl RuntimeCore {
    #[inline]
    fn is_node_id_live(&self, id: NodeId) -> bool {
        self.tree
            .node_index
            .get(&id)
            .is_some_and(|&i| !self.subtree_exiting(i) && !self.subtree_unmounted(i))
    }

    /// Returns the sorted sparse `mount_nodes` / `unmount_nodes` slice for `0..present_len` and
    /// `present_len` when `prev_summary` matches the current tree, or `None` to fall back to a
    /// full scan over `0..self.tree.nodes.len()`.
    #[inline]
    fn sparse_lifecycle_nodes(&self, unmount: bool) -> Option<(&[usize], usize)> {
        let total_len = self.tree.nodes.len();
        let present_len = self.commit.memo.present_len.min(total_len);
        let summary = &self.commit.apply_scratch.prev_summary;
        if !summary.matches(
            self.tree.nodes_gen(),
            present_len,
            total_len,
            self.tree.nodes.as_ptr() as usize,
        ) {
            return None;
        }
        let list = if unmount {
            summary.flags.unmount_nodes.as_slice()
        } else {
            summary.flags.mount_nodes.as_slice()
        };
        #[cfg(debug_assertions)]
        {
            let expected = self.tree.nodes[..present_len]
                .iter()
                .enumerate()
                .filter(|(_, n)| {
                    n.handlers.get().is_some_and(|h| {
                        if unmount {
                            h.on_unmount.is_some()
                        } else {
                            h.on_mount.is_some()
                        }
                    })
                })
                .map(|(i, _)| i);
            debug_assert!(
                list.iter().copied().eq(expected),
                "sparse lifecycle index list diverged from present nodes (unmount={unmount})",
            );
        }
        Some((list, present_len))
    }

    #[inline]
    fn for_each_lifecycle_node(&self, unmount: bool, mut visit: impl FnMut(usize)) {
        let total_len = self.tree.nodes.len();
        if let Some((list, present_len)) = self.sparse_lifecycle_nodes(unmount) {
            for &i in list {
                visit(i);
            }
            for i in present_len..total_len {
                visit(i);
            }
        } else {
            for i in 0..total_len {
                visit(i);
            }
        }
    }

    /// Synchronizes live `El::on_unmount` registrations at every commit boundary:
    /// - Evicts non-live ids from `mounted_seen` so a remove + same-ID remount across commits
    ///   before delivery keeps `on_mount` / `on_unmount` paired 1:1.
    /// - Refreshes each live (non-exiting, non-unmounted) element's latest `on_unmount` closure,
    ///   `local_only` flag, and tree order in `unmount_armed`.
    /// - Disarms elements that stayed live while dropping their `on_unmount` prop.
    /// - Enqueues previously armed elements that left the live tree into `pending_unmounts` in
    ///   reverse tree order so subsequent commits or same-ID remounts before delivery never
    ///   overwrite or stale-close them.
    #[doc(hidden)] pub fn sync_unmount_lifecycle_on_commit(&mut self) {
        if !self.commit.mounted_seen_empty() {
            let (prev_seen, mut live_seen) = self.commit.take_mounted_seen();
            for id in prev_seen.iter().copied() {
                if self.is_node_id_live(id) {
                    live_seen.insert(id);
                }
            }
            self.commit.set_mounted_seen(live_seen, prev_seen);
        }
        if !self.tree.has_unmount && self.commit.unmount_armed_empty() {
            if self.commit.panic.is_panicked() {
                self.commit.clear_pending_unmounts();
            }
            return;
        }
        let (mut prev_armed, mut next_armed) = self.commit.take_unmount_armed();
        if self.tree.has_unmount {
            self.for_each_lifecycle_node(true, |i| {
                let n = &self.tree.nodes[i];
                let Some(h) = n.handlers.get() else {
                    return;
                };
                let Some(f) = h.on_unmount.clone() else {
                    return;
                };
                if self.subtree_exiting(i) || self.subtree_unmounted(i) {
                    return;
                }
                let was_armed = prev_armed.remove(&n.id).is_some();
                if was_armed || h.on_mount.is_none() || self.commit.is_mount_seen(n.id) {
                    next_armed.insert(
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
            });
        }
        if self.commit.panic.is_panicked() {
            self.commit.clear_pending_unmounts();
        } else if !prev_armed.is_empty() {
            let mut batch = Vec::new();
            for (id, armed) in prev_armed.drain() {
                if !self.is_node_id_live(id) {
                    batch.push(armed);
                }
            }
            if batch.len() > 1 {
                rune_core::sort::small_sort_unstable_by(&mut batch, |a, b| b.order < a.order);
            }
            if !batch.is_empty() {
                self.commit.extend_pending_unmounts(batch);
            }
        }
        self.commit.set_unmount_armed(next_armed, prev_armed);
    }

    /// Whether any live, non-exiting, non-unmounted element with `El::on_mount` has not fired yet,
    /// or any `El::on_unmount` callback is queued and waiting to fire (for example after hitting
    /// [`MAX_MOUNT_ROUNDS`] in a chained lifecycle round).
    #[doc(hidden)] pub fn mounts_pending(&self) -> bool {
        if !self.commit.panic.is_panicked() && self.commit.has_pending_unmounts() {
            return true;
        }
        if !self.tree.has_mount || self.commit.mounted_gen() == self.commit.commit_gen() {
            return false;
        }
        let is_pending = |i: usize| {
            let n = &self.tree.nodes[i];
            n.handlers.get().is_some_and(|h| h.on_mount.is_some())
                && !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
                && !self.commit.is_mount_seen(n.id)
        };
        if let Some((list, present_len)) = self.sparse_lifecycle_nodes(false) {
            list.iter().copied().any(is_pending)
                || (present_len..self.tree.nodes.len()).any(is_pending)
        } else {
            (0..self.tree.nodes.len()).any(is_pending)
        }
    }

    /// Fires queued `El::on_unmount` callbacks (in FIFO commit order, reverse tree order per
    /// commit) ahead of newly mounted live `El::on_mount` callbacks (in tree order), re-committing
    /// state changes in the same frame before scrolling and painting, bounded to `max_rounds`
    /// (at most [`MAX_MOUNT_ROUNDS`] across a frame). Returns the number of rounds used and
    /// whether any non-local-only change committed.
    #[inline]
    #[doc(hidden)] pub fn deliver_mounts(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        commits0: u64,
        end_of_frame: &mut super::EndOfFrameRequests,
        max_rounds: usize,
    ) -> (usize, bool) {
        if max_rounds == 0
            || (!self.tree.has_mount
                && self.commit.mounted_seen_empty()
                && !self.commit.has_pending_unmounts())
            || (self.commit.mounted_gen() == self.commit.commit_gen()
                && !self.commit.has_pending_unmounts())
        {
            return (0, false);
        }
        self.deliver_mounts_active(app, tx, commits0, end_of_frame, max_rounds)
    }

    #[inline(never)]
    fn deliver_mounts_active(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        commits0: u64,
        end_of_frame: &mut super::EndOfFrameRequests,
        max_rounds: usize,
    ) -> (usize, bool) {
        let mut rounds_used = 0usize;
        let mut any_shared = false;
        for _ in 0..max_rounds {
            let unmounts_to_fire = if self.commit.panic.is_panicked() {
                self.commit.clear_pending_unmounts();
                Vec::new()
            } else {
                self.commit.take_pending_unmounts()
            };
            let (prev_seen, mut live_seen) = self.commit.take_mounted_seen();
            let mut mounts_to_fire = Vec::new();
            if self.tree.has_mount {
                self.for_each_lifecycle_node(false, |i| {
                    let n = &self.tree.nodes[i];
                    let Some(h) = n.handlers.get() else {
                        return;
                    };
                    let Some(f) = h.on_mount.clone() else {
                        return;
                    };
                    if self.subtree_exiting(i) || self.subtree_unmounted(i) {
                        return;
                    }
                    live_seen.insert(n.id);
                    if !prev_seen.contains(&n.id) {
                        let local_only = self.is_node_local_only(i);
                        let arm_unmount = h.on_unmount.clone().map(|uh| {
                            (
                                n.id,
                                commit::ArmedUnmount {
                                    handler: uh,
                                    local_only,
                                    order: i,
                                    key: n.key.clone(),
                                    path: n.path.clone(),
                                },
                            )
                        });
                        mounts_to_fire.push(LifecycleCall {
                            handler: f,
                            local_only,
                            key: n.key.clone(),
                            path: n.path.clone(),
                            arm_unmount,
                        });
                    }
                });
            }
            self.commit.set_mounted_seen(live_seen, prev_seen);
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
                    arm_unmount: None,
                })
                .chain(mounts_to_fire);
            for call in calls {
                if let Some((id, armed)) = call.arm_unmount {
                    self.commit.insert_unmount_armed(id, armed);
                }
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
                        self.commit.note_state_mutated();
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
                    self.commit.note_state_mutated();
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
                if !self.commit.has_pending_unmounts() {
                    self.commit.set_mounted_gen(self.commit.commit_gen());
                }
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
                    self.tree.geom(&self.commit.layout),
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
    /// `El::on_mount` without marking newly mounted (un-fired) nodes as seen. If any un-fired
    /// live mounts or queued `pending_unmounts` remain, schedules an immediate next-frame wake so
    /// deferred lifecycle callbacks run automatically on the next frame; otherwise marks the
    /// current commit generation synchronized.
    fn prune_mounted_seen_after_cap(&mut self) {
        let (prev_seen, mut kept_seen) = self.commit.take_mounted_seen();
        let mut any_pending =
            !self.commit.panic.is_panicked() && self.commit.has_pending_unmounts();
        if self.commit.panic.is_panicked() {
            self.commit.clear_pending_unmounts();
        }
        if self.tree.has_mount {
            self.for_each_lifecycle_node(false, |i| {
                let n = &self.tree.nodes[i];
                if n.handlers.get().is_none_or(|h| h.on_mount.is_none()) {
                    return;
                }
                if self.subtree_exiting(i) || self.subtree_unmounted(i) {
                    return;
                }
                if prev_seen.contains(&n.id) {
                    kept_seen.insert(n.id);
                } else {
                    any_pending = true;
                }
            });
        }
        self.commit.set_mounted_seen(kept_seen, prev_seen);
        if any_pending {
            self.schedule_wakes([std::time::Duration::ZERO]);
        } else {
            self.commit.set_mounted_gen(self.commit.commit_gen());
        }
    }
}
