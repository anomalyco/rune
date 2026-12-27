//! Web accessibility mirror dirty tracking, scroll digests, schedule events, and patch/snapshot sync.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

mod events;

use rune_json::{JsonError, JsonWriter};

use super::{A11yMirror, FrameStamp, RuntimeCore, schedule};
#[allow(unused_imports)]
use crate::runtime::web::ext::*;

/// While spatial motion runs (a sheet sliding in, a panel opening, a growth stack expanding, a
/// spatial loop, or a live spatial binding), how often the mirror follows what's drawn. Its boxes
/// are the drawn ones, so a build at the commit alone keeps a sliding element where it started:
/// off screen for a sheet, under a reader's focus ring. Purely visual motion (opacity shimmers,
/// rotation spinners, opacity fades, pulsing carets, animated icons, shader clocks, video) never
/// moves any box and triggers zero rebuilds.
const MOVING_EVERY: f64 = 0.1;

#[inline]
pub(super) fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[doc(hidden)] pub use crate::runtime::motion::props::is_spatial_prop;

/// O(1) stamp covering every input that can affect `copy_text()` (selection revision, commits,
/// live text/layout, scene geometry/exits, viewport, zoom, and scroll positions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CopyRevision {
    #[doc(hidden)] pub sel_rev: u64,
    #[doc(hidden)] pub commits: u64,
    #[doc(hidden)] pub live_text_gen: u64,
    #[doc(hidden)] pub live_layout_gen: u64,
    #[doc(hidden)] pub scene_gen: u64,
    #[doc(hidden)] pub exiting_len: usize,
    #[doc(hidden)] pub viewport: (u32, u32),
    #[doc(hidden)] pub zoom: u32,
    #[doc(hidden)] pub scroll_digest: u64,
}

#[allow(dead_code)]
#[doc(hidden)]
pub trait WebA11ySyncCoreExt {
    #[cfg(any(test, feature = "test-helpers"))]
    fn scroll_digest_for_test(&self) -> u64;
    #[cfg(any(test, feature = "test-helpers"))]
    fn web_a11y_needs_sync_for_test(&self, mirror: &A11yMirror) -> bool;
    fn page_scroll_x(&self) -> Vec<(String, f32, bool)>;
    fn has_any_spatial_loop(&self) -> bool;
    fn web_a11y_spatial_moving(&self, mirror: &A11yMirror) -> bool;
    fn web_copy_stamp(&self) -> Option<CopyRevision>;
    fn web_a11y_needs_sync_with(&self, mirror: &A11yMirror, sd: u64, pd: u64, moving: bool) -> bool;
    fn web_a11y_scroll_active(&self) -> bool;
    fn web_a11y_frame_event(
        &self,
        mirror: &mut A11yMirror,
        now: crate::time::Instant,
        document: bool,
    ) -> schedule::ScheduleEvent;
    fn web_a11y_settle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> schedule::ScheduleEvent;
    fn web_a11y_idle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> schedule::ScheduleEvent;
    fn web_a11y_patch<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str>;
    fn web_a11y<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str>;
}

impl WebA11ySyncCoreExt for RuntimeCore {
    #[cfg(any(test, feature = "test-helpers"))]
    fn scroll_digest_for_test(&self) -> u64 {
        self.scroll_digest()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn web_a11y_needs_sync_for_test(&self, mirror: &A11yMirror) -> bool {
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        let moving = self.web_a11y_spatial_moving(mirror);
        self.web_a11y_needs_sync_with(mirror, sd, pd, moving)
    }

    /// The page's horizontal scroll viewports: `(path, offset, rtl)` in tree order.
    /// The browser's mirror holds the containers, so the DOM keeps an offset Rune scrolls too.
    fn page_scroll_x(&self) -> Vec<(String, f32, bool)> {
        if self.host.page.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        super::helpers::core_for_each_preorder_all(self, |i| {
            let n = self.tree.node(i);
            if n.scroll_axes == crate::el::ScrollAxes::X
                && let Some(st) = self.scroll.scrolls.get(&n.id)
            {
                out.push((n.path.to_string(), st.x.offset as f32, n.flow() == crate::el::Flow::Rtl));
            }
        });
        out
    }

    fn has_any_spatial_loop(&self) -> bool {
        events::has_any_spatial_loop(self)
    }

    fn web_a11y_spatial_moving(&self, mirror: &A11yMirror) -> bool {
        events::spatial_moving(self, Some(mirror))
    }

    /// O(1) stamp covering every input that can affect `copy_text()`: returns `None` when no text
    /// selection exists at all (guaranteeing `copy_text()` is empty without scanning or allocating),
    /// or `Some(CopyRevision)` including selection, commits, live text/layout, scene geometry/exits,
    /// viewport, zoom, and scroll digest while a selection is active.
    #[inline]
    fn web_copy_stamp(&self) -> Option<CopyRevision> {
        self.edit.selectable.phase.selection()?;
        Some(CopyRevision {
            sel_rev: self.edit.selectable.revision,
            commits: self.commit.commits,
            live_text_gen: self.frame.live_text_gen,
            live_layout_gen: self.frame.live_layout_gen,
            scene_gen: self.scene.mutation_gen(),
            exiting_len: self.scene.exiting().len(),
            viewport: (self.viewport.0.to_bits(), self.viewport.1.to_bits()),
            zoom: self.zoom().to_bits(),
            scroll_digest: self.scroll_digest(),
        })
    }

    fn web_a11y_needs_sync_with(&self, mirror: &A11yMirror, sd: u64, pd: u64, moving: bool) -> bool {
        let lsd = self.live_spatial_digest_for(mirror);
        self.web_a11y_needs_sync_with_live(mirror, sd, pd, lsd, moving)
    }

    /// Whether any scroll viewport has ongoing scroll motion right now.
    fn web_a11y_scroll_active(&self) -> bool {
        self.a11y_scroll_active()
    }

    fn web_a11y_frame_event(
        &self,
        mirror: &mut A11yMirror,
        now: crate::time::Instant,
        document: bool,
    ) -> schedule::ScheduleEvent {
        events::frame_event(self, mirror, now, document)
    }

    fn web_a11y_settle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> schedule::ScheduleEvent {
        events::settle_event(self, attempt, now)
    }

    fn web_a11y_idle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> schedule::ScheduleEvent {
        events::idle_event(self, attempt, now)
    }

    /// Builds and diffs the mirror against what was previously sent, returning a compact
    /// incremental patch JSON (`{ "p": 1, "d"?, "u"?, "o"? }`) or `None` when nothing changed.
    fn web_a11y_patch<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str> {
        self.refresh_mirror_caches(mirror);
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        let lsd = self.live_spatial_digest_for(mirror);
        let moving = self.web_a11y_spatial_moving(mirror);
        let needs_sync = self.web_a11y_needs_sync_with_live(mirror, sd, pd, lsd, moving);
        if !needs_sync && patch_is_current(mirror) {
            mirror.patch_json.clear();
            trim_json_buf(&mut mirror.patch_json, 0);
            return None;
        }
        let root_dir = self.web_a11y_root_dir();
        let root_lang = self.web_a11y_root_lang();
        self.sync_mirror_tree_if_needed(mirror, needs_sync, sd, pd, lsd, moving, root_dir, root_lang);
        mirror.non_virtual_commits = self.commit.non_virtual_commits;
        mirror.live_region_digest = events::live_region_digest(self, mirror);
        mirror.last_frame = Some(FrameStamp {
            commits: self.commit.commits,
            non_virtual_commits: self.commit.non_virtual_commits,
            scroll_digest: sd,
        });
        let lang_str = root_lang.map(|l| l.to_string());
        let (text_label, password_label) = super::patch::resolved_field_labels();
        let masked_paths = (mirror.tree_cache.cur_buf().modal_active && mirror.patch.has_sent())
            .then(|| self.a11y_modal_mask())
            .flatten()
            .map(|mask| collect_modal_masked_paths(self, &mask));
        mirror.patch_json.clear();
        let changed = mirror.patch.write_diff_cached_with_mask(
            &mut mirror.patch_json,
            &mirror.tree_cache,
            root_dir,
            lang_str.as_deref(),
            (&text_label, &password_label),
            masked_paths.as_ref(),
        );
        mirror.tree_cache.release_oversized_prev();
        if !changed {
            mirror.patch_json.clear();
            trim_json_buf(&mut mirror.patch_json, 0);
            return None;
        }
        let patch_len = mirror.patch_json.len();
        trim_json_buf(&mut mirror.patch_json, patch_len);
        Some(&mirror.patch_json)
    }

    /// Returns updated full-snapshot JSON only when layout commits, viewport, zoom, scroll
    /// positions, or spatial motion changed.
    fn web_a11y<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str> {
        self.refresh_mirror_caches(mirror);
        let zoom_changed = mirror.zoom != self.zoom().to_bits();
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        let lsd = self.live_spatial_digest_for(mirror);
        let moving = self.web_a11y_spatial_moving(mirror);
        let needs_sync = self.web_a11y_needs_sync_with_live(mirror, sd, pd, lsd, moving);
        let cache_id = mirror.tree_cache.cur_buf().build_id;
        let snap_current = cache_id != 0
            && mirror.snapshot_build_id == Some(cache_id)
            && !mirror.json.is_empty();
        if !needs_sync && snap_current {
            return None;
        }
        let root_dir = self.web_a11y_root_dir();
        let root_lang = self.web_a11y_root_lang();
        self.sync_mirror_tree_if_needed(mirror, needs_sync, sd, pd, lsd, moving, root_dir, root_lang);
        let cur_id = mirror.tree_cache.cur_buf().build_id;
        let content_id = mirror.tree_cache.content_id();
        if !zoom_changed && mirror.json_content_id == Some(content_id) && !mirror.json.is_empty() {
            mirror.snapshot_build_id = Some(cur_id);
            if mirror.patch.synced_build_id().is_none_or(|id| id == cur_id) {
                mirror.tree_cache.release_oversized_prev();
            }
            return None;
        }
        let changed = {
            let scratch = mirror.patch.json_scratch_mut();
            scratch.clear();
            let hint = mirror.json.len();
            if scratch.capacity() < hint {
                scratch.reserve(hint);
            }
            write_items_json(scratch, mirror.tree_cache.items()).expect("valid a11y mirror json");
            let changed = mirror.json.len() != scratch.len()
                || mirror.json.as_bytes() != scratch.as_bytes();
            if changed {
                std::mem::swap(&mut mirror.json, scratch);
            }
            scratch.clear();
            let json_len = mirror.json.len();
            trim_json_buf(scratch, json_len);
            trim_json_buf(&mut mirror.json, json_len);
            changed
        };
        mirror.snapshot_build_id = Some(cur_id);
        mirror.json_content_id = Some(content_id);
        if mirror.patch.synced_build_id().is_none_or(|id| id == cur_id) {
            mirror.tree_cache.release_oversized_prev();
        }
        if !changed {
            return None;
        }
        Some(&mirror.json)
    }
}

pub(super) trait WebA11ySyncHelpers {
    fn scroll_digest(&self) -> u64;
    fn tree_cache_stamp(&self) -> (u64, u64, usize);
    fn refresh_mirror_caches(&self, mirror: &mut A11yMirror);
    fn live_spatial_entry_hash(&self, i: usize, n: &super::Node) -> u64;
    fn live_spatial_digest_for(&self, mirror: &A11yMirror) -> u64;
    fn positioned_entry_hash(&self, i: usize, n: &super::Node, pt_id: u64) -> u64;
    fn positioned_digest_for(&self, mirror: &A11yMirror) -> u64;
    fn mirror_viewport(&self) -> (u32, u32);
    fn web_a11y_needs_sync_with_live(
        &self,
        mirror: &A11yMirror,
        sd: u64,
        pd: u64,
        lsd: u64,
        moving: bool,
    ) -> bool;
    fn sync_mirror_tree_if_needed(
        &self,
        mirror: &mut A11yMirror,
        needs_sync: bool,
        sd: u64,
        pd: u64,
        lsd: u64,
        moving: bool,
        root_dir: &'static str,
        root_lang: Option<crate::text::Language>,
    );
}

impl WebA11ySyncHelpers for RuntimeCore {
    fn scroll_digest(&self) -> u64 {
        events::scroll_digest(self)
    }

    #[inline]
    fn tree_cache_stamp(&self) -> (u64, u64, usize) {
        events::tree_cache_stamp(self)
    }

    /// Refreshes `mirror.positioned_nodes`, `mirror.loop_nodes`, `mirror.live_spatial_nodes`, and
    /// `mirror.live_region_nodes` when the committed tree stamp changes, updating only dirty slots
    /// recorded in `self.commit.a11y_reused` (`A11yDeltaTracker`) so incremental commits stay
    /// `O(|dirty|)`. Also observes direct zero-spring spatial scene mutations by advancing
    /// `mirror.spatial_rev` whenever any touched track is spatial.
    fn refresh_mirror_caches(&self, mirror: &mut A11yMirror) {
        let stamp = self.tree_cache_stamp();
        if mirror.positioned_nodes_stamp != Some(stamp) {
            let slot_cap = self.tree.slot_cap();
            let has_loops = !self.motion.loops_is_empty();
            let dirty_ok = if let Some((_, pg, prev_live)) = mirror.positioned_nodes_stamp {
                if pg == stamp.1 && prev_live != stamp.2 {
                    mirror.tree_cache.dirty.invalidate();
                    false
                } else {
                    mirror.tree_cache.dirty.populate_from_tracker(
                        &self.commit.a11y_reused,
                        pg,
                        stamp.1,
                        mirror.tree_cache.refresh_slot_cap,
                        slot_cap,
                    );
                    mirror.tree_cache.dirty.is_valid() && mirror.tree_cache.dirty.is_identity()
                }
            } else {
                false
            };
            #[cfg(any(test, feature = "test-helpers"))]
            let mut scanned = 0usize;
            if dirty_ok {
                let (dirty, pos_nodes, loop_nodes, live_nodes, lr_nodes) = (
                    &mirror.tree_cache.dirty,
                    &mut mirror.positioned_nodes,
                    &mut mirror.loop_nodes,
                    &mut mirror.live_spatial_nodes,
                    &mut mirror.live_region_nodes,
                );
                let all_clean = dirty.is_all_clean();
                if !all_clean {
                    pos_nodes.retain(|&i| dirty.is_clean(i) && self.tree.is_alive(i));
                    live_nodes.retain(|&i| dirty.is_clean(i) && self.tree.is_alive(i));
                    lr_nodes.retain(|&i| dirty.is_clean(i) && self.tree.is_alive(i));
                }
                if has_loops {
                    loop_nodes.retain(|&i| {
                        dirty.is_clean(i)
                            && self.tree.get_node(i).is_some_and(|n| self.motion.has_loop(n.id))
                    });
                } else {
                    loop_nodes.clear();
                }
                if !all_clean {
                    let (pos_base, loop_base, live_base, lr_base) =
                        (pos_nodes.len(), loop_nodes.len(), live_nodes.len(), lr_nodes.len());
                    dirty.for_each_dirty_slot(false, false, |i| {
                        if !self.tree.is_alive(i) { return; }
                        let n = self.tree.node(i);
                        if !n.is_secure()
                            && n.text_spec().and_then(crate::el::TextSpec::positioned).is_some()
                        {
                            pos_nodes.push(i);
                        }
                        if has_loops && self.motion.has_loop(n.id) {
                            loop_nodes.push(i);
                        }
                        if n.has_live_geometry() {
                            live_nodes.push(i);
                        }
                        if events::is_active_live_region(n) {
                            lr_nodes.push(i);
                        }
                        #[cfg(any(test, feature = "test-helpers"))] { scanned += 1; }
                    });
                    merge_sorted_tail(pos_nodes, pos_base);
                    merge_sorted_tail(loop_nodes, loop_base);
                    merge_sorted_tail(live_nodes, live_base);
                    merge_sorted_tail(lr_nodes, lr_base);
                }
            } else {
                mirror.positioned_nodes.clear();
                mirror.loop_nodes.clear();
                mirror.live_spatial_nodes.clear();
                mirror.live_region_nodes.clear();
                for (i, n) in self.tree.walk_nodes() {
                    if !n.is_secure()
                        && n.text_spec().and_then(crate::el::TextSpec::positioned).is_some()
                    {
                        mirror.positioned_nodes.push(i);
                    }
                    if has_loops && self.motion.has_loop(n.id) {
                        mirror.loop_nodes.push(i);
                    }
                    if n.has_live_geometry() {
                        mirror.live_spatial_nodes.push(i);
                    }
                    if events::is_active_live_region(n) {
                        mirror.live_region_nodes.push(i);
                    }
                }
                for list in [
                    &mut mirror.positioned_nodes,
                    &mut mirror.loop_nodes,
                    &mut mirror.live_spatial_nodes,
                    &mut mirror.live_region_nodes,
                ] {
                    if !list.windows(2).all(|w| w[0] < w[1]) {
                        rune_core::sort::sort_usize(list);
                    }
                }
                #[cfg(any(test, feature = "test-helpers"))] { scanned = self.tree.live_len(); }
            }
            mirror.tree_cache.refresh_slot_cap = slot_cap;
            mirror.positioned_nodes_stamp = Some(stamp);
            #[cfg(any(test, feature = "test-helpers"))] { mirror.last_refresh_scanned = scanned; }
        } else {
            #[cfg(any(test, feature = "test-helpers"))] { mirror.last_refresh_scanned = 0; }
        }
        let store = self.scene.store();
        let cur_seq = store.touch_seq();
        let had_touched = store.touched().any(|(_, p)| is_spatial_prop(p));
        let had_logged = mirror.built && {
            let since = mirror.spatial_touch_seq;
            let saw = since != cur_seq && match store.touches_since(since) {
                Some((a, b)) => a.iter().chain(b).any(|&(_, p)| is_spatial_prop(p)),
                None => true,
            };
            if !saw && mirror.tree_cache.last_touch_seq == since {
                mirror.tree_cache.last_touch_seq = cur_seq;
            }
            mirror.spatial_touch_seq = cur_seq;
            saw
        };
        if had_touched || had_logged {
            mirror.spatial_rev = mirror.spatial_rev.wrapping_add(1);
        }
    }

    #[inline]
    fn live_spatial_entry_hash(&self, i: usize, n: &super::Node) -> u64 {
        let mut h = mix64(n.id.0 ^ 0x2545_f491_4f6c_dd1d);
        if let Some(r) = self.scene_exact_rect_at(i, n.id) {
            h = mix64(h ^ ((u64::from(r.x.to_bits()) << 32) | u64::from(r.y.to_bits())));
            h = mix64(h ^ ((u64::from(r.w.to_bits()) << 32) | u64::from(r.h.to_bits())));
        }
        h = mix64(h ^ u64::from(self.paint.drawn_scale_at(i).to_bits()));
        let frac = crate::runtime::motion::tracks::size_frac(&self.scene, n);
        let f0 = frac[0].map_or(u32::MAX, f32::to_bits);
        let f1 = frac[1].map_or(u32::MAX, f32::to_bits);
        mix64(h ^ ((u64::from(f0) << 32) | u64::from(f1)))
    }

    /// Zero-cost-when-empty digest of `El::live_*` spatial bindings (rect, drawn scale, size frac).
    fn live_spatial_digest_for(&self, mirror: &A11yMirror) -> u64 {
        if mirror.positioned_nodes_stamp == Some(self.tree_cache_stamp()) {
            if mirror.live_spatial_nodes.is_empty() {
                return 0;
            }
            let mut digest = 0u64;
            for &i in &mirror.live_spatial_nodes {
                let Some(n) = self.tree.get_node(i) else { continue };
                digest = digest.rotate_left(7) ^ self.live_spatial_entry_hash(i, n);
            }
            return digest;
        }
        let mut digest = 0u64;
        super::helpers::core_for_each_preorder_all(self, |i| {
            let n = self.tree.node(i);
            if n.has_live_geometry() {
                digest = digest.rotate_left(7) ^ self.live_spatial_entry_hash(i, n);
            }
        });
        digest
    }

    #[inline]
    fn positioned_entry_hash(&self, i: usize, n: &super::Node, pt_id: u64) -> u64 {
        let d = self.paint.drawn.get(i).copied().unwrap_or([0.0; 4]);
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
        let mut h = mix64(n.id.0 ^ pt_id.rotate_left(13));
        h = mix64(h ^ u64::from(z.to_bits()));
        h = mix64(h ^ ((u64::from(d[2].to_bits()) << 32) | u64::from(d[3].to_bits())));
        h
    }

    /// Digest of `positioned_text` drawn sizes and `live_scale` factors so zero-commit zoom
    /// updates invalidate the web mirror without marking scroll motion.
    fn positioned_digest_for(&self, mirror: &A11yMirror) -> u64 {
        if mirror.positioned_nodes_stamp == Some(self.tree_cache_stamp()) {
            if mirror.positioned_nodes.is_empty() {
                return 0;
            }
            let mut digest = 0u64;
            for &i in &mirror.positioned_nodes {
                let Some(n) = self.tree.get_node(i) else { continue };
                if n.is_secure() {
                    continue;
                }
                if let Some(pt) = n.text_spec().and_then(crate::el::TextSpec::positioned) {
                    digest = digest.rotate_left(7) ^ self.positioned_entry_hash(i, n, pt.id());
                }
            }
            return digest;
        }
        let mut digest = 0u64;
        super::helpers::core_for_each_preorder_all(self, |i| {
            let n = self.tree.node(i);
            if n.is_secure() {
                return;
            }
            if let Some(pt) = n.text_spec().and_then(crate::el::TextSpec::positioned) {
                digest = digest.rotate_left(7) ^ self.positioned_entry_hash(i, n, pt.id());
            }
        });
        digest
    }

    #[inline]
    fn mirror_viewport(&self) -> (u32, u32) {
        (self.viewport.0.to_bits(), if self.host.page.is_some() { 0 } else { self.viewport.1.to_bits() })
    }

    fn web_a11y_needs_sync_with_live(
        &self,
        mirror: &A11yMirror,
        sd: u64,
        pd: u64,
        lsd: u64,
        moving: bool,
    ) -> bool {
        if !mirror.built {
            return true;
        }
        let vp = self.mirror_viewport();
        let zoom = self.zoom().to_bits();
        // Follow spatial motion while it runs (MOVING_EVERY) AND once more when it settles
        // (`moving != mirror.moving`), plus any direct zero-spring spatial property write.
        let store = self.scene.store();
        let since = mirror.spatial_touch_seq;
        let deferred_spatial = since != store.touch_seq()
            && match store.touches_since(since) {
                Some((a, b)) => a.iter().chain(b).any(|&(_, p)| is_spatial_prop(p)),
                None => true,
            };
        let follow = moving != mirror.moving
            || (moving && self.clock - mirror.built_at >= MOVING_EVERY)
            || mirror.built_spatial_rev != mirror.spatial_rev
            || deferred_spatial;
        let root_dir = self.web_a11y_root_dir();
        let root_lang = self.web_a11y_root_lang();
        let focused = self.kbd.focus.path().unwrap_or_default();
        mirror.commits != self.commit.commits
            || mirror.nodes_gen != self.tree.nodes_gen()
            || mirror.live_text_gen != self.frame.live_text_gen
            || mirror.live_layout_gen != self.frame.live_layout_gen
            || mirror.text_fill_gen != self.tree.text_fill_gen
            || mirror.viewport != vp
            || mirror.zoom != zoom
            || mirror.env_scale != self.env.scale.to_bits()
            || mirror.page_offset != self.page_offset().to_bits()
            || mirror.fit_anchor_offset != self.fit_anchor_offset().to_bits()
            || mirror.is_page != self.host.page.is_some()
            || mirror.web_automation != self.host.web_automation
            || mirror.web_focus_default != self.commit.defaults.web_focus
            || mirror.labelled_buttons_keep_text != self.commit.defaults.labelled_buttons_keep_text
            || mirror.has_portal != self.tree.has_portal
            || mirror.scroll_digest != sd
            || mirror.positioned_digest != pd
            || mirror.live_spatial_digest != lsd
            || mirror.root_dir != Some(root_dir)
            || mirror.root_lang != root_lang
            || mirror.labels_epoch != crate::labels::epoch()
            || mirror.focused_path != focused
            || mirror.focused_idx != self.focused_index()
            || follow
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_mirror_tree_if_needed(
        &self,
        mirror: &mut A11yMirror,
        needs_sync: bool,
        sd: u64,
        pd: u64,
        lsd: u64,
        moving: bool,
        root_dir: &'static str,
        root_lang: Option<crate::text::Language>,
    ) {
        if !needs_sync && mirror.tree_cache.cur_buf().build_id != 0 {
            return;
        }
        mirror.moving = moving;
        mirror.built_at = self.clock;
        mirror.built_spatial_rev = mirror.spatial_rev;
        mirror.commits = self.commit.commits;
        mirror.nodes_gen = self.tree.nodes_gen();
        mirror.live_text_gen = self.frame.live_text_gen;
        mirror.live_layout_gen = self.frame.live_layout_gen;
        mirror.text_fill_gen = self.tree.text_fill_gen;
        mirror.viewport = self.mirror_viewport();
        mirror.zoom = self.zoom().to_bits();
        mirror.env_scale = self.env.scale.to_bits();
        mirror.page_offset = self.page_offset().to_bits();
        mirror.fit_anchor_offset = self.fit_anchor_offset().to_bits();
        mirror.is_page = self.host.page.is_some();
        mirror.web_automation = self.host.web_automation;
        mirror.web_focus_default = self.commit.defaults.web_focus;
        mirror.labelled_buttons_keep_text = self.commit.defaults.labelled_buttons_keep_text;
        mirror.has_portal = self.tree.has_portal;
        mirror.scroll_digest = sd;
        mirror.positioned_digest = pd;
        mirror.live_spatial_digest = lsd;
        mirror.root_dir = Some(root_dir);
        mirror.root_lang = root_lang;
        mirror.labels_epoch = crate::labels::epoch();
        self.kbd.focus.path().unwrap_or_default().clone_into(&mut mirror.focused_path);
        mirror.focused_idx = self.focused_index();
        mirror.built = true;
        self.sync_web_a11y_cache_with(&mut mirror.tree_cache, Some((pd, lsd)));
        mirror.spatial_touch_seq = mirror.tree_cache.last_touch_seq;
    }
}

#[inline]
fn merge_sorted_tail(v: &mut Vec<usize>, tail_start: usize) {
    if tail_start > 0 && tail_start < v.len() && v[tail_start - 1] > v[tail_start] {
        if tail_start + 1 == v.len() {
            let val = v[tail_start];
            let pos = v[..tail_start].partition_point(|&x| x < val);
            v[pos..=tail_start].rotate_right(1);
        } else {
            rune_core::sort::sort_usize(v);
        }
    }
}

/// Collects node paths that are live and unpruned except for being hidden by `mask`.
fn collect_modal_masked_paths<'a>(
    core: &'a RuntimeCore,
    mask: &crate::runtime::semantic::hooks::A11yModalMask,
) -> crate::runtime::HashSet<&'a str> {
    let (n_len, n_live) = (core.tree.slot_cap(), core.tree.live_len());
    let mut status = vec![0u8; n_len];
    let mut chain = Vec::new();
    let mut out = crate::runtime::HashSet::default();
    super::helpers::core_for_each_preorder_all(core, |i| {
        if i >= mask.included.len() || mask.included[i] || mask.outer_modal[i] {
            return;
        }
        let mut cur = i;
        chain.clear();
        let resolved = loop {
            if status[cur] != 0 {
                break status[cur];
            }
            let n = core.tree.node(cur);
            if !core.scene_contains_at(cur, n.id) || core.node_prunes_a11y_subtree(cur, n) {
                status[cur] = 2;
                break 2;
            }
            chain.push(cur);
            match n.parent() {
                Some(p) if p < n_len && p != cur && chain.len() <= n_live => cur = p,
                _ => break 1,
            }
        };
        for &idx in &chain {
            status[idx] = resolved;
        }
        if resolved == 1 {
            let path = core.tree.node(i).path.as_str();
            if !path.is_empty() {
                out.insert(path);
            }
        }
    });
    out
}

/// Minimum warmed capacity retained on `patch_json` and snapshot scratch buffers; larger buffers
/// shrink back with 2x hysteresis once writes drop so initial full-tree spikes do not pin memory.
const JSON_RETAIN_CAP: usize = 16 * 1024;

#[inline]
fn trim_json_buf(buf: &mut String, live_len: usize) {
    let target = live_len.max(JSON_RETAIN_CAP);
    if buf.capacity() > target.saturating_mul(2) {
        buf.shrink_to(target);
    }
}

fn write_items_json(
    out: &mut String,
    items: &[super::tree::cache::CachedItem],
) -> Result<(), JsonError> {
    let mut w = JsonWriter::compact(out);
    w.begin_array()?;
    for ci in items {
        super::patch::write_item_json(&mut w, &ci.item, ci.parent)?;
    }
    w.end_array()?;
    w.finish()
}

#[inline]
pub(super) fn patch_is_current(mirror: &A11yMirror) -> bool {
    let id = mirror.tree_cache.cur_buf().build_id;
    id != 0 && mirror.patch.synced_build_id() == Some(id)
}
