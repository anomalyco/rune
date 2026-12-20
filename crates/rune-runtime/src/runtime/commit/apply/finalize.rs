//! Post-diff commit finalization for [`RuntimeCore::apply`]: retiring removed nodes, committing
//! flattened/parked memo spans, syncing retained regions, pruning detached tables, and compacting
//! the layout engine.

#![forbid(unsafe_code)]

use super::*;

fn retained_node_flags(
    present_nodes: &[Node],
    flag_bits: u64,
) -> crate::memo::retained::RetainedNodeFlags {
    use super::super::prune::flags::{F_ASPECT_OR_ABOVE_FIT, F_REDACTED_TEXT};
    let flags = crate::memo::retained::RetainedNodeFlags {
        has_non_reusable_global: (flag_bits & F_ASPECT_OR_ABOVE_FIT) != 0,
        has_redacted: (flag_bits & F_REDACTED_TEXT) != 0,
    };
    #[cfg(debug_assertions)]
    {
        let mut expected = crate::memo::retained::RetainedNodeFlags::default();
        for n in present_nodes {
            expected.has_non_reusable_global |= n.has_aspect_or_above_fit();
            expected.has_redacted |= n.text().is_some_and(|t| t.redacted);
            if expected.has_non_reusable_global && expected.has_redacted {
                break;
            }
        }
        debug_assert_eq!(flags.has_non_reusable_global, expected.has_non_reusable_global);
        debug_assert_eq!(flags.has_redacted, expected.has_redacted);
    }
    #[cfg(not(debug_assertions))]
    let _ = present_nodes;
    flags
}

#[doc(hidden)] pub struct FinalizeApply {
    #[doc(hidden)] pub kind: relayout::CommitKind,
    #[doc(hidden)] pub taffy: LayoutEngine,
    #[doc(hidden)] pub nodes: Vec<Node>, #[doc(hidden)] pub next_origins: Vec<[f32; 2]>,
    #[doc(hidden)] pub next_overrides: HashMap<NodeId, MRect>,
    #[doc(hidden)] pub titlebar: crate::titlebar::TitlebarSet,
    #[doc(hidden)] pub memo_flattened: Option<Vec<memo_reuse::PendingFlat>>,
    #[doc(hidden)] pub memo_reused: Vec<memo_reuse::ReusedSpan>,
    #[doc(hidden)] pub above_fit_styles: Vec<(usize, CompactStyle)>,
    #[doc(hidden)] pub root_authored_height: Option<Dimension>,
    #[doc(hidden)] pub carried_non_reused: bool,
    #[doc(hidden)] pub retained_rebuilt: u64,
    #[doc(hidden)] pub retained_region_reads: Vec<(u64, crate::memo::RetainedRegionReads)>,
    #[doc(hidden)] pub eager_scroll_culls: Option<Vec<eager_scroll_cull::EagerCullViewport>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub retained_snapshots: Vec<(u64, Vec<String>)>,
    #[doc(hidden)] pub rebound_press: Option<String>,
    #[doc(hidden)] pub scratch: apply_scratch::ApplyScratch,
    #[doc(hidden)] pub next_summary: scan::TreeScanSummary,
    #[doc(hidden)] pub first: bool,
    #[doc(hidden)] pub instant: bool,
    #[doc(hidden)] pub tracing: bool,
    #[doc(hidden)] pub prev_summary_valid: bool,
    #[doc(hidden)] pub any_gone: bool,
    #[doc(hidden)] pub drew_nothing: Vec<bool>,
    #[doc(hidden)] pub exit_parents: HashSet<NodeId>,
    #[doc(hidden)] pub time_scaled: bool,
    #[doc(hidden)] pub time_scales: Vec<f32>,
    #[doc(hidden)] pub skip_spans: Vec<memo_reuse::CleanApplySpan>,
    #[doc(hidden)] pub landed: bool,
    #[doc(hidden)] pub flying_idx: flying::FlyingIndex,
    #[doc(hidden)] pub in_place: Option<retained::InPlaceApplyInfo>,
}

impl RuntimeCore {
    #[doc(hidden)] pub fn finalize_apply(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &Tx,
        fin: FinalizeApply,
    ) -> bool {
        let FinalizeApply {
            kind,
            mut taffy,
            mut nodes, mut next_origins, mut next_overrides,
            titlebar,
            memo_flattened,
            memo_reused,
            above_fit_styles,
            root_authored_height,
            carried_non_reused,
            retained_rebuilt,
            retained_region_reads,
            eager_scroll_culls,
            #[cfg(debug_assertions)]
            retained_snapshots,
            rebound_press,
            mut scratch,
            mut next_summary,
            first,
            instant,
            tracing,
            prev_summary_valid,
            any_gone,
            mut drew_nothing,
            mut exit_parents,
            time_scaled,
            mut time_scales,
            mut skip_spans,
            landed,
            flying_idx,
            in_place,
        } = fin;

        scratch.old_finder.reset();
        // Drop any staged parked subtree whose outgoing root was already `Exiting` before
        // `retire_removed_nodes` starts new exit transitions.
        if !self.commit.memo_reuse.park_staging.is_empty() {
            let scene = &self.scene;
            self.commit.memo_reuse.park_staging.retain(|p| {
                let keep = !matches!(scene.phase(p.root_id), Some(PresencePhase::Exiting { .. }));
                if !keep {
                    taffy.release_staged_park_slots(p.id_slot_pairs());
                }
                keep
            });
        }
        // Removed nodes stay mounted in `Scene` until their exit transition settles at opacity 0.
        let present_len = nodes.len();
        let mut old_nodes = std::mem::take(&mut self.tree.nodes);
        let prev_nodes_gen = self.tree.nodes_gen();
        self.tree.nodes_changed();
        let old_present_len = if in_place.is_some() {
            old_nodes.len()
        } else {
            self.commit.memo.present_len.min(old_nodes.len())
        };
        let old_geom = self.tree.prev_geom(&taffy);
        let new_geom = types::NodeGeom::curr(&taffy, &next_overrides, &self.tree.exiting_boxes, &[], &next_origins);
        if in_place.is_some() {
            exits::carry_live_bindings(
                &self.tree.node_index,
                &mut self.scene,
                &mut nodes,
                &old_nodes,
                old_geom,
                new_geom,
                &[],
                &mut scratch.moved_spans,
                tx,
                None,
                Some(next_summary.node_lists.live.as_slice()),
            );
        } else {
            exits::carry_live_bindings(
                &self.tree.node_index,
                &mut self.scene,
                &mut nodes,
                &old_nodes,
                old_geom,
                new_geom,
                &memo_reused,
                &mut scratch.moved_spans,
                tx,
                prev_summary_valid.then_some((scratch.prev_summary.node_lists.live.as_slice(), old_present_len)),
                Some(next_summary.node_lists.live.as_slice()),
            );
        }
        if !first
            && self.commit.reuse.scale == self.env.scale
            && self.commit.reuse.srgb == Some(self.paint.srgb_blend())
        {
            if let Some(ip) = in_place {
                debug_assert!(scratch.released_layouts.is_empty());
                keep_epoch::preserve_unchanged_epochs_slice(
                    &old_nodes,
                    ip.start,
                    &mut nodes[..present_len],
                    old_geom,
                    new_geom,
                    &self.text,
                );
            } else {
                keep_epoch::preserve_unchanged_epochs(
                    &old_nodes[..old_present_len],
                    &mut nodes[..present_len],
                    old_geom,
                    new_geom,
                    &memo_reused,
                    &mut scratch.moved_spans,
                    &self.tree.node_index,
                    &scratch.released_layouts,
                    &self.text,
                );
            }
        }
        if cfg!(any(target_arch = "wasm32", any(test, feature = "test-helpers"))) || self.a11y_active() {
            if let Some(ip) = in_place {
                let exterior_box_clean = !self.tree.tables.needs_compact()
                    && next_summary.node_lists.live.is_empty();
                self.commit.a11y_reused.record_in_place_commit(
                    prev_nodes_gen,
                    self.tree.nodes_gen(),
                    &old_nodes,
                    ip.container_idx,
                    ip.start,
                    ip.end,
                    &nodes,
                    present_len,
                    &memo_reused[ip.inner_reused_start..ip.inner_reused_end],
                    &taffy,
                    old_geom,
                    new_geom,
                    self.commit.text_epoch == self.text.text_epoch(),
                    self.motion.reflow_widths.is_empty(),
                    exterior_box_clean,
                );
            } else {
                self.commit.a11y_reused.record_commit(
                    prev_nodes_gen,
                    self.tree.nodes_gen(),
                    &old_nodes,
                    old_present_len,
                    &nodes,
                    present_len,
                    &memo_reused,
                    &taffy,
                    old_geom,
                    new_geom,
                    self.commit.text_epoch == self.text.text_epoch(),
                    self.motion.reflow_widths.is_empty(),
                );
            }
        } else {
            self.commit.a11y_reused.clear();
        }
        if let Some(ip) = in_place {
            scan::carry_versioned_shapes_slice(
                &self.tree.versioned_shape_nodes,
                &old_nodes,
                ip.start,
                ip.end,
                &nodes,
                &self.tree.node_index,
                &mut self.scene,
                &mut self.paint,
            );
        } else {
            scan::carry_versioned_shapes(
                &self.tree.versioned_shape_nodes,
                &old_nodes,
                &nodes,
                &self.tree.node_index,
                &mut self.scene,
                &mut self.paint,
            );
        }
        let layer_order_structurally_same = if let Some(ip) = in_place {
            scan::layer_order_unchanged_slice(
                &old_nodes,
                &nodes[ip.start..ip.end],
                scratch.layer_order_guard,
                self.paint.layer_order_gen(),
                prev_summary_valid,
                any_gone,
                !self.motion.flying.is_empty(),
                landed,
                self.scroll.requests.keeps().any(|k| k.hold.is_some()),
                !self.scene.exiting().is_empty(),
            )
        } else {
            scan::layer_order_unchanged(
                &old_nodes,
                &nodes,
                &memo_reused,
                scratch.layer_order_guard,
                self.paint.layer_order_gen(),
                prev_summary_valid,
                any_gone,
                !self.motion.flying.is_empty(),
                landed,
                self.scroll.requests.keeps().any(|k| k.hold.is_some()),
                !self.scene.exiting().is_empty(),
            )
        };
        scratch.released_layouts.clear();
        recycle_replaced_inputs(
            &mut old_nodes,
            old_present_len,
            &nodes,
            present_len,
            &self.tree.node_index,
            &scratch.prev_summary.flags.inputs,
            &next_summary.flags.inputs,
            prev_summary_valid,
            in_place.map(|ip| ip.start),
        );
        let same_id_topo = if in_place.is_some() {
            true
        } else {
            !first
                && !any_gone
                && old_present_len == present_len
                && old_nodes.len() == present_len
                && nodes.len() == present_len
                && is_same_id_topo(&old_nodes, &nodes, &memo_reused)
        };
        if same_id_topo {
            let base_clean_epochs = matches!(
                kind,
                relayout::CommitKind::Rebuild
                    | relayout::CommitKind::Relayout
                    | relayout::CommitKind::Retained
            ) && !self.tree.node_index.last_solve_bumped_reused_epoch()
                && prev_summary_valid
                && self.motion.reflow_widths.is_empty()
                && (kind != relayout::CommitKind::Retained
                    || self.commit.text_epoch == self.text.text_epoch());
            let mut in_place_exterior = [memo_reuse::ReusedSpan {
                new_start: 0,
                old_start: 0,
                len: 0,
                same_path: true,
                moved: true,
            }; 2];
            let reused_for_keep = if let Some(ip) = in_place {
                // `inplace.rs` leaves exterior slots (`0..ip.start`, `ip.end..ip.total_len`)
                // untouched in `nodes` without writing `Node::moved_stub` into `old_nodes`, so
                // `memo_reused` keeps `moved: false` for `clear_old_nodes`. `note_same_id_topo`
                // never reads `old_nodes`; it uses `moved` solely to verify that `same_path` spans
                // kept their original uncloned `Node`s (unchanged `Node::epoch`), distinguishing
                // untouched exterior spans from cloned `input` spans emitted by `eligibility.rs`
                // and `remount/emit.rs` (which take the `else` branch below with `moved: false`).
                // Interior `ip.start..ip.end` stays omitted so cloned interior slots are never
                // accepted as clean spans.
                debug_assert_eq!(ip.total_len, present_len);
                debug_assert!(ip.start <= ip.end && ip.end <= ip.total_len);
                in_place_exterior[0].len = ip.start;
                if ip.end < ip.total_len {
                    in_place_exterior[1] = memo_reuse::ReusedSpan {
                        new_start: ip.end,
                        old_start: ip.end,
                        len: ip.total_len - ip.end,
                        same_path: true,
                        moved: true,
                    };
                    in_place_exterior.as_slice()
                } else {
                    &in_place_exterior[..1]
                }
            } else {
                memo_reused.as_slice()
            };
            crate::runtime::hooks::paint::note_same_id_topo(
                &mut self.paint,
                prev_nodes_gen,
                self.tree.nodes_gen(),
                present_len,
                base_clean_epochs,
                &skip_spans,
                reused_for_keep,
                &next_summary.virtual_list,
                &next_summary.node_lists.live,
                self.tree.text_fill_gen,
            );
        } else {
            crate::runtime::hooks::paint::clear_same_id_topo(&mut self.paint);
        }
        let clean_prefix = if same_id_topo || kind == relayout::CommitKind::Retained {
            let mut prefix = 0usize;
            for span in &memo_reused {
                if span.same_path && span.old_start == prefix && span.new_start == prefix {
                    prefix += span.len;
                } else if span.new_start > prefix {
                    break;
                }
            }
            prefix
        } else {
            0
        };
        self.tree.report_gates.note_commit(
            self.commit.commit_gen,
            self.tree.nodes_gen(),
            same_id_topo,
            kind == relayout::CommitKind::Rebuild,
            kind == relayout::CommitKind::Retained,
            clean_prefix,
        );
        if in_place.is_some() {
            self.tree.exit_slots.clear();
            self.tree.exiting_boxes.clear();
            old_nodes.clear();
            self.commit.memo_reuse.retained_scratch = old_nodes;
        } else if !any_gone {
            self.tree.exit_slots.clear();
            self.tree.exiting_boxes.clear();
            old_nodes =
                apply_scratch::clear_old_nodes(old_nodes, &memo_reused, &mut scratch.moved_spans);
            self.tree.spare_nodes = old_nodes;
        } else {
            let mut pruned = apply_scratch::take_cleared(&mut scratch.pruned);
            exits::retire_removed_nodes(
                &mut self.tree.node_index,
                &mut self.tree.exit_slots,
                &mut self.tree.exiting_boxes,
                &self.tree.root_origins, &mut next_origins, &self.tree.local_overrides,
                &next_overrides,
                &self.tree.hidden_boxes,
                &self.tree.tables,
                &mut self.scene,
                &taffy,
                &self.commit.virtuals,
                &flying_idx,
                &mut self.text,
                self.env.scale,
                self.reduced_motion,
                self.tree.has_sticky || next_summary.flags.has_sticky() || self.scroll.holding(),
                &mut nodes,
                &mut old_nodes,
                old_present_len,
                present_len,
                tx,
                instant,
                &drew_nothing,
                &exit_parents,
                &mut scratch,
                &mut self.motion.retreating_shadows,
                &self.pointer.hover_within,
                &self.pointer.hover_delays,
                self.pointer.link_hover.as_deref().map(|h| h.node_id),
                self.pointer.text_hover.active_node_id(),
                &mut pruned,
                tracing.then_some(&mut self.motion.landed),
            );
            if !pruned.is_empty() {
                for old in &pruned {
                    self.hover_pruned(old);
                }
                pruned.clear();
            }
            scratch.pruned = pruned;
            self.tree.spare_nodes = old_nodes;
        }
        drew_nothing.clear();
        scratch.drew_nothing = drew_nothing;
        scratch.culled.clear();

        if time_scaled {
            // Exits keep following their present ancestors' scale, so one under a frozen subtree
            // finishes once it resumes.
            self.motion
                .sync_time_scales(&mut self.scene, &nodes, &mut time_scales, true);
            self.motion
                .set_time_scaled(time_scales.iter().any(|&k| k != 1.0));
        }
        exit_parents.clear();
        scratch.time_scales = time_scales;
        scratch.exit_parents = exit_parents;
        if !next_overrides.is_empty() && nodes.len() > present_len {
            for ex in &nodes[present_len..] {
                next_overrides.remove(&ex.id);
            }
        }
        self.commit.memo_reuse.recycle_geom_scratch(std::mem::replace(&mut self.tree.root_origins, next_origins), std::mem::replace(&mut self.tree.local_overrides, next_overrides), in_place.is_some());
        if !self.tree.hidden_boxes.is_empty() {
            self.tree.hidden_boxes = Vec::new();
        }
        self.tree.nodes = nodes; self.tree.sync_topo_after_commit(present_len, prev_nodes_gen, same_id_topo);
        self.tree.node_index.mark_synced(self.tree.nodes.len());
        self.tree.node_index.clear_solve_meta();
        let final_geom = self.tree.geom(&taffy);
        if !self.motion.reflow_widths.is_empty() {
            let (tree, scene) = (&self.tree, &self.scene);
            self.motion.reflow_widths.retain(|&id, last| {
                let Some(&i) = tree.node_index.get(&id).filter(|&&i| i < present_len) else {
                    return false;
                };
                let n = &tree.nodes[i];
                if !n.text().is_some_and(|t| t.wrap) || !scene.store().is_animating(id, prop::FRAME) {
                    return false;
                }
                let live = n.text_spec().is_some_and(|s| s.cold.live.is_some())
                    && n.cold.get().is_some_and(|c| c.live_text_seen.is_some());
                *last = tracks::ReflowState { width: final_geom.w(n), live };
                true
            });
        }
        let motion = &mut self.motion;
        motion.wrap_glides.retain(|id, g| {
            self.scene.store().is_animating(*id, prop::FRAME)
                && self.tree.node_index.get(id).is_some_and(|&i| i < present_len && g.matches(&self.tree.nodes[i], final_geom.size(&self.tree.nodes[i])))
        });
        self.scroll.sticky_nodes.update(self.tree.nodes_gen(), &self.tree.nodes, &next_summary.sticky, present_len);
        next_summary.mark_valid(
            self.tree.nodes_gen(),
            present_len,
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        );
        scratch.next_summary = std::mem::take(&mut scratch.prev_summary);
        if !next_summary.mount_whole.is_empty() {
            scratch.next_summary.warm_mount_whole(next_summary.mount_whole.len());
        }
        scratch.prev_summary = next_summary;
        scratch.departing_glides.clear();
        scratch.last_apply_scene_gen = Some(self.scene.presence_gen());
        self.commit.apply_scratch = scratch;
        #[cfg(any(test, feature = "test-helpers"))]
        if in_place.is_some() {
            self.commit.memo_reuse.in_place_retained_splices =
                self.commit.memo_reuse.in_place_retained_splices.saturating_add(1);
        }
        let had_reused = !memo_reused.is_empty();
        let frozen_texts = (!self.edit.selectable.frozen_texts.is_empty())
            .then_some(&self.edit.selectable.frozen_texts);
        self.commit.memo.present_len = present_len;
        if let Some(ip) = in_place
            && frozen_texts.is_none()
        {
            self.commit.memo_reuse.commit_in_place_flattened(
                &self.tree.nodes,
                present_len,
                prev_nodes_gen,
                self.tree.nodes_gen(),
                ip.container_idx,
                ip.start,
                ip.end,
                memo_flattened,
                memo_reused,
            );
        } else {
            self.commit.memo_reuse.commit_flattened_with_frozen(
                &self.tree.nodes,
                present_len,
                memo_flattened,
                memo_reused,
                frozen_texts,
            );
        }
        let park_now_s = self.memo_cold_clock();
        self.commit.memo_reuse.commit_parked(
            kind == relayout::CommitKind::Rebuild,
            park_now_s,
            &mut taffy,
        );
        taffy.clear_box_written();
        if retained::retained_region_active() && (self.commit.retained.is_active() || kind == relayout::CommitKind::Retained) {
            let env_stamp = self.retained_env_stamp();
            let present_nodes = &self.tree.nodes[..present_len];
            let flag_bits = self.commit.apply_scratch.prev_summary.flags.flag_bits;
            let node_flags = || retained_node_flags(present_nodes, flag_bits);
            match kind {
                relayout::CommitKind::Rebuild => self.commit.retained.commit_staged(
                    node_flags,
                    self.frame.live.waker(),
                    env_stamp,
                ),
                relayout::CommitKind::Retained => {
                    self.commit.retained.stats.splices =
                        self.commit.retained.stats.splices.saturating_add(1);
                    self.commit.retained.stats.regions_rebuilt = self
                        .commit
                        .retained
                        .stats
                        .regions_rebuilt
                        .saturating_add(retained_rebuilt);
                    self.commit.retained.commit_splice(
                        node_flags,
                        env_stamp,
                        retained_region_reads,
                        #[cfg(debug_assertions)]
                        retained_snapshots,
                    );
                }
                relayout::CommitKind::Relayout => self.commit.retained.update_env_stamp(env_stamp),
                relayout::CommitKind::Remount => self
                    .commit
                    .retained
                    .refresh_global_node_flags(node_flags),
            }
        }
        if !matches!(kind, relayout::CommitKind::Relayout) {
            self.sync_effective_view_wall_wake();
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        crate::runtime::host_hooks::ensure_drag_out_portal_probe();
        if self.clock_generation_read() {
            self.host.clock_generation_cached = true;
        }
        skip_spans.clear();
        self.commit.memo_reuse.skip_scratch = skip_spans;
        self.find_app_root();
        self.commit.commit_gen = self.commit.commit_gen.wrapping_add(1);
        match eager_scroll_culls {
            Some(culls) => self.commit.eager_scroll_cull.set(culls),
            None => self.commit.eager_scroll_cull.prune_for_nodes(
                &self.tree.node_index,
                &self.tree.nodes,
                present_len,
            ),
        }
        // Reinstall `self.commit.layout` before `scroll_layout_overflow` and `sync_modals`/`sync_follows`
        // so geometry reads see the committed store and callbacks release evicted `PARKED` slots.
        taffy.compact_if_sparse_with_parked(
            |me, slot| self.tree.nodes[me as usize].taffy = slot,
            |table| self.commit.memo_reuse.remap_parked_slots(table),
        );
        self.commit.layout = taffy;
        self.sync_virtual_scroll_owners(present_len);
        let live_layout_gen = self.frame.live_layout_gen;
        let skip_ext_scroll_overflow = in_place.filter(|_| {
            self.commit.virtuals.is_empty()
                && self.commit.memo_reuse.scroll_overflow_gen
                    == Some((prev_nodes_gen, live_layout_gen))
        });
        let scroll_indices = std::mem::take(&mut self.commit.apply_scratch.prev_summary.scroll);
        for &si in &scroll_indices {
            if si < present_len
                && self.tree.nodes[si].scroll_axes.y()
                && !self.tree.nodes[si].hidden()
            {
                if let Some(ip) = skip_ext_scroll_overflow
                    && (si < ip.start || si >= ip.end)
                    && !(si < ip.start
                        && crate::runtime::anchor::in_subtree(
                            &self.tree.nodes,
                            ip.container_idx,
                            si,
                        ))
                    && let Some(prev_ov) = self
                        .scroll
                        .scrolls
                        .get(&self.tree.nodes[si].id)
                        .and_then(|st| st.prev_layout_overflow)
                {
                    debug_assert_eq!(
                        prev_ov.to_bits(),
                        self.scroll_layout_overflow(si).to_bits(),
                        "in-place retained splice exterior scroll_layout_overflow drifted at {si}",
                    );
                    #[cfg(any(test, feature = "test-helpers"))]
                    {
                        self.commit.memo_reuse.in_place_scroll_overflow_skips = self
                            .commit
                            .memo_reuse
                            .in_place_scroll_overflow_skips
                            .saturating_add(1);
                    }
                    continue;
                }
                let ov = self.scroll_layout_overflow(si);
                if let Some(st) = self.scroll.scrolls.get_mut(&self.tree.nodes[si].id) {
                    st.prev_layout_overflow = Some(ov);
                }
            }
        }
        self.commit.apply_scratch.prev_summary.scroll = scroll_indices;
        self.commit.memo_reuse.scroll_overflow_gen = Some((self.tree.nodes_gen(), live_layout_gen));
        let any_loop = self.prune_detached_tables_from_summary(true, present_len);
        self.sync_unmount_lifecycle_on_commit();
        self.sync_layer_paint_order(present_len, landed, layer_order_structurally_same);
        self.refresh_modal_index();
        self.sync_settle_announcements(present_len, first);
        self.tree.built = false;
        self.subscribe_live();
        if let Some(path) = rebound_press {
            self.rebind_press_path(&path);
        }
        let mut modal_cb = self.sync_modals(app);
        self.sync_held_drag(app);
        let follows_cb = self.sync_follows(app);
        let summary = &self.commit.apply_scratch.prev_summary;
        let (matched_or_loop, loop_present_len) = if summary.matches(
            self.tree.nodes_gen(),
            present_len,
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        ) {
            (summary.matched_or_loop.as_slice(), present_len)
        } else {
            (&[][..], 0)
        };
        self.motion.sync_loops(
            &self.tree.nodes,
            self.tree.geom(&self.commit.layout),
            &self.tree.node_index,
            matched_or_loop,
            loop_present_len,
            &self.scene,
            self.t,
            self.clock,
            self.time_scale,
            time_scaled,
            any_loop,
            tx.commit.lands(),
            instant,
            self.reduced_motion,
        );
        #[cfg(debug_assertions)]
        let viewport_resized =
            !first && self.commit.reuse.window_size != self.cx_window_size();
        let relayout_stamp = matches!(kind, relayout::CommitKind::Relayout).then_some((self.commit.commits, self.tree.nodes_gen(), self.tree.nodes.len()));
        self.commit.reuse.built(
            self.env.scale, self.cx_window_size(), self.paint.srgb_blend(),
            above_fit_styles, root_authored_height, relayout_stamp,
        );
        if (had_reused
            && self.stats.layout_commit_kind != Some("remount_bounded")
            && kind != relayout::CommitKind::Retained)
            || carried_non_reused
            || matches!(kind, relayout::CommitKind::Relayout)
        {
            self.text.touch_kept_layouts();
        }
        self.text.end_commit();
        self.commit.text_epoch = self.text.text_epoch();
        self.commit.memo_reuse.committed_text_epoch = self.commit.text_epoch;
        #[cfg(debug_assertions)]
        if viewport_resized {
            self.warn_resize_overflows();
        }
        self.commit.dirty = false;
        self.commit.relayout = false;
        self.clear_a11y_activation_build();
        self.tree.aspect_snap.clear();
        self.commit.viewport_stepped = false;
        self.commit.clear_settle();
        // After the commit: a new height changes the insets, which the next frame's view reads.
        self.set_titlebar(titlebar);
        if retained::retained_region_active()
            && self.commit.retained.is_active()
            && matches!(
                kind,
                relayout::CommitKind::Rebuild
                    | relayout::CommitKind::Relayout
                    | relayout::CommitKind::Retained
            )
        {
            let env_stamp = self.retained_env_stamp();
            self.commit.retained.update_env_stamp(env_stamp);
        }
        let step_cb = self.sync_focus_step(app);
        if self.kbd.modal_scope.is_some() && self.focused_or_virtual_host_index().is_none() {
            modal_cb |= self.sync_modals(app);
        }
        let space_cb = self.sync_armed_space(app);
        modal_cb || step_cb || follows_cb || space_cb || self.kbd.focus_request.is_some()
    }

    fn sync_settle_announcements(&mut self, present_len: usize, initial_commit: bool) {
        self.host.announcement.begin_region_settle_pass();
        let summary = &self.commit.apply_scratch.prev_summary;
        let has_any = if summary.matches(
            self.tree.nodes_gen(),
            present_len,
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        ) {
            let flag = (summary.flags.flag_bits & super::super::prune::flags::F_SETTLE_ANNOUNCE) != 0;
            debug_assert_eq!(
                flag,
                self.tree.nodes[..present_len]
                    .iter()
                    .any(|n| n.a11y.more.as_deref().is_some_and(|m| m.settle_announce.is_some())),
            );
            flag
        } else {
            self.tree.nodes[..present_len]
                .iter()
                .any(|n| n.a11y.more.as_deref().is_some_and(|m| m.settle_announce.is_some()))
        };
        if !has_any {
            self.host.announcement.prune_settled_regions();
            return;
        }
        let view = self.semantic_view();
        let modal_mask = view.active_modal().and_then(|_| crate::runtime::semantic::hooks::modal_mask(view));
        let mut candidates: Vec<(NodeId, Option<(u64, usize)>)> = Vec::new();
        for (i, node) in self.tree.nodes[..present_len].iter().enumerate() {
            let Some(ann) = node
                .a11y
                .more
                .as_deref()
                .and_then(|m| m.settle_announce.as_deref())
            else {
                continue;
            };
            let suppressed = !crate::runtime::semantic::hooks::in_tree_visible(view, i)
                || std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
                    .any(|k| self.tree.nodes[k].inert())
                || (view.active_modal().is_some()
                    && !view.modal_member(i)
                    && !modal_mask.as_ref().is_some_and(|m| m.visible(i)));
            if suppressed {
                candidates.push((node.id, None));
            } else {
                candidates.push((node.id, Some((ann.attempt, i))));
            }
        }
        let a11y_active = self.host.a11y_slot().is_some() || cfg!(target_arch = "wasm32");
        for (id, visible) in candidates {
            match visible {
                None => self.host.announcement.touch_settled_region(id),
                Some((attempt, i)) => {
                    if let Some(ann) = self.tree.nodes[i]
                        .a11y
                        .more
                        .as_deref()
                        .and_then(|m| m.settle_announce.as_deref())
                    {
                        self.host.announcement.note_region_settle(
                            id,
                            attempt,
                            &ann.text,
                            ann.how,
                            initial_commit,
                            a11y_active,
                        );
                    }
                }
            }
        }
        self.host.announcement.prune_settled_regions();
    }
}

/// Returns `true` when `old_nodes` and `nodes` have identical `(id, parent)` at every index,
/// skipping interior slots of in-place `same_path` [`memo_reuse::ReusedSpan`]s whose siblings
/// share the span root's old and new parent.
fn is_same_id_topo(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
) -> bool {
    let n = nodes.len();
    if old_nodes.len() != n {
        return false;
    }
    let mut cur = 0usize;
    for span in reused {
        if !span.same_path
            || span.len == 0
            || span.new_start != span.old_start
            || span.new_start < cur
            || span.new_start.checked_add(span.len).is_none_or(|e| e > n)
        {
            continue;
        }
        for i in cur..span.new_start {
            if old_nodes[i].id != nodes[i].id || old_nodes[i].parent() != nodes[i].parent() {
                return false;
            }
        }
        let r = span.new_start;
        if old_nodes[r].id != nodes[r].id || old_nodes[r].parent() != nodes[r].parent() {
            return false;
        }
        cur = r + span.len;
    }
    for i in cur..n {
        if old_nodes[i].id != nodes[i].id || old_nodes[i].parent() != nodes[i].parent() {
            return false;
        }
    }
    #[cfg(debug_assertions)]
    for (i, (old_n, new_n)) in old_nodes.iter().zip(nodes).enumerate() {
        debug_assert!(
            old_n.id == new_n.id && old_n.parent() == new_n.parent(),
            "is_same_id_topo mismatch at node {i}"
        );
    }
    true
}

fn wipe_unmasked_secure_old(old: &mut Node, had_text: bool) {
    drop(
        old.cold
            .get_mut_if_some()
            .and_then(|c| c.rare.get_mut_if_some())
            .and_then(|r| r.input.take()),
    );
    if let Some(tn) = old.cold.text_mut() {
        let spec = &mut tn.spec;
        spec.redacted = true;
        spec.set_input_plain_content(false);
        spec.conceal();
        if had_text && spec.content.is_empty() {
            spec.content = crate::el::TextStr::from_static(crate::edit::MULTILINE_SECURE_MASK);
        }
        tn.layout = None;
    }
    old.set_elided(None);
}

/// Recycles retired non-secure `Box<InputSpec>` allocations (carrying pre-allocated `String`
/// capacity) for text fields that stay mounted as plain non-secure inputs, while guaranteeing that
/// secure, inherited-secure, transitioning-to-secure, exiting, and unmounted fields drop normally
/// so `TextEdit::drop` zeroizes their buffers immediately.
#[allow(clippy::too_many_arguments)]
fn recycle_replaced_inputs(
    old_nodes: &mut [Node],
    old_present_len: usize,
    nodes: &[Node],
    present_len: usize,
    node_index: &NodeIndex,
    prev_inputs: &[usize],
    next_inputs: &[usize],
    prev_summary_valid: bool,
    slice_offset: Option<usize>,
) {
    let old_present_len = old_present_len.min(old_nodes.len());
    let has_exiting = old_present_len < old_nodes.len();
    if old_nodes.is_empty() || (!has_exiting && prev_summary_valid && prev_inputs.is_empty()) {
        return;
    }
    let handle = |old: &mut Node, is_present: bool| {
        if old.is_moved_stub() {
            return;
        }
        let Some(old_inp) = old.input.as_deref() else {
            return;
        };
        let model_id = old_inp.edit.model_id();
        let had_text = !old_inp.edit.text.is_empty();
        let edit_secure = old_inp.edit.is_secure();
        let node_secure = old.is_secure() || old.in_secure();
        if edit_secure || node_secure {
            crate::el::InputSpec::evict_model_from_pool(model_id);
            // `exits/retire.rs` calls `TextEdit::conceal()`, which is a no-op when
            // `!edit.is_secure()`. Wipe inherited/view-only secure inputs immediately so
            // exiting nodes never retain plaintext, while preserving `edit.is_secure()`
            // snapshots for `retire_removed_nodes` to conceal with their exact mask.
            if !edit_secure {
                wipe_unmasked_secure_old(old, had_text);
            }
            return;
        }
        let mut found_live = false;
        let mut any_live_secure = false;
        for &ni in next_inputs {
            let Some(new_node) = nodes.get(ni).filter(|_| ni < present_len) else {
                continue;
            };
            let Some(new_inp) = new_node.input.as_deref() else {
                continue;
            };
            if new_inp.edit.model_id() != model_id {
                continue;
            }
            found_live = true;
            if new_node.is_secure()
                || new_node.in_secure()
                || new_inp.edit.is_secure()
                || std::iter::successors(new_node.parent(), |&p| nodes[p].parent())
                    .any(|k| nodes[k].is_secure() || nodes[k].in_secure())
            {
                any_live_secure = true;
                break;
            }
        }
        if !found_live || any_live_secure {
            crate::el::InputSpec::evict_model_from_pool(model_id);
            if any_live_secure {
                wipe_unmasked_secure_old(old, had_text);
            }
            return;
        }
        if !is_present || !node_index.get(&old.id).is_some_and(|&ni| ni < present_len) {
            return;
        }
        if !old
            .cold
            .extra()
            .is_some_and(|e| e.cold.strong_count() == 1 && e.cold.rare.strong_count() == 1)
            || !old_inp.is_edit_unique()
        {
            return;
        }
        if let Some(boxed) = old
            .cold
            .get_mut_if_some()
            .and_then(|c| c.rare.get_mut_if_some())
            .and_then(|r| r.input.take())
        {
            crate::el::InputSpec::recycle_box(model_id, boxed);
        }
    };
    if let Some(start) = slice_offset {
        for &oi in prev_inputs {
            if let Some(local) = oi.checked_sub(start)
                && let Some(old) = old_nodes.get_mut(local)
            {
                handle(old, true);
            }
        }
        return;
    }
    for old in &mut old_nodes[old_present_len..] {
        handle(old, false);
    }
    if prev_summary_valid {
        for &oi in prev_inputs {
            if let Some(old) = old_nodes.get_mut(oi).filter(|_| oi < old_present_len) {
                handle(old, true);
            }
        }
    } else {
        for old in &mut old_nodes[..old_present_len] {
            handle(old, true);
        }
    }
}
