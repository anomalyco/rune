//! Low-level Taffy 0.15 solver trait implementations over [`LayoutStore`].

#![forbid(unsafe_code)]

use taffy::compute::{
    compute_block_layout, compute_cached_layout, compute_grid_layout, compute_hidden_layout,
    compute_oof_layout,
};
use taffy::geometry::Size;
use taffy::style::{
    AlignSelf, AvailableSpace, CoreStyle, Dimension, Display, ExpandedDimension, FlexDirection,
    FlexboxItemStyle, Style,
};
use taffy::tree::{
    DetailedLayoutInfo, Layout, LayoutBlockContainer, LayoutContainingBlock,
    LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree,
    NodeId, RequestedAxis, RunMode, SizingMode, TraversePartialTree, TraverseTree,
};
use taffy::{BlockContext, CacheTree, DetailedGridInfo};

use crate::aspect::{
    AspectStyle, ContainerCtx, FlexAspectOverride, GridChildStyle, container_aspect_override,
    flex_child_aspect_override, forward_style_methods, grid_child_aspect_override,
    impl_core_style_passthrough, round_dim, round_lpa,
};
use crate::store::{LayoutStore, RetainedSlot, SlotChildIter};
use crate::style::CompactStyle;

const NONE_DETAIL: DetailedLayoutInfo = DetailedLayoutInfo::None;

type LeafMeasure<'m> =
    &'m mut (dyn FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput + 'm);

type BlockLayoutFn = fn(
    &mut LayoutStoreView<'_, LeafMeasure<'_>>,
    NodeId,
    LayoutInput,
    Option<&mut BlockContext<'_>>,
) -> LayoutOutput;

static BLOCK_LAYOUT_HOOK: std::sync::OnceLock<BlockLayoutFn> = std::sync::OnceLock::new();

/// Registers the CSS Block / FlowRoot solver (`taffy::compute_block_layout`) on first
/// `Display::Block` / `Display::FlowRoot` style construction so Flex-only apps never root
/// block-layout codegen.
#[inline]
pub fn register_block_layout() {
    if BLOCK_LAYOUT_HOOK.get().is_some() {
        return;
    }
    register_block_layout_cold();
}

#[cold]
#[inline(never)]
fn register_block_layout_cold() {
    BLOCK_LAYOUT_HOOK
        .set(compute_block_layout_hook as BlockLayoutFn)
        .ok();
}

#[cfg(test)]
pub(crate) fn block_layout_hook_registered() -> bool {
    BLOCK_LAYOUT_HOOK.get().is_some()
}

fn compute_block_layout_hook(
    view: &mut LayoutStoreView<'_, LeafMeasure<'_>>,
    node_id: NodeId,
    inputs: LayoutInput,
    block_ctx: Option<&mut BlockContext<'_>>,
) -> LayoutOutput {
    compute_block_layout(view, node_id, inputs, block_ctx)
}

type GridLayoutFn =
    fn(&mut LayoutStoreView<'_, LeafMeasure<'_>>, NodeId, LayoutInput) -> LayoutOutput;

static CSS_GRID_HOOK: std::sync::OnceLock<GridLayoutFn> = std::sync::OnceLock::new();

/// Registers the CSS Grid solver (`rune_taffy::grid` fast path + `taffy::compute_grid_layout`)
/// on first CSS Grid style construction so Flex-only apps never root CSS Grid codegen.
#[inline]
pub fn register_css_grid_layout() {
    if CSS_GRID_HOOK.get().is_some() {
        return;
    }
    register_css_grid_layout_cold();
}

#[cold]
#[inline(never)]
fn register_css_grid_layout_cold() {
    CSS_GRID_HOOK
        .set(compute_css_grid_layout as GridLayoutFn)
        .ok();
}

#[cfg(test)]
pub(crate) fn css_grid_hook_registered() -> bool {
    CSS_GRID_HOOK.get().is_some()
}

#[cfg(test)]
thread_local! {
    static GRID_OOF_SCANNED_CHILDREN: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn grid_oof_scanned_children() -> u64 {
    GRID_OOF_SCANNED_CHILDREN.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_grid_oof_scanned_children() {
    GRID_OOF_SCANNED_CHILDREN.with(|c| c.set(0));
}

fn compute_css_grid_layout(
    view: &mut LayoutStoreView<'_, LeafMeasure<'_>>,
    node_id: NodeId,
    inputs: LayoutInput,
) -> LayoutOutput {
    let has_oof = view.grid_has_oof_children(node_id);
    let want_detail = view.store.retain_grid_info || has_oof;
    if !want_detail && let Some(out) = crate::grid::try_compute_grid_layout(view, node_id, inputs) {
        if out.oof_candidates.is_empty() {
            out
        } else {
            let prev_keep = core::mem::replace(&mut view.keep_grid_info, true);
            let out = compute_grid_layout(view, node_id, inputs);
            view.keep_grid_info = prev_keep;
            out
        }
    } else {
        let prev_keep = core::mem::replace(&mut view.keep_grid_info, want_detail);
        let out = compute_grid_layout(view, node_id, inputs);
        view.keep_grid_info = prev_keep;
        if !want_detail && !out.oof_candidates.is_empty() {
            let prev_keep = core::mem::replace(&mut view.keep_grid_info, true);
            let out = compute_grid_layout(view, node_id, inputs);
            view.keep_grid_info = prev_keep;
            out
        } else {
            out
        }
    }
}

/// Available border-box width to clamp an auto-width flex row against under CSS fit-content sizing.
///
/// Upstream Taffy 0.15's `determine_container_main_size` returns a single line's sum of flex bases
/// under `AvailableSpace::Definite(avail)` without clamping to `min(max-content, max(min-content, avail))`,
/// so non-stretched row items in columns (`align-items: flex-start` / `center` / `end`) expand to
/// their unwrapped width instead of shrinking their flexible children.
#[inline]
fn fit_content_row_limit(style: &CompactStyle, inputs: &LayoutInput) -> Option<f32> {
    if !matches!(
        style.flex_direction(),
        FlexDirection::Row | FlexDirection::RowReverse
    ) || inputs.known_dimensions.width.is_some()
    {
        return None;
    }
    let AvailableSpace::Definite(avail_w) = inputs.available_space.width else {
        return None;
    };
    if inputs.sizing_mode == SizingMode::InherentSize {
        match style.size().width.expand() {
            ExpandedDimension::Auto | ExpandedDimension::FitContent => {}
            ExpandedDimension::Percent(_) if inputs.parent_size.width.is_none() => {}
            _ => return None,
        }
        let height_definite = inputs.known_dimensions.height.is_some()
            || match style.size().height.expand() {
                ExpandedDimension::Length(_) => true,
                ExpandedDimension::Percent(_) => inputs.parent_size.height.is_some(),
                _ => false,
            };
        if style.aspect_ratio().is_some() && height_definite {
            return None;
        }
    }
    Some(avail_w)
}

#[derive(Clone, Copy)]
pub(crate) struct FlexChildStyle<'a> {
    pub(crate) style: &'a CompactStyle,
    round_height: bool,
    pub(crate) aspect: Option<FlexAspectOverride>,
}

#[inline(always)]
fn maybe_round_height<T>(mut s: Size<T>, round: bool, f: impl FnOnce(T) -> T) -> Size<T> {
    if round {
        s.height = f(s.height);
    }
    s
}

impl_core_style_passthrough!(FlexChildStyle<'_>, self => {
    size: match self.aspect { Some(a) => a.size, None => maybe_round_height(self.style.size(), self.round_height, round_dim) },
    min_size: match self.aspect { Some(a) => a.min_size, None => maybe_round_height(self.style.min_size(), self.round_height, round_lpa) },
    max_size: maybe_round_height(self.style.max_size(), self.round_height, round_lpa),
});

impl FlexboxItemStyle for FlexChildStyle<'_> {
    #[inline(always)]
    fn flex_basis(&self) -> Dimension {
        if let Some(a) = self.aspect {
            return a.flex_basis;
        }
        let b = self.style.flex_basis();
        if self.round_height { round_dim(b) } else { b }
    }
    forward_style_methods!(FlexboxItemStyle =>
        flex_grow -> f32;
        flex_shrink -> f32;
        align_self -> Option<AlignSelf>;
    );
}

pub(crate) struct LayoutStoreView<'s, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    pub(crate) store: &'s mut LayoutStore,
    pub(crate) measure_leaf: F,
    pub(crate) leaf_parent_independent: bool,
    pub(crate) in_whole_rows_col: bool,
    pub(crate) keep_grid_info: bool,
    pub(crate) container_ctx: Option<ContainerCtx>,
    pub(crate) computed_nodes: usize,
}

impl<F> LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    #[inline(always)]
    fn slot(&self, node_id: NodeId) -> &RetainedSlot {
        &self.store.slots[u64::from(node_id) as usize]
    }

    #[inline]
    fn grid_has_oof_children(&mut self, node_id: NodeId) -> bool {
        let node_key = u64::from(node_id);
        let (start, child_len) = {
            let s = self.slot(node_id);
            (s.child_start as usize, s.child_len() as usize)
        };
        if !self.store.uniform_grids.is_empty()
            && let Some(ug) = self.store.uniform_grids.get(&node_key)
            && ug.sig.child_count == child_len
            && let Some(dirty_slice) = ug.dirty.dirty_slice()
        {
            let mut has_oof = false;
            for &ord in dirty_slice {
                #[cfg(test)]
                GRID_OOF_SCANNED_CHILDREN.with(|c| c.set(c.get().wrapping_add(1)));
                let order = ord as usize;
                if order >= child_len {
                    has_oof = true;
                    break;
                }
                let child = self.store.curr_children[start + order];
                if self.store.slots[child as usize]
                    .style
                    .position()
                    .is_out_of_flow()
                {
                    has_oof = true;
                    break;
                }
            }
            if has_oof {
                self.store.uniform_grids.remove(&node_key);
                return self.store.curr_children[start..start + child_len]
                    .iter()
                    .any(|&child| {
                        self.store.slots[child as usize]
                            .style
                            .position()
                            .is_out_of_flow()
                    });
            }
            return false;
        }
        let mut has_oof = false;
        for &child in &self.store.curr_children[start..start + child_len] {
            #[cfg(test)]
            GRID_OOF_SCANNED_CHILDREN.with(|c| c.set(c.get().wrapping_add(1)));
            if self.store.slots[child as usize]
                .style
                .position()
                .is_out_of_flow()
            {
                has_oof = true;
                break;
            }
        }
        if has_oof && !self.store.uniform_grids.is_empty() {
            self.store.uniform_grids.remove(&node_key);
        }
        has_oof
    }

    #[inline(always)]
    fn container_style(&self, node_id: NodeId) -> AspectStyle<'_> {
        let style = &self.slot(node_id).style;
        let aspect = if style.aspect_ratio().is_some() {
            self.container_ctx
                .filter(|ctx| ctx.node_id == node_id)
                .and_then(|ctx| {
                    container_aspect_override(
                        style,
                        ctx.parent_size,
                        ctx.known_dimensions,
                        ctx.sizing_mode,
                    )
                })
        } else {
            None
        };
        AspectStyle { style, aspect }
    }

    #[inline(always)]
    fn compute_child_layout_inner(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        let round_for_parent = core::mem::replace(&mut self.in_whole_rows_col, false);
        let prev_ctx = self.container_ctx.take();
        if inputs.run_mode == RunMode::PerformHiddenLayout {
            self.store.clear_box_layout(u64::from(node_id) as usize);
            let out = compute_hidden_layout(self, node_id);
            self.in_whole_rows_col = round_for_parent;
            self.container_ctx = prev_ctx;
            return out;
        }

        let mut out = compute_cached_layout(self, node_id, inputs, |view, node_id, inputs| {
            view.computed_nodes += 1;
            let idx = u64::from(node_id) as usize;
            let s = &view.store.slots[idx];
            let (display_mode, has_children, whole_col) = (
                s.style.display(),
                s.child_len() != 0,
                s.style.whole_rows_column(),
            );
            let fit_row_avail = (display_mode == Display::Flex && has_children)
                .then(|| fit_content_row_limit(&s.style, &inputs))
                .flatten();

            match (display_mode, has_children) {
                (Display::None, _) => compute_hidden_layout(view, node_id),
                (Display::Block | Display::FlowRoot | Display::Flex | Display::Grid, true) => {
                    crate::stack::maybe_grow(|| {
                        view.container_ctx = Some(ContainerCtx::new(node_id, &inputs));
                        let mut output = match display_mode {
                            Display::Block | Display::FlowRoot => {
                                let ctx = if display_mode == Display::Block {
                                    block_ctx
                                } else {
                                    None
                                };
                                if let Some(block_fn) = BLOCK_LAYOUT_HOOK.get().copied() {
                                    let mut block_view = LayoutStoreView {
                                        store: &mut *view.store,
                                        measure_leaf: &mut view.measure_leaf as LeafMeasure<'_>,
                                        leaf_parent_independent: view.leaf_parent_independent,
                                        in_whole_rows_col: view.in_whole_rows_col,
                                        keep_grid_info: view.keep_grid_info,
                                        container_ctx: view.container_ctx,
                                        computed_nodes: view.computed_nodes,
                                    };
                                    let out = block_fn(&mut block_view, node_id, inputs, ctx);
                                    view.keep_grid_info = block_view.keep_grid_info;
                                    view.container_ctx = block_view.container_ctx;
                                    view.computed_nodes = block_view.computed_nodes;
                                    out
                                } else {
                                    debug_assert!(
                                        false,
                                        "Display::Block / Display::FlowRoot container laid out without rune_taffy::register_block_layout()"
                                    );
                                    LayoutOutput::from_outer_size(Size {
                                        width: 0.0,
                                        height: 0.0,
                                    })
                                }
                            }
                            Display::Flex => {
                                view.in_whole_rows_col = whole_col;
                                let mut r =
                                    crate::flex::compute_flexbox_layout(view, node_id, inputs);
                                if let Some(avail_w) = fit_row_avail
                                    && r.size.width > avail_w
                                {
                                    let min_inputs = LayoutInput {
                                        run_mode: RunMode::ComputeSize,
                                        axis: RequestedAxis::Horizontal,
                                        available_space: Size {
                                            width: AvailableSpace::MinContent,
                                            height: inputs.available_space.height,
                                        },
                                        ..inputs
                                    };
                                    view.container_ctx =
                                        Some(ContainerCtx::new(node_id, &min_inputs));
                                    let min_w = crate::flex::compute_flexbox_layout(
                                        view, node_id, min_inputs,
                                    )
                                    .size
                                    .width;
                                    let clamped_w = r.size.width.min(avail_w.max(min_w));
                                    if clamped_w < r.size.width {
                                        if inputs.run_mode == RunMode::ComputeSize
                                            && inputs.axis == RequestedAxis::Horizontal
                                        {
                                            r = LayoutOutput::from_outer_size(Size {
                                                width: clamped_w,
                                                height: 0.0,
                                            });
                                        } else {
                                            let clamped_inputs = LayoutInput {
                                                known_dimensions: Size {
                                                    width: Some(clamped_w),
                                                    height: inputs.known_dimensions.height,
                                                },
                                                known_dimensions_are_definite: Size {
                                                    width: true,
                                                    height: inputs
                                                        .known_dimensions_are_definite
                                                        .height,
                                                },
                                                ..inputs
                                            };
                                            view.container_ctx =
                                                Some(ContainerCtx::new(node_id, &clamped_inputs));
                                            r = crate::flex::compute_flexbox_layout(
                                                view,
                                                node_id,
                                                clamped_inputs,
                                            );
                                        }
                                    }
                                }
                                view.in_whole_rows_col = false;
                                r
                            }
                            Display::Grid => {
                                if let Some(grid_fn) = CSS_GRID_HOOK.get().copied() {
                                    let mut grid_view = LayoutStoreView {
                                        store: &mut *view.store,
                                        measure_leaf: &mut view.measure_leaf as LeafMeasure<'_>,
                                        leaf_parent_independent: view.leaf_parent_independent,
                                        in_whole_rows_col: view.in_whole_rows_col,
                                        keep_grid_info: view.keep_grid_info,
                                        container_ctx: view.container_ctx,
                                        computed_nodes: view.computed_nodes,
                                    };
                                    let out = grid_fn(&mut grid_view, node_id, inputs);
                                    view.keep_grid_info = grid_view.keep_grid_info;
                                    view.container_ctx = grid_view.container_ctx;
                                    view.computed_nodes = grid_view.computed_nodes;
                                    out
                                } else {
                                    debug_assert!(
                                        false,
                                        "Display::Grid container laid out without rune_taffy::register_css_grid_layout()"
                                    );
                                    LayoutOutput::from_outer_size(Size {
                                        width: 0.0,
                                        height: 0.0,
                                    })
                                }
                            }
                            Display::None => unreachable!(),
                        };
                        view.container_ctx = None;
                        if inputs.run_mode == RunMode::PerformLayout {
                            compute_oof_layout(view, node_id, &mut output);
                        }
                        output
                    })
                }
                (_, false) => {
                    let s = &view.store.slots[idx];
                    let ctx = s.has_context().then(|| view.store.node_idx[idx] as usize);
                    (view.measure_leaf)(inputs, ctx, &s.style)
                }
            }
        });
        self.in_whole_rows_col = round_for_parent;
        self.container_ctx = prev_ctx;
        if round_for_parent
            && (inputs.run_mode == RunMode::ComputeSize
                || inputs
                    .known_dimensions
                    .height
                    .is_none_or(|h| h == h.floor()))
        {
            out.size.height = (out.size.height + 0.5).floor();
        }
        out
    }
}

impl<F> TraversePartialTree for LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    type ChildIter<'a>
        = SlotChildIter<'a>
    where
        Self: 'a;

    #[inline(always)]
    fn child_ids(&self, parent_node_id: NodeId) -> Self::ChildIter<'_> {
        let s = self.slot(parent_node_id);
        let start = s.child_start as usize;
        let end = start + s.child_len() as usize;
        SlotChildIter(self.store.curr_children[start..end].iter())
    }

    #[inline(always)]
    fn child_count(&self, parent_node_id: NodeId) -> usize {
        self.slot(parent_node_id).child_len() as usize
    }

    #[inline(always)]
    fn get_child_id(&self, parent_node_id: NodeId, child_index: usize) -> NodeId {
        let s = self.slot(parent_node_id);
        debug_assert!(child_index < s.child_len() as usize);
        let child_slot = self.store.curr_children[s.child_start as usize + child_index];
        NodeId::new(child_slot as u64)
    }
}

impl<F> TraverseTree for LayoutStoreView<'_, F> where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput
{
}

impl<F> LayoutPartialTree for LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    type CoreContainerStyle<'a>
        = &'a CompactStyle
    where
        Self: 'a;

    type CustomIdent = <Style as CoreStyle>::CustomIdent;

    #[inline(always)]
    fn get_core_container_style(&self, node_id: NodeId) -> Self::CoreContainerStyle<'_> {
        &self.slot(node_id).style
    }

    #[inline(always)]
    fn set_unrounded_layout(&mut self, node_id: NodeId, layout: &Layout) {
        self.store
            .set_box_layout(u64::from(node_id) as usize, layout);
    }

    #[inline(always)]
    fn resolve_calc_value(&self, _val: *const (), _basis: f32) -> f32 {
        0.0
    }

    #[inline(always)]
    fn compute_child_layout(&mut self, node_id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        self.compute_child_layout_inner(node_id, inputs, None)
    }
}

impl<F> LayoutContainingBlock for LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    type OofItemStyle<'a>
        = &'a CompactStyle
    where
        Self: 'a;

    #[inline(always)]
    fn get_oof_item_style(&self, node_id: NodeId) -> Self::OofItemStyle<'_> {
        &self.slot(node_id).style
    }

    #[inline(always)]
    fn clear_hoisted_children(&mut self, _node_id: NodeId) {}

    #[inline(always)]
    fn add_hoisted_children(&mut self, _node_id: NodeId, _hoisted: &[NodeId]) {}

    #[inline(always)]
    fn get_detailed_layout_info(&self, node_id: NodeId) -> &DetailedLayoutInfo {
        if self.store.grid_infos.is_empty() {
            &NONE_DETAIL
        } else {
            self.store
                .grid_infos
                .get(&u64::from(node_id))
                .unwrap_or(&NONE_DETAIL)
        }
    }
}

impl<F> CacheTree for LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    #[inline(always)]
    fn cache_get(&mut self, node_id: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        let idx = u64::from(node_id) as usize;
        let store = &mut *self.store;
        let slot = &mut store.slots[idx];
        // Custom leaf measurers receive the full `LayoutInput` (including `parent_size`), so
        // leaf slots only mask parent axes when the caller opts in via `leaf_parent_independent`.
        let allow_mask = slot.child_len() != 0 || self.leaf_parent_independent;
        let ignore_parent_w = allow_mask && slot.style.ignores_parent_width();
        let ignore_parent_h = allow_mask && slot.style.ignores_parent_height();
        slot.cache.get_masked(
            slot.cache_overflow,
            &store.cache_overflows,
            input,
            ignore_parent_w,
            ignore_parent_h,
        )
    }

    #[inline(always)]
    fn cache_store(&mut self, node_id: NodeId, input: &LayoutInput, layout_output: LayoutOutput) {
        let idx = u64::from(node_id) as usize;
        let store = &mut *self.store;
        let slot = &mut store.slots[idx];
        let allow_mask = slot.child_len() != 0 || self.leaf_parent_independent;
        let ignore_parent_w = allow_mask && slot.style.ignores_parent_width();
        let ignore_parent_h = allow_mask && slot.style.ignores_parent_height();
        slot.cache.store_masked(
            &mut slot.cache_overflow,
            &mut store.cache_overflows,
            input,
            layout_output,
            ignore_parent_w,
            ignore_parent_h,
        );
    }

    #[inline(always)]
    fn cache_clear(&mut self, node_id: NodeId) {
        let idx = u64::from(node_id) as usize;
        let store = &mut *self.store;
        let slot = &mut store.slots[idx];
        slot.cache
            .clear(&mut slot.cache_overflow, &mut store.cache_overflows);
    }
}

impl<F> LayoutBlockContainer for LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    type BlockContainerStyle<'a>
        = AspectStyle<'a>
    where
        Self: 'a;
    type BlockItemStyle<'a>
        = &'a CompactStyle
    where
        Self: 'a;

    #[inline(always)]
    fn get_block_container_style(&self, node_id: NodeId) -> Self::BlockContainerStyle<'_> {
        self.container_style(node_id)
    }

    #[inline(always)]
    fn get_block_child_style(&self, child_node_id: NodeId) -> Self::BlockItemStyle<'_> {
        &self.slot(child_node_id).style
    }

    #[inline(always)]
    fn compute_block_child_layout(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        self.compute_child_layout_inner(node_id, inputs, block_ctx)
    }
}

impl<F> LayoutFlexboxContainer for LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    type FlexboxContainerStyle<'a>
        = AspectStyle<'a>
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = FlexChildStyle<'a>
    where
        Self: 'a;

    #[inline(always)]
    fn get_flexbox_container_style(&self, node_id: NodeId) -> Self::FlexboxContainerStyle<'_> {
        self.container_style(node_id)
    }

    #[inline(always)]
    fn get_flexbox_child_style(&self, child_node_id: NodeId) -> Self::FlexboxItemStyle<'_> {
        let style = &self.slot(child_node_id).style;
        let round_height = self.in_whole_rows_col
            && !style.position().is_out_of_flow()
            && style.display() != Display::None;
        let aspect = if style.aspect_ratio().is_some() {
            self.container_ctx.and_then(|ctx| {
                let parent_style = &self.slot(ctx.node_id).style;
                flex_child_aspect_override(parent_style, ctx, style, round_height)
            })
        } else {
            None
        };
        FlexChildStyle {
            style,
            round_height,
            aspect,
        }
    }
}

impl<F> LayoutGridContainer for LayoutStoreView<'_, F>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    type GridContainerStyle<'a>
        = AspectStyle<'a>
    where
        Self: 'a;
    type GridItemStyle<'a>
        = GridChildStyle<'a>
    where
        Self: 'a;

    #[inline(always)]
    fn get_grid_container_style(&self, node_id: NodeId) -> Self::GridContainerStyle<'_> {
        self.container_style(node_id)
    }

    #[inline(always)]
    fn get_grid_child_style(&self, child_node_id: NodeId) -> Self::GridItemStyle<'_> {
        let style = &self.slot(child_node_id).style;
        let aspect = if style.aspect_ratio().is_some() {
            grid_child_aspect_override(style)
        } else {
            None
        };
        GridChildStyle { style, aspect }
    }

    #[inline(always)]
    fn set_detailed_grid_info(&mut self, node_id: NodeId, detailed_grid_info: DetailedGridInfo) {
        if self.keep_grid_info || self.store.retain_grid_info {
            self.store.grid_infos.insert(
                u64::from(node_id),
                DetailedLayoutInfo::Grid(Box::new(detailed_grid_info)),
            );
        } else if !self.store.grid_infos.is_empty() {
            self.store.grid_infos.remove(&u64::from(node_id));
        }
    }
}
