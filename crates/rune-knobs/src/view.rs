//! The layer ⌃⌥⌘K opens: region picking over the window, and the panel, drawn in a minimal
//! monochrome look (flat slider fills with a hairline handle, label left and readout right on one
//! row, rows sharing one card, a searchable group picker, and a preset tray).

use std::sync::Arc;

use rune::{
    BoolHandler, Cursor, Curve, Direction, Drag, DragHandler, El, Icon, Phase, ScrollSpec,
    StateAccess, TextStyle, Tx, TxHandler, col, el, icon, row, spacer, text,
};

use crate::drag::{
    Bounds, HEAD_H, HEAD_PAD_BOTTOM, HEADER_STRIP_H, MARGIN, PanelDrag, PanelDragEvent,
    PanelDragStep, clamp_to_bounds,
};
use crate::lens::KnobsLens;
use crate::menu::{Host, group_picker, overlays};
use crate::rows::{Ctx, LABEL, PAD, ROW, TITLE, VALUE, card, presets};
use crate::{Action, Group, Knobs, Style, icons};

const W: f32 = 300.0;
const CARD_W: f32 = W - 2.0 * PAD;
/// Where an inline panel's first frame starts, before its card's laid-out width is known: the
/// playground's side column.
const INLINE_CARD_W: f32 = 220.0;
const BODY_MAX_H: f32 = 520.0;

const TAG: TextStyle = TextStyle::new(11.0, 550.0).lh(14.0);

/// The smallest region under the point.
fn region_at(rects: &[(&'static str, [f32; 4])], x: f32, y: f32) -> Option<&'static str> {
    rects
        .iter()
        .filter(|(_, r)| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
        .min_by(|a, b| (a.1[2] * a.1[3]).total_cmp(&(b.1[2] * b.1[3])))
        .map(|(n, _)| *n)
}

/// The whole layer, to add over the app's root (it draws nothing while closed). `lens` finds
/// the app's `Knobs` in its state. Region rects are read in window points, so put it where
/// its top-left is the window's and nothing scales it.
///
/// The floating panel anchors to the top-right corner by default (`12 pt` margin) and can be
/// dragged anywhere inside the window by its header strip; double-clicking the header resets it
/// back to the default corner. Placing it via layout insets (`pin`) keeps hit-testing and
/// `anchored_fit` dropdown sizing aligned with the panel's live position on every frame.
pub fn layer<S: 'static>(k: &Knobs, groups: &'static [Group], st: Style, lens: fn(&mut S) -> &mut Knobs) -> El {
    if !k.open {
        return closed_layer();
    }
    layer_inner(k, groups, st, &KnobsLens::new(lens))
}

pub(crate) fn closed_overlay(key: &'static str) -> El {
    el().key(key).absolute(0.0, 0.0).w_full().h_full().unmirrored().dir(Direction::Ltr)
}

#[inline(never)]
fn closed_layer() -> El {
    closed_overlay("knobs-layer").hover_motion_within(Curve::Instant, Curve::Instant)
}

#[inline(never)]
fn layer_inner(k: &Knobs, groups: &'static [Group], st: Style, lens: &KnobsLens) -> El {
    let l = overlay(k, groups, st, lens, "knobs-layer").hover_motion_within(Curve::Instant, Curve::Instant);
    if !k.open {
        return l;
    }
    let layer_size = rune::memo::window_layout_with("knobs-layer", |r| (r[2], r[3]));
    let panel_size = rune::memo::window_layout_with("knobs-panel", |r| (r[2], r[3]));
    let bounds = layer_size.zip(panel_size);
    let clamped = clamp_to_bounds(k.panel_offset, bounds);
    k.panel_drag.sync_layout(clamped, bounds);
    let top = MARGIN + clamped[1];
    let right = MARGIN - clamped[0];
    l.child(
        floating_panel(k, groups, st, lens, clamped, bounds)
            .pin(None, Some(top), Some(right), None),
    )
    .children(overlays(k, groups, st, lens, Host::Layer))
}

/// Region picking and the outline around a group's region, over the element keyed `key`
/// (which this is): it reads that element's place to put window rects inside it.
pub(crate) fn overlay(k: &Knobs, groups: &'static [Group], st: Style, lens: &KnobsLens, key: &'static str) -> El {
    let mut l = closed_overlay(key);
    if !k.open {
        return l;
    }
    let (ox, oy) = rune::memo::window_layout_with(key, |r| (r[0], r[1])).unwrap_or((0.0, 0.0));
    // Where the regions are in the window follows every scroll, so read only the ones in use:
    // all of them while picking (the pointer is tested against each), else the outlined one.
    let rect = |g: &Group| rune::memo::window_layout(g.region).map(|r| (g.name, r));
    let picking = k.picking;
    let rects: Vec<(&'static str, [f32; 4])> = if picking {
        groups.iter().filter_map(rect).collect()
    } else {
        k.hover.as_deref().and_then(|h| groups.iter().filter(|g| g.name == h).find_map(rect)).into_iter().collect()
    };
    // The outlined rect is `Copy`, so it's found first and `rects` moves into the picker.
    let outlined = k.hover.as_deref().and_then(|n| rects.iter().find(|(g, _)| *g == n).copied());
    if picking {
        let at = rects;
        l = l.child(
            el().key("knobs-pick")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .on_pointer_move_local_handler(lens.pointer(move |k, e, tx| {
                    let h = region_at(&at, e.window_x, e.window_y);
                    if k.hover.as_deref() != h {
                        tx.instant();
                        k.hover = h.map(str::to_owned);
                    } else {
                        // Still over the outlined region: nothing the view shows moves.
                        tx.live_only();
                    }
                }))
                .on_hover_change_handler({
                    let lens = lens.clone();
                    BoolHandler::from_erased(move |mut state: StateAccess<'_>, inside: bool, tx: &mut Tx| {
                        lens.assert_state(state.reborrow());
                        if !inside {
                            tx.instant();
                            lens.get_mut(state).hover = None;
                        }
                    })
                })
                .on_press(lens.press(move |k, tx| {
                    tx.instant();
                    // `pick` closes the menu, which clears `hover` anyway: move the name out
                    // instead of cloning it.
                    if let Some(h) = k.hover.take() {
                        k.pick(&h);
                        if let Some(i) = groups.iter().position(|g| g.name == h) {
                            tx.scroll_into_view(crate::side::section_key(i));
                        }
                    }
                })),
        );
    }
    if let Some((name, r)) = outlined {
        let mut o = el().key("knobs-outline").absolute(r[0] - ox, r[1] - oy).w(r[2]).h(r[3]).radius(6.0).border(1.0, st.outline);
        if picking {
            o = o.child(row().key("knobs-tag").absolute(6.0, 6.0).h(20.0).px(7.0).center_y().radius(5.0).fill(st.bg).child(text(name).font(TAG).color(st.fg)));
        }
        l = l.child(o);
    }
    l
}

/// The panel alone, for an app's own layout (a storybook's right-hand column): it doesn't
/// float, pick regions or take keys itself, and a single group shows no group picker. The app
/// sends it ↑ ↓ ← → with [`Knobs::panel_key`]; `active` marks the knob those keys move. It fills
/// its parent's width, and its rows lay out from the width they get (a slider's track grows with
/// it), so a 240 pt column and a 300 pt one both read.
pub fn inline<S: 'static>(k: &Knobs, groups: &'static [Group], st: Style, lens: fn(&mut S) -> &mut Knobs, active: bool) -> El {
    inline_inner(k, groups, st, &KnobsLens::new(lens), active)
}

#[inline(never)]
fn inline_inner(k: &Knobs, groups: &'static [Group], st: Style, lens: &KnobsLens, active: bool) -> El {
    let g = k.current(groups);
    let title = panel_title(groups);
    let p = col()
        .key("knobs-panel")
        .w_full()
        .padding(PAD)
        .radius(12.0)
        .fill(st.bg)
        .border_gradient(0.5, st.rim, st.border)
        .child(head(k, groups, st, lens, g, title, false).pl(2.0));
    let p = if groups.len() > 1 {
        p.child(group_picker(k, groups, st, lens, true, false).mt(8.0))
    } else {
        p
    };
    let p = match g {
        Some(g) => inline_body(p, k, groups, &g, st, lens, active),
        None => p,
    };
    p.hover_motion_within(Curve::Instant, Curve::Instant)
        .children(overlays(k, groups, st, lens, Host::Inline))
}

/// A card of buttons that each do one thing, with the key that does it on a cap: a story's
/// triggers ("R  Replay", "F  Finish a task"). The app binds the keys. It fills its parent's
/// width up to 300 pt.
pub fn actions<S: 'static>(st: Style, items: &[Action<S>]) -> El {
    actions_inner(st, &ActionSlice(items))
}

trait ActionSource {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> (&'static str, &'static str, TxHandler);
}

const _: Option<&dyn ActionSource> = None;

struct ActionSlice<'a, S>(&'a [Action<S>]);

impl<S: 'static> ActionSource for ActionSlice<'_, S> {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn get(&self, index: usize) -> (&'static str, &'static str, TxHandler) {
        let action = &self.0[index];
        (action.cap, action.label, TxHandler::new(action.run))
    }
}

#[inline(never)]
fn actions_inner(st: Style, items: &dyn ActionSource) -> El {
    let mut card = col()
        .key("knobs-actions")
        .w_full()
        .max_w(W)
        .padding(4.0)
        .gap(2.0)
        .radius(12.0)
        .fill(st.bg)
        .border_gradient(0.5, st.rim, st.border)
        .hover_motion_within(Curve::Instant, Curve::Instant);
    for i in 0..items.len() {
        let (cap, label, run) = items.get(i);
        card = card.child(
            row()
                .key(format!("knobs-action-{i}"))
                .role("button")
                .label(label)
                .w_full()
                .h(ROW)
                .px(6.0)
                .gap(10.0)
                .center_y()
                .radius(8.0)
                .hover(st.fill_hover)
                .on_press(run)
                .child(row().key("cap").h(20.0).min_w(22.0).px(6.0).radius(5.0).fill(st.fill_selected).center().child(text(cap).font(VALUE).color(st.fg)))
                .child(text(label).font(LABEL).color(st.fg2)),
        );
    }
    card
}

pub(crate) fn tool(st: Style, key: &str, glyph: &'static Icon, label: &str, enabled: bool, lens: &KnobsLens, f: impl Fn(&mut Knobs, &mut Tx) + 'static) -> El {
    let on_press = enabled.then(|| {
        lens.press(move |k, tx| {
            tx.instant();
            f(k, tx);
        })
    });
    tool_button(st, key, glyph, label, on_press)
}

#[inline(never)]
fn tool_button(st: Style, key: &str, glyph: &'static Icon, label: &str, on_press: Option<TxHandler>) -> El {
    let b = row()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .w(HEAD_H)
        .h(HEAD_H)
        .radius(6.0)
        .center()
        .child(icon(glyph, 14.0).color(st.fg2));
    match on_press {
        Some(handler) => b.hover(st.fill_hover).on_press(handler),
        // `.hit()` prevents hovers/presses on a disabled header tool from falling through to the
        // floating panel's sibling drag handle behind it.
        None => b.opacity(0.3).hit(),
    }
}

#[allow(clippy::too_many_arguments)]
fn with_head_items(
    mut head: El,
    k: &Knobs,
    groups: &'static [Group],
    st: Style,
    lens: &KnobsLens,
    g: Option<Group>,
    title: &str,
    pick: bool,
) -> El {
    head = head
        .child(text(title.to_owned()).font(TITLE).color(st.fg).truncate_fade().shrink())
        .child(spacer());
    if pick {
        head = head.child(tool(st, "knobs-repick", &icons::TARGET, "Pick a part", true, lens, |k, _| k.pick_region()));
    }
    if let Some(g) = g {
        head = head
            .child(tool(st, "knobs-random", &icons::RANDOM, "Random", true, lens, move |k, _| k.random(&g)))
            .child(tool(st, "knobs-reset", &icons::RESET, "Reset", k.can_reset(&g), lens, move |k, _| k.reset(&g)));
    }
    head.child(tool(st, "knobs-undo", &icons::UNDO, "Undo", k.can_undo(), lens, |k, _| {
        k.undo();
    }))
    .child(tool(st, "knobs-copy", &icons::COPY, "Copy values", true, lens, move |k, tx| {
        if let Some(g) = k.current(groups) {
            tx.copy(k.code(&g));
            return;
        }
        let mut out = String::new();
        for (i, g) in groups.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&k.code(g));
        }
        tx.copy(out);
    }))
}

/// The panel's title and its tools: pick a part (with `pick`), Random and Reset for `g`, Undo,
/// Copy values.
pub(crate) fn head(k: &Knobs, groups: &'static [Group], st: Style, lens: &KnobsLens, g: Option<Group>, title: &str, pick: bool) -> El {
    let base = row().key("knobs-head").w_full().h(HEAD_H).gap(2.0).center_y();
    with_head_items(base, k, groups, st, lens, g, title, pick)
}

fn panel_title(groups: &[Group]) -> &'static str {
    match groups {
        [one] => one.name,
        _ => "Knobs",
    }
}

#[allow(clippy::too_many_arguments)]
fn floating_head(
    k: &Knobs,
    groups: &'static [Group],
    st: Style,
    lens: &KnobsLens,
    g: Option<Group>,
    title: &str,
    clamped: [f32; 2],
    bounds: Option<Bounds>,
) -> El {
    // Full-header sibling behind title and tool buttons: title text and empty header space drag
    // the panel with `Grab`/`Grabbing`, while tool buttons (including disabled ones with `.hit()`)
    // sit above it and keep their own cursor, tooltip, and click behavior.
    let cursor = if k.is_dragging_panel() { Cursor::Grabbing } else { Cursor::Grab };
    let menu_open = k.menu_open();
    let fallback_before = k.panel_offset;
    let drag = k.panel_drag.handle();
    let double_drag = Arc::clone(&drag);
    let handle = el()
        .key("knobs-head-drag")
        .role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .a11y_hidden()
        .focusable(false)
        .cursor(cursor)
        .help("Drag to move; double-click to reset position")
        .on_drag_handler({
            let lens = lens.clone();
            DragHandler::from_erased(move |mut state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
                lens.assert_state(state.reborrow());
                let event = match d.phase {
                    Phase::Down => PanelDragEvent::Down {
                        fallback_clamped: clamped,
                        fallback_before,
                        bounds,
                        menu_open,
                    },
                    Phase::Move => PanelDragEvent::Move {
                        dx: d.dx,
                        dy: d.dy,
                        pin: clamped,
                        bounds,
                    },
                    Phase::Up => PanelDragEvent::Up {
                        dx: d.dx,
                        dy: d.dy,
                        bounds,
                        cancelled: d.cancelled(),
                    },
                };
                match drag.step(event) {
                    PanelDragStep::LiveOnly { live_delta } => {
                        if let Some(delta) = live_delta {
                            drag.snap_live(delta);
                        }
                        tx.live_only();
                    }
                    PanelDragStep::Promote { live_delta } => {
                        drag.snap_live(live_delta);
                        let k = lens.get_mut(state);
                        if k.menu_open() {
                            k.close_menu();
                        }
                        tx.instant();
                    }
                    PanelDragStep::Commit { commit_offset } => {
                        drag.snap_live([0.0, 0.0]);
                        lens.get_mut(state).panel_offset = commit_offset;
                        tx.instant();
                    }
                }
            })
        })
        .on_double_press({
            let lens = lens.clone();
            TxHandler::from_erased(move |mut state: StateAccess<'_>, tx: &mut Tx| {
                lens.assert_state(state.reborrow());
                let stored = match double_drag.state() {
                    PanelDrag::Idle(Some(s)) => s,
                    _ => fallback_before,
                };
                if stored == [0.0, 0.0] {
                    tx.live_only();
                    return;
                }
                let k = lens.get_mut(state);
                if k.panel_offset != [0.0, 0.0] {
                    tx.motion(k.slide());
                    k.reset_panel_offset();
                } else {
                    k.reset_panel_drag();
                    tx.live_only();
                }
            })
        });
    let base = row()
        .key("knobs-head")
        .w_full()
        .h(HEADER_STRIP_H)
        .pt(PAD)
        .pb(HEAD_PAD_BOTTOM)
        .pl(PAD + 2.0)
        .pr(PAD)
        .gap(2.0)
        .center_y()
        .child(handle);
    with_head_items(base, k, groups, st, lens, g, title, true)
}

fn floating_panel(
    k: &Knobs,
    groups: &'static [Group],
    st: Style,
    lens: &KnobsLens,
    clamped: [f32; 2],
    bounds: Option<Bounds>,
) -> El {
    let g = k.current(groups);
    let title = panel_title(groups);
    let head = floating_head(k, groups, st, lens, g, title, clamped, bounds);

    let mut content = col().w_full().px(PAD).pt(8.0 - HEAD_PAD_BOTTOM);
    if groups.len() > 1 {
        content = content.child(group_picker(k, groups, st, lens, false, true));
    }
    let content = match g {
        Some(g) => {
            let gap_top = if groups.len() > 1 { 8.0 } else { 0.0 };
            body_floating(content, k, groups, &g, st, lens, k.kbd, gap_top)
        }
        None => content.child(
            text("Click a part of the window to tune it.")
                .key("knobs-hint")
                .font(LABEL)
                .color(st.fg3)
                .px(PAD)
                .mt(if groups.len() > 1 { 12.0 } else { 4.0 })
                .mb(4.0),
        ),
    };

    let mut panel = col()
        .key("knobs-panel")
        .w(W)
        .pb(PAD)
        .radius(12.0)
        .fill(st.bg)
        .border_gradient(0.5, st.rim, st.border)
        .shadow(8.0, 24.0, st.shadow)
        .shadow(1.0, 3.0, st.shadow)
        .live_offset(k.panel_drag.live());
    if k.picking {
        let has_hover = k.hover.is_some();
        let lens = lens.clone();
        panel = panel.on_hover_change_handler(BoolHandler::from_erased(
            move |mut state: StateAccess<'_>, inside: bool, tx: &mut Tx| {
                lens.assert_state(state.reborrow());
                if inside && has_hover {
                    tx.instant();
                    lens.get_mut(state).hover = None;
                } else {
                    tx.live_only();
                }
            },
        ));
    }
    panel
        .focusable(true)
        .focus_on_press()
        .no_focus_ring()
        .on_key_handler(lens.key(move |k, ev, tx| {
            let ret = tx.focused().map(str::to_owned).filter(|_| !tx.text_focused());
            let taken = k.panel_key_with_focus(groups, ev, ret.as_deref(), Some(tx));
            if taken {
                tx.instant();
            }
            taken
        }))
        .on_press(lens.press(|k, tx| {
            tx.instant();
            k.kbd = true;
        }))
        .child(head)
        .child(content)
}

#[allow(clippy::too_many_arguments)]
fn body_floating(
    p: El,
    k: &Knobs,
    groups: &[Group],
    g: &Group,
    st: Style,
    lens: &KnobsLens,
    active: bool,
    mt: f32,
) -> El {
    let cx = Ctx { k, st, lens, w: CARD_W };
    let gi = groups.iter().position(|x| x.name == g.name).unwrap_or(0);
    let all: Vec<usize> = (0..g.knobs.len()).collect();
    let mark = (active && !all.is_empty()).then(|| k.cursor.min(all.len() - 1));
    p.child(
        col()
            .key("knobs-body")
            .w_full()
            .max_h(BODY_MAX_H)
            .mt(mt)
            .gap(8.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(presets(cx, g))
            .child(card(cx, g, gi, &all, mark)),
    )
}

/// The presets and the knobs' card, under the inline panel's head; `active` marks the keyboard's
/// knob.
fn inline_body(p: El, k: &Knobs, groups: &[Group], g: &Group, st: Style, lens: &KnobsLens, active: bool) -> El {
    let cx = Ctx { k, st, lens, w: INLINE_CARD_W };
    let gi = groups.iter().position(|x| x.name == g.name).unwrap_or(0);
    let all: Vec<usize> = (0..g.knobs.len()).collect();
    let mark = (active && !all.is_empty()).then(|| k.cursor.min(all.len() - 1));
    p.child(presets(cx, g).mt(8.0)).child(card(cx, g, gi, &all, mark).mt(8.0))
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "drag_tests.rs"]
mod drag_tests;