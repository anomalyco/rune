//! Web accessibility mirror dirty tracking, scroll digests, schedule events, and patch/snapshot sync.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use rune_json::Value;

use super::{A11yMirror, FrameStamp, RuntimeCore, schedule};
#[allow(unused_imports)]
use crate::runtime::web::ext::*;
use crate::runtime::AnimSource;

/// While spatial motion runs (a sheet sliding in, a panel opening, a growth stack expanding, a
/// spatial loop, or a live spatial binding), how often the mirror follows what's drawn. Its boxes
/// are the drawn ones, so a build at the commit alone keeps a sliding element where it started:
/// off screen for a sheet, under a reader's focus ring. Purely visual motion (opacity shimmers,
/// rotation spinners, opacity fades, pulsing carets, animated icons, shader clocks, video) never
/// moves any box and triggers zero rebuilds.
const MOVING_EVERY: f64 = 0.1;

#[inline]
fn mix64(mut x: u64) -> u64 {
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
        self.tree
            .nodes
            .iter()
            .filter(|n| n.scroll_axes == crate::el::ScrollAxes::X)
            .filter_map(|n| {
                self.scroll
                    .scrolls
                    .get(&n.id)
                    .map(|st| (n.path.to_string(), st.x.offset as f32, n.flow() == crate::el::Flow::Rtl))
            })
            .collect()
    }

    fn has_any_spatial_loop(&self) -> bool {
        !self.motion.loops_is_empty() && self.tree.nodes.iter().any(|n| self.node_has_spatial_loop(n))
    }

    /// Whether active motion can move, resize, or rescale any element's drawn box.
    ///
    /// Covers spatial `AnimSource` bits (`GROWTH`, `SCROLL`, `SCALE_SETTLE`, `TEXT_FLIGHT`),
    /// spatial loops (`Slide`, `Scale`, translating `Sequence`), spatial live bindings
    /// (`live_size_springs`, `drawn_rect_wrote`, direct spatial scene mutations), and all spatial
    /// built-in + custom motion tracks (`FRAME`, `OFFSET`, `SCALE`, `SCROLL`, `PRESENCE`, `TRAVEL`,
    /// `P_PRESS_SCALE`, `P_PRESS_SCALE_Y`, `P_HOVER_SCALE`, `P_GROUP_SCALE`, `P_PRESS_OX`, `P_PRESS_OY`, `P_SCALE`,
    /// `P_W_FRAC`, `P_H_FRAC`, `P_LIVE_W`, `P_LIVE_H`).
    ///
    /// Purely visual motion (opacity shimmers, rotation spinners, opacity fades, word reveals,
    /// pulsing carets, animated icons, shader clocks, video) returns `false` so ambient indicators
    /// trigger zero a11y rebuilds.
    fn web_a11y_spatial_moving(&self, mirror: &A11yMirror) -> bool {
        if !self.animating {
            return false;
        }
        let sources = self.motion.anim_sources();
        const ALWAYS_SPATIAL: u16 =
            AnimSource::GROWTH | AnimSource::SCROLL | AnimSource::SCALE_SETTLE | AnimSource::TEXT_FLIGHT;
        if (sources & ALWAYS_SPATIAL) != 0 {
            return true;
        }
        if (sources & AnimSource::LOOP) != 0 && self.has_spatial_loop(mirror) {
            return true;
        }
        if (sources & AnimSource::LIVE) != 0
            && (self.frame.live_size_springs
                || self.paint.drawn_rect_wrote
                || self.scene.store().touched().any(|(_, p)| is_spatial_prop(p)))
        {
            return true;
        }
        if (sources & AnimSource::TRACKS) != 0 && self.scene.store().active().any(|(_, p)| is_spatial_prop(p)) {
            return true;
        }
        false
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

    /// Builds the [`schedule::ScheduleEvent::Frame`] input for the web host and tests alike.
    fn web_a11y_frame_event(
        &self,
        mirror: &mut A11yMirror,
        now: crate::time::Instant,
        document: bool,
    ) -> schedule::ScheduleEvent {
        self.refresh_mirror_caches(mirror);
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        let lsd = self.live_spatial_digest_for(mirror);
        let moving = self.web_a11y_spatial_moving(mirror);
        let dirty = self.web_a11y_needs_sync_with_live(mirror, sd, pd, lsd, moving) || !patch_is_current(mirror);
        let cur = FrameStamp {
            commits: self.commit.commits,
            non_virtual_commits: self.commit.non_virtual_commits,
            scroll_digest: sd,
        };
        let prev = mirror.last_frame.replace(cur);
        let frame_scroll_moved = prev.is_some_and(|p| {
            p.scroll_digest != cur.scroll_digest
                || (p.commits != cur.commits && p.non_virtual_commits == cur.non_virtual_commits)
        });
        schedule::ScheduleEvent::Frame {
            now,
            document,
            dirty,
            scrolling: self.web_a11y_scroll_active() || frame_scroll_moved,
            non_virtual_commit: cur.non_virtual_commits != mirror.non_virtual_commits,
        }
    }

    /// Builds the [`schedule::ScheduleEvent::SettleDue`] input for the web host and tests alike.
    fn web_a11y_settle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> schedule::ScheduleEvent {
        schedule::ScheduleEvent::SettleDue {
            attempt,
            now,
            scrolling: self.web_a11y_scroll_active(),
        }
    }

    /// Builds the [`schedule::ScheduleEvent::IdleDue`] input for the web host and tests alike.
    fn web_a11y_idle_event(
        &self,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> schedule::ScheduleEvent {
        schedule::ScheduleEvent::IdleDue {
            attempt,
            now,
            scrolling: self.web_a11y_scroll_active(),
        }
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
            return None;
        }
        let root_dir = self.web_a11y_root_dir();
        let root_lang = self.web_a11y_root_lang();
        self.sync_mirror_tree_if_needed(mirror, needs_sync, sd, pd, lsd, moving, root_dir, root_lang);
        mirror.non_virtual_commits = self.commit.non_virtual_commits;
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
        let patch = mirror.patch.diff_cached_with_mask(
            &mirror.tree_cache,
            root_dir,
            lang_str.as_deref(),
            (&text_label, &password_label),
            masked_paths.as_ref(),
        );
        mirror.tree_cache.release_oversized_prev();
        let patch = patch?;
        mirror.patch_json = patch.to_string();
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
        let values: Vec<Value> = mirror
            .tree_cache
            .items()
            .iter()
            .map(|ci| Value::Object(super::patch::item_json_fields(&ci.item, ci.parent)))
            .collect();
        mirror.snapshot_build_id = Some(cur_id);
        mirror.json_content_id = Some(content_id);
        if mirror.patch.synced_build_id().is_none_or(|id| id == cur_id) {
            mirror.tree_cache.release_oversized_prev();
        }
        let next = Value::Array(values).to_string();
        if mirror.json == next {
            return None;
        }
        mirror.json = next;
        Some(&mirror.json)
    }
}

trait WebA11ySyncHelpers {
    fn retained_pose_digest(&self) -> u64;
    fn scroll_digest(&self) -> u64;
    fn tree_cache_stamp(&self) -> (u64, u64, usize);
    fn refresh_mirror_caches(&self, mirror: &mut A11yMirror);
    fn live_spatial_entry_hash(&self, i: usize, n: &super::Node) -> u64;
    fn live_spatial_digest_for(&self, mirror: &A11yMirror) -> u64;
    fn positioned_entry_hash(&self, i: usize, n: &super::Node, pt_id: u64) -> u64;
    fn positioned_digest_for(&self, mirror: &A11yMirror) -> u64;
    fn node_has_spatial_loop(&self, n: &super::Node) -> bool;
    fn has_spatial_loop(&self, mirror: &A11yMirror) -> bool;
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
    /// Zero-allocation, order-independent digest of active `PresentBridge` retained-layer scroll
    /// and translation poses (`0` when no retained layers are active).
    fn retained_pose_digest(&self) -> u64 {
        let Some(bridge) = self.paint.present.as_deref() else {
            return 0;
        };
        let Some(frame) = self.retained_selected_frame(bridge) else {
            return 0;
        };
        let pack = |x: f32, y: f32| (u64::from((x + 0.0).to_bits()) << 32) | u64::from((y + 0.0).to_bits());
        let (mut sum, mut xor, mut count) = (0u64, 0u64, 0u64);
        for content in &bridge.contents {
            let Some(sample) = frame.layer(content.layer_id) else {
                continue;
            };
            let mut h = mix64(content.root_node.0 ^ content.layer_id.0.rotate_left(19) ^ 0xd6e8_feb8_6659_fd93);
            h = mix64(h ^ pack(sample.snapped_translation.x, sample.snapped_translation.y));
            if sample.populated_scroll.is_some() {
                h = mix64(h ^ pack(sample.snapped_scroll_offset.x, sample.snapped_scroll_offset.y));
                h = mix64(h ^ pack(content.base_scroll_offset.x, content.base_scroll_offset.y) ^ 1);
            }
            sum = sum.wrapping_add(h);
            xor ^= h.rotate_left(13);
            count += 1;
        }
        if count == 0 { 0 } else { mix64(sum ^ xor ^ count.wrapping_mul(0x94d0_49bb_1331_11eb)) }
    }

    /// Zero-allocation, order-independent digest of active scroll viewports and retained-layer
    /// scroll/translation poses.
    fn scroll_digest(&self) -> u64 {
        let retained = self.retained_pose_digest();
        if self.scroll.scrolls.is_empty() {
            return retained;
        }
        // A page hands horizontal scrolling to the DOM, whose container scrolls its own children:
        // its offset changes nothing in the mirror, and hashing it would rewrite the whole page's
        // items on every frame of a horizontal flick.
        let is_page = self.host.page.is_some();
        let mut sum = 0u64;
        let mut xor = 0u64;
        for (id, s) in &self.scroll.scrolls {
            let mut h = mix64(id.0 ^ 0x9e37_79b9_7f4a_7c15);
            h = mix64(h ^ s.offset.to_bits());
            h = mix64(h ^ s.drawn.y().to_bits());
            if !is_page {
                h = mix64(h ^ s.x.offset.to_bits());
                h = mix64(h ^ u64::from(s.drawn_x.to_bits()));
            }
            sum = sum.wrapping_add(h);
            xor ^= h.rotate_left(17);
        }
        mix64(sum ^ xor ^ retained ^ (self.scroll.scrolls.len() as u64).wrapping_mul(0x517c_c1b7_2722_0a95))
    }

    #[inline]
    fn tree_cache_stamp(&self) -> (u64, u64, usize) {
        (self.commit.commits, self.tree.nodes_gen(), self.tree.nodes.len())
    }

    /// Refreshes `mirror.positioned_nodes`, `mirror.loop_nodes`, and `mirror.live_spatial_nodes`
    /// when the committed node slice changes, skipping `box_clean` reused spans from
    /// `compose_web_spans_into` so incremental commits stay `O(dirty)`. Also observes direct
    /// zero-spring spatial scene mutations by advancing `mirror.spatial_rev` whenever any touched
    /// track is spatial.
    fn refresh_mirror_caches(&self, mirror: &mut A11yMirror) {
        let stamp = self.tree_cache_stamp();
        if mirror.positioned_nodes_stamp != Some(stamp) {
            let nodes = &self.tree.nodes;
            let n_nodes = nodes.len();
            let has_loops = !self.motion.loops_is_empty();
            let prev_gen = mirror.positioned_nodes_stamp.map(|(_, g, _)| g);
            let spans = mirror.tree_cache.scratch_node_spans_mut();
            let has_spans = prev_gen.is_some_and(|pg| {
                self.commit.a11y_reused.compose_web_spans_into(pg, stamp.1, spans)
            });
            #[cfg(any(test, feature = "test-helpers"))]
            let mut scanned = 0usize;
            if has_spans {
                let old_pos = std::mem::take(&mut mirror.positioned_nodes);
                let old_loop = std::mem::take(&mut mirror.loop_nodes);
                let old_live = std::mem::take(&mut mirror.live_spatial_nodes);
                let (mut new_pos, mut new_loop, mut new_live) = (Vec::new(), Vec::new(), Vec::new());
                let scan_one = |i: usize, np: &mut Vec<usize>, nl: &mut Vec<usize>, nls: &mut Vec<usize>| {
                    let n = &nodes[i];
                    if !n.is_secure() && n.text_spec().and_then(crate::el::TextSpec::positioned).is_some() {
                        np.push(i);
                    }
                    if has_loops && self.motion.has_loop(n.id) {
                        nl.push(i);
                    }
                    if n.has_live_geometry() {
                        nls.push(i);
                    }
                };
                let mut cur = 0usize;
                for sp in spans.iter() {
                    if !sp.box_clean || sp.len == 0 { continue; }
                    let (ns, os, len) = (sp.new_start as usize, sp.old_start as usize, sp.len as usize);
                    if ns < cur || ns + len > n_nodes { continue; }
                    for i in cur..ns {
                        scan_one(i, &mut new_pos, &mut new_loop, &mut new_live);
                        #[cfg(any(test, feature = "test-helpers"))] { scanned += 1; }
                    }
                    copy_reused_indices(&old_pos, os, os + len, ns, &mut new_pos, |_| true);
                    if has_loops {
                        copy_reused_indices(&old_loop, os, os + len, ns, &mut new_loop, |ni| self.motion.has_loop(nodes[ni].id));
                    }
                    copy_reused_indices(&old_live, os, os + len, ns, &mut new_live, |_| true);
                    cur = ns + len;
                }
                for i in cur..n_nodes {
                    scan_one(i, &mut new_pos, &mut new_loop, &mut new_live);
                    #[cfg(any(test, feature = "test-helpers"))] { scanned += 1; }
                }
                mirror.positioned_nodes = new_pos;
                mirror.loop_nodes = new_loop;
                mirror.live_spatial_nodes = new_live;
            } else {
                mirror.positioned_nodes.clear();
                mirror.loop_nodes.clear();
                mirror.live_spatial_nodes.clear();
                for (i, n) in nodes.iter().enumerate() {
                    if !n.is_secure() && n.text_spec().and_then(crate::el::TextSpec::positioned).is_some() {
                        mirror.positioned_nodes.push(i);
                    }
                    if has_loops && self.motion.has_loop(n.id) {
                        mirror.loop_nodes.push(i);
                    }
                    if n.has_live_geometry() {
                        mirror.live_spatial_nodes.push(i);
                    }
                }
                #[cfg(any(test, feature = "test-helpers"))] { scanned = n_nodes; }
            }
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
        if let Some(r) = self.scene.exact_rect(n.id) {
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
                let Some(n) = self.tree.nodes.get(i) else { continue };
                digest = digest.rotate_left(7) ^ self.live_spatial_entry_hash(i, n);
            }
            return digest;
        }
        let mut digest = 0u64;
        for (i, n) in self.tree.nodes.iter().enumerate() {
            if n.has_live_geometry() {
                digest = digest.rotate_left(7) ^ self.live_spatial_entry_hash(i, n);
            }
        }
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
                let Some(n) = self.tree.nodes.get(i) else { continue };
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
        for (i, n) in self.tree.nodes.iter().enumerate() {
            if n.is_secure() {
                continue;
            }
            if let Some(pt) = n.text_spec().and_then(crate::el::TextSpec::positioned) {
                digest = digest.rotate_left(7) ^ self.positioned_entry_hash(i, n, pt.id());
            }
        }
        digest
    }

    #[inline]
    fn node_has_spatial_loop(&self, n: &super::Node) -> bool {
        if n.hidden() {
            return false;
        }
        let Some(track) = self.motion.loop_track(n.id) else {
            return false;
        };
        let reduced = self.reduced_motion;
        let now = self.scene.store().node_time(n.id);
        if track.held_still(now, reduced) || !track.active(now) {
            return false;
        }
        track.offset(now, reduced).is_some()
            || track.scale(now, reduced).is_some()
            || track.motion(now, reduced).is_some()
    }

    /// Whether any active loop drives spatial motion (`Slide`, `Scale`, or translating `Sequence`).
    fn has_spatial_loop(&self, mirror: &A11yMirror) -> bool {
        if self.motion.loops_is_empty() {
            return false;
        }
        if mirror.positioned_nodes_stamp == Some(self.tree_cache_stamp()) {
            mirror.loop_nodes.iter().any(|&i| self.tree.nodes.get(i).is_some_and(|n| self.node_has_spatial_loop(n)))
        } else {
            self.tree.nodes.iter().any(|n| self.node_has_spatial_loop(n))
        }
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
fn copy_reused_indices(
    old: &[usize],
    old_start: usize,
    old_end: usize,
    new_start: usize,
    out: &mut Vec<usize>,
    mut keep: impl FnMut(usize) -> bool,
) {
    if old.is_empty() { return; }
    let mut k = old.partition_point(|&oi| oi < old_start);
    while let Some(&oi) = old.get(k) && oi < old_end {
        let ni = new_start + (oi - old_start);
        if keep(ni) { out.push(ni); }
        k += 1;
    }
}

/// Collects node paths that are live and unpruned except for being hidden by `mask`.
fn collect_modal_masked_paths<'a>(
    core: &'a RuntimeCore,
    mask: &crate::runtime::semantic::hooks::A11yModalMask,
) -> crate::runtime::HashSet<&'a str> {
    let nodes = &core.tree.nodes;
    let n_len = nodes.len();
    let mut status = vec![0u8; n_len];
    let mut chain = Vec::new();
    let mut out = crate::runtime::HashSet::default();
    for i in 0..n_len {
        if i >= mask.included.len() || mask.included[i] || mask.outer_modal[i] {
            continue;
        }
        let mut cur = i;
        chain.clear();
        let resolved = loop {
            if status[cur] != 0 {
                break status[cur];
            }
            let n = &nodes[cur];
            if n.is_moved_stub() || !core.scene.contains(n.id) || core.node_prunes_a11y_subtree(cur, n) {
                status[cur] = 2;
                break 2;
            }
            chain.push(cur);
            match n.parent() {
                Some(p) if p < n_len && p != cur && chain.len() <= n_len => cur = p,
                _ => break 1,
            }
        };
        for &idx in &chain {
            status[idx] = resolved;
        }
        if resolved == 1 {
            let path = nodes[i].path.as_str();
            if !path.is_empty() {
                out.insert(path);
            }
        }
    }
    out
}

#[inline]
fn patch_is_current(mirror: &A11yMirror) -> bool {
    let id = mirror.tree_cache.cur_buf().build_id;
    id != 0 && mirror.patch.synced_build_id() == Some(id)
}