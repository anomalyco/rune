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

/// Process-global Rust-heap breakdown gauge for `rune_core::Tracked`'s slot table and free-slot
/// pool.
static TRACKED_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.core.tracked");

/// Refreshes `rune.core.tracked` from `rune_core::tracked_slab_bytes()`.
#[inline]
pub(in crate::runtime) fn sync_tracked_slab_gauge() {
    if procwatch::gauges_enabled() {
        TRACKED_GAUGE.set(rune_core::tracked_slab_bytes());
    }
}

fn handlers_retained_bytes(
    h: &crate::el::Handlers,
    seen: &mut HashSet<usize>,
    skip_shared: bool,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let mut bytes = rc_hdr
        .saturating_add(size_of_val(h))
        .saturating_add(h.inline_closure_heap_bytes_dedup(seen));
    if let Some(r) = h.rare.get()
        && (h.rare.strong_count() == 1
            || (!skip_shared && seen.insert(std::ptr::from_ref(r).addr())))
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
    skip_shared: bool,
) -> usize {
    let rc_hdr = 2 * size_of::<usize>();
    let mut bytes = rc_hdr.saturating_add(size_of_val(vc));
    if let Some(vr) = vc.rare.get()
        && (vc.rare.strong_count() == 1
            || (!skip_shared && seen.insert(std::ptr::from_ref(vr).addr())))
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
    /// When `memo` is `Some(cache)` and non-empty, `seen` is pre-seeded with every shared `Rc`
    /// pointer owned by `cache`'s named (`entries`) and digest-backed (`digest_entries`) memo
    /// entries, so neither named nor digest-backed memos are double-counted across
    /// `rune.runtime.nodes` and `rune.runtime.memo.{live,cold}` while non-memo shared `Rc`s
    /// (such as `FrozenMap`, `ParkedKey::List`, or sibling clones) are counted once.
    pub(in crate::runtime) fn retained_bytes_with_memo(
        &self,
        memo: Option<&crate::memo::MemoCache>,
    ) -> usize {
        let mut seen = self.seen_scratch.borrow_mut();
        seen.clear();
        if let Some(cache) = memo
            && !cache.is_empty()
        {
            cache.seed_owned_rc_addrs(&mut seen);
        }
        let bytes = self.retained_bytes_inner(false, &mut seen);
        let cap = seen.len().saturating_mul(2).max(64);
        seen.clear();
        if seen.capacity() > cap.saturating_mul(2).saturating_add(16) {
            seen.shrink_to(cap);
        }
        bytes
    }

    /// Releases `seen_scratch` heap storage when the window hides (`release_hidden`).
    #[inline]
    pub(in crate::runtime) fn clear_seen_scratch(&mut self) {
        *self.seen_scratch.get_mut() = HashSet::default();
    }

    /// Retained heap bytes with a boolean fallback (`memo_active`) for callers without a
    /// `MemoCache` reference; skips shared `Rc`s when `memo_active` is true.
    #[cfg(test)]
    pub(in crate::runtime) fn retained_bytes(&self, memo_active: bool) -> usize {
        let mut seen = self.seen_scratch.borrow_mut();
        seen.clear();
        let bytes = self.retained_bytes_inner(memo_active, &mut seen);
        seen.clear();
        bytes
    }

    fn retained_bytes_inner(&self, skip_shared: bool, seen: &mut HashSet<usize>) -> usize {
        #[inline]
        fn count_shared<T: ?Sized>(
            strong: usize,
            shared: &T,
            skip_shared: bool,
            seen: &mut HashSet<usize>,
        ) -> bool {
            if strong == 1 {
                true
            } else if skip_shared {
                false
            } else {
                seen.insert(std::ptr::from_ref(shared).cast::<u8>().addr())
            }
        }
        let rc_hdr = 2 * size_of::<usize>();
        let path_hdr = NodePath::HEADER_BYTES;
        let mut path_bytes: usize = self
            .path_ids
            .keys()
            .filter(|p| !p.is_empty())
            .map(|p| path_hdr.saturating_add(p.len()))
            .sum();
        let mut key_bytes = 0usize;
        let mut text_box_bytes = 0usize;
        let mut extra_box_bytes = 0usize;
        let mut cold_box_bytes = 0usize;
        for n in &self.nodes {
            if !n.path.is_empty() && n.path.strong_count() == 1 {
                path_bytes = path_bytes
                    .saturating_add(path_hdr)
                    .saturating_add(n.path.len());
            }
            if let Some((strong, k)) = n.key.shared_heap_info()
                && count_shared(strong, k, skip_shared, seen)
            {
                key_bytes = key_bytes.saturating_add(rc_hdr).saturating_add(k.len());
            }
            if let Some(h) = n.handlers.get()
                && count_shared(n.handlers.strong_count(), h, skip_shared, seen)
            {
                extra_box_bytes = extra_box_bytes.saturating_add(handlers_retained_bytes(
                    h,
                    seen,
                    skip_shared,
                ));
            }
            if let Some(ex) = n.vis.cold.extra_get()
                && count_shared(n.vis.cold.extra_strong_count(), ex, skip_shared, seen)
            {
                extra_box_bytes = extra_box_bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(size_of_val(ex));
                if let Some(vc) = ex.cold.get()
                    && count_shared(ex.cold.strong_count(), vc, skip_shared, seen)
                {
                    extra_box_bytes = extra_box_bytes.saturating_add(visual_cold_retained_bytes(
                        vc,
                        seen,
                        skip_shared,
                    ));
                }
            }
            if let Some(ex) = n.cold.extra() {
                if let Some(tn) = ex.text.as_ref() {
                    text_box_bytes = text_box_bytes.saturating_add(size_of_val(ex));
                    let spec: &TextSpec = &tn.spec;
                    if count_shared(tn.spec.strong_count(), spec, skip_shared, seen) {
                        text_box_bytes = text_box_bytes
                            .saturating_add(rc_hdr)
                            .saturating_add(spec.retained_bytes(seen));
                    }
                } else {
                    cold_box_bytes = cold_box_bytes.saturating_add(size_of_val(ex));
                }
                if let Some(c) = ex.cold.get()
                    && (ex.cold.strong_count() == 1 || seen.insert(std::ptr::from_ref(c) as usize))
                {
                    cold_box_bytes =
                        cold_box_bytes.saturating_add(c.retained_bytes(seen, skip_shared));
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
        .saturating_add(vec_cap_bytes(&self.pinned_unmounted_paths))
        .saturating_add(
            self.pinned_unmounted_paths
                .iter()
                .map(String::capacity)
                .sum::<usize>(),
        )
        .saturating_add(vec_cap_bytes(&self.retired_paths))
        .saturating_add(self.retired_paths.iter().map(String::capacity).sum::<usize>())
        .saturating_add(map_cap_bytes(&self.exit_slots))
        .saturating_add(self.tables.retained_bytes())
        .saturating_add(self.key_index.retained_bytes())
    }

    /// Syncs `rune.runtime.nodes` without compacting `NodeTables` (used on post-commit ticks).
    #[inline]
    pub(in crate::runtime) fn sync_nodes_gauge_only(
        &mut self,
        memo: Option<&crate::memo::MemoCache>,
    ) {
        if procwatch::gauges_enabled() {
            self.nodes_gauge.set(self.retained_bytes_with_memo(memo));
            NodeColdSlot::sync_extra_pool_gauge();
        }
    }

    /// Compacts saturated `NodeTables` (when `spare_nodes` is empty), trims or clears the
    /// recycled `Box<NodeExtra>` pool (and arms the post-`memo`/`parked` rest/trim hook), and
    /// syncs `rune.runtime.nodes` on `TreeState::rest` / `release_hidden`.
    #[inline]
    pub(in crate::runtime) fn sync_nodes_gauge(&mut self, memo: Option<&crate::memo::MemoCache>) {
        self.maybe_compact_tables();
        if self.spare_nodes.capacity() == 0 {
            if self.pinned_unmounted_paths.is_empty() {
                self.pinned_unmounted_paths = Vec::new();
            } else {
                crate::runtime::rest::shrink_vec(&mut self.pinned_unmounted_paths, 16);
            }
            self.retired_paths = Vec::new();
            NodeColdSlot::arm_post_rest_pool_target(0);
            NodePath::clear_retired();
            NodeColdSlot::clear_extra_pool();
        } else {
            let keep = self.nodes.len().max(64);
            crate::runtime::rest::shrink_vec(&mut self.pinned_unmounted_paths, 16);
            crate::runtime::rest::shrink_vec(&mut self.retired_paths, 16);
            NodeColdSlot::arm_post_rest_pool_target(keep);
            NodeColdSlot::trim_extra_pool(keep);
        }
        self.sync_nodes_gauge_only(memo);
    }
}

impl RuntimeCore {
    /// Syncs commit-sampled `procwatch::Gauge::heap` arena leases (`layout`, `nodes`, `paint`,
    /// `interaction`, and the process-global `rune.core.tracked` slab).
    #[inline]
    pub(in crate::runtime) fn sync_arena_gauges(&mut self) {
        sync_tracked_slab_gauge();
        self.commit.sync_layout_gauge();
        self.tree.sync_nodes_gauge_only(Some(&self.commit.memo));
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
        let retained_tree_bytes = self.tree.retained_bytes_with_memo(Some(&self.commit.memo)) as u64;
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
    fn tree_retained_bytes_deduplicates_named_and_digest_memos_while_keeping_non_memo_shared_rc() {
        use crate::{memo, text};

        // 1. Sibling nodes outside any memo sharing one `TxHandler` must still be counted once
        // even when unrelated named memos exist in `MemoCache`.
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

        let large_bytes = rt.core().tree.retained_bytes_with_memo(Some(&rt.core().commit.memo));
        let small_bytes =
            rt_small.core().tree.retained_bytes_with_memo(Some(&rt_small.core().commit.memo));
        assert!(
            large_bytes >= small_bytes + 512,
            "non-memo shared Rc must not be dropped when MemoCache is active (large={large_bytes}, small={small_bytes})",
        );

        // 2. Digest-backed `memo::cached` subtrees (which leave `NodeCold::memo == None`) must
        // NOT double-count their shared `Handlers` / closures in `TreeState::retained_bytes_with_memo`
        // because `MemoCache` already accounts them in `rune.runtime.memo.live`.
        let run_digest = |large: bool| -> usize {
            let mut r = Runtime::new(
                large,
                |&big, _| {
                    col().child(crate::memo::cached((1u64, u64::from(big)), move || {
                        if big {
                            let cap = [5u8; 1024];
                            el().on_press(move |_: &mut bool| {
                                std::hint::black_box(cap);
                            })
                        } else {
                            el().on_press(|_: &mut bool| {})
                        }
                    }))
                },
                (160.0, 80.0),
                Env::new(true, 1.0),
            );
            r.frame(0.0);
            assert!(!r.core().commit.memo.is_empty());
            r.core().tree.retained_bytes_with_memo(Some(&r.core().commit.memo))
        };
        let digest_small = run_digest(false);
        let digest_large = run_digest(true);
        assert!(
            digest_large < digest_small + 512,
            "digest-backed memo::cached closures must not double-count in TreeState (small={digest_small}, large={digest_large})",
        );
    }
}
