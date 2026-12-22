//! Concrete non-generic iterative layout solver (`O(1)` OS stack depth, zero `unsafe`).

pub(crate) mod aspect;
#[cfg(any(feature = "block-layout", test))]
pub(crate) mod block;
pub(crate) mod leaf;
pub(crate) mod oof;
pub(crate) mod root;

#[cfg(any(feature = "css-grid", feature = "block-layout", test))]
use std::sync::OnceLock;
#[cfg(any(feature = "css-grid", feature = "block-layout", test))]
use std::sync::atomic::{AtomicBool, Ordering};

use crate::flex;
use crate::geom::{AvailableSpace, Size};
#[cfg(any(feature = "css-grid", test))]
use crate::grid::GridResumeState;
use crate::length::ExpandedDimension;
use crate::scratch::{FlexFitMinState, FrameStacks};
use crate::store::{LayoutStore, SlotId};
use crate::style::LayoutStyle;
use crate::types::{
    Baselines, BoxSizing, Display, FlexDirection, LayoutInput, LayoutOutput, RequestedAxis,
    RunMode, SizingMode,
};

use aspect::ContainerCtx;
#[cfg(any(feature = "block-layout", test))]
use block::BlockResumeState;

/// Type-erased leaf measurement callback avoiding solver monomorphization across call sites.
pub type MeasureFn<'m> =
    &'m mut (dyn FnMut(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput + 'm);

#[cfg(any(feature = "css-grid", test))]
pub(crate) type GridEnterFn = fn(
    &mut LayoutSolver<'_, '_>,
    SlotId,
    LayoutInput,
    ContainerCtx,
) -> (Option<GridResumeState>, StepOutcome);
#[cfg(any(feature = "css-grid", test))]
pub(crate) type GridResumeFn =
    fn(&mut LayoutSolver<'_, '_>, &mut GridResumeState, Option<LayoutOutput>) -> StepOutcome;

#[cfg(any(feature = "block-layout", test))]
pub(crate) type BlockEnterFn = fn(
    &mut LayoutSolver<'_, '_>,
    SlotId,
    LayoutInput,
    ContainerCtx,
) -> (Option<BlockResumeState>, StepOutcome);
#[cfg(any(feature = "block-layout", test))]
pub(crate) type BlockResumeFn =
    fn(&mut LayoutSolver<'_, '_>, &mut BlockResumeState, Option<LayoutOutput>) -> StepOutcome;

/// Monotonic latch set only by explicit CSS Grid style builders so the solver lazily installs
/// [`CSS_GRID_HOOK`] on demand and LTO folds unused latches to `false` (dead-stripping the Grid
/// solver) in Flex-only builds.
#[cfg(any(feature = "css-grid", test))]
static USED_CSS_GRID: AtomicBool = AtomicBool::new(false);
/// Monotonic latch set only by explicit CSS Block / FlowRoot style builders so the solver lazily
/// installs [`BLOCK_LAYOUT_HOOK`] on demand and LTO folds unused latches to `false` in Flex-only
/// builds.
#[cfg(any(feature = "block-layout", test))]
static USED_BLOCK_LAYOUT: AtomicBool = AtomicBool::new(false);

#[cfg(any(feature = "css-grid", test))]
static CSS_GRID_HOOK: OnceLock<(GridEnterFn, GridResumeFn)> = OnceLock::new();
#[cfg(any(feature = "block-layout", test))]
static BLOCK_LAYOUT_HOOK: OnceLock<(BlockEnterFn, BlockResumeFn)> = OnceLock::new();

/// Marks the CSS Grid solver used so [`LayoutSolver`] lazily installs the Grid hook.
///
/// No-op when the `css-grid` feature is disabled.
#[inline(always)]
pub(crate) fn mark_css_grid() {
    #[cfg(any(feature = "css-grid", test))]
    USED_CSS_GRID.store(true, Ordering::Relaxed);
}

/// Returns whether any CSS Grid style builder has latched the Grid solver in this process.
///
/// Always returns `false` when the `css-grid` feature is disabled.
#[inline(always)]
#[doc(hidden)]
pub fn css_grid_used() -> bool {
    #[cfg(any(feature = "css-grid", test))]
    { USED_CSS_GRID.load(Ordering::Relaxed) }
    #[cfg(not(any(feature = "css-grid", test)))]
    { false }
}

/// Marks the CSS Block / FlowRoot solver used so [`LayoutSolver`] lazily installs the Block hook.
///
/// No-op when the `block-layout` feature is disabled.
#[inline(always)]
pub(crate) fn mark_block_layout() {
    #[cfg(any(feature = "block-layout", test))]
    USED_BLOCK_LAYOUT.store(true, Ordering::Relaxed);
}

/// Marks the solver latch corresponding to `display`, if any.
#[inline(always)]
pub(crate) fn mark_display(display: Display) {
    match display {
        Display::Grid => mark_css_grid(),
        Display::Block | Display::FlowRoot => mark_block_layout(),
        Display::Flex | Display::None => {}
    }
}

#[cfg(any(feature = "css-grid", test))]
#[inline(always)]
fn css_grid_hook() -> Option<&'static (GridEnterFn, GridResumeFn)> {
    if let Some(hook) = CSS_GRID_HOOK.get() {
        return Some(hook);
    }
    if USED_CSS_GRID.load(Ordering::Relaxed) {
        register_css_grid_layout_cold();
        return CSS_GRID_HOOK.get();
    }
    None
}

#[cfg(any(feature = "block-layout", test))]
#[inline(always)]
fn block_layout_hook() -> Option<&'static (BlockEnterFn, BlockResumeFn)> {
    if let Some(hook) = BLOCK_LAYOUT_HOOK.get() {
        return Some(hook);
    }
    if USED_BLOCK_LAYOUT.load(Ordering::Relaxed) {
        register_block_layout_cold();
        return BLOCK_LAYOUT_HOOK.get();
    }
    None
}

/// Eagerly registers the CSS Grid solver hook (Grid style builders otherwise latch lazily).
///
/// No-op when the `css-grid` feature is disabled.
#[inline]
pub fn register_css_grid_layout() {
    #[cfg(any(feature = "css-grid", test))]
    {
        if CSS_GRID_HOOK.get().is_some() {
            return;
        }
        register_css_grid_layout_cold();
    }
}

#[cfg(any(feature = "css-grid", test))]
#[cold]
#[inline(never)]
fn register_css_grid_layout_cold() {
    CSS_GRID_HOOK
        .set((crate::grid::enter_grid, crate::grid::step_grid))
        .ok();
}

/// Eagerly registers the CSS Block / FlowRoot solver hook (Block style builders otherwise latch lazily).
///
/// No-op when the `block-layout` feature is disabled.
#[inline]
pub fn register_block_layout() {
    #[cfg(any(feature = "block-layout", test))]
    {
        if BLOCK_LAYOUT_HOOK.get().is_some() {
            return;
        }
        register_block_layout_cold();
    }
}

#[cfg(any(feature = "block-layout", test))]
#[cold]
#[inline(never)]
fn register_block_layout_cold() {
    BLOCK_LAYOUT_HOOK
        .set((block::enter_block, block::step_block))
        .ok();
}

/// Outcome returned by stepping an active container state machine.
pub(crate) enum StepOutcome {
    Done(LayoutOutput),
    PushChild { slot: SlotId, input: LayoutInput, round_for_parent: bool },
    PushUncachedChild { slot: SlotId, input: LayoutInput, round_for_parent: bool },
}

/// Compact side-stack index tag for one frame on [`FrameStacks::work`].
#[derive(Clone, Copy)]
pub(crate) enum FramePhase {
    FastCol(u32),
    FastRow(u32),
    Cull(u32),
    Flex(u32),
    FlexFitMin(u32),
    FlexFitClamp,
    #[cfg(any(feature = "css-grid", test))]
    Grid(u32),
    #[cfg(any(feature = "block-layout", test))]
    Block(u32),
    Oof(u32),
}

/// One active container frame on the heap-allocated explicit solver stack (`80 B`).
pub(crate) struct SolveFrame {
    pub(crate) slot: SlotId,
    pub(crate) input: LayoutInput,
    pub(crate) round_for_parent: bool,
    pub(crate) is_root: bool,
    pub(crate) suppress_baseline: bool,
    pub(crate) fit_row_avail: Option<f32>,
    pub(crate) cache_result: bool,
    pub(crate) phase: FramePhase,
}

const _: () = assert!(core::mem::size_of::<FramePhase>() <= 8);
const _: () = assert!(core::mem::size_of::<SolveFrame>() <= 96);

/// Owns a live [`LayoutSolver`] and its detached [`FrameStacks`] so buffers are always returned
/// (and cleared on unwind) back to `store.scratch.frames`.
struct ActiveSolve<'s, 'm> {
    solver: LayoutSolver<'s, 'm>,
    frames: FrameStacks,
}

impl Drop for ActiveSolve<'_, '_> {
    #[inline]
    fn drop(&mut self) {
        if !self.solver.completed {
            self.frames.clear();
        }
        self.solver.store.scratch.frames = core::mem::take(&mut self.frames);
    }
}

/// Concrete non-generic solver context driving all layout modes iteratively.
pub(crate) struct LayoutSolver<'s, 'm> {
    pub(crate) store: &'s mut LayoutStore,
    pub(crate) measure: MeasureFn<'m>,
    pub(crate) leaf_parent_independent: bool,
    pub(crate) computed_nodes: usize,
    pub(crate) completed: bool,
}

impl Drop for LayoutSolver<'_, '_> {
    #[inline]
    fn drop(&mut self) {
        self.store.clear_cull_materializing();
        if !self.completed {
            self.store.scratch.clear_transient();
        }
    }
}

#[inline]
fn apply_whole_rows_round(mut out: LayoutOutput, input: &LayoutInput, round: bool) -> LayoutOutput {
    if round
        && (input.run_mode == RunMode::ComputeSize
            || input.known_dimensions.height.is_none_or(|h| h == h.floor()))
    {
        out.size.height = (out.size.height + 0.5).floor();
    }
    out
}

#[inline]
fn fit_content_row_limit(style: &LayoutStyle, inputs: &LayoutInput) -> Option<f32> {
    if !matches!(style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse)
        || inputs.known_dimensions.width.is_some()
    {
        return None;
    }
    let AvailableSpace::Definite(avail_w) = inputs.available_space.width else { return None };
    if inputs.sizing_mode == SizingMode::InherentSize {
        match style.size().width.expand() {
            ExpandedDimension::Auto | ExpandedDimension::FitContent => {}
            ExpandedDimension::Percent(_) if inputs.parent_size.width.is_none() => {}
            _ => return None,
        }
        let h_def = inputs.known_dimensions.height.is_some()
            || match style.size().height.expand() {
                ExpandedDimension::Length(_) => true,
                ExpandedDimension::Percent(_) => inputs.parent_size.height.is_some(),
                _ => false,
            };
        if style.aspect_ratio().is_some() && h_def {
            return None;
        }
    }
    Some(avail_w)
}

/// Canonicalizes `input` for cache lookup/storage when `style` has `size.width = Percent(pct)` and
/// `max_size.width = Length(max_w)` with no other parent-width-dependent fields, and `parent_w`
/// already reaches `max_w`.
///
/// Replaces `parent_size.width` with the smallest finite `canon_pw >= 0.0` satisfying
/// `pct * canon_pw >= max_w` (rather than masking to `None`), so clamped queries never collide
/// with `parent_size.width = None` (`NONE_BITS`) or with unclamped `parent_w < canon_pw`.
#[inline]
fn canonical_clamped_width_input(style: &LayoutStyle, input: &LayoutInput) -> Option<LayoutInput> {
    let (pct, max_w) = style.clamped_percent_width_cap()?;
    if let Some(min_w) = style.min_size().width.resolve_to_option(None)
        && (!min_w.is_finite() || min_w > max_w)
    {
        return None;
    }
    let pw = input.parent_size.width?;
    if !pw.is_finite() || pw < 0.0 {
        return None;
    }
    let resolved = pct * pw;
    if !resolved.is_finite() || resolved < max_w {
        return None;
    }
    let outer_cap = if style.box_sizing() == BoxSizing::ContentBox {
        let pad = style.padding();
        let border = style.border();
        let (pl, pr) = (pad.left.value(), pad.right.value());
        let (bl, br) = (border.left.value(), border.right.value());
        if pl < 0.0 || pr < 0.0 || bl < 0.0 || br < 0.0 {
            return None;
        }
        let pb_w = pl + pr + bl + br;
        let cap = max_w + pb_w;
        if !pb_w.is_finite() || !cap.is_finite() || !(resolved + pb_w).is_finite() {
            return None;
        }
        cap
    } else {
        max_w
    };
    let mut canon_pw = if pct == 1.0 {
        max_w
    } else {
        let mut c = max_w / pct;
        if pct * c < max_w {
            c = c.next_up();
        }
        if !c.is_finite() || c < 0.0 {
            return None;
        }
        let c_res = pct * c;
        if !c_res.is_finite() || c_res < max_w {
            return None;
        }
        c
    };
    if canon_pw == 0.0 {
        canon_pw = 0.0;
    }
    let mut clamped = *input;
    clamped.parent_size.width = Some(canon_pw);
    if clamped.sizing_mode == SizingMode::InherentSize
        && clamped.known_dimensions.width.is_none()
        && let AvailableSpace::Definite(aw) = clamped.available_space.width
        && aw.is_finite()
        && aw >= outer_cap
    {
        clamped.available_space.width = AvailableSpace::Definite(outer_cap);
    }
    Some(clamped)
}

impl LayoutSolver<'_, '_> {
    #[inline]
    fn cache_key_args(&self, idx: usize, input: &LayoutInput) -> (bool, bool, Option<LayoutInput>) {
        let allow_mask = self.store.meta[idx].child_len() != 0 || self.leaf_parent_independent;
        let style = &self.store.styles[idx];
        let iw = allow_mask && style.ignores_parent_width();
        let ih = allow_mask && style.ignores_parent_height();
        let clamped = (allow_mask && !iw && input.parent_size.width.is_some())
            .then(|| canonical_clamped_width_input(style, input))
            .flatten();
        (iw, ih, clamped)
    }

    #[inline]
    pub(crate) fn cache_get(&mut self, slot: SlotId, input: &LayoutInput) -> Option<LayoutOutput> {
        let idx = slot.0 as usize;
        if self.store.caches[idx].is_empty() {
            return None;
        }
        let (iw, ih, clamped) = self.cache_key_args(idx, input);
        let key_input = clamped.as_ref().unwrap_or(input);
        let ov = self.store.cache_overflow[idx];
        self.store.caches[idx].get_masked(ov, &self.store.cache_overflows, key_input, iw, ih)
    }

    #[inline]
    pub(crate) fn cache_store(&mut self, slot: SlotId, input: &LayoutInput, out: &LayoutOutput) {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return;
        }
        let idx = slot.0 as usize;
        let (iw, ih, clamped) = self.cache_key_args(idx, input);
        let key_input = clamped.as_ref().unwrap_or(input);
        self.store.caches[idx].store_masked(
            &mut self.store.cache_overflow[idx],
            &mut self.store.cache_overflows,
            key_input,
            out,
            iw,
            ih,
        );
        self.store.invalidate_cull_cleared_for_slot(slot.0);
    }

    /// Evaluates `slot` synchronously when it is hidden, cached, or a leaf node.
    /// Returns `None` only for uncached non-leaf containers (which must be pushed onto `work_stack`).
    #[inline]
    pub(crate) fn try_eval_immediate(
        &mut self,
        slot: SlotId,
        input: LayoutInput,
        round_for_parent: bool,
    ) -> Option<LayoutOutput> {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return Some(root::clear_hidden_subtree(self.store, slot));
        }
        if let Some(cached) = self.cache_get(slot, &input) {
            return Some(apply_whole_rows_round(cached, &input, round_for_parent));
        }
        let idx = slot.0 as usize;
        let disp = self.store.styles[idx].display();
        if disp == Display::None {
            self.computed_nodes += 1;
            let out = root::clear_hidden_subtree(self.store, slot);
            self.cache_store(slot, &input, &out);
            return Some(apply_whole_rows_round(out, &input, round_for_parent));
        }
        if self.store.meta[idx].child_len() == 0 {
            self.computed_nodes += 1;
            let ctx = self.store.meta[idx].has_context().then(|| self.store.resolved_node_idx(slot.0) as usize);
            let mut out = (self.measure)(input, ctx, &self.store.styles[idx]);
            out.baselines.first = out.baselines.first.filter(|b| !b.is_nan());
            self.cache_store(slot, &input, &out);
            return Some(apply_whole_rows_round(out, &input, round_for_parent));
        }
        None
    }

    #[inline]
    fn finish_output(
        &mut self,
        frames: &mut FrameStacks,
        slot: SlotId,
        input: &LayoutInput,
        round_for_parent: bool,
        is_root: bool,
        suppress_baseline: bool,
        cache_result: bool,
        was_oof: bool,
        mut out: LayoutOutput,
    ) -> Result<LayoutOutput, (FramePhase, SlotId, LayoutInput, bool)> {
        if suppress_baseline {
            out.baselines = Baselines::NONE;
        } else {
            out.baselines.first = out.baselines.first.filter(|b| !b.is_nan());
        }
        if cache_result
            && input.run_mode == RunMode::PerformLayout
            && !was_oof
            && !out.oof_candidates.is_empty()
            && let Some((oof_state, push)) =
                oof::begin_oof_pass(self, slot, input.parent_size.width, is_root, &mut out)
        {
            let StepOutcome::PushChild { slot: child, input: child_input, round_for_parent: r } =
                push
            else {
                unreachable!("begin_oof_pass only returns PushChild");
            };
            return Err((frames.push_oof(oof_state), child, child_input, r));
        }
        if cache_result {
            self.cache_store(slot, input, &out);
        }
        Ok(apply_whole_rows_round(out, input, round_for_parent))
    }

    /// Enters a node onto the iterative work stack; loops cleanly until a container yields or
    /// the node finishes synchronously.
    fn push_or_eval(
        &mut self, frames: &mut FrameStacks, slot: SlotId, input: LayoutInput,
        round_for_parent: bool, is_root: bool, cache_result: bool, checked: bool,
    ) -> Option<LayoutOutput> {
        let (mut cur_slot, mut cur_input, mut cur_round, mut cur_root, mut cur_cache, mut cur_checked) =
            (slot, input, round_for_parent, is_root, cache_result, checked);
        loop {
            if cur_cache && !cur_checked
                && let Some(out) = self.try_eval_immediate(cur_slot, cur_input, cur_round)
            {
                return Some(out);
            }
            let idx = cur_slot.0 as usize;
            let disp = self.store.styles[idx].display();
            debug_assert!(
                !cur_checked || (cur_cache && cur_input.run_mode != RunMode::PerformHiddenLayout
                    && disp != Display::None && self.store.meta[idx].child_len() > 0
                    && self.cache_get(cur_slot, &cur_input).is_none())
            );
            let suppress_baseline = self.store.styles[idx].contain().suppresses_baseline();
            let fit_row_avail = if cur_cache && disp == Display::Flex {
                fit_content_row_limit(&self.store.styles[idx], &cur_input)
            } else {
                None
            };
            let ctx = ContainerCtx::new(&cur_input);
            if cur_cache {
                self.computed_nodes += 1;
            }
            let (maybe_phase, outcome) = match disp {
                Display::None => {
                    let out = root::clear_hidden_subtree(self.store, cur_slot);
                    (None, StepOutcome::Done(out))
                }
                Display::Flex => flex::enter_flex(self, frames, cur_slot, cur_input, ctx),
                #[cfg(any(feature = "css-grid", test))]
                Display::Grid => {
                    if let Some(&(enter_fn, _)) = css_grid_hook() {
                        let (st, oc) = enter_fn(self, cur_slot, cur_input, ctx);
                        (st.map(|s| frames.push_grid(s)), oc)
                    } else {
                        debug_assert!(false, "Display::Grid laid out without register_css_grid_layout()");
                        (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size::ZERO)))
                    }
                }
                #[cfg(not(any(feature = "css-grid", test)))]
                Display::Grid => {
                    debug_assert!(false, "Display::Grid laid out with `css-grid` feature disabled");
                    (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size::ZERO)))
                }
                #[cfg(any(feature = "block-layout", test))]
                Display::Block | Display::FlowRoot => {
                    if let Some(&(enter_fn, _)) = block_layout_hook() {
                        let (st, oc) = enter_fn(self, cur_slot, cur_input, ctx);
                        (st.map(|s| frames.push_block(s)), oc)
                    } else {
                        debug_assert!(false, "Display::Block laid out without register_block_layout()");
                        (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size::ZERO)))
                    }
                }
                #[cfg(not(any(feature = "block-layout", test)))]
                Display::Block | Display::FlowRoot => {
                    debug_assert!(
                        false,
                        "Display::Block laid out with `block-layout` feature disabled",
                    );
                    (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size::ZERO)))
                }
            };
            match outcome {
                StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. } => {
                    let (child, child_input, r, next_checked) = match outcome {
                        StepOutcome::PushChild { slot, input, round_for_parent } => (slot, input, round_for_parent, false),
                        StepOutcome::PushUncachedChild { slot, input, round_for_parent } => (slot, input, round_for_parent, true),
                        StepOutcome::Done(_) => unreachable!(),
                    };
                    let phase = maybe_phase.expect("PushChild must yield resume phase");
                    frames.push_work(SolveFrame {
                        slot: cur_slot, input: cur_input, round_for_parent: cur_round,
                        is_root: cur_root, suppress_baseline, fit_row_avail,
                        cache_result: cur_cache, phase,
                    });
                    (cur_slot, cur_input, cur_round, cur_root, cur_cache, cur_checked) =
                        (child, child_input, r, false, true, next_checked);
                }
                StepOutcome::Done(out) => {
                    debug_assert!(maybe_phase.is_none());
                    if let Some(avail_w) = fit_row_avail && out.size.width > avail_w {
                        let min_in = LayoutInput {
                            run_mode: RunMode::ComputeSize,
                            axis: RequestedAxis::Horizontal,
                            available_space: Size {
                                width: AvailableSpace::MinContent,
                                height: cur_input.available_space.height,
                            },
                            ..cur_input
                        };
                        let phase = frames.push_fit_min(FlexFitMinState { first_out: out, avail_w });
                        frames.push_work(SolveFrame {
                            slot: cur_slot,
                            input: cur_input,
                            round_for_parent: cur_round,
                            is_root: cur_root,
                            suppress_baseline,
                            fit_row_avail: None,
                            cache_result: cur_cache,
                            phase,
                        });
                        (cur_input, cur_round, cur_root, cur_cache, cur_checked) =
                            (min_in, false, false, false, false);
                        continue;
                    }
                    match self.finish_output(
                        frames, cur_slot, &cur_input, cur_round, cur_root, suppress_baseline,
                        cur_cache, false, out,
                    ) {
                        Ok(final_out) => return Some(final_out),
                        Err((phase, child, child_input, r)) => {
                            frames.push_work(SolveFrame {
                                slot: cur_slot,
                                input: cur_input,
                                round_for_parent: cur_round,
                                is_root: cur_root,
                                suppress_baseline,
                                fit_row_avail: None,
                                cache_result: cur_cache,
                                phase,
                            });
                            (cur_slot, cur_input, cur_round, cur_root, cur_cache, cur_checked) =
                                (child, child_input, r, false, true, false);
                        }
                    }
                }
            }
        }
    }
}

/// Runs layout on `root` iteratively in `O(1)` OS call-stack space, returning cache-miss count.
pub(crate) fn solve_root(
    store: &mut LayoutStore,
    root_slot: SlotId,
    available_space: Size<AvailableSpace>,
    measure: MeasureFn<'_>,
    leaf_parent_independent: bool,
) -> usize {
    let root_input = root::root_layout_input(store, root_slot, available_space);
    store.scratch.clear_transient();
    let frames = core::mem::take(&mut store.scratch.frames);
    let mut active = ActiveSolve {
        solver: LayoutSolver {
            store,
            measure,
            leaf_parent_independent,
            computed_nodes: 0,
            completed: false,
        },
        frames,
    };
    let mut pending = active.solver.push_or_eval(
        &mut active.frames, root_slot, root_input, false, true, true, false,
    );
    while let Some(phase) = active.frames.work.last().map(|f| f.phase) {
        let child_out = pending.take();
        let outcome = match phase {
            FramePhase::FastCol(i) => flex::step_fast_col(
                &mut active.solver, &mut active.frames.fast_col[i as usize], child_out,
            ),
            FramePhase::FastRow(i) => flex::step_fast_row(
                &mut active.solver, &mut active.frames.fast_row[i as usize], child_out,
            ),
            FramePhase::Cull(i) => flex::step_culled_column(
                &mut active.solver, &mut active.frames.cull[i as usize], child_out,
            ),
            FramePhase::Flex(i) => flex::step_flex(
                &mut active.solver, &mut active.frames.flex[i as usize], child_out,
            ),
            #[cfg(any(feature = "css-grid", test))]
            FramePhase::Grid(i) => {
                let &(_, resume_fn) = CSS_GRID_HOOK.get().expect("grid hook registered");
                resume_fn(&mut active.solver, &mut active.frames.grid[i as usize], child_out)
            }
            #[cfg(any(feature = "block-layout", test))]
            FramePhase::Block(i) => {
                let &(_, resume_fn) = BLOCK_LAYOUT_HOOK.get().expect("block hook registered");
                resume_fn(&mut active.solver, &mut active.frames.block[i as usize], child_out)
            }
            FramePhase::Oof(i) => oof::step_oof_pass(
                &mut active.solver, &mut active.frames.oof[i as usize], child_out,
            ),
            FramePhase::FlexFitMin(i) => {
                let min_w = child_out.expect("min probe output").size.width;
                let saved = &mut active.frames.fit_min[i as usize];
                let first = core::mem::take(&mut saved.first_out);
                let avail = saved.avail_w;
                let clamped_w = first.size.width.min(avail.max(min_w));
                if clamped_w < first.size.width {
                    let frame = active.frames.work.last_mut().expect("active frame");
                    if frame.input.run_mode == RunMode::ComputeSize
                        && frame.input.axis == RequestedAxis::Horizontal
                    {
                        StepOutcome::Done(LayoutOutput::from_outer_size(Size {
                            width: clamped_w,
                            height: 0.0,
                        }))
                    } else {
                        let clamped_in = LayoutInput {
                            known_dimensions: Size {
                                width: Some(clamped_w),
                                height: frame.input.known_dimensions.height,
                            },
                            known_dimensions_are_definite: Size {
                                width: true,
                                height: frame.input.known_dimensions_are_definite.height,
                            },
                            ..frame.input
                        };
                        let slot = frame.slot;
                        frame.phase = FramePhase::FlexFitClamp;
                        active.frames.pop_phase(FramePhase::FlexFitMin(i));
                        pending = active.solver.push_or_eval(
                            &mut active.frames, slot, clamped_in, false, false, false, false,
                        );
                        continue;
                    }
                } else {
                    StepOutcome::Done(first)
                }
            }
            FramePhase::FlexFitClamp => StepOutcome::Done(child_out.expect("clamp output")),
        };
        match outcome {
            StepOutcome::PushChild { slot, input, round_for_parent } => {
                pending = active.solver.push_or_eval(
                    &mut active.frames, slot, input, round_for_parent, false, true, false,
                );
            }
            StepOutcome::PushUncachedChild { slot, input, round_for_parent } => {
                pending = active.solver.push_or_eval(
                    &mut active.frames, slot, input, round_for_parent, false, true, true,
                );
            }
            StepOutcome::Done(out) => {
                active.frames.pop_phase(phase);
                let was_flex = matches!(
                    phase,
                    FramePhase::Flex(_)
                        | FramePhase::FastCol(_)
                        | FramePhase::FastRow(_)
                        | FramePhase::Cull(_)
                );
                let top = active.frames.work.last_mut().expect("active frame");
                if was_flex
                    && let Some(avail_w) = top.fit_row_avail
                    && out.size.width > avail_w
                {
                    let min_in = LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        axis: RequestedAxis::Horizontal,
                        available_space: Size {
                            width: AvailableSpace::MinContent,
                            height: top.input.available_space.height,
                        },
                        ..top.input
                    };
                    let slot = top.slot;
                    top.fit_row_avail = None;
                    let fit_phase =
                        active.frames.push_fit_min(FlexFitMinState { first_out: out, avail_w });
                    active.frames.work.last_mut().expect("active frame").phase = fit_phase;
                    pending = active.solver.push_or_eval(
                        &mut active.frames, slot, min_in, false, false, false, false,
                    );
                    continue;
                }
                let (slot, input, round_for_parent, is_root, suppress_baseline, cache_result) = (
                    top.slot,
                    top.input,
                    top.round_for_parent,
                    top.is_root,
                    top.suppress_baseline,
                    top.cache_result,
                );
                match active.solver.finish_output(
                    &mut active.frames, slot, &input, round_for_parent, is_root, suppress_baseline,
                    cache_result, matches!(phase, FramePhase::Oof(_)), out,
                ) {
                    Ok(final_out) => {
                        active.frames.work.pop();
                        pending = Some(final_out);
                    }
                    Err((oof_phase, child, child_input, r)) => {
                        active.frames.work.last_mut().expect("active frame").phase = oof_phase;
                        pending = active.solver.push_or_eval(
                            &mut active.frames, child, child_input, r, false, true, false,
                        );
                    }
                }
            }
        }
    }
    debug_assert!(active.frames.is_empty());
    let root_out = pending.unwrap_or(LayoutOutput::HIDDEN);
    root::commit_root_layout(active.solver.store, root_slot, available_space, &root_out);
    active.solver.completed = true;
    active.solver.computed_nodes
}
