//! Responsive width enforcement for [`SplitView::main_min_width`](super::SplitView::main_min_width):
//! non-destructive inspector-then-sidebar suppression, narrow toggle coordination, and grip-resize
//! clamping so the main column stays usable at small window widths.

use std::cell::RefCell;
use std::rc::Rc;

use rune::StateAccess;

use super::PaneState;
use super::slot::ErasedPaneAccess;

/// Per-runtime cached laid-out width of the `"shell"` root, updated by `on_layout_handler`
/// with `tx.live_only()` so toggle and grip handlers always read the current shell width without
/// forcing view commits on resize.
#[derive(Default)]
pub(super) struct ShellWidth(pub(super) f32);

pub(super) fn shell_width_slot() -> Rc<RefCell<ShellWidth>> {
    rune::runtime_slot(ShellWidth::default, None)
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

/// Resolved docked visibility of `SplitView`'s side panes after applying `main_min_width`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EffectivePanes {
    pub(super) sidebar_open: bool,
    pub(super) inspector_open: bool,
}

/// Non-destructively suppresses the inspector first and then the sidebar when the available main
/// pane width drops strictly below `main_min_width`.
///
/// Each pane input is `(is_open, width, force_dock)` where `force_dock` holds during an active
/// grip resize or explicit narrow dock override.
pub(super) fn resolve_effective_panes(
    shell_width: Option<f32>,
    main_min_width: Option<f32>,
    frame: f32,
    sidebar: Option<(bool, f32, bool)>,
    inspector: Option<(bool, f32, bool)>,
) -> EffectivePanes {
    let (sb_want, sb_w, sb_force) = sidebar.unwrap_or((false, 0.0, false));
    let (in_want, in_w, in_force) = inspector.unwrap_or((false, 0.0, false));

    let (Some(shell_w), Some(min_main)) = (shell_width, main_min_width) else {
        return EffectivePanes { sidebar_open: sb_want, inspector_open: in_want };
    };
    if !shell_w.is_finite() || shell_w <= 0.0 || !min_main.is_finite() || min_main <= 0.0 {
        return EffectivePanes { sidebar_open: sb_want, inspector_open: in_want };
    }

    let mut sb_open = sb_want;
    let mut in_open = in_want;

    if in_open
        && !in_force
        && available_main_width(shell_w, frame, sb_open, sb_w, true, in_w) < min_main
    {
        in_open = false;
    }
    if sb_open
        && !sb_force
        && available_main_width(shell_w, frame, true, sb_w, in_open, in_w) < min_main
    {
        sb_open = false;
    }

    EffectivePanes { sidebar_open: sb_open, inspector_open: in_open }
}

/// Context captured by the sidebar toggle button when coordinating with `main_min_width`.
pub(super) struct NarrowToggleCtx {
    pub(super) sidebar: ErasedPaneAccess,
    pub(super) inspector: Option<ErasedPaneAccess>,
    pub(super) shell_w: Option<Rc<RefCell<ShellWidth>>>,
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
    let shell_w = ctx.shell_w.as_ref().map_or(0.0, |c| c.borrow().0);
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

/// Applies `main_min_width` after a user resizes a pane via grip drag, keyboard step, assistive
/// range value, or double-click reset.
///
/// If widening `this` crowds the main pane below `main_min` while `other` is open, collapses
/// `other` first (returning `true` so a cancelled drag can restore it), then clamps `this`'s
/// width so the main pane keeps at least `main_min` points (never below `this.min_width()`).
pub(super) fn apply_main_min_resize(
    mut s: StateAccess<'_>,
    this_access: &ErasedPaneAccess,
    other_access: Option<&ErasedPaneAccess>,
    shell_w: f32,
    main_min: f32,
    frame: f32,
) -> bool {
    let (this_open, this_w, this_min) = {
        let this = this_access(s.reborrow());
        (this.is_open(), this.width(), this.min_width())
    };
    if !this_open
        || !shell_w.is_finite()
        || shell_w <= 0.0
        || !main_min.is_finite()
        || main_min <= 0.0
    {
        return false;
    }
    let mut collapsed_other = false;
    let other_w = match other_access {
        Some(other_acc) => {
            let other = other_acc(s.reborrow());
            if other.is_open() {
                if shell_w - this_w - other.width() < main_min {
                    other.set_open(false);
                    collapsed_other = true;
                    frame
                } else {
                    other.width()
                }
            } else {
                frame
            }
        }
        None => frame,
    };
    let max_allowed = (shell_w - other_w - main_min).max(this_min);
    if this_w > max_allowed {
        this_access(s).set_width(max_allowed);
    }
    collapsed_other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_inspector_first_then_sidebar_and_restores_on_widen() {
        let sb = Some((true, 264.0, false));
        let insp = Some((true, 280.0, false));
        let frame = 8.0;
        let min_main = Some(380.0);

        // Wide enough for both (264 + 280 + 380 = 924).
        assert_eq!(
            resolve_effective_panes(Some(924.0), min_main, frame, sb, insp),
            EffectivePanes { sidebar_open: true, inspector_open: true },
        );
        // Just below 924: inspector steps aside, sidebar stays (923 - 264 - 8 = 651 >= 380).
        assert_eq!(
            resolve_effective_panes(Some(923.0), min_main, frame, sb, insp),
            EffectivePanes { sidebar_open: true, inspector_open: false },
        );
        // 720 pt window: inspector suppressed, sidebar open (720 - 264 - 8 = 448 >= 380).
        assert_eq!(
            resolve_effective_panes(Some(720.0), min_main, frame, sb, insp),
            EffectivePanes { sidebar_open: true, inspector_open: false },
        );
        // Exact sidebar-only threshold (264 + 8 + 380 = 652).
        assert_eq!(
            resolve_effective_panes(Some(652.0), min_main, frame, sb, insp),
            EffectivePanes { sidebar_open: true, inspector_open: false },
        );
        // Below 652: sidebar steps aside too.
        assert_eq!(
            resolve_effective_panes(Some(651.0), min_main, frame, sb, insp),
            EffectivePanes { sidebar_open: false, inspector_open: false },
        );
        // Closed sidebar lets inspector fit at 720 (720 - 8 - 280 = 432 >= 380).
        assert_eq!(
            resolve_effective_panes(Some(720.0), min_main, frame, Some((false, 264.0, false)), insp),
            EffectivePanes { sidebar_open: false, inspector_open: true },
        );
        // Force-docked sidebar stays visible even below 652 while inspector stays suppressed.
        assert_eq!(
            resolve_effective_panes(Some(500.0), min_main, frame, Some((true, 264.0, true)), insp),
            EffectivePanes { sidebar_open: true, inspector_open: false },
        );
        // Disabled when main_min_width is None or shell width is unmeasured.
        assert_eq!(
            resolve_effective_panes(Some(500.0), None, frame, sb, insp),
            EffectivePanes { sidebar_open: true, inspector_open: true },
        );
        assert_eq!(
            resolve_effective_panes(None, min_main, frame, sb, insp),
            EffectivePanes { sidebar_open: true, inspector_open: true },
        );
    }
}