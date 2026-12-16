//! A long paste's paragraphs that wait to be shaped (`text::Lazy`): shaped a few a frame, those
//! the field shows first, and all of those near what an input needs before it reads them.
use super::*;

/// How long a frame shapes waiting paragraphs.
const BUDGET: std::time::Duration = std::time::Duration::from_micros(1_500);
/// Displayed byte threshold enabling automatic viewport-bounded fill and eviction on clipped inputs.
const AUTO_VIEWPORT_FILL_MIN_BYTES: usize = 64 * 1024;
/// Extra viewport heights retained around the painted clip during continuous background eviction.
const EVICT_VIEWPORTS: f32 = 4.0;

/// Which waiting text nodes [`RuntimeCore::fill_text_within`] may shape.
#[derive(Clone, Copy)]
enum TextFillScope {
    /// Every waiting node in `paint.text_rows` plus waiting `input` nodes.
    All,
    /// Waiting nodes inside up to two target subtrees (for example a pointer action's target path,
    /// a text drag's source/target paths, or the focused node for caret/edit actions).
    Subtrees([Option<usize>; 2]),
}

impl TextFillScope {
    #[inline]
    fn contains(self, tree: &types::TreeState, i: usize) -> bool {
        match self {
            Self::All => true,
            Self::Subtrees(roots) => roots
                .into_iter()
                .flatten()
                .any(|root| tree.is_descendant(i, root)),
        }
    }
}

#[inline]
fn effective_reach(is_input: bool, viewport_bounded: bool, rows: (f32, f32), reach: Option<f32>) -> f32 {
    if is_input && reach.is_none() && !viewport_bounded {
        f32::INFINITY
    } else {
        (rows.1 - rows.0).max(0.0) * reach.unwrap_or(1.0) + 1.0
    }
}

/// Whether `p` has any unshaped paragraph overlapping the inclusive vertical band `[top, bottom]`.
#[inline]
fn has_waiting_in_rows(p: &crate::text::ParagraphLayout, top: f32, bottom: f32) -> bool {
    p.has_waiting_in_rows(top, bottom)
}

#[inline]
fn has_waiting_in_reach(
    p: &crate::text::ParagraphLayout,
    rows: (f32, f32),
    eff_reach: f32,
) -> bool {
    if !p.waiting() {
        return false;
    }
    if eff_reach.is_infinite() {
        return true;
    }
    has_waiting_in_rows(p, rows.0 - eff_reach, rows.1 + eff_reach)
}

/// Visible vertical row range (in unscaled layout device pixels) drawn by `paint_content` and `fill_visible_by_line`.
pub(crate) fn visible_text_rows(
    spec: &crate::el::TextSpec,
    rest_y: f32,
    shown: [f32; 2],
    tk: f32,
    raster: f32,
    s: f32,
) -> std::ops::Range<f32> {
    let em = spec
        .spans
        .iter()
        .filter_map(|sp| sp.size)
        .fold(spec.style.size.max(spec.style.line_px()), f32::max);
    let pad = 2.0 * em * s + 2.0 / raster.max(1e-4);
    if tk > 1e-4 {
        (shown[0] - rest_y) / tk - pad..(shown[1] - rest_y) / tk + pad
    } else {
        f32::NEG_INFINITY..f32::INFINITY
    }
}

impl types::TreeState {
    /// Whether any painted text still has unshaped paragraphs needing a background fill frame:
    /// every waiting paragraph for an input field, or those within a viewport's height of the
    /// painted clip for a read-only `by_line` block (whose off-screen lines stay compact runs).
    pub(super) fn text_fill_due(&self, text_rows: &HashMap<NodeId, (f32, f32)>) -> bool {
        text_rows.iter().any(|(&id, &rows)| {
            let Some(n) = self.node_by_id(id) else { return false };
            let Some(crate::text::TextLayout::Paragraphs(p)) = n.text_layout() else { return false };
            let vp = is_viewport_bounded_input(n, rows);
            has_waiting_in_reach(p, rows, effective_reach(n.input.is_some(), vp, rows, None))
                || (vp && node_evict_due(n, p, rows, EVICT_VIEWPORTS))
        })
    }
}

impl RuntimeCore {
    /// Shapes waiting paragraphs of each field for up to [`BUDGET`], prioritizing visible and
    /// focused fields and rotating across waiting candidates so no field starves. True while some
    /// still wait, so another frame comes.
    pub(super) fn fill_text(&mut self) -> bool {
        self.fill_text_within(BUDGET, None, TextFillScope::All)
    }

    /// Before an untargeted text-offset query: shapes every waiting paragraph within a window's
    /// height of the drawn rows.
    pub(super) fn fill_text_near(&mut self) {
        self.fill_text_within(std::time::Duration::MAX, Some(1.0), TextFillScope::All);
    }

    /// Before a targeted layout read (such as a post-dismiss secondary repost or text drag-drop
    /// caret lookup): shapes waiting paragraphs within a window's height of the drawn rows only
    /// inside `target`'s subtree.
    pub(in crate::runtime) fn fill_text_near_node(&mut self, target: usize) {
        if self.paint.text_rows.is_empty()
            && self
                .tree
                .fresh_input_indices()
                .is_some_and(|ix| ix.inputs.is_empty())
        {
            return;
        }
        self.fill_text_within(
            std::time::Duration::MAX,
            Some(1.0),
            TextFillScope::Subtrees([Some(target), None]),
        );
    }

    /// Before an input action that reads text layout (a caret key, a press, a drag, focus, field
    /// menu, or touch handle drag): shapes waiting paragraphs within a window's height of the
    /// drawn rows only for `action`'s target subtree or focused node, leaving unrelated off-target
    /// `by_line` blocks to background [`BUDGET`] [`Self::fill_text`].
    pub(super) fn fill_text_near_for(&mut self, action: &Action) {
        let Some(scope) = self.text_fill_scope_for(action) else {
            return;
        };
        self.fill_text_within(std::time::Duration::MAX, Some(1.0), scope);
    }

    fn text_fill_scope_for(&self, action: &Action) -> Option<TextFillScope> {
        match action {
            Action::Key { .. }
            | Action::KeyboardEdit { .. }
            | Action::Physical(..)
            | Action::EditCommands(_)
            | Action::HandleDrag(..) => {
                let fi = self.kbd.focused_index(&self.tree)?;
                Some(TextFillScope::Subtrees([Some(fi), None]))
            }
            Action::Focus(path, ..)
            | Action::FieldMenu(path, ..)
            | Action::Press(path, ..)
            | Action::DoublePress(path, ..)
            | Action::MiddlePress(path, ..)
            | Action::ModifiedPress(path, ..)
            | Action::SecondaryPress(path, ..)
            | Action::LongPress(path, ..)
            | Action::LongPressDrag(path, ..)
            | Action::Drag(path, ..)
            | Action::DragStart(path) => {
                let target = self.tree.index_of_path(path)?;
                Some(TextFillScope::Subtrees([Some(target), None]))
            }
            Action::TextDrag(drop) => {
                let src = self.tree.index_of_path(&drop.source_path);
                let dst = self.tree.index_of_path(&drop.target_path);
                (src.is_some() || dst.is_some()).then_some(TextFillScope::Subtrees([src, dst]))
            }
            _ => None,
        }
    }

    #[inline]
    pub(super) fn text_fill_due(&self) -> bool {
        self.tree.text_fill_due(&self.paint.text_rows)
    }

    /// Steps incremental retirement of evicted or superseded large paragraph layouts within the
    /// active (`500 µs`) or quiet-skip (`1,000 µs`) frame budget. Returns `true` while retired
    /// batches remain queued.
    #[inline]
    pub(super) fn step_retired_text(&mut self, quiet_skip: bool) -> bool {
        if !self.text.has_retired_paragraphs() {
            return false;
        }
        let _text_stage =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Text);
        let budget = if quiet_skip {
            std::time::Duration::from_micros(1_000)
        } else {
            std::time::Duration::from_micros(500)
        };
        self.text.step_retired_paragraphs(budget)
    }

    /// Before painting a `by_line` block or finite-clipped multiline input: shapes any waiting
    /// lines inside its visible clip with no time budget, so a jump, scrollbar drag, `End` or
    /// restored session never paints interior lines blank for a frame; `fill_text` keeps its
    /// budget for the margin and off-screen paragraphs.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_visible_by_line(
        &mut self,
        i: usize,
        r: [f32; 4],
        exact_off: [f32; 2],
        sc: f32,
        cover: Option<(f32, [f32; 2])>,
        scale_motion: ScaleMotion,
        rest: f32,
        moving_to_one: bool,
        gliding: bool,
        shown: [f32; 2],
    ) {
        let n = &self.tree.nodes[i];
        if n.text().is_none()
            || !matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting())
        {
            return;
        }
        self.fill_visible_by_line_cold(i, r, exact_off, sc, cover, scale_motion, rest, moving_to_one, gliding, shown);
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn fill_visible_by_line_cold(
        &mut self,
        i: usize,
        r: [f32; 4],
        exact_off: [f32; 2],
        sc: f32,
        cover: Option<(f32, [f32; 2])>,
        scale_motion: ScaleMotion,
        rest: f32,
        moving_to_one: bool,
        gliding: bool,
        shown: [f32; 2],
    ) {
        let n = &self.tree.nodes[i];
        let is_input = n.input.is_some();
        let node_id = n.id;
        let (Some(spec), Some(crate::text::TextLayout::Paragraphs(p))) =
            (n.text(), n.text_layout())
        else {
            return;
        };
        if !p.waiting() {
            return;
        }
        let s = self.env.scale;
        let mut sh = shown;
        if is_input {
            if let Some(cap) = self
                .paint
                .present
                .as_deref()
                .and_then(|pr| pr.open_capture.as_ref())
                .filter(|c| c.children_active)
            {
                sh = [
                    sh[0].max(cap.outer_clip_px[1]),
                    sh[1].min(cap.outer_clip_px[3]),
                ];
                if cap.spec.scroll.is_some() {
                    sh = [
                        sh[0].max((cap.base_bounds.y * s).floor()),
                        sh[1].min((cap.base_bounds.bottom() * s).ceil()),
                    ];
                }
            }
            if !(sh[0].is_finite()
                && sh[1].is_finite()
                && sh[1] > sh[0]
                && sh[0] > NO_CLIP[1] * 0.5
                && sh[1] < NO_CLIP[3] * 0.5)
            {
                return;
            }
        }
        let tk = if cover.is_some() { 1.0 } else { sc };
        let zk = match cover {
            Some((k, _)) => k,
            None => sc,
        };
        let ratio = self.paint.fast.isolated_scale_ratio.unwrap_or(1.0).max(1e-4);
        let raster = if cover.is_some() {
            1.0
        } else {
            scale_motion.raster(sc / ratio, rest / ratio) * ratio
        };
        let still = scale_motion == ScaleMotion::Still;
        let exact_dy =
            if cover.is_none() && !is_input && ((sc - 1.0).abs() <= 1e-5 || moving_to_one) {
                exact_off[1]
            } else {
                0.0
            };
        let (zr1, zr3) = match cover {
            Some((k, c)) => (
                r[1] + c[1] * s,
                r[1] + (c[1] + n.local.h * k) * s,
            ),
            None => (r[1] + exact_dy, r[3] + exact_dy),
        };
        let ins = self.tree.tables.node_inset(n);
        let (y0, y1) = (zr1 + ins[1] * zk * s, zr3 - ins[3] * zk * s);
        let y_top = text_y(
            spec,
            y0,
            y1,
            text_height(spec, TextFlow::Paragraphs(p), s) * tk,
        );
        let rest_y = y_top
            - if gliding && cover.is_none() && still {
                r[1] - r[1].round()
            } else {
                0.0
            };
        let rows = visible_text_rows(spec, rest_y, sh, tk, raster, s);
        let rows = (rows.start, rows.end);
        if !(rows.0.is_finite() && rows.1.is_finite() && rows.1 >= rows.0)
            || !has_waiting_in_rows(p, rows.0, rows.1)
        {
            return;
        }
        let unwrapped = !spec.wrap;
        let old_full_width = TextFlow::Paragraphs(p).full_width();
        let Some(crate::text::TextLayout::Paragraphs(mut p)) =
            self.tree.nodes[i].take_text_layout()
        else {
            return;
        };
        // Enter `FrameStage::Text` directly instead of `frame::profile::Scope(Phase::Text)` so
        // nested `rune-text` shaping scopes unwind cleanly in `AttemptReducer` without
        // double-accumulating `Phase::Text` wall time in `frame/profile.rs`.
        let _text_stage =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Text);
        let filled =
            self.text
                .fill_paragraphs_in_place(&mut p, std::time::Duration::MAX, rows, 0.0);
        let still_waiting = p.waiting();
        let width_moved = unwrapped
            && (TextFlow::Paragraphs(&p).full_width() - old_full_width).abs() > 0.5;
        self.tree.nodes[i].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
        if let Some(moved) = filled {
            self.tree.nodes[i].set_text_epoch(self.text.text_epoch());
            self.tree.text_fill_gen = self.tree.text_fill_gen.wrapping_add(1);
            if !still_waiting && !is_viewport_bounded_input(&self.tree.nodes[i], rows) {
                self.paint.text_rows.remove(&node_id);
            }
            if moved || width_moved {
                self.commit.dirty = true;
            }
        }
    }

    fn fill_text_within(
        &mut self,
        budget: std::time::Duration,
        reach: Option<f32>,
        scope: TextFillScope,
    ) -> bool {
        // Candidate entry: `(node_idx, rows, eff_reach, priority_tier)`.
        // Tier 0: visible painted nodes (`paint.text_rows`) and the focused node.
        // Tier 1: unpainted off-screen waiting `input` nodes.
        // Before frame 0's first paint (`paint.drawn.is_empty()`), bound unpainted `input` nodes
        // to the visible viewport band with a finite reach so visible rows shape on frame 0 while
        // off-screen lines stay deferred until frame 1+.
        let pre_first_paint = self.paint.drawn.is_empty();
        let scale = if self.env.scale.is_finite() && self.env.scale > 0.0 {
            self.env.scale
        } else {
            1.0
        };
        let pre_paint_rows = (0.0, self.viewport.1.max(0.0) * scale);
        let bounded = budget != std::time::Duration::MAX;
        let run_evict = bounded && !pre_first_paint && reach.is_none();
        let focused = self.kbd.focused_index(&self.tree);
        let mut candidates: Vec<(usize, (f32, f32), f32, u8)> = Vec::new();
        let mut evict_candidates: Vec<(usize, (f32, f32))> = Vec::new();
        let mut needs_prune = false;

        for (&id, &rows) in &self.paint.text_rows {
            let Some(i) = self.tree.index_of_id(id) else {
                needs_prune = true;
                continue;
            };
            let n = &self.tree.nodes[i];
            let Some(crate::text::TextLayout::Paragraphs(p)) = n.text_layout() else {
                needs_prune = true;
                continue;
            };
            let vp = is_viewport_bounded_input(n, rows);
            let in_scope = scope.contains(&self.tree, i);
            if run_evict && vp && in_scope && node_evict_due(n, p, rows, EVICT_VIEWPORTS) {
                evict_candidates.push((i, rows));
            }
            if !p.waiting() {
                if !vp {
                    needs_prune = true;
                }
                continue;
            }
            if !in_scope {
                continue;
            }
            let eff_reach = effective_reach(n.input.is_some(), vp, rows, reach);
            if has_waiting_in_reach(p, rows, eff_reach) {
                candidates.push((i, rows, eff_reach, 0));
            }
        }

        let unpainted_rows = if pre_first_paint { pre_paint_rows } else { (0.0, 0.0) };
        let unpainted_reach = if pre_first_paint {
            reach.map_or(0.0, |r| (unpainted_rows.1 - unpainted_rows.0).max(0.0) * r + 1.0)
        } else {
            effective_reach(true, false, unpainted_rows, reach)
        };
        if let Some(ix) = self.tree.fresh_input_indices() {
            for &i in &ix.inputs {
                let n = &self.tree.nodes[i];
                if self.paint.text_rows.contains_key(&n.id)
                    || !scope.contains(&self.tree, i)
                    || (!pre_first_paint && is_viewport_bounded_policy(n))
                {
                    continue;
                }
                let Some(crate::text::TextLayout::Paragraphs(p)) = n.text_layout() else {
                    continue;
                };
                if has_waiting_in_reach(p, unpainted_rows, unpainted_reach) {
                    let tier = u8::from(Some(i) != focused);
                    candidates.push((i, unpainted_rows, unpainted_reach, tier));
                }
            }
        } else {
            for (i, n) in self.tree.nodes.iter().enumerate() {
                if n.input.is_none()
                    || self.paint.text_rows.contains_key(&n.id)
                    || !scope.contains(&self.tree, i)
                    || (!pre_first_paint && is_viewport_bounded_policy(n))
                {
                    continue;
                }
                let Some(crate::text::TextLayout::Paragraphs(p)) = n.text_layout() else {
                    continue;
                };
                if has_waiting_in_reach(p, unpainted_rows, unpainted_reach) {
                    let tier = u8::from(Some(i) != focused);
                    candidates.push((i, unpainted_rows, unpainted_reach, tier));
                }
            }
        }

        if candidates.is_empty() && evict_candidates.is_empty() {
            if bounded {
                self.paint.text_fill_cursor = 0;
            }
            if needs_prune && !self.paint.text_rows.is_empty() {
                self.prune_text_rows();
            }
            return false;
        }

        if candidates.len() > 1 {
            rune_core::sort::small_sort_unstable_by(
                &mut candidates,
                |&(ia, _, _, ta), &(ib, _, _, tb)| {
                    (ta, Some(ia) != focused, ia) < (tb, Some(ib) != focused, ib)
                },
            );
            if bounded {
                let cursor = self.paint.text_fill_cursor;
                let split = candidates.partition_point(|&(_, _, _, tier)| tier == 0);
                let (front, back) = candidates.split_at_mut(split);
                if front.len() > 1 {
                    let shift = cursor % front.len();
                    front.rotate_left(shift);
                }
                if back.len() > 1 {
                    let shift = cursor % back.len();
                    back.rotate_left(shift);
                }
            }
        }

        let _text_stage =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Text);
        let started = (bounded && !pre_first_paint).then(crate::time::now);
        let mut more = false;
        let mut shaped_any = false;

        for &(i, rows, eff_reach, _) in &candidates {
            let rem_budget = if let Some(start) = started {
                let elapsed = start.elapsed();
                if shaped_any && elapsed >= budget {
                    more = true;
                    break;
                }
                budget.saturating_sub(elapsed)
            } else {
                std::time::Duration::MAX
            };
            let old_full_width = match self.tree.nodes[i].text_layout() {
                Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting() => {
                    TextFlow::Paragraphs(p).full_width()
                }
                _ => continue,
            };
            let Some(crate::text::TextLayout::Paragraphs(mut p)) =
                self.tree.nodes[i].take_text_layout()
            else {
                continue;
            };
            let Some(moved) = self
                .text
                .fill_paragraphs_in_place(&mut p, rem_budget, rows, eff_reach)
            else {
                self.tree.nodes[i].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
                continue;
            };
            shaped_any = true;
            let width_moved = self.tree.nodes[i].text().is_some_and(|spec| !spec.wrap)
                && (TextFlow::Paragraphs(&p).full_width() - old_full_width).abs() > 0.5;
            more |= has_waiting_in_reach(&p, rows, eff_reach);
            let n = &mut self.tree.nodes[i];
            n.set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
            n.set_text_epoch(self.text.text_epoch());
            n.epoch = paint_keep::next_epoch();
            self.tree.text_fill_gen = self.tree.text_fill_gen.wrapping_add(1);
            // A waiting height is exact; should one not be, the field lays out again.
            if moved {
                #[cfg(debug_assertions)]
                eprintln!(
                    "rune: text fill: a waiting paragraph of {} wasn't the height it waited at",
                    self.tree.nodes[i].path
                );
                self.commit.dirty = true;
            } else if width_moved {
                self.commit.dirty = true;
            }
        }

        let mut evicted_any = false;
        let mut evict_worked = false;
        if !evict_candidates.is_empty() {
            rune_core::sort::small_sort_unstable_by(&mut evict_candidates, |&(ia, _), &(ib, _)| {
                (Some(ia) != focused, ia) < (Some(ib) != focused, ib)
            });
            for &(i, rows) in &evict_candidates {
                let rem_budget = if let Some(start) = started {
                    let elapsed = start.elapsed();
                    if (shaped_any || evict_worked) && elapsed >= budget {
                        more = true;
                        break;
                    }
                    budget.saturating_sub(elapsed)
                } else {
                    std::time::Duration::MAX
                };
                evicted_any |= self.evict_node_offscreen(i, rows, EVICT_VIEWPORTS, rem_budget);
                evict_worked = true;
                let n = &self.tree.nodes[i];
                if let Some(crate::text::TextLayout::Paragraphs(p)) = n.text_layout()
                    && node_evict_due(n, p, rows, EVICT_VIEWPORTS)
                {
                    more = true;
                }
            }
        }

        if bounded {
            if more && !candidates.is_empty() {
                self.paint.text_fill_cursor = self.paint.text_fill_cursor.wrapping_add(1);
            } else {
                self.paint.text_fill_cursor = 0;
            }
        }
        if (shaped_any || evicted_any || needs_prune) && !self.paint.text_rows.is_empty() {
            self.prune_text_rows();
        }
        more
    }

    /// Evicts strictly off-screen shaped paragraphs of every tracked viewport-bounded input
    /// outside `viewports` extra viewport heights of its painted clip (used by active soft trim
    /// and idle rest). Never sets `commit.dirty`, bumps `n.epoch`, or advances `text_fill_gen`.
    pub(super) fn evict_offscreen_text(&mut self, viewports: f32, budget: std::time::Duration) -> bool {
        if self.paint.text_rows.is_empty() {
            return false;
        }
        let targets: Vec<(usize, (f32, f32))> = self
            .paint
            .text_rows
            .iter()
            .filter_map(|(&id, &rows)| {
                let i = self.tree.index_of_id(id)?;
                let n = &self.tree.nodes[i];
                let due = is_viewport_bounded_input(n, rows)
                    && matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(p)) if node_evict_due(n, p, rows, viewports));
                due.then_some((i, rows))
            })
            .collect();
        if targets.is_empty() {
            return false;
        }
        let started = (budget != std::time::Duration::MAX).then(crate::time::now);
        let mut evicted_any = false;
        for (i, rows) in targets {
            let rem = if let Some(start) = started {
                let elapsed = start.elapsed();
                if evicted_any && elapsed >= budget {
                    break;
                }
                budget.saturating_sub(elapsed)
            } else {
                std::time::Duration::MAX
            };
            evicted_any |= self.evict_node_offscreen(i, rows, viewports, rem);
        }
        evicted_any
    }

    fn evict_node_offscreen(&mut self, i: usize, rows: (f32, f32), viewports: f32, budget: std::time::Duration) -> bool {
        let Some(crate::text::TextLayout::Paragraphs(mut p)) = self.tree.nodes[i].take_text_layout() else {
            return false;
        };
        let evicted = {
            let n = &self.tree.nodes[i];
            if let (Some(spec), Some(inp)) = (n.text(), n.input.as_deref()) {
                let content = spec.display_str(Some(inp));
                let pinned = collect_pinned_bytes(spec, inp, content);
                self.text.evict_offscreen_paragraphs_in_place(&mut p, content, keep_rows_for(rows, viewports), &pinned, budget)
            } else {
                false
            }
        };
        self.tree.nodes[i].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
        evicted
    }

    fn prune_text_rows(&mut self) {
        let tree = &self.tree;
        self.paint.text_rows.retain(|&id, &mut rows| {
            tree.node_by_id(id).is_some_and(|n| {
                matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting() || tracks_viewport_text_rows(n, rows))
            })
        });
    }
}

/// Extra viewport heights retained around the painted clip during periodic active soft trim.
pub(super) const TRIM_EVICT_VIEWPORTS: f32 = 2.0;
/// Extra viewport heights retained around the painted clip during idle rest.
pub(super) const REST_EVICT_VIEWPORTS: f32 = 1.0;

#[inline]
fn has_finite_vertical_clip(rows: (f32, f32)) -> bool {
    rows.0.is_finite() && rows.1.is_finite() && rows.1 > rows.0 && (rows.1 - rows.0) < NO_CLIP[3] * 0.5
}

#[inline]
fn is_viewport_bounded_policy(n: &Node) -> bool {
    let Some(inp) = n.input.as_deref() else { return false };
    if inp.single_line || inp.edit.is_secure() { return false; }
    match inp.viewport_text_fill {
        Some(v) => v,
        None => n.text().is_some_and(|spec| spec.display_str(Some(inp)).len() >= AUTO_VIEWPORT_FILL_MIN_BYTES),
    }
}

#[inline]
fn is_viewport_bounded_input(n: &Node, rows: (f32, f32)) -> bool {
    has_finite_vertical_clip(rows) && is_viewport_bounded_policy(n)
}

/// Whether `paint.text_rows` should keep tracking `n` even when `!p.waiting()` so off-screen
/// eviction stays anchored to its painted vertical clip.
#[inline]
pub(in crate::runtime) fn tracks_viewport_text_rows(n: &Node, rows: (f32, f32)) -> bool {
    is_viewport_bounded_input(n, rows)
}

#[inline]
fn keep_rows_for(rows: (f32, f32), viewports: f32) -> (f32, f32) {
    let margin = (rows.1 - rows.0).max(0.0) * viewports + 1.0;
    (rows.0 - margin, rows.1 + margin)
}

fn collect_pinned_bytes(spec: &crate::el::TextSpec, inp: &crate::el::InputSpec, content: &str) -> Vec<(usize, usize)> {
    let len = content.len();
    let edit = &inp.edit;
    let mlen = edit.text.len();
    let dmap = edit.display_map_cow();
    let mut out = Vec::with_capacity(4);
    if let Some((pre, _)) = edit.preedit() {
        let ps = edit.display_preedit_start().min(len);
        out.push((ps, (ps + pre.len()).min(len)));
        let c = crate::runtime::caret_index(edit, content).min(len);
        out.push((c, c));
    }
    let mut push_model = |a: usize, b: usize| {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let da = dmap.model_to_display(lo.min(mlen)).min(len);
        let db = dmap.model_to_display_end(hi.min(mlen)).min(len);
        out.push((da.min(db), da.max(db)));
    };
    push_model(edit.anchor, edit.focus);
    if edit.has_extra_carets() {
        for (sa, sf, _) in edit.secondary_carets() {
            push_model(sa, sf);
        }
    }
    if let Some(rare) = spec.cold.get().and_then(|c| c.rare.get()) {
        for h in &rare.highlights {
            if h.is_caret() {
                let at = (h.start as usize).min(len);
                out.push((at, at));
            } else {
                let (s, e) = ((h.start as usize).min(len), (h.end as usize).min(len));
                out.push((s.min(e), s.max(e)));
            }
        }
    }
    out
}

fn node_evict_due(n: &Node, p: &std::rc::Rc<crate::text::ParagraphLayout>, rows: (f32, f32), viewports: f32) -> bool {
    let keep_rows = keep_rows_for(rows, viewports);
    if keep_rows.0 <= 0.0 && keep_rows.1 >= TextFlow::Paragraphs(p).height() {
        return false;
    }
    let (Some(spec), Some(inp)) = (n.text(), n.input.as_deref()) else { return false };
    let content = spec.display_str(Some(inp));
    let pinned = collect_pinned_bytes(spec, inp, content);
    crate::text::ParagraphLayout::has_evictable_offscreen(p, keep_rows, &pinned)
}

#[cfg(test)]
#[path = "text_fill_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "text_fill_editor_jump_tests.rs"]
mod editor_jump_tests;
#[cfg(test)]
#[path = "text_retire_tests.rs"]
mod retire_tests;
#[cfg(test)]
#[path = "text_fill_evict_tests.rs"]
mod evict_tests;
