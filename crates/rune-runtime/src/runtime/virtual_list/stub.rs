//! Thin compile-time stub for `runtime::virtual_list`, `runtime::virtual_items`, and
//! `runtime::commit::measure::virtuals` when the `virtual-list` feature is disabled outside
//! unit-test builds.
//!
//! Keeps all public `El`/`Tx`/`Runtime` APIs, `VIRTUAL_HOOK` dispatch signatures, and
//! non-virtual `El::growth` row-reorder animations (`runtime::motion::reorder::Reorder`) intact
//! while omitting virtual windowing, fill pacing, enclosing-growth projection, and
//! resize-proportion modules. Virtual-row text selection (`virtual_list/selection.rs`) stays
//! mounted separately by `runtime::selection::selectable`.

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments)]

use std::ops::Range;

use crate::el::virtual_list::VirtualList;
use crate::el::{El, InputSpec, Tx};
use crate::growth::GrowTrack;
use crate::input::key_diagnostics::KeyDiagnostics;
use crate::runtime::motion::reorder::Reorder;
use crate::runtime::motion::tracks::MotionState;
use crate::runtime::types;
use crate::runtime::types::NodePath;
use crate::runtime::{
    AppDriver, HashMap, HashSet, Measurement, Node, NodeId, NodeIndex, RuntimeCore, ScrollRequest,
    ScrollReveal, ScrollState, Stack, ViewDriver,
};

type Grows = HashMap<NodeId, GrowTrack>;
type Scrolls = HashMap<NodeId, ScrollState>;
type PathIds = HashMap<NodePath, NodeId>;
type VL = VirtualList;

/// Warns when a virtualized container is flattened with the `virtual-list` feature disabled.
#[cold]
#[inline(never)]
pub(crate) fn warn_feature_disabled(path: &str, el: &El, virtual_items: bool) {
    let lazy = virtual_items || el.cold.virtual_rows.is_some();
    #[cfg(debug_assertions)]
    {
        let site = if virtual_items {
            el.cold.virtual_items_source
        } else {
            el.cold.virtual_source
        };
        crate::runtime::tooling_hooks::virtual_list_feature_disabled(path, site, lazy);
    }
    #[cfg(not(debug_assertions))]
    {
        crate::runtime::tooling_hooks::warn_virtual_list_disabled_once(path, lazy);
    }
}

#[doc(hidden)] pub mod enclosing_growth {
    use super::{MotionState, Node, Tx, VL, types};

    #[derive(Clone, Copy, Debug, Default)]
    #[doc(hidden)] pub struct EnclosingGrowthProjection {
        #[doc(hidden)] pub unsettled: bool,
        #[doc(hidden)] pub dy: f64,
    }

    #[derive(Clone, Copy)]
    pub enum TreeGrowthMode<'a> {
        Applied,
        PreApply {
            tx: Option<&'a Tx>,
            first: bool,
            reduced_motion: bool,
            viewport: (f32, f32),
            geom: types::NodeGeom<'a>,
        },
    }

    pub fn at_in_tree(
        _: &[Node],
        _: types::NodeGeom<'_>,
        _: usize,
        _: usize,
        _: Option<&MotionState>,
        _: &VL,
        _: f64,
        _: bool,
        _: TreeGrowthMode<'_>,
    ) -> (f64, bool) {
        (0.0, false)
    }

    pub fn locate_in_tree(
        _: &[Node],
        _: types::NodeGeom<'_>,
        _: usize,
        _: usize,
        _: Option<&MotionState>,
        _: &mut VL,
        _: f64,
        _: bool,
        _: TreeGrowthMode<'_>,
    ) -> (f64, bool) {
        (0.0, false)
    }

    #[doc(hidden)] pub fn project_in_tree_state(
        _: &types::TreeState,
        _: types::NodeGeom<'_>,
        _: usize,
        _: usize,
        _: &MotionState,
        _: TreeGrowthMode<'_>,
    ) -> EnclosingGrowthProjection {
        EnclosingGrowthProjection::default()
    }

    #[doc(hidden)] pub fn at_in_tree_state(
        _: &types::TreeState,
        _: types::NodeGeom<'_>,
        _: usize,
        _: usize,
        _: Option<&MotionState>,
        _: &VL,
        _: f64,
        _: bool,
        _: TreeGrowthMode<'_>,
    ) -> (f64, bool) {
        (0.0, false)
    }

    #[doc(hidden)] pub fn locate_in_tree_state(
        _: &types::TreeState,
        _: types::NodeGeom<'_>,
        _: usize,
        _: usize,
        _: Option<&MotionState>,
        _: &mut VL,
        _: f64,
        _: bool,
        _: TreeGrowthMode<'_>,
    ) -> (f64, bool) {
        (0.0, false)
    }
}

#[doc(hidden)]
pub mod window {
    use super::{MotionState, Node, NodeIndex, VL, types};

    #[inline]
    #[doc(hidden)]
    pub fn extend_for_active_growth(
        _: &mut VL,
        _: Option<usize>,
        _: &[Node],
        _: &NodeIndex,
        _: Option<&MotionState>,
        _: f64,
        _: bool,
    ) {
    }

    #[inline]
    #[doc(hidden)]
    pub fn extend_for_active_growth_tree(
        _: &mut VL,
        _: Option<usize>,
        _: &types::TreeState,
        _: &NodeIndex,
        _: Option<&MotionState>,
        _: f64,
        _: bool,
    ) {
    }
}

#[doc(hidden)] pub mod fill {
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    #[doc(hidden)] pub struct Fill;

    impl Fill {
        #[inline]
        pub fn resuming(&self, _: f64) -> bool {
            false
        }
        #[inline]
        pub fn is_idle_waiting_before(&self, _: f64) -> bool {
            false
        }
        #[inline]
        pub fn is_active(&self) -> bool {
            false
        }
    }
}

#[doc(hidden)] pub mod row_reorder {
    #[doc(hidden)] pub use crate::runtime::motion::reorder::Reorder;

    pub mod handoff {
        use super::super::{Grows, NodeId, Scrolls};
        use rune_motion::Scene;

        #[derive(Clone, Copy, Debug, Default)]
        pub struct Handoff;

        impl Handoff {
            #[inline]
            pub fn row(&self) -> Option<NodeId> {
                None
            }
            #[inline]
            pub fn sync_row_heights(&mut self, _: &Grows) {}
            #[inline]
            pub fn place(
                &mut self,
                _: &mut Grows,
                _: &mut Scene,
                _: &mut crate::runtime::types::TreeState,
                _: &rune_layout::LayoutEngine,
                _: &mut Scrolls,
            ) -> bool {
                false
            }
        }
    }

    pub mod joined {
        #[derive(Clone, Copy, Debug)]
        pub struct Seam;
    }

    #[derive(Clone, Copy)]
    pub struct LiveRow {
        pub ink: bool,
        pub shift: Option<f32>,
        pub joins: bool,
    }
}

#[doc(hidden)] pub mod items_stub {
    use std::borrow::Borrow;
    use std::ops::Deref;
    use std::rc::Rc;

    use super::{El, HashMap, HashSet, KeyDiagnostics, types};
    use crate::VirtualItems;
    use crate::el::el;

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    #[doc(hidden)] pub enum ItemKey {}

    impl ItemKey {
        #[doc(hidden)] pub fn as_str(&self) -> &str {
            match *self {}
        }
    }
    impl Deref for ItemKey {
        type Target = str;
        fn deref(&self) -> &str {
            match *self {}
        }
    }
    impl Borrow<str> for ItemKey {
        fn borrow(&self) -> &str {
            match *self {}
        }
    }
    impl AsRef<str> for ItemKey {
        fn as_ref(&self) -> &str {
            match *self {}
        }
    }

    #[derive(Clone)]
    #[doc(hidden)] pub struct ItemContainer;

    impl ItemContainer {
        #[doc(hidden)] pub fn wants_window(&self, _: &str, _: Option<&str>) -> bool {
            false
        }
    }

    pub struct ItemsPlan {
        pub path: String,
        pub old_idx: usize,
        pub mounted_items: HashMap<ItemKey, usize>,
        pub next_mounted: Vec<ItemKey>,
        pub source: Rc<dyn VirtualItems>,
        pub built_items: Vec<(usize, El)>,
    }

    #[derive(Default)]
    #[doc(hidden)] pub struct VirtualItemsState;

    #[doc(hidden)] pub fn build_item_el(
        _: &dyn VirtualItems,
        _: &str,
        _: &str,
        _: &mut KeyDiagnostics,
    ) -> El {
        el()
    }

    impl VirtualItemsState {
        pub fn rest(&mut self) {}
        #[doc(hidden)] pub fn is_empty(&self) -> bool {
            true
        }
        #[doc(hidden)] pub fn iter(&self) -> impl Iterator<Item = (&String, &ItemContainer)> {
            std::iter::empty()
        }
        #[doc(hidden)] pub fn keys(&self) -> impl Iterator<Item = &String> {
            std::iter::empty()
        }
        pub fn mounted_keys(&self, _: &str) -> impl Iterator<Item = &str> {
            std::iter::empty()
        }
        #[doc(hidden)] pub fn plan_remounts(
            &mut self,
            _: &types::TreeState,
            _: Option<&str>,
            _: &mut KeyDiagnostics,
            _: &mut HashSet<String>,
            _: impl FnMut(&str) -> bool,
        ) -> Vec<ItemsPlan> {
            Vec::new()
        }
        #[doc(hidden)] pub fn commit_staged(&mut self) -> bool {
            false
        }
        pub fn snapshot_under(&self, _: impl FnMut(&str) -> bool) -> Vec<(String, ItemContainer)> {
            Vec::new()
        }
        pub fn restore_under(
            &mut self,
            _: impl FnMut(&str) -> bool,
            _: Vec<(String, ItemContainer)>,
        ) {
        }
        #[doc(hidden)] pub fn clear_staged(&mut self) {}
        #[doc(hidden)] pub fn retain_matching(&mut self, _: impl FnMut(&str) -> bool) {}
        #[doc(hidden)] pub fn reset_fill(&mut self) {}
        #[doc(hidden)] pub fn fill_resuming(&self, _: f64) -> bool {
            false
        }
    }
}

#[doc(hidden)] pub mod measure_stub {
    use std::marker::PhantomData;

    use super::{El, HashMap, InputSpec, NodeId};

    pub mod nested_anchor {
        use super::super::{HashMap, VL};

        pub fn list_may_own_anchor(_: &HashMap<String, VL>, _: &str, _: bool, _: f64) -> bool {
            false
        }
    }

    pub mod resize_proportion {
        #[derive(Clone, Default)]
        pub struct ResizeProportions;

        impl ResizeProportions {
            #[inline]
            pub fn rest(&mut self) {}
            #[inline]
            pub fn is_empty(&self) -> bool {
                true
            }
        }
    }

    #[derive(Clone, Copy)]
    pub struct ScrollCtx<'a>(PhantomData<&'a str>);

    pub fn collect_virtual_inputs(
        _: &El,
        _: &str,
        _: usize,
        _: bool,
        _: bool,
        _: &mut HashMap<String, Box<InputSpec>>,
    ) {
    }
    pub fn collect_virtual_focus(
        _: &El,
        _: &crate::el::virtual_list::RowKey,
        _: &crate::runtime::input::focus::virtual_focus::CollectVirtualFocusCtx<'_>,
        _: &mut Option<Box<crate::runtime::input::focus::virtual_focus::VirtualFocus>>,
    ) {
    }
    pub fn set_uniform_grid_cell_h(_: Option<(NodeId, u64, u32)>) {}
    pub fn fixed_uniform_cell_height(_: &El) -> Option<f32> {
        None
    }
}

impl Measurement<'_> {
    #[inline]
    #[doc(hidden)] pub fn measure_virtuals_matching(
        &mut self,
        _: &crate::runtime::LayoutEngine,
        _: bool,
        _: Option<&Tx>,
        _: impl FnMut(&str) -> bool,
    ) -> bool {
        false
    }
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn note_drawn_rows(&mut self) {}
    #[inline]
    #[doc(hidden)] pub fn virtual_viewport_uncovered(&self) -> bool {
        false
    }
    #[inline]
    #[doc(hidden)] pub fn wants_window(&self, _: &str, _: &VL) -> bool {
        false
    }
    #[inline]
    #[doc(hidden)] pub fn has_unhydrated_virtual_prefix(&self) -> bool {
        false
    }
    #[inline]
    #[doc(hidden)] pub fn hydrate_virtual_prefix_to(&mut self, _: &dyn ViewDriver, _: &str, _: usize) {}
    #[inline]
    #[doc(hidden)] pub fn hydrate_all_virtual_prefixes(&mut self, _: &dyn ViewDriver) {}
    #[inline]
    #[doc(hidden)] pub fn hydrate_virtual_prefixes_for_offsets(
        &mut self,
        _: &mut dyn AppDriver,
        _: &[ScrollRequest],
    ) {
    }
    #[inline]
    #[doc(hidden)] pub fn hydrate_virtual_prefixes_for_reveal(
        &mut self,
        _: &mut dyn AppDriver,
        _: &ScrollReveal,
    ) {
    }
    #[inline]
    #[doc(hidden)] pub fn live_row(
        &self,
        _: &Node,
        _: &Reorder,
        _: bool,
        _: bool,
        _: &VL,
        _: &Range<usize>,
    ) -> Option<(NodeId, row_reorder::LiveRow)> {
        None
    }
    #[inline]
    #[doc(hidden)] pub fn live_tail(
        &self,
        _: &types::OldTreeView<'_>,
        _: types::NodeGeom<'_>,
        _: types::NodeGeom<'_>,
        _: usize,
        _: &Tx,
        _: &mut Stack,
    ) -> Option<Range<usize>> {
        None
    }
    #[inline]
    #[doc(hidden)] pub fn join_live_rows(
        &self,
        _: &mut Stack,
        _: &types::OldTreeView<'_>,
        _: types::NodeGeom<'_>,
        _: &[usize],
        _: &VL,
        _: &Range<usize>,
    ) {
    }
    #[inline]
    #[doc(hidden)] pub fn place_joined_rows(&mut self) {}
    #[inline]
    #[doc(hidden)] pub fn capture_resize_proportions(&mut self, _: &Tx) {}
    #[inline]
    #[doc(hidden)] pub fn finish_resize_proportions(&mut self) {}
    #[inline]
    #[doc(hidden)] pub fn track_focused_rows(&mut self) {}
}
