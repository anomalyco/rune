//! Lazy `OnceLock` dispatch sub-tables for terminal cell-grid painting and accessibility tree
//! walks (`grid()`, `GridRow`, `El::grid_caret`).
//!
//! When an application never constructs a terminal grid, Thin LTO folds `GRID_HOOK.get()` to
//! `None` and dead-strips `PaintState::paint_grid` (`runtime/paint/grid.rs`) and `a11y` grid row
//! emission (`a11y::text::grid_rows`, `a11y::node::hash_grid_node`, `a11y::text::grid_sub_print`)
//! automatically with zero feature-flag friction. Paint and accessibility handlers live in
//! dedicated `OnceLock` sub-tables (`GRID_PAINT_HOOK`, `GRID_A11Y_HOOK`) populated before the
//! primary `GRID_HOOK` gate is published.

use std::sync::OnceLock;

use rune_motion::NodeId;

use super::HookSlot;
use crate::a11y::tree::Walk;
use crate::a11y::{Node as AkNode, NodeId as AkId};
use crate::render::Instance;
use crate::runtime::paint;
use crate::runtime::semantic::SemanticView;

/// Marker stored in `GRID_HOOK` once both companion grid sub-tables have been published.
#[doc(hidden)]
pub struct GridHooks;

/// Paint sub-table for terminal [`Grid`](crate::el::grid::Grid) rendering.
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct GridPaintHooks {
    #[doc(hidden)]
    pub paint_grid: fn(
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
}

/// Accessibility sub-table for terminal [`Grid`](crate::el::grid::Grid) tree walks.
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct GridA11yHooks {
    #[doc(hidden)]
    pub a11y_grid_rows:
        fn(SemanticView<'_>, usize, &crate::el::grid::Grid, &Walk, &mut Vec<(AkId, AkNode)>),
    #[doc(hidden)]
    pub a11y_hash_grid_node: fn(&crate::el::grid::Grid, &mut rune_core::fx::FxHasher),
    #[doc(hidden)]
    pub a11y_grid_sub_print: fn(SemanticView<'_>, usize, &crate::el::grid::Grid, &Walk) -> u64,
}

static GRID_PAINT_HOOK: OnceLock<GridPaintHooks> = OnceLock::new();
static GRID_PAINT_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();
static GRID_A11Y_HOOK: OnceLock<GridA11yHooks> = OnceLock::new();
static GRID_A11Y_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();
static DEFAULT_GRID_A11Y: GridA11yHooks = GridA11yHooks {
    a11y_grid_rows: |_, _, _, _, _| {},
    a11y_hash_grid_node: |_, _| {},
    a11y_grid_sub_print: |_, _, _, _| 0,
};
static GRID_HOOK: HookSlot<GridHooks> = HookSlot::new();

/// Registers the terminal grid paint sub-table; the first registration wins.
#[inline]
#[doc(hidden)]
pub fn register_grid_paint(hooks: GridPaintHooks) {
    GRID_PAINT_HOOK.set(hooks).ok();
}

/// Registers the lazy bootstrap populating `GRID_PAINT_HOOK` when grids initialize; the first
/// registration wins.
#[inline]
#[doc(hidden)]
pub fn register_grid_paint_bootstrap(boot: fn()) {
    GRID_PAINT_BOOTSTRAP.set(boot).ok();
}

/// Registers the terminal grid accessibility sub-table; the first registration wins.
#[inline]
#[doc(hidden)]
pub fn register_grid_a11y(hooks: GridA11yHooks) {
    GRID_A11Y_HOOK.set(hooks).ok();
}

/// Registers the lazy bootstrap populating `GRID_A11Y_HOOK` when grids initialize; the first
/// registration wins.
#[inline]
#[doc(hidden)]
pub fn register_grid_a11y_bootstrap(boot: fn()) {
    GRID_A11Y_BOOTSTRAP.set(boot).ok();
}

#[cold]
#[inline(never)]
fn ensure_grid_paint() {
    if GRID_PAINT_HOOK.get().is_some() {
        return;
    }
    if let Some(boot) = GRID_PAINT_BOOTSTRAP.get() {
        boot();
        if GRID_PAINT_HOOK.get().is_some() {
            return;
        }
    }
    // Temporary default bootstrap until `rune-runtime-paint` is extracted into its own crate.
    register_grid_paint(GridPaintHooks {
        paint_grid: paint::state::PaintState::paint_grid,
    });
}

#[cold]
#[inline(never)]
fn ensure_grid_a11y() {
    if GRID_A11Y_HOOK.get().is_some() {
        return;
    }
    if GRID_A11Y_BOOTSTRAP.get().is_none() {
        crate::runtime::host_hooks::ensure_el_hooks();
        if GRID_A11Y_HOOK.get().is_some() {
            return;
        }
    }
    if let Some(boot) = GRID_A11Y_BOOTSTRAP.get() {
        boot();
    }
}

#[cold]
#[inline(never)]
fn register_grid_cold() {
    // Publish companion sub-tables before `GRID_HOOK` so any concurrent reader observing
    // `GRID_HOOK` also observes both paint and accessibility handlers.
    ensure_grid_paint();
    ensure_grid_a11y();
    GRID_HOOK.register(GridHooks);
}

#[cold]
#[inline(never)]
fn grid_a11y_cold() -> &'static GridA11yHooks {
    ensure_grid_a11y();
    GRID_A11Y_HOOK.get().unwrap_or(&DEFAULT_GRID_A11Y)
}

#[inline(always)]
fn grid_a11y() -> Option<&'static GridA11yHooks> {
    if let Some(h) = GRID_A11Y_HOOK.get() {
        return Some(h);
    }
    // `GRID_HOOK` only guards whether a grid widget exists; if it was published before
    // `GRID_A11Y_BOOTSTRAP` was registered, retry the companion slot without poisoning it.
    grid()?;
    Some(grid_a11y_cold())
}

/// Returns the registered terminal grid marker, or `None` if no grid element has been constructed
/// in this process.
#[inline(always)]
#[doc(hidden)]
pub fn grid() -> Option<&'static GridHooks> {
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
#[doc(hidden)]
pub fn paint_grid(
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
    let Some(h) = grid().and_then(|_| GRID_PAINT_HOOK.get()) else {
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
#[doc(hidden)]
pub fn a11y_grid_rows(
    view: SemanticView<'_>,
    i: usize,
    g: &crate::el::grid::Grid,
    w: &Walk,
    out: &mut Vec<(AkId, AkNode)>,
) {
    let Some(h) = grid_a11y() else {
        debug_assert!(
            false,
            "a11y_grid_rows dispatched without grid hook registered"
        );
        return;
    };
    (h.a11y_grid_rows)(view, i, g, w, out);
}

#[inline]
#[doc(hidden)]
pub fn a11y_hash_grid_node(g: &crate::el::grid::Grid, hasher: &mut rune_core::fx::FxHasher) {
    let Some(h) = grid_a11y() else {
        debug_assert!(
            false,
            "a11y_hash_grid_node dispatched without grid hook registered"
        );
        return;
    };
    (h.a11y_hash_grid_node)(g, hasher);
}

#[inline]
#[doc(hidden)]
pub fn a11y_grid_sub_print(
    view: SemanticView<'_>,
    i: usize,
    g: &crate::el::grid::Grid,
    w: &Walk,
) -> u64 {
    let Some(h) = grid_a11y() else {
        debug_assert!(
            false,
            "a11y_grid_sub_print dispatched without grid hook registered"
        );
        return 0;
    };
    (h.a11y_grid_sub_print)(view, i, g, w)
}
