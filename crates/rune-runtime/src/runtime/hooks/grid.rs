//! Lazy `OnceLock` dispatch table for terminal cell-grid painting and accessibility tree walks
//! (`grid()`, `GridRow`, `El::grid_caret`).
//!
//! When an application never constructs a terminal grid, Thin LTO folds `GRID_HOOK.get()` to
//! `None` and dead-strips `PaintState::paint_grid` (`runtime/paint/grid.rs`) and `a11y` grid row
//! emission (`a11y::text::grid_rows`, `a11y::node::hash_grid_node`, `a11y::text::grid_sub_print`)
//! automatically with zero feature-flag friction.

use crate::a11y::{Node as AkNode, NodeId as AkId};

use super::HookSlot;
use crate::a11y::tree::Walk;
use crate::render::Instance;
use crate::runtime::semantic::SemanticView;
use rune_motion::NodeId;
use crate::runtime::paint;

/// Dispatch table for terminal [`Grid`](crate::el::grid::Grid) painting and accessibility walks.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct GridHooks {
    #[doc(hidden)] pub paint_grid: fn(
        &mut paint::state::PaintState,
        NodeId,
        crate::el::Flow,
        f32,
        &crate::el::grid::Grid,
        [f32; 4],
        [f32; 4],
        [f32; 4],
        [f32; 4],
        f32,
        &mut usize,
        &mut crate::text::TextSystem,
        &mut crate::pixels::ImageAtlas,
        &mut Vec<Instance>,
    ),
    #[doc(hidden)] pub a11y_grid_rows:
        fn(SemanticView<'_>, usize, &crate::el::grid::Grid, &Walk, &mut Vec<(AkId, AkNode)>),
    #[doc(hidden)] pub a11y_hash_grid_node: fn(&crate::el::grid::Grid, &mut rune_core::fx::FxHasher),
    #[doc(hidden)] pub a11y_grid_sub_print:
        fn(SemanticView<'_>, usize, &crate::el::grid::Grid, &Walk) -> u64,
}

static GRID_HOOK: HookSlot<GridHooks> = HookSlot::new();

#[cold]
#[inline(never)]
fn register_grid_cold() {
    GRID_HOOK.register(GridHooks {
        paint_grid: paint::state::PaintState::paint_grid,
        a11y_grid_rows: crate::a11y::text::grid_rows,
        a11y_hash_grid_node: crate::a11y::node::hash_grid_node,
        a11y_grid_sub_print: crate::a11y::text::grid_sub_print,
    });
}

/// Returns the registered terminal grid hooks, or `None` if no grid element has been constructed in
/// this process.
#[inline(always)]
#[doc(hidden)] pub fn grid() -> Option<&'static GridHooks> {
    if let Some(h) = GRID_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_GRID.load(std::sync::atomic::Ordering::Relaxed) {
        register_grid_cold();
        return GRID_HOOK.get();
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn paint_grid(
    paint: &mut paint::state::PaintState,
    node: NodeId,
    flow: crate::el::Flow,
    s: f32,
    g: &crate::el::grid::Grid,
    r: [f32; 4],
    r_exact: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
    o: f32,
    glyph_count: &mut usize,
    text: &mut crate::text::TextSystem,
    images: &mut crate::pixels::ImageAtlas,
    instances: &mut Vec<Instance>,
) {
    let Some(h) = grid() else {
        debug_assert!(false, "paint_grid dispatched without grid hook registered");
        return;
    };
    (h.paint_grid)(
        paint,
        node,
        flow,
        s,
        g,
        r,
        r_exact,
        clip,
        fade,
        o,
        glyph_count,
        text,
        images,
        instances,
    );
}

#[inline]
#[doc(hidden)] pub fn a11y_grid_rows(
    view: SemanticView<'_>,
    i: usize,
    g: &crate::el::grid::Grid,
    w: &Walk,
    out: &mut Vec<(AkId, AkNode)>,
) {
    let Some(h) = grid() else {
        debug_assert!(
            false,
            "a11y_grid_rows dispatched without grid hook registered"
        );
        return;
    };
    (h.a11y_grid_rows)(view, i, g, w, out);
}

#[inline]
#[doc(hidden)] pub fn a11y_hash_grid_node(g: &crate::el::grid::Grid, hasher: &mut rune_core::fx::FxHasher) {
    let Some(h) = grid() else {
        debug_assert!(
            false,
            "a11y_hash_grid_node dispatched without grid hook registered"
        );
        return;
    };
    (h.a11y_hash_grid_node)(g, hasher);
}

#[inline]
#[doc(hidden)] pub fn a11y_grid_sub_print(
    view: SemanticView<'_>,
    i: usize,
    g: &crate::el::grid::Grid,
    w: &Walk,
) -> u64 {
    let Some(h) = grid() else {
        debug_assert!(
            false,
            "a11y_grid_sub_print dispatched without grid hook registered"
        );
        return 0;
    };
    (h.a11y_grid_sub_print)(view, i, g, w)
}
