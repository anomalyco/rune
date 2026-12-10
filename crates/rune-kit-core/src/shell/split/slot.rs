//! A pane's slot in the split: the grip, toggle and peek handlers typed by the app's state
//! (`pane`), and the clipped, springing slot that holds the pane's contents (`dock`).

use std::rc::Rc;
use std::time::Duration;

use rune::{Anim, Color, Curve, Cursor, Drag, Easing, El, Key, KeyEvent, Phase, Spring, Transition, Tx, col, el};
use rune_headless::split_drag::{SplitKeyConfig, SplitKeyOutcome, step_key};

use super::{
    Apply, DEFAULT_INSPECTOR_GRIP_LABEL, DEFAULT_SIDEBAR_GRIP_LABEL, GRIP, GripBind, GripStep, Hover, Pane, PaneMotion,
    PaneState, Peek, PeekHover, SidebarPeek, grip_direction,
};
use crate::Kit;

pub(super) type PaneAccess<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut PaneState>;

/// Handlers for a pane's grip and toggle, typed by the app's state.
pub(super) fn pane<S: 'static>(state: PaneState, access: PaneAccess<S>, content: El, leading: bool, toggle: bool) -> Pane {
    let drag_access = access.clone();
    let grip: GripBind = Box::new(move |e: El, step: GripStep| {
        let (a1, a2, a3, a4) = (drag_access.clone(), drag_access.clone(), drag_access.clone(), drag_access.clone());
        let mut e = e
            .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                let p = a1(s);
                match d.phase {
                    Phase::Down => p.press_grip(d.window_point()),
                    Phase::Move => {
                        if p.drag_grip(d.window_point(), d.dx, grip_direction(leading, d.direction())) {
                            tx.instant();
                        } else {
                            tx.live_only();
                        }
                    }
                    Phase::Up => p.release_grip(d.cancelled()),
                }
            })
            .on_double_press(move |s: &mut S| a2(s).reset_width())
            .on_step(move |s: &mut S, steps, _| {
                let p = a3(s);
                p.set_width(p.width() + steps as f32 * step.fine);
            })
            .on_set_value(move |s: &mut S, value, _| {
                a4(s).set_width(value as f32);
            });
        if step.tab_stop {
            let a_key = drag_access;
            e = e.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                let p = a_key(s);
                let before = p.width();
                let dir = grip_direction(leading, tx.key_direction());
                let cfg = SplitKeyConfig::horizontal(dir, step.fine, step.coarse, p.min_width(), p.max_width())
                    .home(p.default_width())
                    .end(p.max_width());
                match step_key(before, ev, &cfg) {
                    SplitKeyOutcome::Set { value, .. } => p.set_width(value),
                    SplitKeyOutcome::Unhandled => {
                        if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo || ev.mods.shift {
                            return false;
                        }
                        match &ev.key {
                            Key::Enter => if !tx.key_repeat() { p.reset_width(); },
                            Key::Text(t) if t == " " => if !tx.key_repeat() { p.reset_width(); },
                            _ => return false,
                        }
                    }
                }
                if p.width() == before {
                    tx.live_only();
                }
                true
            });
        }
        e
    });
    let toggle: Option<Apply> = toggle.then(|| {
        let toggle_access = access.clone();
        Box::new(move |e: El| e.on_press(move |s: &mut S| toggle_access(s).toggle())) as Apply
    });
    // A drag whose release is lost (the grip unmounted, a modal took the pointer) ends on blur
    // or once the pointer moves where the drag doesn't hear it. Blur also ends a peek.
    let resizing = state.is_resizing();
    let peeking = state.is_peeking();
    let clear = (resizing || peeking).then(|| {
        let clear_access = access.clone();
        Box::new(move |mut e: El| {
            let blur_access = clear_access.clone();
            e = e.on_window_focus(move |s: &mut S, focused, tx| {
                if focused || !blur_access(s).blur_clear() {
                    tx.live_only();
                }
            });
            if resizing {
                e = e.on_pointer_move_local(move |s: &mut S, p, tx| {
                    if !clear_access(s).pointer_grip([p.window_x, p.window_y]) {
                        tx.live_only();
                    }
                });
            }
            e
        }) as Apply
    });
    let hover = leading.then(|| {
        Rc::new(move |e: El, enter: Duration, leave: Duration, mode: PeekHover| {
            let hover_access = access.clone();
            e.hover_delays(enter, leave).on_hover_change(move |s: &mut S, inside, tx: &mut Tx| match mode {
                PeekHover::Open(zone) => {
                    if inside { hover_access(s).peek_from(zone); } else { tx.live_only(); }
                }
                PeekHover::Hold(zone) => {
                    if !hover_access(s).peek_hover(zone, inside) { tx.live_only(); }
                }
            })
        }) as Hover
    });
    Pane { state, content, grip, toggle, clear, hover }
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
}

/// How one pane holds its contents.
pub(super) struct Contents {
    pub(super) pad: [f32; 2],
    pub(super) slide: bool,
    pub(super) peek: Option<SidebarPeek>,
    pub(super) band: Option<El>,
    pub(super) hold: Option<Apply>,
}

/// The pane's slot: its width springs between 0 and the pane's width while the content keeps
/// its full width, clipped, pinned to the leading edge (or the trailing one, sliding). The
/// content fades as the motion says. A peeking sidebar's content slides out past the slot's
/// edge, unclipped and raised over the main pane, on a floating surface.
pub(super) fn dock(d: &Dock, key: &str, p: Pane, leading: bool, content: Contents) -> El {
    let (k, spring) = (d.k, d.spring);
    let s = p.state;
    let open = s.is_open();
    let w = s.width();
    let phase = if content.peek.is_some() { s.peek_phase() } else { Peek::None };
    let floating = phase != Peek::None;
    let fade_peek = |pk: &SidebarPeek| -> Anim {
        let sec = pk.reduced_fade_for(pk.spring.unwrap_or(k.motion.control));
        if d.reduced && sec > 0.0 { Curve::tween(sec, Easing::EASE_IN_OUT).into() } else { Anim::INSTANT }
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
            .fill(k.c.bg_deep)
            .opacity(if shown { 1.0 } else { 0.0 })
            .opacity_motion(surface_motion)
            // Its size only changes while it's hidden (a resize of the open pane).
            .motion(Spring::NONE);
        body = body.offset(x, 0.0).offset_motion(slide).child(k.elevate(surface, &k.elevation.floating));
    }
    if floating {
        body = body.raise();
    }
    if let Some(hold) = content.hold {
        body = hold(body);
    }
    let body = body
        .children(content.band)
        .child(col().key("pane-body").w_full().grow(1.0).min_h(0.0).child(p.content.w_full().h_full()));
    let mut slot = el().key(key).role("region").label(if leading { "Sidebar" } else { "Inspector" })
        .w(s.shown_width()).h_full().motion(spring).child(body);
    if !floating {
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
                .child(el().key("pane-open").size(0.0, 0.0).a11y_hidden().transition(instant).focus_return("sidebar-toggle"));
        } else {
            slot = slot
                .child(el().key("pane-open").size(0.0, 0.0).a11y_hidden().transition(instant).focus_return("sidebar-toggle"))
                .child(el().key("pane-open-main").size(0.0, 0.0).a11y_hidden().transition(instant).focus_return("main-pane"));
        }
    }
    if open || s.is_resizing() {
        let grip_label = if leading {
            d.sidebar_grip_label.unwrap_or(DEFAULT_SIDEBAR_GRIP_LABEL)
        } else {
            d.inspector_grip_label.unwrap_or(DEFAULT_INSPECTOR_GRIP_LABEL)
        };
        let mut grip = el()
            .key(if leading { "sidebar-grip" } else { "inspector-grip" })
            .role("separator")
            .label(grip_label)
            // Its value is the pane's width; a reader's increment and decrement step it.
            .range_value(f64::from(s.width()), f64::from(s.min_width()), f64::from(s.max_width()))
            .range_step(f64::from(d.grip.fine))
            .w(GRIP)
            .cursor(Cursor::ResizeColumn)
            .fill(Color::TRANSPARENT)
            .transition(Transition::none());
        grip = if leading { grip.pin(None, Some(0.0), Some(0.0), Some(0.0)) } else { grip.pin(Some(0.0), Some(0.0), None, Some(0.0)) };
        if floating {
            grip = grip.raise();
        }
        grip = (p.grip)(grip, d.grip);
        grip = if d.grip.tab_stop {
            // Inset inside the 6pt grip so the pane's clip_soft(0.0) never trims the ring.
            grip.focusable(true).focus_ring(2.0, -2.0, k.c.border_focus)
        } else {
            // Not a Tab stop by default: AppKit's dividers aren't either.
            grip.opacity(0.02).focusable(false)
        };
        slot = slot.child(grip);
    }
    slot
}
