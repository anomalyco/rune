//! Reads of the last presented frame for tools, scripts and point picking: which node a
//! selector names, its drawn rect and opacity, where its text sits, and where a keyed layout
//! read lands.

use super::*;

/// Why [`Runtime::try_click`] could not click the element named `key`.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ClickError {
    /// No live (mounted, non-exiting) element, inline link, or text highlight matched `key`
    /// after settling active animations and rendering a frame.
    NotFound {
        /// Key or key path passed to [`Runtime::try_click`].
        key: String,
    },
    /// The element matched `key`, but its drawn box (`[x, y, width, height]` in view points)
    /// has zero, non-positive, or non-finite size and therefore no clickable area.
    ZeroSize {
        /// Key or key path passed to [`Runtime::try_click`].
        key: String,
        /// Drawn rect `[x, y, width, height]` in view points.
        rect: [f32; 4],
    },
    /// The element matched `key`, but none of its drawn box intersects its ancestors' clips
    /// and the viewport (`visible_within`, `[x, y, width, height]` in view points).
    NotVisible {
        /// Key or key path passed to [`Runtime::try_click`].
        key: String,
        /// Drawn rect `[x, y, width, height]` in view points.
        rect: [f32; 4],
        /// Visible clip rect `[x, y, width, height]` in view points (ancestors' clips
        /// intersected with the viewport).
        visible_within: [f32; 4],
    },
    /// More than one live element matched the selector (for example
    /// [`Runtime::try_click_by_role`]).
    Ambiguous {
        /// Selector description passed to the click lookup.
        selector: String,
        /// Human-readable descriptions of every matching candidate.
        candidates: Vec<String>,
    },
}

impl std::fmt::Display for ClickError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { key } => write!(f, "cannot click {key:?}: no live element with that key"),
            Self::ZeroSize { key, rect } => write!(
                f,
                "cannot click {key:?}: element has zero or non-finite size [{}, {}, {}, {}] (x, y, width, height)",
                rect[0], rect[1], rect[2], rect[3],
            ),
            Self::NotVisible { key, rect, visible_within } => write!(
                f,
                "cannot click {key:?}: element box [{}, {}, {}, {}] (x, y, width, height) is clipped outside visible bounds [{}, {}, {}, {}]",
                rect[0], rect[1], rect[2], rect[3],
                visible_within[0], visible_within[1], visible_within[2], visible_within[3],
            ),
            Self::Ambiguous { selector, candidates } => write!(
                f,
                "cannot click {selector}: matched {} elements: [{}]",
                candidates.len(),
                candidates.join(", "),
            ),
        }
    }
}

impl std::error::Error for ClickError {}

/// `find_shown` rejections, formatted out of line: only a failed lookup pays for them.
#[cold]
#[inline(never)]
fn no_element_err(key: &str) -> String {
    format!("no element with key {key:?}")
}

#[cold]
#[inline(never)]
fn not_shown_err(key: &str, r: [f32; 4], within: [f32; 4]) -> String {
    format!(
        "the element with key {key:?} is not shown: its box [{}, {}, {}, {}] (x, y, width, height) lies outside what is drawn of the window [{}, {}, {}, {}]; scroll it into view first, or aim at a point with \"x\" and \"y\"",
        r[0], r[1], r[2], r[3], within[0], within[1], (within[2] - within[0]).max(0.0), (within[3] - within[1]).max(0.0),
    )
}

impl RuntimeCore {
    /// Index of the first live (non-exiting, mounted) node matching `key` within optional ancestor
    /// `scope`. Matches [`Node::named`] (key, full path, or keyed-ancestor suffix such as
    /// `slider/knob`) and `/`-separated path suffixes.
    #[doc(hidden)] pub fn live_named(&self, scope: Option<&str>, key: &str) -> Option<usize> {
        if key.is_empty() { return None; }
        let has_slash = key.contains('/');
        self.tree.walk_present().find(|&i| {
            self.live_node_matches(i, key, has_slash)
                && self.tree.node(i).parent().is_none_or(|p| in_scope(&self.tree.node(p).path, scope))
        })
    }

    /// Whether live (non-exiting, mounted) node `i` matches `key`: [`Node::named`] (key, full
    /// path, or keyed-ancestor suffix such as `slider/knob`), or a `/`-separated path suffix
    /// when `has_slash` (its caller's `key.contains('/')`).
    #[doc(hidden)] pub fn live_node_matches(&self, i: usize, key: &str, has_slash: bool) -> bool {
        let n = self.tree.node(i);
        let matched = n.named(key)
            || (has_slash && (n.path.strip_suffix(key).is_some_and(|head| head.ends_with('/')) || element_path::keyed_suffix_matches(&n.path, key)));
        matched && !self.subtree_exiting(i) && !self.subtree_unmounted(i)
    }

    /// Centre of the first element whose key is `key`, or whose path ends with `key` when it
    /// contains a `/` (e.g. `slider/knob`), in points. Elements without keys between them don't
    /// count, so `slider/knob` finds a knob inside unkeyed rows inside the slider. Failing that,
    /// the first line box of the link (`El::link`) or highlight (`El::text_highlight`) keyed
    /// `key`. Exiting elements and their children are gone here; [`Runtime::presented`] still
    /// reads them.
    pub fn find(&self, key: &str) -> Option<(f32, f32)> {
        let Some(i) = self.live_named(None, key) else { return self.find_link(key).or_else(|| self.find_highlight(key)) };
        let r = self.offset_xywh_for_presented(i, self.paint.drawn.get(i).copied()?);
        Some((r[0] + r[2] * 0.5, r[1] + r[3] * 0.5))
    }
    /// Where a script event aimed at `key` lands, in points: the centre of the part of the element
    /// that is shown, its drawn box inside its ancestors' clips and the window. An element taller
    /// than its scroll viewport, or partly scrolled out, is hit where it can be seen and not at a
    /// centre that lies outside the window. `Err` names the key, its box and what is shown of the
    /// window when no part of the element is shown: an event sent there reaches nothing, and the
    /// script would end as if it had acted. A link or highlight keyed `key`, and an element in a
    /// rotated subtree, keep [`Runtime::find`]'s point.
    #[doc(hidden)] pub fn find_shown(&self, key: &str) -> Result<(f32, f32), String> {
        let Some(i) = self.live_named(None, key) else {
            return self.find_link(key).or_else(|| self.find_highlight(key)).ok_or_else(|| no_element_err(key));
        };
        match self.node_shown_point(i) {
            None => Err(no_element_err(key)),
            Some(Ok(pt)) => Ok(pt),
            Some(Err((r, within))) => Err(not_shown_err(key, r, within)),
        }
    }

    /// Visible centre of node `i` in view points, `None` when it has no drawn box yet, or
    /// `Some(Err((rect, within)))` when clipped completely outside its ancestors and viewport.
    #[doc(hidden)] pub fn node_shown_point(&self, i: usize) -> Option<Result<(f32, f32), ([f32; 4], [f32; 4])>> {
        let r = self.offset_xywh_for_presented(i, self.paint.drawn.get(i).copied()?);
        if self.paint.inh_scratch.get(i).is_some_and(|h| self.paint.inh_mod_of(h).turn != 0) {
            return Some(Ok((r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)));
        }
        let edges = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
        let clip = self.presented_clip_for(i, self.tree.node(i).parent().and_then(|p| self.paint.inh_scratch.get(p)).map_or(NO_CLIP, |h| self.paint.inh_clip_of(h)).map(|v| v / self.env.scale), false);
        let window = [0.0, 0.0, self.viewport.0, self.viewport.1];
        let shown = intersect(intersect(edges, clip), window);
        // An element with no width or height of its own (an anchor) is shown when its line is.
        let across = shown[2] > shown[0] || (r[2] == 0.0 && shown[2] >= shown[0]);
        let down = shown[3] > shown[1] || (r[3] == 0.0 && shown[3] >= shown[1]);
        if across && down {
            return Some(Ok(((shown[0] + shown[2]) * 0.5, (shown[1] + shown[3]) * 0.5)));
        }
        Some(Err((r, intersect(clip, window))))
    }

    /// Visible click point in view points for [`Runtime::try_click`]: the centre of the part of
    /// `key` (element, inline link, or text highlight) inside its ancestors' clips and the viewport.
    /// Rejects missing/exiting targets, zero or non-finite boxes, and targets clipped completely
    /// outside visible bounds.
    #[doc(hidden)] pub fn find_click_point(&self, key: &str) -> Result<(f32, f32), ClickError> {
        if key.is_empty() {
            return Err(ClickError::NotFound { key: String::new() });
        }
        if let Some(i) = self.live_named(None, key) {
            let Some(r) = self.paint.drawn.get(i).copied().map(|d| self.offset_xywh_for_presented(i, d)) else {
                return Err(ClickError::NotFound { key: key.to_owned() });
            };
            return self.click_point_in_node(key, i, r);
        }
        let inline = self.tree.walk_present()
            .filter(|&i| !self.subtree_exiting(i) && !self.subtree_unmounted(i))
            .find_map(|i| {
                let k = self.tree.node(i).text()?.cold.links.iter().position(|l| l.id == key)?;
                let (_, b) = self.link_boxes_for(i, k, self.drawn_box(i)).into_iter().next()?;
                Some((i, b))
            })
            .or_else(|| self.find_highlight_box(key).filter(|&(i, _)| !self.subtree_unmounted(i)));
        if let Some((i, b)) = inline {
            return self.click_point_in_node(key, i, [b[0], b[1], b[2] - b[0], b[3] - b[1]]);
        }
        Err(ClickError::NotFound { key: key.to_owned() })
    }

    #[doc(hidden)] pub fn click_point_in_node(&self, key: &str, i: usize, r: [f32; 4]) -> Result<(f32, f32), ClickError> {
        if !r.iter().all(|v| v.is_finite()) || r[2] <= 0.0 || r[3] <= 0.0 {
            return Err(ClickError::ZeroSize { key: key.to_owned(), rect: r });
        }
        let edges = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
        let clip = self.presented_clip_for(i, self.screen_clip_of_parent(self.tree.node(i).parent()).map(|v| v / self.env.scale), false);
        let window = [0.0, 0.0, self.viewport.0, self.viewport.1];
        let within = intersect(clip, window);
        let shown = intersect(edges, within);
        if shown[2] > shown[0] && shown[3] > shown[1] {
            if self.paint.inh_scratch.get(i).is_some_and(|h| self.paint.inh_mod_of(h).turn != 0) {
                return Ok((r[0] + r[2] * 0.5, r[1] + r[3] * 0.5));
            }
            let cx = (shown[0] + shown[2]) * 0.5;
            let cy = (shown[1] + shown[3]) * 0.5;
            return Ok((
                if cx < shown[2] { cx } else { shown[0] },
                if cy < shown[3] { cy } else { shown[1] },
            ));
        }
        Err(ClickError::NotVisible {
            key: key.to_owned(),
            rect: r,
            visible_within: [
                within[0],
                within[1],
                (within[2] - within[0]).max(0.0),
                (within[3] - within[1]).max(0.0),
            ],
        })
    }

    /// Index of the first node matching `selector` (key or key path) that is still presented in
    /// `self.scene` (exiting or not; unmounted nodes awaiting `prune_exited` are skipped so
    /// [`Self::presented`] and [`Self::presented_pose`] agree with [`Self::elements`] and paint).
    #[doc(hidden)] pub fn presented_index(&self, selector: &str) -> Option<usize> {
        self.tree.walk_present().chain(self.tree.exiting_slots()).find(|&i| {
            let n = self.tree.node(i);
            n.named(selector)
                && self.scene_presented_at(i, n.id).is_some()
                && !self.subtree_unmounted(i)
        })
    }

    /// Drawn rect `[x, y, w, h]` in points and effective opacity (ancestors included) of the
    /// element keyed `key` (or key path such as `card-2/title`), exiting or not, as of the last
    /// frame.
    pub fn presented(&self, key: &str) -> Option<([f32; 4], f32)> {
        let i = self.presented_index(key)?;
        Some((self.offset_xywh_for_presented(i, *self.paint.drawn.get(i)?), self.paint.inh_scratch.get(i)?.opacity))
    }

    /// Authored key of the non-exiting presented focused element, or the focused inline link's
    /// id, matching `self.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)`
    /// without building the inspection list.
    pub fn presented_focus_key(&self) -> Option<&str> {
        let path = self.kbd.focus.path()?;
        let i = self.tree.find_path(path, |i| !self.subtree_exiting(i) && self.scene_presented_at(i, self.tree.node(i).id).is_some())?;
        let n = self.tree.node(i);
        if let Some(spec) = n.text().filter(|t| !t.cold.links.is_empty()) {
            if let Some(k) = self.edit.link_focus()
                && let Some(link) = spec.cold.links.get(k)
                && !self.link_boxes_for(i, k, self.drawn_box(i)).is_empty()
            {
                return Some(link.id.as_str());
            }
            n.input.as_ref()?;
        }
        n.key.as_deref()
    }

    /// UTF-8 byte offset in the text or text field named `key` (a key or key path, as
    /// [`Runtime::find`] resolves it) under window point (`x`, `y`) in points, as of the last
    /// presented frame, following `El::scale`, `El::rotate`, scrolling and single-line field
    /// horizontal scroll. Returns `None` when `key` is missing, exiting, not a text or text
    /// field, or secure, or when `x` or `y` is not finite. Running handlers can use
    /// [`Tx::text_offset_at`](crate::Tx::text_offset_at) without holding a `Runtime`.
    pub fn text_offset_at(&self, key: &str, x: f32, y: f32) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() { return None; }
        let i = self.live_named(None, key)?;
        let n = self.tree.node(i);
        if n.is_secure() { return None; }
        if let Some(inp) = n.input.as_deref() {
            return self.input_hit_at(i, &inp.edit, x, y, inp.single_line).map(|h| h.caret);
        }
        self.text_index_at(i, x, y)
    }

    /// The trailing visual caret rect `[x, y, w, h]` in window points of the last grapheme that
    /// has started to appear inside the mounted, non-exiting, non-secure text element or
    /// container subtree named `key` (key or key path).
    ///
    /// `x` sits at the trailing edge of that grapheme (following soft wraps, styled runs,
    /// combining marks, joined emoji, RTL/BiDi runs, and paragraph boundaries), `y` and `h` span
    /// its visual line, and `w` is the caret width (`CaretStyle::DEFAULT_WIDTH`, or the text's
    /// `El::caret_style` width). Advances frame-by-frame while streaming reveal plays (even when
    /// no new text chunk arrives) and settles at the end of the text once reveal completes or
    /// under reduced motion. Returns `None` when `key` is missing, exiting, unmounted, secure, or
    /// contains no laid-out text.
    pub fn reveal_caret(&self, key: &str) -> Option<[f32; 4]> {
        let i = self.live_named(None, key)?;
        self.reveal_caret_of_node(i)
    }

    /// Trailing visual caret rect `[x, y, w, h]` of the last visible revealed grapheme in the
    /// subtree rooted at `root`.
    #[doc(hidden)] pub fn reveal_caret_of_node(&self, root: usize) -> Option<[f32; 4]> {
        if self.subtree_exiting(root) || self.subtree_unmounted(root) {
            return None;
        }
        if std::iter::successors(Some(root), |&p| self.tree.node(p).parent())
            .any(|k| self.tree.node(k).is_secure())
        {
            return None;
        }
        let root_present = self.tree.is_present(root);
        let mut any_reveal = false;
        let mut first_reveal: Option<(usize, usize)> = None;
        let mut last_visible_reveal: Option<(usize, usize)> = None;
        let mut first_any: Option<(usize, usize)> = None;
        let mut last_visible_any: Option<(usize, usize)> = None;

        let mut cur = self.tree.walk_preorder_skip(root);
        while let Some(j) = cur.next() {
            let n = self.tree.node(j);
            if j != root && ((root_present && self.tree.is_exiting(j)) || self.subtree_exiting(j) || n.is_secure()) {
                cur.skip_subtree(j);
                continue;
            }
            if let Some(spec) = n.text()
                && (n.text_layout().is_some() || spec.positioned().is_some())
            {
                let content = spec.display_str(n.input.as_deref());
                let (byte, has_visible) = if spec.cold.advance_in.is_none()
                    && let Some(fade) = self.motion.reveal_fade(n.id)
                {
                    let now = self.scene.store().node_time(n.id);
                    match fade.visible_cutoff(now) {
                        Some(cutoff) => {
                            let clamped = content.floor_char_boundary(cutoff.min(content.len()));
                            let trimmed = content[..clamped].trim_end().len();
                            (trimmed, trimmed > 0)
                        }
                        None => (content.len(), !content.trim_end().is_empty()),
                    }
                } else {
                    (content.len(), !content.trim_end().is_empty())
                };
                if first_any.is_none() {
                    first_any = Some((j, byte));
                }
                if has_visible {
                    last_visible_any = Some((j, byte));
                }
                if spec.reveal >= 0.0 {
                    any_reveal = true;
                    if first_reveal.is_none() {
                        first_reveal = Some((j, byte));
                    }
                    if has_visible {
                        last_visible_reveal = Some((j, byte));
                    }
                }
            }
        }
        let (target, byte) = if any_reveal {
            last_visible_reveal.or(first_reveal)?
        } else {
            last_visible_any.or(first_any)?
        };
        let affinity = if byte > 0 {
            crate::text::Affinity::Upstream
        } else {
            crate::text::Affinity::Downstream
        };
        self.reveal_caret_for_text_node(target, byte, affinity)
    }

    fn reveal_caret_for_text_node(
        &self,
        i: usize,
        byte: usize,
        affinity: crate::text::Affinity,
    ) -> Option<[f32; 4]> {
        let n = self.tree.node(i);
        let spec = n.text()?;
        let valid_drawn = self.tree.built
            && self.paint.drawn.get(i).is_some_and(|d| d[2] > 0.0 || d[3] > 0.0);
        let rect = self.drawn_box(i);
        let z = if valid_drawn {
            self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4)
        } else {
            1.0
        };
        let width_pt = spec
            .cold
            .caret_style
            .map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
        let ins = self.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let tf = crate::runtime::selection::positioned::PositionedTransform::from_window_box(
                ins, pt, rect, z,
            );
            let c = pt.caret(byte.min(pt.len()))?;
            return Some([
                tf.ox + c[0] * tf.sx,
                tf.oy + c[1] * tf.sy,
                width_pt,
                (c[3] * tf.sy).max(1.0),
            ]);
        }
        let laid = n.text_layout()?;
        let flow = laid.view();
        let s = self.env.scale;
        let [mut ox, oy] = links::origin(ins, spec, flow, rect, s, z);
        if let Some(inp) = n.input.as_deref()
            && inp.single_line
        {
            ox -= self.edit.single_line_scroll(&n.path) * z;
        }
        let content = spec.display_str(n.input.as_deref());
        let clamped = content.floor_char_boundary(byte.min(content.len()));
        let drawn_byte = n.elided.map_or(clamped, |e| e.range(clamped, clamped).0);
        let bb = flow.caret(drawn_byte, affinity, 0.0);
        let h = if bb.y1 > bb.y0 {
            ((bb.y1 - bb.y0) / s) * z
        } else {
            spec.style.line_px() * z
        };
        Some([
            ox + (bb.x0 / s) * z,
            oy + (bb.y0 / s) * z,
            width_pt,
            h,
        ])
    }

    /// Drains queued pick reads and prepares the tree's `KeyIndex` when a batch holds more than
    /// [`crate::runtime::key_index::SCAN_READS`] non-empty `Tx::read_layout` queries.
    pub(super) fn take_pick_reads(&mut self, tx: &mut Tx) -> Vec<crate::el::PickRead> {
        let reads = tx.take_cold(|cold| &mut cold.pick_reads);
        if reads.len() > crate::runtime::key_index::SCAN_READS && !self.tree.is_empty() {
            let layout_reads = reads
                .iter()
                .filter(|r| matches!(r, crate::el::PickRead::Layout { key, .. } if !key.is_empty()))
                .count();
            if layout_reads > crate::runtime::key_index::SCAN_READS {
                self.tree.prepare_key_index(self.commit.commit_gen(), layout_reads);
            }
        }
        reads
    }

    /// The current tree's laid-out rect of `key` (a key or key path) in window points, after its
    /// viewports' scrolling, for [`Tx::read_layout`](crate::Tx::read_layout). It notes no layout
    /// read, so nothing re-runs when the rect moves.
    #[doc(hidden)] pub fn window_layout_now(&self, key: &str) -> Option<[f32; 4]> {
        if key.is_empty() { return None; }
        self.layout_of_tree(self.key_index(), &crate::runtime::layout_read::window_key(key))
    }

    fn live_virtual_with_scroll_offset(&self, key: &str) -> Option<(&crate::el::virtual_list::VirtualList, f64)> {
        if self.commit.virtuals.is_empty() { return None; }
        let i = self.live_named(None, key)?;
        let n = self.tree.node(i);
        if !n.virtual_list() { return None; }
        let v = self.commit.virtuals.get(n.path.as_str())?;
        let scroll_offset = self.tree.id_of_path(&v.scroll_path)
            .and_then(|id| self.scroll.scrolls.get(&id))
            .map_or(0.0, |s| if v.horizontal { s.x.offset } else { s.offset });
        Some((v, scroll_offset))
    }

    /// Current scroll anchor `(raw_row_key, viewport_relative_offset)` of the live virtual list
    /// named `key` (bare key or scoped key path), for [`Tx::read_anchor`](crate::Tx::read_anchor).
    #[doc(hidden)] pub fn virtual_anchor(&self, key: &str) -> Option<(String, f32)> {
        let (v, scroll_offset) = self.live_virtual_with_scroll_offset(key)?;
        v.scroll_anchor(scroll_offset)
    }

    /// Up to `limit` visible wide scroll anchors of the live virtual list named `key` (bare key
    /// or scoped key path), ordered from the leading edge forward, for
    /// [`Tx::read_anchors`](crate::Tx::read_anchors).
    #[doc(hidden)] pub fn virtual_anchors(&self, key: &str, limit: usize) -> Vec<crate::ScrollAnchor> {
        if limit == 0 { return Vec::new(); }
        let Some((v, scroll_offset)) = self.live_virtual_with_scroll_offset(key) else {
            return Vec::new();
        };
        v.scroll_anchors_wide(scroll_offset, limit)
    }
}
