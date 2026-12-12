//! Web accessibility mirror dirty tracking, scroll digests, schedule events, and patch/snapshot sync.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use serde_json::Value;

use super::{A11yItem, A11yMirror, FrameStamp, RuntimeCore, schedule};
use crate::runtime::AnimSource;

/// While spatial motion runs (a sheet sliding in, a panel opening, a growth stack expanding), how
/// often the mirror follows what's drawn. Its boxes are the drawn ones, so a build at the commit
/// alone keeps a sliding element where it started: off screen for a sheet, under a reader's focus
/// ring. Purely visual motion (shimmers, spinners, opacity fades, pulsing carets, animated icons,
/// shader clocks, video) never moves any box and triggers zero rebuilds.
const MOVING_EVERY: f64 = 0.1;

#[inline]
fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

impl RuntimeCore {
    #[cfg(test)]
    pub(super) fn scroll_digest_for_test(&self) -> u64 {
        self.scroll_digest()
    }

    /// Zero-allocation, order-independent digest of active scroll viewports.
    fn scroll_digest(&self) -> u64 {
        if self.scroll.scrolls.is_empty() {
            return 0;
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
        mix64(sum ^ xor ^ (self.scroll.scrolls.len() as u64).wrapping_mul(0x517c_c1b7_2722_0a95))
    }

    /// The page's horizontal scroll viewports: `(path, offset, rtl)` in tree order.
    /// The browser's mirror holds the containers, so the DOM keeps an offset Rune scrolls too.
    pub(crate) fn page_scroll_x(&self) -> Vec<(String, f32, bool)> {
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

    #[inline]
    fn positioned_nodes_stamp(&self) -> (u64, u64, usize) {
        (self.commit.commits, self.tree.nodes_gen(), self.tree.nodes.len())
    }

    /// Refreshes `mirror.positioned_nodes` only when the committed node slice changed, keeping
    /// per-rAF `positioned_digest` O(1) whenever no `positioned_text` nodes are mounted.
    fn refresh_positioned_nodes(&self, mirror: &mut A11yMirror) {
        let stamp = self.positioned_nodes_stamp();
        if mirror.positioned_nodes_stamp == Some(stamp) {
            return;
        }
        mirror.positioned_nodes.clear();
        for (i, n) in self.tree.nodes.iter().enumerate() {
            if !n.is_secure() && n.text_spec().and_then(crate::el::TextSpec::positioned).is_some() {
                mirror.positioned_nodes.push(i);
            }
        }
        mirror.positioned_nodes_stamp = Some(stamp);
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
    /// updates invalidate the web mirror without marking scroll motion. Uses the per-commit
    /// cached index list when fresh (O(1) when empty).
    fn positioned_digest_for(&self, mirror: &A11yMirror) -> u64 {
        if mirror.positioned_nodes_stamp == Some(self.positioned_nodes_stamp()) {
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

    /// Whether active motion can move or resize any element's drawn box.
    ///
    /// Purely visual animations (`AnimSource::LOOP` shimmers/spinners, `AnimSource::REVEAL` word
    /// opacity fades, `AnimSource::ICON_ANIM`, `AnimSource::SHADER_CLOCK`, `AnimSource::CARET_PULSE`,
    /// `AnimSource::VIDEO`, and non-spatial tracks like `prop::OPACITY`, `prop::FILL`, `prop::BLUR`,
    /// `prop::ROTATION`, `prop::RADIUS`, `prop::PRESENCE_OPACITY`) never move mirror rects and
    /// return `false` so ambient indicators trigger zero a11y rebuilds.
    pub(crate) fn web_a11y_spatial_moving(&self) -> bool {
        if !self.animating {
            return false;
        }
        let sources = self.motion.anim_sources();
        const ALWAYS_SPATIAL: u16 =
            AnimSource::GROWTH | AnimSource::SCROLL | AnimSource::SCALE_SETTLE | AnimSource::TEXT_FLIGHT;
        if (sources & ALWAYS_SPATIAL) != 0 {
            return true;
        }
        if (sources & AnimSource::LIVE) != 0 && (self.frame.live_size_springs || self.paint.drawn_rect_wrote) {
            return true;
        }
        if (sources & AnimSource::TRACKS) != 0 {
            use rune_motion::prop;
            return self.scene.store().active().any(|(_, prop_id)| {
                prop_id == prop::FRAME.id
                    || prop_id == prop::OFFSET.id
                    || prop_id == prop::SCALE.id
                    || prop_id == prop::SCROLL.id
                    || prop_id == prop::PRESENCE.id
                    || prop_id == prop::TRAVEL.id
            });
        }
        false
    }

    /// O(1) stamp covering every input that can affect `copy_text()`: returns `None` when no text
    /// selection exists at all (guaranteeing `copy_text()` is empty without scanning or allocating),
    /// or `Some((selection_revision, commits, live_text_gen))` while a selection is active.
    #[inline]
    pub(crate) fn web_copy_stamp(&self) -> Option<(u64, u64, u64)> {
        self.edit.selectable.phase.selection()?;
        Some((self.edit.selectable.revision, self.commit.commits, self.frame.live_text_gen))
    }

    #[inline]
    fn mirror_viewport(&self) -> (u32, u32) {
        (self.viewport.0.to_bits(), if self.host.page.is_some() { 0 } else { self.viewport.1.to_bits() })
    }

    fn web_a11y_needs_sync_with(&self, mirror: &A11yMirror, sd: u64, pd: u64, moving: bool) -> bool {
        if !mirror.built {
            return true;
        }
        let vp = self.mirror_viewport();
        let zoom = self.zoom().to_bits();
        let follow = moving != mirror.moving || (moving && self.clock - mirror.built_at >= MOVING_EVERY);
        let root_dir = self.web_a11y_root_dir();
        let root_lang = self.web_a11y_root_lang();
        let focused = self.kbd.focus.path().unwrap_or_default();
        mirror.commits != self.commit.commits
            || mirror.live_text_gen != self.frame.live_text_gen
            || mirror.live_layout_gen != self.frame.live_layout_gen
            || mirror.viewport != vp
            || mirror.zoom != zoom
            || mirror.scroll_digest != sd
            || mirror.positioned_digest != pd
            || mirror.root_dir != Some(root_dir)
            || mirror.root_lang != root_lang
            || mirror.focused_path != focused
            || follow
    }

    /// Cheap stamp check: true when the mirror has not been built yet or commits, live text/layout,
    /// viewport, zoom, scroll offsets, or spatial motion moved since the last build.
    pub(crate) fn web_a11y_needs_sync(&self, mirror: &A11yMirror) -> bool {
        if !mirror.built {
            return true;
        }
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        let moving = self.web_a11y_spatial_moving();
        self.web_a11y_needs_sync_with(mirror, sd, pd, moving)
    }

    /// Whether any scroll viewport has ongoing scroll motion right now.
    pub(crate) fn web_a11y_scroll_active(&self) -> bool {
        self.a11y_scroll_active()
    }

    /// Builds the [`schedule::ScheduleEvent::Frame`] input for the web host and tests alike.
    ///
    /// Reports whether scroll motion is active or scroll / `CommitWhy::VIRTUAL` movement occurred
    /// on *this* frame (compared against the previous frame's stamp), not how stale the unflushed
    /// mirror is.
    pub(crate) fn web_a11y_frame_event(
        &self,
        mirror: &mut A11yMirror,
        now: crate::time::Instant,
        document: bool,
    ) -> schedule::ScheduleEvent {
        self.refresh_positioned_nodes(mirror);
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        let moving = self.web_a11y_spatial_moving();
        let dirty = self.web_a11y_needs_sync_with(mirror, sd, pd, moving);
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
    pub(crate) fn web_a11y_settle_event(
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
    pub(crate) fn web_a11y_idle_event(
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
    pub(crate) fn web_a11y_patch<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str> {
        self.refresh_positioned_nodes(mirror);
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        let moving = self.web_a11y_spatial_moving();
        if !self.web_a11y_needs_sync_with(mirror, sd, pd, moving) {
            return None;
        }
        mirror.moving = moving;
        mirror.built_at = self.clock;
        mirror.commits = self.commit.commits;
        mirror.non_virtual_commits = self.commit.non_virtual_commits;
        mirror.live_text_gen = self.frame.live_text_gen;
        mirror.live_layout_gen = self.frame.live_layout_gen;
        mirror.viewport = self.mirror_viewport();
        mirror.zoom = self.zoom().to_bits();
        mirror.scroll_digest = sd;
        mirror.positioned_digest = pd;
        mirror.last_frame = Some(FrameStamp {
            commits: self.commit.commits,
            non_virtual_commits: self.commit.non_virtual_commits,
            scroll_digest: sd,
        });
        let root_dir = self.web_a11y_root_dir();
        let root_lang = self.web_a11y_root_lang();
        mirror.root_dir = Some(root_dir);
        mirror.root_lang = root_lang;
        self.kbd.focus.path().unwrap_or_default().clone_into(&mut mirror.focused_path);
        mirror.built = true;
        let items = self.web_a11y_items();
        let lang_str = root_lang.map(|l| l.to_string());
        let patch = mirror.patch.diff_owned_with_root(items, root_dir, lang_str.as_deref())?;
        mirror.patch_json = serde_json::to_string(&patch).unwrap_or_else(|_| r#"{"p":1}"#.into());
        Some(&mirror.patch_json)
    }

    /// Returns updated full-snapshot JSON only when layout commits, viewport, zoom, scroll
    /// positions, or spatial motion changed.
    pub(crate) fn web_a11y<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str> {
        self.refresh_positioned_nodes(mirror);
        let vp = self.mirror_viewport();
        let zoom = self.zoom().to_bits();
        let sd = self.scroll_digest();
        let pd = self.positioned_digest_for(mirror);
        // Spatial motion moves drawn boxes without a commit: follow it while it runs, and once more where it stops.
        let moving = self.web_a11y_spatial_moving();
        let follow = moving != mirror.moving || (moving && self.clock - mirror.built_at >= MOVING_EVERY);
        let focused = self.kbd.focus.path().unwrap_or_default();
        if mirror.commits == self.commit.commits
            && mirror.live_text_gen == self.frame.live_text_gen
            && mirror.live_layout_gen == self.frame.live_layout_gen
            && mirror.viewport == vp
            && mirror.zoom == zoom
            && mirror.scroll_digest == sd
            && mirror.positioned_digest == pd
            && mirror.focused_path == focused
            && !follow
            && !mirror.json.is_empty()
        {
            return None;
        }
        mirror.moving = moving;
        mirror.built_at = self.clock;
        mirror.commits = self.commit.commits;
        mirror.non_virtual_commits = self.commit.non_virtual_commits;
        mirror.live_text_gen = self.frame.live_text_gen;
        mirror.live_layout_gen = self.frame.live_layout_gen;
        mirror.viewport = vp;
        mirror.zoom = zoom;
        mirror.scroll_digest = sd;
        mirror.positioned_digest = pd;
        focused.clone_into(&mut mirror.focused_path);
        mirror.built = true;
        let values: Vec<Value> = self.web_a11y_items().iter().map(A11yItem::to_json).collect();
        let next = serde_json::to_string(&values).unwrap_or_else(|_| "[]".into());
        if mirror.json == next {
            return None;
        }
        mirror.json = next;
        Some(&mirror.json)
    }
}