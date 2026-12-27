//! A pane's slot in the split: erased state accessors (`erase_access`), grip/toggle/peek/clear
//! handlers, and the clipped, springing slot that holds the pane's contents (`dock`).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune::{
    Anim, BoolHandler, Color, Curve, Cursor, Drag, DragHandler, Easing, El, Key, KeyEvent,
    KeyHandler, Orientation, Phase, PointerEvent, PointerHandler, Spring, StateAccess, StepHandler,
    Transition,
    Tx, TxHandler, ValueHandler, col, el,
};
use rune_headless::split_drag::{SplitKeyConfig, SplitKeyOutcome, step_key};

use super::narrow::{
    NarrowToggleCtx, ResizePolicy, apply_main_min_resize, apply_narrow_toggle,
};
use crate::shell::pane::Peek;
use super::{
    DEFAULT_INSPECTOR_GRIP_LABEL, DEFAULT_SIDEBAR_GRIP_LABEL, GRIP, GripStep, Pane, PaneMotion,
    PaneState, PeekHover, SidebarPeek, grip_direction,
};
use crate::{FocusRingMetrics, Kit};

/// Type-erased mutable projection to a pane's [`PaneState`] inside the app's state.
pub(super) type ErasedPaneAccess = Rc<dyn for<'a> Fn(StateAccess<'a>) -> &'a mut PaneState>;

/// Type-erased callback fired after a pane's width changes via user resize interaction.
pub(super) type ErasedWidthHandler = Rc<dyn Fn(StateAccess<'_>, f32, &mut Tx)>;

/// Wraps a typed pane accessor in a non-generic [`ErasedPaneAccess`] so `SplitView` handlers can
/// coordinate sidebar and inspector states regardless of registration order.
pub(super) fn erase_access<S: 'static>(
    access: impl for<'a> Fn(&'a mut S) -> &'a mut PaneState + 'static,
) -> ErasedPaneAccess {
    Rc::new(move |s: StateAccess<'_>| access(s.downcast::<S>()))
}

/// Wraps a typed width-change callback in a non-generic [`ErasedWidthHandler`].
pub(super) fn erase_width_handler<S: 'static>(
    f: impl Fn(&mut S, f32, &mut Tx) + 'static,
) -> ErasedWidthHandler {
    Rc::new(move |s: StateAccess<'_>, width: f32, tx: &mut Tx| f(s.downcast::<S>(), width, tx))
}

/// Optional `main_min_width` context passed into a pane's resize grip handlers.
#[derive(Clone)]
pub(super) struct NarrowResizeCfg {
    pub(super) other: Option<ErasedPaneAccess>,
    pub(super) other_effective_open: bool,
    pub(super) has_peek: bool,
    pub(super) shell_w: Option<Rc<Cell<f32>>>,
    pub(super) main_min: Option<f32>,
    pub(super) frame: f32,
}

impl NarrowResizeCfg {
    fn policy(&self, leading: bool) -> Option<ResizePolicy> {
        let (min_main, w_cell) = (self.main_min?, self.shell_w.as_ref()?);
        Some(ResizePolicy {
            leading,
            other_effective_open: self.other_effective_open,
            has_peek: self.has_peek,
            shell_w: w_cell.get(),
            main_min: min_main,
            frame: self.frame,
        })
    }
}

/// What the panes share.
pub(super) struct Dock<'a> {
    pub(super) k: &'a Kit,
    pub(super) spring: Spring,
    pub(super) motion: PaneMotion,
    pub(super) reduced: bool,
    pub(super) grip: GripStep,
    pub(super) sidebar_grip_label: Option<&'a str>,
    pub(super) inspector_grip_label: Option<&'a str>,
    pub(super) sidebar_region_label: Option<&'a str>,
    pub(super) inspector_region_label: Option<&'a str>,
    pub(super) main_pane_key: &'a str,
    pub(super) sidebar_grip_key: &'a str,
    pub(super) inspector_grip_key: &'a str,
    pub(super) sidebar_toggle_key: &'a str,
    pub(super) surface_bg: Color,
}

/// How one pane holds its contents.
pub(super) struct Contents {
    pub(super) pad: [f32; 2],
    pub(super) slide: bool,
    pub(super) peek: Option<SidebarPeek>,
    pub(super) band: Option<El>,
    pub(super) hold: Option<Box<dyn FnOnce(El) -> El>>,
    pub(super) effective_open: bool,
    pub(super) narrow: NarrowResizeCfg,
    pub(super) on_width_change: Option<ErasedWidthHandler>,
}

/// Attaches the sidebar toggle button's press handler, honoring `main_min_width` and
/// `sidebar_peek` when narrow.
pub(super) fn bind_sidebar_toggle(e: El, ctx: NarrowToggleCtx) -> El {
    e.on_press(TxHandler::from_erased(move |s: StateAccess<'_>, _: &mut Tx| {
        apply_narrow_toggle(s, &ctx);
    }))
}

/// Attaches a delayed hover handler for opening or holding a sidebar peek.
pub(super) fn bind_peek_hover(
    e: El,
    access: ErasedPaneAccess,
    enter: Duration,
    leave: Duration,
    mode: PeekHover,
) -> El {
    e.hover_delays(enter, leave).on_hover_change_handler(BoolHandler::from_erased(
        move |s: StateAccess<'_>, inside: bool, tx: &mut Tx| match mode {
            PeekHover::Open(zone) => {
                if inside {
                    access(s).peek_suppressed_from(zone);
                } else {
                    tx.live_only();
                }
            }
            PeekHover::Hold(zone) => {
                if !access(s).peek_hover(zone, inside) {
                    tx.live_only();
                }
            }
        },
    ))
}

/// Attaches window-blur and lost-release pointer-move recovery on the shell root for any
/// currently resizing or peeking side panes without overwriting handlers across panes.
pub(super) fn bind_shell_clears(
    mut root: El,
    sidebar: Option<(PaneState, ErasedPaneAccess)>,
    inspector: Option<(PaneState, ErasedPaneAccess)>,
) -> El {
    let sb_blur = sidebar.as_ref().filter(|(s, _)| s.is_resizing() || s.is_peeking()).map(|(_, a)| Rc::clone(a));
    let in_blur = inspector.as_ref().filter(|(s, _)| s.is_resizing() || s.is_peeking()).map(|(_, a)| Rc::clone(a));
    if sb_blur.is_some() || in_blur.is_some() {
        root = root.on_window_focus_handler(BoolHandler::from_erased(
            move |mut s: StateAccess<'_>, focused: bool, tx: &mut Tx| {
                if focused {
                    tx.live_only();
                    return;
                }
                let mut changed = false;
                if let Some(acc) = &sb_blur {
                    changed |= acc(s.reborrow()).blur_clear();
                }
                if let Some(acc) = &in_blur {
                    changed |= acc(s).blur_clear();
                }
                if !changed {
                    tx.live_only();
                }
            },
        ));
    }

    let sb_resize = sidebar.as_ref().filter(|(s, _)| s.is_resizing()).map(|(_, a)| Rc::clone(a));
    let in_resize = inspector.as_ref().filter(|(s, _)| s.is_resizing()).map(|(_, a)| Rc::clone(a));
    if sb_resize.is_some() || in_resize.is_some() {
        root = root.on_pointer_move_local_handler(PointerHandler::from_erased(
            move |mut s: StateAccess<'_>, p: PointerEvent, tx: &mut Tx| {
                let at = [p.window_x, p.window_y];
                let mut released = false;
                if let Some(acc) = &sb_resize {
                    released |= acc(s.reborrow()).pointer_grip(at);
                }
                if let Some(acc) = &in_resize {
                    released |= acc(s).pointer_grip(at);
                }
                if !released {
                    tx.live_only();
                }
            },
        ));
    }
    root
}

fn bind_grip(
    e: El,
    access: ErasedPaneAccess,
    leading: bool,
    step: GripStep,
    narrow: NarrowResizeCfg,
    on_width_change: Option<ErasedWidthHandler>,
) -> El {
    let (a_drag, a_dbl, a_step, a_val) =
        (Rc::clone(&access), Rc::clone(&access), Rc::clone(&access), Rc::clone(&access));
    let (n_drag, n_dbl, n_step, n_val) =
        (narrow.clone(), narrow.clone(), narrow.clone(), narrow.clone());
    let (cb_drag, cb_dbl, cb_step, cb_val) = (
        on_width_change.as_ref().map(Rc::clone),
        on_width_change.as_ref().map(Rc::clone),
        on_width_change.as_ref().map(Rc::clone),
        on_width_change.as_ref().map(Rc::clone),
    );
    let mut e = e
        .on_drag_handler(DragHandler::from_erased(
            move |mut s: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| match d.phase {
                Phase::Down => {
                    a_drag(s).press_grip(d.window_point());
                }
                Phase::Move => {
                    let before = {
                        let p = a_drag(s.reborrow());
                        (p.width(), p.is_open(), p.is_peeking())
                    };
                    let moved = a_drag(s.reborrow()).drag_grip(
                        d.window_point(),
                        d.dx,
                        grip_direction(leading, d.direction()),
                    );
                    let mut collapsed_now = false;
                    if let Some(policy) = n_drag.policy(leading) {
                        collapsed_now = apply_main_min_resize(
                            s.reborrow(),
                            &a_drag,
                            n_drag.other.as_ref(),
                            policy,
                        );
                        if collapsed_now {
                            a_drag(s.reborrow()).note_collapsed_other();
                        }
                    }
                    let after = {
                        let p = a_drag(s.reborrow());
                        (p.width(), p.is_open(), p.is_peeking())
                    };
                    let changed = if n_drag.main_min.is_some() {
                        after != before || collapsed_now
                    } else {
                        moved
                    };
                    if changed {
                        tx.instant();
                    } else {
                        tx.live_only();
                    }
                    if (after.0 - before.0).abs() > f32::EPSILON
                        && let Some(cb) = &cb_drag
                    {
                        cb(s, after.0, tx);
                    }
                }
                Phase::Up => {
                    let before_w = a_drag(s.reborrow()).width();
                    let restore_other = a_drag(s.reborrow()).release_grip(d.cancelled());
                    if restore_other && let Some(other) = &n_drag.other {
                        other(s.reborrow()).set_open(true);
                    }
                    let after_w = a_drag(s.reborrow()).width();
                    if (after_w - before_w).abs() > f32::EPSILON
                        && let Some(cb) = &cb_drag
                    {
                        cb(s, after_w, tx);
                    }
                }
            },
        ))
        .on_double_press(TxHandler::from_erased(move |mut s: StateAccess<'_>, tx: &mut Tx| {
            let before_w = a_dbl(s.reborrow()).width();
            a_dbl(s.reborrow()).reset_width();
            if let Some(policy) = n_dbl.policy(leading) {
                apply_main_min_resize(s.reborrow(), &a_dbl, n_dbl.other.as_ref(), policy);
            }
            let after_w = a_dbl(s.reborrow()).width();
            if (after_w - before_w).abs() > f32::EPSILON
                && let Some(cb) = &cb_dbl
            {
                cb(s, after_w, tx);
            }
        }))
        .on_step_handler(StepHandler::from_erased(
            move |mut s: StateAccess<'_>, steps: i32, tx: &mut Tx| {
                let before_w = {
                    let p = a_step(s.reborrow());
                    let b = p.width();
                    p.set_width(b + steps as f32 * step.fine);
                    b
                };
                if let Some(policy) = n_step.policy(leading) {
                    apply_main_min_resize(s.reborrow(), &a_step, n_step.other.as_ref(), policy);
                }
                let after_w = a_step(s.reborrow()).width();
                if (after_w - before_w).abs() > f32::EPSILON
                    && let Some(cb) = &cb_step
                {
                    cb(s, after_w, tx);
                }
            },
        ))
        .on_set_value_handler(ValueHandler::from_erased(
            move |mut s: StateAccess<'_>, value: f64, tx: &mut Tx| {
                let before_w = {
                    let p = a_val(s.reborrow());
                    let b = p.width();
                    p.set_width(value as f32);
                    b
                };
                if let Some(policy) = n_val.policy(leading) {
                    apply_main_min_resize(s.reborrow(), &a_val, n_val.other.as_ref(), policy);
                }
                let after_w = a_val(s.reborrow()).width();
                if (after_w - before_w).abs() > f32::EPSILON
                    && let Some(cb) = &cb_val
                {
                    cb(s, after_w, tx);
                }
            },
        ));
    if step.tab_stop {
        let a_key = access;
        let n_key = narrow;
        let cb_key = on_width_change;
        e = e.on_key_handler(KeyHandler::from_erased(
            move |mut s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
                let before = {
                    let p = a_key(s.reborrow());
                    let before = (p.width(), p.is_open(), p.is_peeking());
                    let dir = grip_direction(leading, tx.key_direction());
                    let cfg = SplitKeyConfig::horizontal(
                        dir,
                        step.fine,
                        step.coarse,
                        p.min_width(),
                        p.max_width(),
                    )
                    .home(p.default_width())
                    .end(p.max_width());
                    match step_key(before.0, ev, &cfg) {
                        SplitKeyOutcome::Set { value, .. } => p.set_width(value),
                        SplitKeyOutcome::Unhandled => {
                            if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo || ev.mods.shift {
                                return false;
                            }
                            match &ev.key {
                                Key::Enter => {
                                    if !tx.key_repeat() {
                                        p.reset_width();
                                    }
                                }
                                Key::Text(t) if t == " " => {
                                    if !tx.key_repeat() {
                                        p.reset_width();
                                    }
                                }
                                _ => return false,
                            }
                        }
                    }
                    before
                };
                let mut collapsed = false;
                if let Some(policy) = n_key.policy(leading) {
                    collapsed = apply_main_min_resize(
                        s.reborrow(),
                        &a_key,
                        n_key.other.as_ref(),
                        policy,
                    );
                }
                let after = {
                    let p = a_key(s.reborrow());
                    (p.width(), p.is_open(), p.is_peeking())
                };
                if after == before && !collapsed {
                    tx.live_only();
                }
                if (after.0 - before.0).abs() > f32::EPSILON
                    && let Some(cb) = &cb_key
                {
                    cb(s, after.0, tx);
                }
                true
            },
        ));
    }
    e
}

/// The pane's slot: its width springs between 0 and the pane's width while the content keeps
/// its full width, clipped, pinned to the leading edge (or the trailing one, sliding). The
/// content fades as the motion says. A peeking sidebar's content slides out past the slot's
/// edge, unclipped and ordered above its split siblings, on a floating surface.
pub(super) fn dock(d: &Dock, key: &str, p: Pane, leading: bool, content: Contents) -> El {
    let (k, spring) = (d.k, d.spring);
    let s = p.state;
    let open = content.effective_open;
    let w = s.width();
    let phase = if content.peek.is_some() { s.peek_phase_for(open) } else { Peek::None };
    let floating = phase != Peek::None;
    let fade_peek = |pk: &SidebarPeek| -> Anim {
        let sec = pk.reduced_fade_for(pk.spring.unwrap_or(k.motion.control));
        if d.reduced && sec > 0.0 {
            Curve::tween(sec, Easing::EASE_IN_OUT).into()
        } else {
            Anim::INSTANT
        }
    };
    let (opacity, fade) = match (open, phase, &content.peek) {
        (false, Peek::Shown, Some(pk)) => (1.0, fade_peek(pk)),
        // It slides out past the edge; under Reduce Motion it fades where it is.
        (false, Peek::Left, Some(pk)) => (if d.reduced { 0.0 } else { 1.0 }, fade_peek(pk)),
        (true, ..) => (1.0, d.motion.fade(spring, true, d.reduced)),
        (false, ..) => (0.0, d.motion.fade(spring, false, d.reduced)),
    };
    let mut body = col()
        .key("pane-content")
        .w(w)
        .h_full()
        .pl(content.pad[0])
        .pr(content.pad[1])
        .opacity(opacity)
        .opacity_motion(fade);
    body = if content.slide {
        body.pin(None, Some(0.0), Some(0.0), Some(0.0)).motion(spring)
    } else {
        body.pin(Some(0.0), Some(0.0), None, Some(0.0))
    };
    if let Some(pk) = content.peek {
        let peek_spring: Anim = pk.spring.unwrap_or(k.motion.control).into();
        // Peeking, the contents sit at the window's edge: a whole width past the closed slot.
        let shown = !open && phase == Peek::Shown;
        let (x, slide) = match phase {
            Peek::Shown | Peek::Left => (if shown { w } else { 0.0 }, peek_spring),
            // Docking, the slot's edge carries the contents as far as the offset lets go of
            // them, on the same spring, so they hold still.
            _ => (0.0, spring.into()),
        };
        let surface_motion: Anim = if d.reduced {
            fade_peek(&pk)
        } else if phase == Peek::Docked {
            spring.into()
        } else {
            peek_spring
        };
        let surface = el()
            .key("pane-surface")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(d.surface_bg)
            .opacity(if shown { 1.0 } else { 0.0 })
            .opacity_motion(surface_motion)
            // Its size only changes while it's hidden (a resize of the open pane).
            .motion(Spring::NONE);
        body = body.offset(x, 0.0).offset_motion(slide).child(k.elevate(surface, &k.elevation.floating));
    }
    if let Some(hold) = content.hold {
        body = hold(body);
    }
    let body = body
        .children(content.band)
        .child(col().key("pane-body").w_full().grow(1.0).min_h(0.0).child(p.content.w_full().h_full()));
    let shown_w = if open { w } else { 0.0 };
    let region_label = if leading {
        d.sidebar_region_label.unwrap_or("Sidebar")
    } else {
        d.inspector_region_label.unwrap_or("Inspector")
    };
    let mut slot = el()
        .key(key)
        .role("region")
        .label(region_label)
        .w(shown_w)
        .h_full()
        .motion(spring)
        .child(body);
    if floating {
        slot = slot.paint_order(1);
    } else {
        slot = slot.clip_soft(0.0);
    }
    if !open && !floating && !s.is_resizing() {
        slot = slot.a11y_hidden();
    }
    if open {
        let instant = Transition::none();
        if leading {
            slot = slot
                .child(el().key("pane-open-main").size(0.0, 0.0).a11y_hidden().transition(instant).focus_return("main-column"))
                .child(el().key("pane-open").size(0.0, 0.0).a11y_hidden().transition(instant).focus_return(d.sidebar_toggle_key));
        } else {
            slot = slot
                .child(el().key("pane-open").size(0.0, 0.0).a11y_hidden().transition(instant).focus_return(d.sidebar_toggle_key))
                .child(el().key("pane-open-main").size(0.0, 0.0).a11y_hidden().transition(instant).focus_return(d.main_pane_key));
        }
    }
    if open || s.is_resizing() {
        let grip_label = if leading {
            d.sidebar_grip_label.unwrap_or(DEFAULT_SIDEBAR_GRIP_LABEL)
        } else {
            d.inspector_grip_label.unwrap_or(DEFAULT_INSPECTOR_GRIP_LABEL)
        };
        let grip_key = if leading { d.sidebar_grip_key } else { d.inspector_grip_key };
        let mut grip = el()
            .key(grip_key)
            .role("separator")
            .orientation(Orientation::Vertical)
            .label(grip_label)
            // Its value is the pane's width; a reader's increment and decrement step it.
            .range_value(f64::from(s.width()), f64::from(s.min_width()), f64::from(s.max_width()))
            .range_step(f64::from(d.grip.fine))
            .w(GRIP)
            .hit_slop_xy(d.grip.hit_slop, 0.0)
            .cursor(Cursor::ResizeColumn)
            .fill(Color::TRANSPARENT)
            .transition(Transition::none());
        grip = if leading {
            grip.pin(None, Some(0.0), Some(0.0), Some(0.0))
        } else {
            grip.pin(Some(0.0), Some(0.0), None, Some(0.0))
        };
        grip = bind_grip(grip, p.access, leading, d.grip, content.narrow, content.on_width_change);
        grip = if d.grip.tab_stop {
            // Inset inside the 6pt grip so the pane's clip_soft(0.0) never trims the ring.
            let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
            grip.focusable(true).focus_ring(fr.width, fr.offset, k.c.border_focus)
        } else {
            // Not a Tab stop by default: AppKit's dividers aren't either.
            grip.opacity(0.02).focusable(false)
        };
        slot = slot.child(grip);
    }
    slot
}