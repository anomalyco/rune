//! `procwatch::Gauge::heap` retained-byte accounting and gauge synchronization for [`TreeState`]
//! and [`RuntimeCore`].

use super::*;

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(size_of::<T>())
}

#[inline]
fn opt_box_bytes<T>(opt: &Option<Box<T>>) -> usize {
    if opt.is_some() { size_of::<T>() } else { 0 }
}

#[inline]
fn map_cap_bytes<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize {
    m.capacity()
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
}

fn handlers_retained_bytes(
    h: &crate::el::Handlers,
    seen: &mut HashSet<usize>,
    in_memo: bool,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let mut bytes = rc_hdr
        .saturating_add(size_of_val(h))
        .saturating_add(h.inline_closure_heap_bytes_dedup(seen));
    if let Some(r) = h.rare.get()
        && (h.rare.strong_count() == 1
            || (!in_memo && seen.insert(std::ptr::from_ref(r).addr())))
    {
        bytes = bytes
            .saturating_add(rc_hdr)
            .saturating_add(size_of_val(r))
            .saturating_add(r.closure_heap_bytes_dedup(seen))
            .saturating_add(opt_box_bytes(&r.keymap))
            .saturating_add(opt_box_bytes(&r.drop))
            .saturating_add(opt_box_bytes(&r.app_drag))
            .saturating_add(opt_box_bytes(&r.app_drop))
            .saturating_add(r.app_drop.as_deref().map_or(0, |d| d.extra_heap_bytes()))
            .saturating_add(opt_box_bytes(&r.edge_drags))
            .saturating_add(opt_box_bytes(&r.long_press))
            .saturating_add(opt_box_bytes(&r.system_context_menu))
            .saturating_add(opt_box_bytes(&r.selection_menu))
            .saturating_add(opt_box_bytes(&r.on_intersection));
        if let Some(m) = &r.modal
            && let Some(scope) = &m.scope
        {
            bytes = bytes.saturating_add(scope.capacity());
        }
        if let Some(g) = r.gestures.as_deref() {
            bytes = bytes
                .saturating_add(size_of_val(g))
                .saturating_add(opt_box_bytes(&g.gesture_arena));
        }
        if let Some(acts) = r.custom_a11y_actions.as_deref() {
            bytes = bytes
                .saturating_add(size_of_val(acts))
                .saturating_add(vec_cap_bytes(acts));
            for a in acts {
                bytes = bytes
                    .saturating_add(a.id.capacity())
                    .saturating_add(a.label.capacity());
            }
        }
    }
    bytes
}

fn visual_cold_retained_bytes(
    vc: &crate::el::VisualCold,
    seen: &mut HashSet<usize>,
    in_memo: bool,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let mut bytes = rc_hdr.saturating_add(size_of_val(vc));
    if let Some(vr) = vc.rare.get()
        && (vc.rare.strong_count() == 1
            || (!in_memo && seen.insert(std::ptr::from_ref(vr).addr())))
    {
        bytes = bytes
            .saturating_add(rc_hdr)
            .saturating_add(vr.retained_bytes());
    }
    bytes
}

impl TreeState {
    /// Retained heap bytes of node arenas, shared `Rc<str>` paths, text/visual/cold boxes,
    /// deduplicated dynamic handler closures, `NodeTables`, and lookup tables.
    ///
    /// When `memo_active` is true, only nodes belonging to a mounted `memo(...)`/`region(...)`
    /// subtree (`NodeCold::memo.is_some()` or an ancestor carrying one) skip shared `Rc`s (which
    /// `rune.runtime.memo.live` already accounts for). Nodes outside any mounted memo subtree
    /// deduplicate shared `Rc`s via `seen`, so `Rc`s shared solely with `FrozenMap`,
    /// `ParkedKey::List`, or sibling clones are never silently dropped from `rune.runtime.nodes`.
    pub(in crate::runtime) fn retained_bytes(&self, memo_active: bool) -> usize {
        #[inline]
        fn count_memo_shared<T: ?Sized>(
            strong: usize,
            shared: &T,
            in_memo: bool,
            seen: &mut HashSet<usize>,
        ) -> bool {
            if strong == 1 {
                true
            } else if in_memo {
                false
            } else {
                seen.insert(std::ptr::from_ref(shared).cast::<u8>().addr())
            }
        }
        let rc_hdr = 2 * size_of::<usize>();
        let mut path_bytes: usize = self
            .path_ids
            .keys()
            .filter(|p| !p.is_empty())
            .map(|p| rc_hdr.saturating_add(p.len()))
            .sum();
        let mut seen: HashSet<usize> = HashSet::default();
        let mut key_bytes = 0usize;
        let mut text_box_bytes = 0usize;
        let mut extra_box_bytes = 0usize;
        let mut cold_box_bytes = 0usize;
        // Preorder propagation of memo-subtree membership: when `memo_active`, a node's `Rc`
        // fields can only be shared with `MemoCache` entries if the node itself or an ancestor
        // is a mounted memo root (`n.cold.get().is_some_and(|c| c.memo.is_some())`).
        let mut memo_mask: Vec<bool> = if memo_active {
            Vec::with_capacity(self.nodes.len())
        } else {
            Vec::new()
        };
        for n in &self.nodes {
            let in_memo = if memo_active {
                let is_root = n.cold.get().is_some_and(|c| c.memo.is_some());
                let from_parent = n
                    .parent()
                    .and_then(|p| memo_mask.get(p).copied())
                    .unwrap_or(false);
                let inside = is_root || from_parent;
                memo_mask.push(inside);
                inside
            } else {
                false
            };
            if !n.path.is_empty() && n.path.strong_count() == 1 {
                path_bytes = path_bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(n.path.len());
            }
            if let Some(k) = n.key.as_ref()
                && count_memo_shared(Rc::strong_count(k), k.as_ref(), in_memo, &mut seen)
            {
                key_bytes = key_bytes.saturating_add(rc_hdr).saturating_add(k.len());
            }
            if let Some(h) = n.handlers.get()
                && count_memo_shared(n.handlers.strong_count(), h, in_memo, &mut seen)
            {
                extra_box_bytes = extra_box_bytes.saturating_add(handlers_retained_bytes(
                    h,
                    &mut seen,
                    in_memo,
                ));
            }
            if let Some(ex) = n.vis.cold.extra_get()
                && count_memo_shared(n.vis.cold.extra_strong_count(), ex, in_memo, &mut seen)
            {
                extra_box_bytes = extra_box_bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(size_of_val(ex));
                if let Some(vc) = ex.cold.get()
                    && count_memo_shared(ex.cold.strong_count(), vc, in_memo, &mut seen)
                {
                    extra_box_bytes = extra_box_bytes.saturating_add(visual_cold_retained_bytes(
                        vc,
                        &mut seen,
                        in_memo,
                    ));
                }
            }
            if let Some(ex) = n.cold.extra() {
                if let Some(tn) = ex.text.as_ref() {
                    text_box_bytes = text_box_bytes.saturating_add(size_of_val(ex));
                    let spec: &TextSpec = &tn.spec;
                    if count_memo_shared(tn.spec.strong_count(), spec, in_memo, &mut seen) {
                        text_box_bytes = text_box_bytes
                            .saturating_add(rc_hdr)
                            .saturating_add(spec.retained_bytes(&mut seen));
                    }
                } else {
                    cold_box_bytes = cold_box_bytes.saturating_add(size_of_val(ex));
                }
                if let Some(c) = ex.cold.get()
                    && (ex.cold.strong_count() == 1 || seen.insert(std::ptr::from_ref(c) as usize))
                {
                    cold_box_bytes =
                        cold_box_bytes.saturating_add(c.retained_bytes(&mut seen, in_memo));
                }
            }
        }
        (self
            .nodes
            .capacity()
            .saturating_add(self.spare_nodes.capacity()))
        .saturating_mul(size_of::<Node>())
        .saturating_add(path_bytes)
        .saturating_add(key_bytes)
        .saturating_add(text_box_bytes)
        .saturating_add(extra_box_bytes)
        .saturating_add(cold_box_bytes)
        .saturating_add(vec_cap_bytes(&self.built_ids))
        .saturating_add(vec_cap_bytes(&self.aspect_snap))
        .saturating_add(vec_cap_bytes(&self.versioned_shape_nodes))
        .saturating_add(self.input_indices.retained_bytes())
        .saturating_add(self.node_index.retained_bytes())
        .saturating_add(map_cap_bytes(&self.path_ids))
        .saturating_add(map_cap_bytes(&self.exit_slots))
        .saturating_add(self.tables.retained_bytes())
        .saturating_add(self.key_index.retained_bytes())
    }

    /// Syncs `rune.runtime.nodes` without compacting `NodeTables` (used on post-commit ticks).
    #[inline]
    pub(in crate::runtime) fn sync_nodes_gauge_only(&mut self, memo_active: bool) {
        if procwatch::gauges_enabled() {
            self.nodes_gauge.set(self.retained_bytes(memo_active));
        }
    }

    /// Compacts saturated `NodeTables` (when `spare_nodes` is empty) and syncs
    /// `rune.runtime.nodes` on `TreeState::rest` / `release_hidden`.
    #[inline]
    pub(in crate::runtime) fn sync_nodes_gauge(&mut self, memo_active: bool) {
        self.maybe_compact_tables();
        self.sync_nodes_gauge_only(memo_active);
    }
}

impl RuntimeCore {
    /// Syncs commit-sampled `procwatch::Gauge::heap` arena leases (`layout`, `nodes`, `paint`,
    /// `interaction`, and the process-global `rune.core.tracked` slab).
    #[inline]
    pub(in crate::runtime) fn sync_arena_gauges(&mut self) {
        static TRACKED_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.core.tracked");
        if procwatch::gauges_enabled() {
            TRACKED_GAUGE.set(rune_core::tracked_slab_bytes());
        }
        self.commit.sync_layout_gauge();
        self.tree
            .sync_nodes_gauge_only(!self.commit.memo.is_empty());
        self.paint
            .sync_paint_gauge(self.instances.capacity(), self.marks.capacity());
        self.sync_interaction_gauge();
    }

    fn interaction_retained_bytes(&self) -> usize {
        let hit_bytes = self.hit.retained_bytes();
        let motion_bytes = self.motion.retained_bytes();
        let scroll_bytes = vec_cap_bytes(&self.scroll.stuck)
            .saturating_add(self.scroll.sticky_frame.retained_bytes())
            .saturating_add(vec_cap_bytes(&self.scroll.sticky_bands))
            .saturating_add(map_cap_bytes(&self.scroll.fold_sections))
            .saturating_add(map_cap_bytes(&self.scroll.scrolls))
            .saturating_add(vec_cap_bytes(&self.scroll.stop_reanchor));
        hit_bytes
            .saturating_add(scroll_bytes)
            .saturating_add(motion_bytes)
    }

    /// Syncs `rune.runtime.interaction` (`HitState`, `MotionState`, and `ScrollTables` retained
    /// capacities, excluding shared `Rewind`). Called only on commit-sampled / `trim_unused` /
    /// `rest` / `release_hidden` paths so scroll-only and focus-only turns stay O(1).
    pub(in crate::runtime) fn sync_interaction_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        self.paint
            .interaction_gauge
            .set(self.interaction_retained_bytes());
    }

    /// On-demand per-island CPU heap memory estimate plus font-sharing info
    /// `(runtime_memory, fonts_shared, shared_font_collection_bytes)`.
    ///
    /// Shared font collection bytes are kept out of `runtime_memory.text_caches_bytes` whenever
    /// `fonts_shared` is `true` so callers can report shared fonts once without double-counting.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn memory_estimate(&mut self) -> (crate::app::RuntimeMemory, bool, u64) {
        let retained_tree_bytes = self.tree.retained_bytes(!self.commit.memo.is_empty()) as u64;
        let layout_bytes = self.commit.layout_and_virtuals_bytes() as u64;
        let paint_interaction_bytes = self
            .paint
            .retained_bytes(self.instances.capacity(), self.marks.capacity())
            .saturating_add(self.interaction_retained_bytes())
            .saturating_add(self.scene.estimated_bytes())
            .saturating_add(self.images.cpu_bytes()) as u64;
        let fonts_shared = self.text.shares_fonts();
        let shared_font_bytes = self.text.shared_font_collection_bytes();
        let text_caches_bytes = self.text.private_cache_bytes();
        let cpu_glyph_atlas_bytes = self.text.atlas.cpu_residency().allocated_bytes;
        (
            crate::app::RuntimeMemory {
                retained_tree_bytes,
                layout_bytes,
                paint_interaction_bytes,
                text_caches_bytes,
                cpu_glyph_atlas_bytes,
            },
            fonts_shared,
            shared_font_bytes,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{Cx, El, Env, Runtime, Tx, TxHandler, col, el};

    fn run_once(build: fn(&(), &mut Cx<()>) -> El) -> usize {
        let mut rt = Runtime::new((), build, (120.0, 40.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.core().tree.retained_bytes(false)
    }

    #[test]
    fn tree_retained_bytes_accounts_for_dynamic_handler_closures_and_deduplicates_shared_rc() {
        let small = run_once(|_, _| el().on_press(|_: &mut ()| {}));
        let large = run_once(|_, _| {
            let captured = [9u8; 256];
            el().on_press(move |_: &mut ()| {
                std::hint::black_box(captured);
            })
        });
        assert!(
            large >= small + 256,
            "256 B captured closure must increase TreeState::retained_bytes ({large} vs {small})",
        );

        let two_distinct = run_once(|_, _| {
            let a = [1u8; 256];
            let b = [2u8; 256];
            col()
                .child(el().on_press(move |_: &mut ()| {
                    std::hint::black_box(a);
                }))
                .child(el().on_press(move |_: &mut ()| {
                    std::hint::black_box(b);
                }))
        });
        let two_shared = run_once(|_, _| {
            let payload = [3u8; 256];
            let shared = TxHandler::new(move |_: &mut (), _: &mut Tx| {
                std::hint::black_box(payload);
            });
            col()
                .child(el().on_press(shared.clone()))
                .child(el().on_press(shared))
        });
        assert!(
            two_distinct >= two_shared + 256,
            "cloned TxHandler across sibling nodes must not double-count ({two_distinct} vs {two_shared})",
        );
    }

    #[test]
    fn tree_retained_bytes_keeps_non_memo_shared_rc_when_memo_active_and_skips_memo_subtree() {
        use crate::{memo, text};

        // Sibling nodes outside any `memo(...)` sharing one `TxHandler` must still be counted
        // once even when an unrelated `memo(...)` exists in the same tree (`memo_active == true`).
        let mut rt = Runtime::new(
            (),
            |_, _| {
                let payload = [7u8; 512];
                let shared = TxHandler::new(move |_: &mut (), _: &mut Tx| {
                    std::hint::black_box(payload);
                });
                col()
                    .child(memo("unrelated-memo", 1u32, || text("inside memo")))
                    .child(el().on_press(shared.clone()))
                    .child(el().on_press(shared))
            },
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(!rt.core().commit.memo.is_empty());

        let mut rt_small = Runtime::new(
            (),
            |_, _| {
                let shared = TxHandler::new(|_: &mut (), _: &mut Tx| {});
                col()
                    .child(memo("unrelated-memo", 1u32, || text("inside memo")))
                    .child(el().on_press(shared.clone()))
                    .child(el().on_press(shared))
            },
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        rt_small.frame(0.0);

        let large_bytes = rt.core().tree.retained_bytes(true);
        let small_bytes = rt_small.core().tree.retained_bytes(true);
        assert!(
            large_bytes >= small_bytes + 512,
            "non-memo shared Rc must not be dropped when memo_active (large={large_bytes}, small={small_bytes})",
        );
    }
}
