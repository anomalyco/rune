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
#[derive(Clone, Copy)]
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
        crate::Color,
        Option<crate::Color>,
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

#[doc(hidden)]
pub const DEFAULT_GRID_PAINT_HOOKS: GridPaintHooks = GridPaintHooks {
    paint_grid: |_, _, _, _, _, _, _, _, _, _, _, _, _, _, _, _| {},
};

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
    if GRID_PAINT_BOOTSTRAP.get().is_none() {
        crate::runtime::host_hooks::ensure_el_hooks();
        if GRID_PAINT_HOOK.get().is_some() {
            return;
        }
    }
    if let Some(boot) = GRID_PAINT_BOOTSTRAP.get() {
        boot();
    }
}

/// Ensures the grid paint hook is bootstrapped if available, preserving `None` if unset rather
/// than substituting a silent no-op (matching `grid_a11y_cold`).
#[cold]
#[inline(never)]
fn grid_paint_cold() -> Option<&'static GridPaintHooks> {
    ensure_grid_paint();
    GRID_PAINT_HOOK.get()
}

#[inline(always)]
fn grid_paint() -> Option<&'static GridPaintHooks> {
    grid()?;
    if let Some(h) = GRID_PAINT_HOOK.get() {
        return Some(h);
    }
    grid_paint_cold()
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
fn grid_a11y_cold() -> Option<&'static GridA11yHooks> {
    ensure_grid_a11y();
    GRID_A11Y_HOOK.get()
}

#[inline(always)]
fn grid_a11y() -> Option<&'static GridA11yHooks> {
    // Guard strictly behind `grid()?` first so Thin LTO strips the companion lookup when no
    // grid widget is used; once active, retry a missing companion slot without poisoning it and
    // preserve `None` if still unset.
    grid()?;
    if let Some(h) = GRID_A11Y_HOOK.get() {
        return Some(h);
    }
    grid_a11y_cold()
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
    default_color: crate::Color,
    caret_color: Option<crate::Color>,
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
    let Some(h) = grid_paint() else {
        debug_assert!(
            false,
            "paint_grid dispatched without grid paint hook registered (enable the `terminal-grid` feature)"
        );
        return;
    };
    (h.paint_grid)(
        paint,
        node,
        flow,
        s,
        g,
        default_color,
        caret_color,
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

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::{Color, Cx, El, Env, Runtime, el};

    const CHILD_ENV: &str = "RUNE_GRID_PAINT_HOOK_CHILD";
    const TEST_NAME: &str = "runtime::hooks::grid::tests::grid_paint_hook_dispatch";

    fn test_runtime() -> Runtime<()> {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            el()
        }
        Runtime::new((), view, (100.0, 100.0), Env::new(false, 1.0))
    }

    fn test_grid() -> crate::el::grid::Grid {
        crate::el::grid::Grid {
            cols: 4,
            cell: [8.0, 16.0],
            rows: Vec::new(),
            caret: None,
        }
    }

    fn invoke_paint_grid(rt: &mut Runtime<()>, g: &crate::el::grid::Grid) {
        let core = rt.core_mut();
        let mut glyphs = 0usize;
        paint_grid(
            &mut core.paint,
            NodeId(1),
            crate::el::Flow::Ltr,
            1.0,
            g,
            Color::WHITE,
            None,
            [0.0, 0.0, 32.0, 16.0],
            [0.0, 0.0, 32.0, 16.0],
            [0.0, 0.0, 100.0, 100.0],
            [0.0; 4],
            1.0,
            &mut glyphs,
            &mut core.text,
            &mut core.images,
            &mut core.instances,
        );
    }

    fn run_child(case: &str) {
        match case {
            "unregistered" => {
                let _grid = crate::el::grid::grid(4, 8.0, 16.0, Vec::new());
                assert!(
                    grid().is_some(),
                    "constructing a grid must latch `USED_GRID` and publish `GRID_HOOK`"
                );
                assert!(
                    grid_paint_cold().is_none(),
                    "missing grid paint hook must return `None` from `grid_paint_cold`"
                );
                assert!(
                    grid_paint().is_none(),
                    "missing grid paint hook must return `None` from `grid_paint`"
                );
                let mut rt = test_runtime();
                let g = test_grid();
                #[cfg(debug_assertions)]
                {
                    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        invoke_paint_grid(&mut rt, &g);
                    }))
                    .expect_err("paint_grid must debug_assert when grid paint hook is unregistered");
                    let msg = err
                        .downcast_ref::<&str>()
                        .copied()
                        .or_else(|| err.downcast_ref::<String>().map(String::as_str))
                        .unwrap_or("");
                    assert!(
                        msg.contains("terminal-grid"),
                        "expected debug_assert message to mention `terminal-grid`, got: {msg:?}"
                    );
                }
                #[cfg(not(debug_assertions))]
                {
                    invoke_paint_grid(&mut rt, &g);
                }
            }
            "registered" => {
                static CALLS: AtomicUsize = AtomicUsize::new(0);
                register_grid_paint(GridPaintHooks {
                    paint_grid: |_, _, _, _, _, _, _, _, _, _, _, _, _, _, _, _| {
                        CALLS.fetch_add(1, Ordering::Relaxed);
                    },
                });
                let _grid = crate::el::grid::grid(4, 8.0, 16.0, Vec::new());
                assert!(
                    grid().is_some(),
                    "constructing a grid must latch `USED_GRID` and publish `GRID_HOOK`"
                );
                assert!(
                    grid_paint().is_some(),
                    "registered grid paint hook must be returned by `grid_paint`"
                );
                let mut rt = test_runtime();
                let g = test_grid();
                invoke_paint_grid(&mut rt, &g);
                assert_eq!(CALLS.load(Ordering::Relaxed), 1);
            }
            other => panic!("unknown grid paint hook test case `{other}`"),
        }
    }

    #[test]
    fn grid_paint_hook_dispatch() {
        if let Some(case) = crate::env::var(CHILD_ENV) {
            run_child(&case);
            return;
        }
        let exe = std::env::current_exe().expect("current test executable path");
        for case in ["unregistered", "registered"] {
            let output = Command::new(&exe)
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_ENV, case)
                .env("RUST_BACKTRACE", "0")
                .output()
                .unwrap_or_else(|e| panic!("failed to spawn child process for `{case}`: {e}"));
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stdout.contains("running 1 test"),
                "isolated case `{case}` failed ({:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
                output.status
            );
        }
    }
}
