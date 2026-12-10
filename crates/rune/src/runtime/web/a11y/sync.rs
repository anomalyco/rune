//! Web accessibility mirror dirty tracking, scroll digests, schedule events, and patch/snapshot sync.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::hash::{Hash, Hasher};

use serde_json::Value;

use super::{A11yItem, A11yMirror, FrameStamp, RuntimeCore, schedule};

/// While motion runs (a sheet sliding in, a panel opening), how often the mirror follows what's
/// drawn. Its boxes are the drawn ones, so a build at the commit alone keeps a sliding element
/// where it started: off screen for a sheet, under a reader's focus ring.
const MOVING_EVERY: f64 = 0.1;

impl RuntimeCore {
    #[cfg(test)]
    pub(super) fn scroll_digest_for_test(&self) -> u64 { self.scroll_digest() }

    fn scroll_digest(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        // A page hands horizontal scrolling to the DOM, whose container scrolls its own children:
        // its offset changes nothing in the mirror, and hashing it would rewrite the whole page's
        // items on every frame of a horizontal flick.
        let mut entries: Vec<_> = self.scroll.scrolls.iter()
            .map(|(id, s)| (
                id.0,
                s.offset.to_bits(),
                s.drawn.y().to_bits(),
                if self.host.page.is_some() { 0 } else { s.x.offset.to_bits() },
                if self.host.page.is_some() { 0 } else { s.drawn_x.to_bits() },
            ))
            .collect();
        entries.sort_unstable_by_key(|e| e.0);
        entries.hash(&mut h);
        h.finish()
    }

    /// The page's horizontal scroll viewports: `(path, offset, rtl)` in tree order.
    /// The browser's mirror holds the containers, so the DOM keeps an offset Rune scrolls too.
    pub(crate) fn page_scroll_x(&self) -> Vec<(String, f32, bool)> {
        if self.host.page.is_none() { return Vec::new(); }
        self.tree.nodes.iter()
            .filter(|n| n.scroll_axes == crate::el::ScrollAxes::X)
            .filter_map(|n| self.scroll.scrolls.get(&n.id).map(|st| (n.path.to_string(), st.x.offset as f32, n.flow() == crate::el::Flow::Rtl)))
            .collect()
    }

    /// Digest of `positioned_text` drawn sizes and `live_scale` factors so zero-commit zoom
    /// updates invalidate the web mirror without marking scroll motion.
    fn positioned_digest(&self) -> u64 {
        let mut digest = 0u64;
        for (i, n) in self.tree.nodes.iter().enumerate() {
            if n.is_secure() { continue; }
            if let Some(pt) = n.text_spec().and_then(crate::el::TextSpec::positioned) {
                let d = self.paint.drawn.get(i).copied().unwrap_or([0.0; 4]);
                let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (n.id.0, pt.id(), z.to_bits(), d[2].to_bits(), d[3].to_bits()).hash(&mut h);
                digest = digest.rotate_left(7) ^ h.finish();
            }
        }
        digest
    }

    #[inline]
    fn mirror_viewport(&self) -> (u32, u32) {
        (self.viewport.0.to_bits(), if self.host.page.is_some() { 0 } else { self.viewport.1.to_bits() })
    }

    /// Cheap O(1) stamp check: true when the mirror has not been built yet or commits, live text,
    /// viewport, zoom, scroll offsets, or motion moved since the last build.
    pub(crate) fn web_a11y_needs_sync(&self, mirror: &A11yMirror) -> bool {
        if !mirror.built { return true; }
        let vp = self.mirror_viewport();
        let zoom = self.zoom().to_bits();
        let sd = self.scroll_digest();
        let pd = self.positioned_digest();
        let moving = self.animating;
        let follow = moving != mirror.moving || (moving && self.clock - mirror.built_at >= MOVING_EVERY);
        let root_dir = self.web_a11y_root_dir();
        let root_lang = self.web_a11y_root_lang();
        let focused = self.kbd.focus.path().unwrap_or_default();
        mirror.commits != self.commit.commits
            || mirror.live_text_gen != self.frame.live_text_gen
            || mirror.viewport != vp
            || mirror.zoom != zoom
            || mirror.scroll_digest != sd
            || mirror.positioned_digest != pd
            || mirror.root_dir != Some(root_dir)
            || mirror.root_lang != root_lang
            || mirror.focused_path != focused
            || follow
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
        let dirty = self.web_a11y_needs_sync(mirror);
        let cur = FrameStamp {
            commits: self.commit.commits,
            non_virtual_commits: self.commit.non_virtual_commits,
            scroll_digest: self.scroll_digest(),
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
        if !self.web_a11y_needs_sync(mirror) {
            return None;
        }
        let sd = self.scroll_digest();
        let pd = self.positioned_digest();
        mirror.moving = self.animating;
        mirror.built_at = self.clock;
        mirror.commits = self.commit.commits;
        mirror.non_virtual_commits = self.commit.non_virtual_commits;
        mirror.live_text_gen = self.frame.live_text_gen;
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
        let patch = mirror.patch.diff_with_root(&items, root_dir, lang_str.as_deref())?;
        mirror.patch_json = serde_json::to_string(&patch).unwrap_or_else(|_| r#"{"p":1}"#.into());
        Some(&mirror.patch_json)
    }

    /// Returns updated full-snapshot JSON only when layout commits, viewport, zoom or scroll
    /// positions changed.
    pub(crate) fn web_a11y<'a>(&self, mirror: &'a mut A11yMirror) -> Option<&'a str> {
        let vp = self.mirror_viewport();
        let zoom = self.zoom().to_bits();
        let sd = self.scroll_digest();
        let pd = self.positioned_digest();
        // Motion moves drawn boxes without a commit: follow it while it runs, and once more where it stops.
        let moving = self.animating;
        let follow = moving != mirror.moving || (moving && self.clock - mirror.built_at >= MOVING_EVERY);
        let focused = self.kbd.focus.path().unwrap_or_default();
        if mirror.commits == self.commit.commits && mirror.live_text_gen == self.frame.live_text_gen && mirror.viewport == vp && mirror.zoom == zoom && mirror.scroll_digest == sd && mirror.positioned_digest == pd && mirror.focused_path == focused && !follow && !mirror.json.is_empty() {
            return None;
        }
        mirror.moving = moving;
        mirror.built_at = self.clock;
        mirror.commits = self.commit.commits;
        mirror.non_virtual_commits = self.commit.non_virtual_commits;
        mirror.live_text_gen = self.frame.live_text_gen;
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
