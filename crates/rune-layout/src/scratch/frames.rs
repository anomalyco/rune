//! Typed LIFO side-stacks backing [`SolveFrame`] so container resume states step in place.

use core::mem::size_of;

use crate::flex::cull::CullResumeState;
use crate::flex::{FastColResumeState, FastRowResumeState, FlexResumeState};
#[cfg(any(feature = "css-grid", test))]
use crate::grid::GridResumeState;
#[cfg(any(feature = "block-layout", test))]
use crate::solver::block::BlockResumeState;
use crate::solver::oof::OofResumeState;
use crate::solver::{FramePhase, SolveFrame};
use crate::types::LayoutOutput;

use super::shrink_scratch_vec;
/// Saved first-pass output for a fit-content flex row running a `MinContent` width probe.
#[derive(Debug, Clone)]
pub(crate) struct FlexFitMinState {
    pub(crate) first_out: LayoutOutput,
    pub(crate) avail_w: f32,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn push_phase<T>(vec: &mut Vec<T>, peak: &mut usize, val: T) -> u32 {
    let idx = vec.len();
    assert!(idx < u32::MAX as usize);
    vec.push(val);
    *peak = (*peak).max(idx + 1);
    idx as u32
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn pop_phase_slot<T>(vec: &mut Vec<T>, idx: u32) {
    debug_assert_eq!(vec.len(), idx as usize + 1);
    vec.pop();
}

/// Typed LIFO side-stacks backing the compact [`SolveFrame`] work stack so container resume
/// states step in place without copying across `push`/`pop` or bloating [`SolveFrame`].
pub(crate) struct FrameStacks {
    pub(crate) work: Vec<SolveFrame>,
    pub(crate) fast_col: Vec<FastColResumeState>,
    pub(crate) fast_row: Vec<FastRowResumeState>,
    pub(crate) cull: Vec<CullResumeState>,
    pub(crate) flex: Vec<FlexResumeState>,
    pub(crate) fit_min: Vec<FlexFitMinState>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid: Vec<GridResumeState>,
    #[cfg(any(feature = "block-layout", test))]
    pub(crate) block: Vec<BlockResumeState>,
    pub(crate) oof: Vec<OofResumeState>,
    peak_work: usize,
    peak_fast_col: usize,
    peak_fast_row: usize,
    peak_cull: usize,
    peak_flex: usize,
    peak_fit_min: usize,
    #[cfg(any(feature = "css-grid", test))]
    peak_grid: usize,
    #[cfg(any(feature = "block-layout", test))]
    peak_block: usize,
    peak_oof: usize,
}

impl Default for FrameStacks {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl FrameStacks {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            work: Vec::new(),
            fast_col: Vec::new(),
            fast_row: Vec::new(),
            cull: Vec::new(),
            flex: Vec::new(),
            fit_min: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid: Vec::new(),
            #[cfg(any(feature = "block-layout", test))]
            block: Vec::new(),
            oof: Vec::new(),
            peak_work: 0,
            peak_fast_col: 0,
            peak_fast_row: 0,
            peak_cull: 0,
            peak_flex: 0,
            peak_fit_min: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid: 0,
            #[cfg(any(feature = "block-layout", test))]
            peak_block: 0,
            peak_oof: 0,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_work(&mut self, frame: SolveFrame) {
        self.work.push(frame);
        self.peak_work = self.peak_work.max(self.work.len());
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_fast_col(&mut self, st: FastColResumeState) -> FramePhase {
        FramePhase::FastCol(push_phase(&mut self.fast_col, &mut self.peak_fast_col, st))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_fast_row(&mut self, st: FastRowResumeState) -> FramePhase {
        FramePhase::FastRow(push_phase(&mut self.fast_row, &mut self.peak_fast_row, st))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_cull(&mut self, st: CullResumeState) -> FramePhase {
        FramePhase::Cull(push_phase(&mut self.cull, &mut self.peak_cull, st))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_flex(&mut self, st: FlexResumeState) -> FramePhase {
        FramePhase::Flex(push_phase(&mut self.flex, &mut self.peak_flex, st))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_fit_min(&mut self, st: FlexFitMinState) -> FramePhase {
        FramePhase::FlexFitMin(push_phase(&mut self.fit_min, &mut self.peak_fit_min, st))
    }

    #[cfg(any(feature = "css-grid", test))]
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_grid(&mut self, st: GridResumeState) -> FramePhase {
        FramePhase::Grid(push_phase(&mut self.grid, &mut self.peak_grid, st))
    }

    #[cfg(any(feature = "block-layout", test))]
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_block(&mut self, st: BlockResumeState) -> FramePhase {
        FramePhase::Block(push_phase(&mut self.block, &mut self.peak_block, st))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn push_oof(&mut self, st: OofResumeState) -> FramePhase {
        FramePhase::Oof(push_phase(&mut self.oof, &mut self.peak_oof, st))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn pop_phase(&mut self, phase: FramePhase) {
        match phase {
            FramePhase::FastCol(i) => pop_phase_slot(&mut self.fast_col, i),
            FramePhase::FastRow(i) => pop_phase_slot(&mut self.fast_row, i),
            FramePhase::Cull(i) => pop_phase_slot(&mut self.cull, i),
            FramePhase::Flex(i) => pop_phase_slot(&mut self.flex, i),
            FramePhase::FlexFitMin(i) => pop_phase_slot(&mut self.fit_min, i),
            FramePhase::FlexFitClamp => {}
            #[cfg(any(feature = "css-grid", test))]
            FramePhase::Grid(i) => pop_phase_slot(&mut self.grid, i),
            #[cfg(any(feature = "block-layout", test))]
            FramePhase::Block(i) => pop_phase_slot(&mut self.block, i),
            FramePhase::Oof(i) => pop_phase_slot(&mut self.oof, i),
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        #[cfg(any(feature = "css-grid", test))]
        if !self.grid.is_empty() {
            return false;
        }
        #[cfg(any(feature = "block-layout", test))]
        if !self.block.is_empty() {
            return false;
        }
        self.work.is_empty()
            && self.fast_col.is_empty()
            && self.fast_row.is_empty()
            && self.cull.is_empty()
            && self.flex.is_empty()
            && self.fit_min.is_empty()
            && self.oof.is_empty()
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.work.clear();
        self.fast_col.clear();
        self.fast_row.clear();
        self.cull.clear();
        self.flex.clear();
        self.fit_min.clear();
        #[cfg(any(feature = "css-grid", test))]
        self.grid.clear();
        #[cfg(any(feature = "block-layout", test))]
        self.block.clear();
        self.oof.clear();
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        #[cfg(any(feature = "css-grid", test))]
        let grid_bytes = self.grid.capacity() * size_of::<GridResumeState>();
        #[cfg(not(any(feature = "css-grid", test)))]
        let grid_bytes = 0;
        #[cfg(any(feature = "block-layout", test))]
        let block_bytes = self.block.capacity() * size_of::<BlockResumeState>();
        #[cfg(not(any(feature = "block-layout", test)))]
        let block_bytes = 0;
        self.work.capacity() * size_of::<SolveFrame>()
            + self.fast_col.capacity() * size_of::<FastColResumeState>()
            + self.fast_row.capacity() * size_of::<FastRowResumeState>()
            + self.cull.capacity() * size_of::<CullResumeState>()
            + self.flex.capacity() * size_of::<FlexResumeState>()
            + self.fit_min.capacity() * size_of::<FlexFitMinState>()
            + self.oof.capacity() * size_of::<OofResumeState>()
            + grid_bytes
            + block_bytes
    }

    pub(crate) fn trim(&mut self) {
        shrink_scratch_vec(&mut self.work, &mut self.peak_work, 32);
        shrink_scratch_vec(&mut self.fast_col, &mut self.peak_fast_col, 16);
        shrink_scratch_vec(&mut self.fast_row, &mut self.peak_fast_row, 16);
        shrink_scratch_vec(&mut self.cull, &mut self.peak_cull, 4);
        shrink_scratch_vec(&mut self.flex, &mut self.peak_flex, 16);
        shrink_scratch_vec(&mut self.fit_min, &mut self.peak_fit_min, 4);
        #[cfg(any(feature = "css-grid", test))]
        shrink_scratch_vec(&mut self.grid, &mut self.peak_grid, 8);
        #[cfg(any(feature = "block-layout", test))]
        shrink_scratch_vec(&mut self.block, &mut self.peak_block, 8);
        shrink_scratch_vec(&mut self.oof, &mut self.peak_oof, 8);
    }
}
