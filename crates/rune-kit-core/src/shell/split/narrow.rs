//! Responsive width enforcement for [`SplitView::main_min_width`](super::SplitView::main_min_width):
//! per-instance width caching, non-destructive inspector-then-sidebar suppression, narrow toggle
//! coordination, and grip-resize clamping/peek handoff so the main column stays usable at small
//! window widths.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use rune::StateAccess;

use super::PaneState;
use super::slot::ErasedPaneAccess;

const KEPT_SHELLS: usize = 64;

/// Per-runtime map of laid-out widths keyed by each `SplitView`'s root key, updated by
/// `memo::layout_with` and `on_layout_handler` so multiple `SplitView`s in the same app never
/// overwrite each other's container width.
#[derive(Default)]
struct ShellWidthMap(HashMap<String, Rc<Cell<f32>>>);

pub(super) fn shell_width_cell(shell_key: &str) -> Rc<Cell<f32>> {
    let slot = rune::runtime_slot(ShellWidthMap::default, None);
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    if let Some(hit) = map.get(shell_key) {
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_SHELLS {
        map.retain(|_, v| Rc::strong_count(v) > 1);
    }
    let cell = Rc::new(Cell::new(0.0));
    map.insert(shell_key.to_owned(), Rc::clone(&cell));
    cell
}

/// Available main-pane width in points given the shell width, frame inset, and docked pane widths.
#[inline]
pub(super) fn available_main_width(
    shell_width: f32,
    frame: f32,
    sidebar_open: bool,
    sidebar_w: f32,
    inspector_open: bool,
    inspector_w: f32,
) -> f32 {
    let left = if sidebar_open { sidebar_w } else { frame };
    let right = if inspector_open { inspector_w } else { frame };
    shell_width - left - right
}

/// Snapshot of one pane's inputs to [`resolve_effective_panes`].
#[derive(Clone, Copy, Debug)]
pub(super) struct PaneInput {
    pub(super) is_open: bool,
    pub(super) width: f32,
    pub(super) force_dock: bool,
    pub(super) narrow_docked: bool,
}

/// Resolved docked visibility of `SplitView`'s side panes after applying `main_min_width`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EffectivePanes {
    pub(super) sidebar_open: bool,
    pub(super) inspector_open: bool,
}

/// Non-destructively suppresses the inspector first and then the sidebar when the available main
/// pane width drops strictly below `main_min_width`.
///
/// The returned `bool` is `true` while an explicit narrow dock override is still needed to keep
/// the sidebar open; it flips to `false` as soon as the shell widens enough to dock naturally so
/// `memo::layout_with` refreshes before any subsequent re-narrowing.
pub(super) fn resolve_effective_panes(
    shell_width: Option<f32>,
    main_min_width: Option<f32>,
    frame: f32,
    sidebar: Option<PaneInput>,
    inspector: Option<PaneInput>,
) -> (EffectivePanes, bool) {
    let sb = sidebar.unwrap_or(PaneInput {
        is_open: false,
        width: 0.0,
        force_dock: false,
        narrow_docked: false,
    });
    let insp = inspector.unwrap_or(PaneInput {
        is_open: false,
        width: 0.0,
        force_dock: false,
        narrow_docked: false,
    });

    let (Some(shell_w), Some(min_main)) = (shell_width, main_min_width) else {
        return (
            EffectivePanes { sidebar_open: sb.is_open, inspector_open: insp.is_open },
            sb.narrow_docked && sb.is_open,
        );
    };
    if !shell_w.is_finite() || shell_w <= 0.0 || !min_main.is_finite() || min_main <= 0.0 {
        return (
            EffectivePanes { sidebar_open: sb.is_open, inspector_open: insp.is_open },
            sb.narrow_docked && sb.is_open,
        );
    }

    let mut sb_open = sb.is_open;
    let mut in_open = insp.is_open;

    if in_open
        && !insp.force_dock
        && available_main_width(shell_w, frame, sb_open, sb.width, true, insp.width) < min_main
    {
        in_open = false;
    }
    if sb_open
        && !sb.force_dock
        && available_main_width(shell_w, frame, true, sb.width, in_open, insp.width) < min_main
    {
        sb_open = false;
    }

    let narrow_dock_needed = sb.narrow_docked
        && sb.is_open
        && available_main_width(shell_w, frame, true, sb.width, false, 0.0) < min_main;

    (EffectivePanes { sidebar_open: sb_open, inspector_open: in_open }, narrow_dock_needed)
}

/// Context captured by the sidebar toggle button when coordinating with `main_min_width`.
pub(super) struct NarrowToggleCtx {
    pub(super) sidebar: ErasedPaneAccess,
    pub(super) inspector: Option<ErasedPaneAccess>,
    pub(super) shell_w: Option<Rc<Cell<f32>>>,
    pub(super) main_min: Option<f32>,
    pub(super) frame: f32,
    pub(super) has_peek: bool,
    pub(super) sidebar_effective_open: bool,
}

/// Handles pressing the sidebar toggle button: toggles normally when wide; while narrow, opens or
/// dismisses a floating peek overlay if `sidebar_peek` is configured, or docks the sidebar and
/// collapses the inspector otherwise.
pub(super) fn apply_narrow_toggle(mut s: StateAccess<'_>, ctx: &NarrowToggleCtx) {
    let Some(min_main) = ctx.main_min else {
        (ctx.sidebar)(s).toggle();
        return;
    };
    if ctx.sidebar_effective_open {
        (ctx.sidebar)(s).set_open(false);
        return;
    }
    let shell_w = ctx.shell_w.as_ref().map_or(0.0, |c| c.get());
    let (sb_w, sb_peeking) = {
        let sb = (ctx.sidebar)(s.reborrow());
        (sb.width(), sb.is_peeking())
    };
    let (in_open, in_w) = ctx.inspector.as_ref().map_or((false, 0.0), |acc| {
        let p = acc(s.reborrow());
        (p.is_open(), p.width())
    });

    let fits_with_inspector = shell_w <= 0.0
        || available_main_width(shell_w, ctx.frame, true, sb_w, in_open, in_w) >= min_main;
    if fits_with_inspector {
        (ctx.sidebar)(s).set_open(true);
        return;
    }
    if ctx.has_peek {
        let sb = (ctx.sidebar)(s);
        if sb_peeking {
            sb.end_peek();
        } else {
            sb.peek_suppressed_from(PaneState::PEEK_TOGGLE);
        }
        return;
    }

    if let Some(insp_acc) = &ctx.inspector {
        let insp = insp_acc(s.reborrow());
        if insp.is_open() {
            insp.set_open(false);
        }
    }
    let fits_alone = shell_w <= 0.0
        || available_main_width(shell_w, ctx.frame, true, sb_w, false, 0.0) >= min_main;
    let sb = (ctx.sidebar)(s);
    if fits_alone {
        sb.set_open(true);
    } else {
        sb.force_narrow_dock();
    }
}

/// Parameters controlling `main_min_width` enforcement during a grip resize.
#[derive(Clone, Copy)]
pub(super) struct ResizePolicy {
    pub(super) leading: bool,
    pub(super) other_effective_open: bool,
    pub(super) has_peek: bool,
    pub(super) shell_w: f32,
    pub(super) main_min: f32,
    pub(super) frame: f32,
}

/// Applies `main_min_width` after a user resizes a pane via grip drag, keyboard step, assistive
/// range value, or double-click reset.
///
/// - Never mutates an already-suppressed opposite pane (`!other_effective_open`), keeping its
///   saved `PaneState::is_open()` intact.
/// - When resizing the leading sidebar with `sidebar_peek` configured and the new width would
///   crowd the main pane below `main_min`, leaves any docked inspector open and floats the
///   sidebar as a peek overlay at the resized width instead of collapsing the inspector.
/// - Otherwise, if widening crowds `main` below `main_min` while `other` is visibly docked,
///   collapses `other` (returning `true` so a cancelled drag restores it) and clamps `this` so
///   `main` keeps at least `main_min` points (never below `this.min_width()`).
pub(super) fn apply_main_min_resize(
    mut s: StateAccess<'_>,
    this_access: &ErasedPaneAccess,
    other_access: Option<&ErasedPaneAccess>,
    policy: ResizePolicy,
) -> bool {
    let (this_open, this_w, this_min) = {
        let this = this_access(s.reborrow());
        (this.is_open(), this.width(), this.min_width())
    };
    if !this_open
        || !policy.shell_w.is_finite()
        || policy.shell_w <= 0.0
        || !policy.main_min.is_finite()
        || policy.main_min <= 0.0
    {
        return false;
    }

    let other_docked_w = if policy.other_effective_open {
        other_access.and_then(|acc| {
            let o = acc(s.reborrow());
            o.is_open().then_some(o.width())
        })
    } else {
        None
    };

    if policy.leading && policy.has_peek {
        let right = other_docked_w.unwrap_or(policy.frame);
        if policy.shell_w - this_w - right < policy.main_min {
            let sb = this_access(s);
            sb.set_open(false);
            sb.peek_from(PaneState::PEEK_PANE);
        }
        return false;
    }

    let mut collapsed_other = false;
    let other_w = match (other_docked_w, other_access) {
        (Some(ow), Some(other_acc)) => {
            if policy.shell_w - this_w - ow < policy.main_min {
                other_acc(s.reborrow()).set_open(false);
                collapsed_other = true;
                policy.frame
            } else {
                ow
            }
        }
        _ => policy.frame,
    };
    let max_allowed = (policy.shell_w - other_w - policy.main_min).max(this_min);
    if this_w > max_allowed {
        this_access(s).set_width(max_allowed);
    }
    collapsed_other
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(is_open: bool, width: f32, force_dock: bool, narrow_docked: bool) -> Option<PaneInput> {
        Some(PaneInput { is_open, width, force_dock, narrow_docked })
    }

    #[test]
    fn suppresses_inspector_first_then_sidebar_and_restores_on_widen() {
        let sb = pane(true, 264.0, false, false);
        let insp = pane(true, 280.0, false, false);
        let frame = 8.0;
        let min_main = Some(380.0);

        // Wide enough for both (264 + 280 + 380 = 924).
        assert_eq!(
            resolve_effective_panes(Some(924.0), min_main, frame, sb, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: true }, false),
        );
        // Just below 924: inspector steps aside, sidebar stays (923 - 264 - 8 = 651 >= 380).
        assert_eq!(
            resolve_effective_panes(Some(923.0), min_main, frame, sb, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: false }, false),
        );
        // 720 pt window: inspector suppressed, sidebar open (720 - 264 - 8 = 448 >= 380).
        assert_eq!(
            resolve_effective_panes(Some(720.0), min_main, frame, sb, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: false }, false),
        );
        // Exact sidebar-only threshold (264 + 8 + 380 = 652).
        assert_eq!(
            resolve_effective_panes(Some(652.0), min_main, frame, sb, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: false }, false),
        );
        // Below 652: sidebar steps aside too.
        assert_eq!(
            resolve_effective_panes(Some(651.0), min_main, frame, sb, insp),
            (EffectivePanes { sidebar_open: false, inspector_open: false }, false),
        );
        // Closed sidebar lets inspector fit at 720 (720 - 8 - 280 = 432 >= 380).
        assert_eq!(
            resolve_effective_panes(Some(720.0), min_main, frame, pane(false, 264.0, false, false), insp),
            (EffectivePanes { sidebar_open: false, inspector_open: true }, false),
        );
        // Force-docked sidebar reports narrow_dock_needed=true while narrow and false once wide.
        let forced = pane(true, 264.0, true, true);
        assert_eq!(
            resolve_effective_panes(Some(500.0), min_main, frame, forced, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: false }, true),
        );
        assert_eq!(
            resolve_effective_panes(Some(700.0), min_main, frame, forced, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: false }, false),
        );
        // Disabled when main_min_width is None or shell width is unmeasured.
        assert_eq!(
            resolve_effective_panes(Some(500.0), None, frame, sb, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: true }, false),
        );
        assert_eq!(
            resolve_effective_panes(None, min_main, frame, sb, insp),
            (EffectivePanes { sidebar_open: true, inspector_open: true }, false),
        );
    }

    #[test]
    fn shell_width_cells_isolate_distinct_keys() {
        let a = shell_width_cell("left-shell");
        let b = shell_width_cell("right-shell");
        a.set(1000.0);
        b.set(600.0);
        assert_eq!(shell_width_cell("left-shell").get(), 1000.0);
        assert_eq!(shell_width_cell("right-shell").get(), 600.0);
    }
}