//! Dialog surface: modal by default, or non-modal via [`Dialog::modal`] (`false`), optionally
//! draggable by its header via [`Dialog::movable`], optionally corner-resizable via
//! [`Dialog::resizable`], and optionally carrying a pinned action band via [`Dialog::footer`].
//! Whether it's open is the app's; a modal dialog's focus lifecycle is Rune's modal stack
//! (`runtime/input/modal_focus.rs`), as Desktop's dialog stack has it
//! (`ui/src/context/dialog-machine.ts`): the top modal holds the trap, opens on its content and
//! hands focus back to where it was before it opened.
use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use rune::{Anim, Color, Cursor, El, KeyHandler, ScrollSpec, TextStyle, TxHandler, col, el, icon, row, text};
#[cfg(test)]
use rune::Tx;
use crate::{ControlSize, IconButton, IconButtonVariant, Kit};

mod builder;
type MoveFn = Rc<dyn Fn(&mut dyn Any, [f32; 2])>;
type MoveAttach = Box<dyn FnOnce(El, Rc<RefCell<ActiveDrags>>, String, [f32; 2], Option<MoveBounds>) -> El>;
type ResizeAttach = Box<dyn FnOnce(El, [f32; 2], Option<([f32; 2], MoveFn)>, Option<([f32; 4], f32)>) -> El>;

const MAX_ACTIVE_DRAGS: usize = 64;

#[derive(Default)]
struct ActiveDrags(Vec<(String, u64)>);

fn rest_active_drags(drags: &mut ActiveDrags, commit_gen: u64) {
    drags.0.retain(|(_, g)| commit_gen > 0 && *g == commit_gen);
    if drags.0.is_empty() {
        drags.0.shrink_to_fit();
    }
}

fn active_drags() -> Rc<RefCell<ActiveDrags>> {
    rune::runtime_slot(ActiveDrags::default, Some(rest_active_drags))
}

fn is_dragging(drags: &RefCell<ActiveDrags>, key: &str) -> bool {
    drags.borrow().0.iter().any(|(k, _)| k == key)
}

fn set_dragging(drags: &RefCell<ActiveDrags>, key: &str, active: bool) {
    let mut drags = drags.borrow_mut();
    if active {
        let commit = rune::runtime_commit_generation();
        if let Some(entry) = drags.0.iter_mut().find(|(k, _)| k == key) {
            entry.1 = commit;
            return;
        }
        if drags.0.len() >= MAX_ACTIVE_DRAGS {
            drags.0.clear();
        }
        drags.0.push((key.to_owned(), commit));
    } else {
        drags.0.retain(|(k, _)| k != key);
    }
}

struct Movable {
    offset: [f32; 2],
    on_move: MoveFn,
    attach: MoveAttach,
}

struct Resizable {
    size: [f32; 2],
    attach: ResizeAttach,
}

fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn sanitize_offset([x, y]: [f32; 2]) -> [f32; 2] {
    [finite_or_zero(x), finite_or_zero(y)]
}

fn sanitize_dim(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { fallback }
}

fn sanitize_size([w, h]: [f32; 2], fallback: [f32; 2]) -> [f32; 2] {
    [sanitize_dim(w, fallback[0]), sanitize_dim(h, fallback[1])]
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MoveBounds {
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

impl MoveBounds {
    fn clamp(self, offset: [f32; 2]) -> [f32; 2] {
        let [ox, oy] = sanitize_offset(offset);
        [ox.clamp(self.min_x, self.max_x), oy.clamp(self.min_y, self.max_y)]
    }
}

fn clamp_range_x(pos: f32, size: f32, layer_left: f32, layer_width: f32, margin: f32) -> (f32, f32) {
    let min_edge = layer_left + margin;
    let max_edge = layer_left + layer_width - margin;
    let lo = min_edge - pos;
    let hi = max_edge - (pos + size);
    if lo.is_finite() && hi.is_finite() && lo <= hi {
        (lo, hi)
    } else if size > layer_width {
        // Panel is wider than the viewport: allow panning horizontally across the viewport so
        // both the left edge and right-side close button can be brought into view without
        // dragging the panel offscreen.
        let pan_min = (layer_left + layer_width) - (pos + size);
        let pan_max = layer_left - pos;
        if pan_min.is_finite() && pan_max.is_finite() && pan_min <= pan_max {
            (pan_min, pan_max)
        } else {
            (0.0, 0.0)
        }
    } else {
        (0.0, 0.0)
    }
}

fn clamp_range_y(pos: f32, size: f32, layer_top: f32, layer_height: f32, margin: f32) -> (f32, f32) {
    let min_edge = layer_top + margin;
    let max_edge = layer_top + layer_height - margin;
    let lo = min_edge - pos;
    let hi = max_edge - (pos + size);
    if lo.is_finite() && hi.is_finite() && lo <= hi {
        (lo, hi)
    } else if pos.is_finite() && layer_top.is_finite() && pos < layer_top {
        // Panel is taller than the viewport: pin its top to the viewport top so the header
        // drag handle and close button stay reachable.
        let pin_top = layer_top - pos;
        (pin_top, pin_top)
    } else {
        (0.0, 0.0)
    }
}

fn move_bounds(layer_rect: [f32; 4], panel_rect: [f32; 4], layer_margin: f32) -> Option<MoveBounds> {
    if !layer_rect.iter().all(|v| v.is_finite()) || !panel_rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let margin = if layer_margin.is_finite() { layer_margin.max(0.0) } else { DEFAULT_LAYER_MARGIN };
    let [lx, ly, lw, lh] = layer_rect;
    let [px, py, pw, ph] = panel_rect;
    let (min_x, max_x) = clamp_range_x(px, pw.max(0.0), lx, lw.max(0.0), margin);
    let (min_y, max_y) = clamp_range_y(py, ph.max(0.0), ly, lh.max(0.0), margin);
    Some(MoveBounds { min_x, max_x, min_y, max_y })
}

fn move_bounds_for_size(layer_rect: [f32; 4], panel_size: [f32; 2], layer_margin: f32) -> Option<MoveBounds> {
    if !layer_rect.iter().all(|v| v.is_finite()) || !panel_size.iter().all(|v| v.is_finite()) {
        return None;
    }
    let margin = if layer_margin.is_finite() { layer_margin.max(0.0) } else { DEFAULT_LAYER_MARGIN };
    let [lx, ly, lw, lh] = layer_rect;
    let lw = lw.max(0.0);
    let lh = lh.max(0.0);
    let pw = panel_size[0].max(0.0).min((lw - 2.0 * margin).max(0.0));
    let ph = panel_size[1].max(0.0).min((lh - 2.0 * margin).max(0.0));
    let px = lx + (lw - pw) * 0.5;
    let py = ly + (lh - ph) * 0.5;
    move_bounds(layer_rect, [px, py, pw, ph], margin)
}

const DEFAULT_WIDTH: f32 = 480.0;
const DEFAULT_HEIGHT: f32 = 368.0;
const DEFAULT_LAYER_MARGIN: f32 = 16.0;
const RESIZE_HANDLE_SIZE: f32 = 16.0;

use crate::glyphs::RESIZE_GRIP;

#[derive(Clone, Copy)]
enum DialogHeight {
    Fixed(f32),
    Fit,
}

pub struct Dialog {
    key: String,
    title: String,
    description: Option<String>,
    body: Vec<El>,
    open: bool,
    modal: bool,
    outside: bool,
    role: &'static str,
    content_key: Option<String>,
    focus_return: Option<String>,
    modal_scope: Option<String>,
    on_key: Option<KeyHandler>,
    width: f32,
    height: DialogHeight,
    layer_margin: f32,
    body_padded: bool,
    body_scrollable: bool,
    body_scroll_edge_fade: f32,
    header: bool,
    header_actions: Vec<El>,
    close_label: Option<String>,
    close_disabled: bool,
    close: Option<TxHandler>,
    close_button: bool,
    close_variant: IconButtonVariant,
    footer: Option<El>,
    footer_fill: Option<Color>,
    preserve_focus_on_body_press: bool,
    movable: Option<Movable>,
    resizable: Option<Resizable>,
}

impl Dialog {
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) {
        let drags = active_drags();
        if !self.open {
            set_dragging(&drags, &self.key, false);
            return;
        }
        if let Some(entry) = drags.borrow_mut().0.iter_mut().find(|(k, _)| *k == self.key) {
            entry.1 = rune::runtime_commit_generation();
        }
        let dm = k.dialog_metrics();
        let fallback_w = sanitize_dim(self.width, DEFAULT_WIDTH);
        let fallback_h = match self.height {
            DialogHeight::Fixed(h) => h,
            DialogHeight::Fit => DEFAULT_HEIGHT,
        };
        let (width, height, resize_start) = match self.resizable.as_ref() {
            Some(r) => {
                let size = sanitize_size(r.size, [fallback_w, fallback_h]);
                (size[0], DialogHeight::Fixed(size[1]), Some(size))
            }
            None => (fallback_w, self.height, None),
        };
        let pad_body = |el: El| {
            let el = el.px(dm.padding).pb(dm.padding);
            if self.header { el } else { el.pt(dm.padding) }
        };
        let body_scroll_edge_fade = if self.body_scroll_edge_fade.is_finite()
            && self.body_scroll_edge_fade > 0.0
        {
            self.body_scroll_edge_fade
        } else {
            0.0
        };
        let scroll_body = |el: El| {
            let el = el.scroll(ScrollSpec { stick_bottom: false });
            if body_scroll_edge_fade > 0.0 {
                // Pair with scroll_margin (matching popover::fit_scroll) so focused controls,
                // carets, and scroll_into_view targets stop clear of the faded edge.
                el.scroll_edge_fade(body_scroll_edge_fade).scroll_margin(body_scroll_edge_fade)
            } else {
                el
            }
        };
        let body = col().key("body").w_full().shrink().min_h(0.0);
        let body = match (self.body_padded, self.body_scrollable) {
            (false, false) => body.children(self.body),
            (true, false) => pad_body(body).children(self.body),
            (false, true) => scroll_body(body).children(self.body),
            // Keep padding on an inner column so bottom padding is included in the scroll extent
            // and reachable at max scroll, while wheel events over the side gutters still scroll.
            (true, true) => scroll_body(body).child(pad_body(col().w_full()).children(self.body)),
        };
        let (mut panel, body) = match height {
            DialogHeight::Fit => (col(), body),
            DialogHeight::Fixed(h) => (col().h(h), body.grow(1.0)),
        };
        if self.preserve_focus_on_body_press {
            // Full-panel sibling shield below header/body/footer (shared headless primitive from #3857).
            panel = panel.child(crate::headless::Dialog::focus_shield());
        }
        let (layer_rect, clamp_bounds) = if self.movable.is_some() {
            let layer_key = crate::headless::dialog_layer_key(&self.key);
            let layer_rect = rune::memo::layout(&layer_key);
            let panel_rect = match self.content_key.as_deref() {
                Some(panel_key) => rune::memo::layout(panel_key),
                None => rune::memo::layout(&crate::headless::dialog_key(&self.key)),
            };
            let bounds = layer_rect
                .zip(panel_rect)
                .and_then(|(lr, pr)| move_bounds(lr, pr, self.layer_margin));
            (layer_rect, bounds)
        } else {
            (None, None)
        };
        let movable_state = self.movable.as_ref().map(|m| {
            let clamped = clamp_bounds.map_or(m.offset, |b| b.clamp(m.offset));
            (clamped, Rc::clone(&m.on_move))
        });
        let offset = movable_state.as_ref().map(|(o, _)| *o);
        if !self.header || self.movable.is_none() {
            set_dragging(&drags, &self.key, false);
        }
        if self.header {
            let title_font = dm.title.unwrap_or_else(|| {
                if self.description.is_some() { TextStyle { size: k.text_size(15.0), tracking: k.text_size(-0.13), ..k.ty.ui_medium }.lh(k.text_size(20.0)) }
                else { k.ty.ui_medium.lh(k.text_size(16.0)) }
            });
            // The title wraps, as the description does: a long one (a translation, a file's name) takes
            // a second line instead of running under the close button beside it.
            let mut title = col().grow(1.0).shrink().gap(4.0).child(text(self.title.clone())
                .font(title_font).color(k.c.text_base).wrap().w_full());
            if let Some(description) = self.description.clone() {
                title = title.child(text(description).font(k.ty.ui.lh(k.text_size(20.0))).color(k.c.text_muted).wrap().w_full());
            }
            let is_movable = self.movable.is_some();
            let has_header_actions = !self.header_actions.is_empty();
            let mut header = row().key("header").w_full().padding(dm.padding).items_start();
            if has_header_actions {
                header = header.gap(8.0);
            }
            if let Some(movable) = self.movable {
                if self.preserve_focus_on_body_press {
                    header = header.preserve_focus_on_press(true);
                }
                // Full-header sibling below title, header actions, and close button: covers title,
                // description, and header padding as the drag handle without making header actions
                // or `close` inherit its `Grab` cursor, so buttons keep normal cursor rules
                // (including `Cx::press_cursor` and `Cx::disabled_cursor`).
                let handle = el()
                    .key("header-drag")
                    .role("none")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .a11y_hidden()
                    .focusable(false);
                let clamped_start = offset.unwrap_or(movable.offset);
                header = header.child((movable.attach)(
                    handle,
                    drags,
                    self.key.clone(),
                    clamped_start,
                    clamp_bounds,
                ));
            }
            header = header.child(title);
            let close_el = self.close.as_ref().filter(|_| self.close_button).map(|close| {
                let close_label = self.close_label
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| rune::labels::label(rune::Label::Close));
                let close_size = dm.close_button_size.unwrap_or(ControlSize::Regular);
                // Keep the compact 20×20 (-2, -2) close button on untouched default kits; honour
                // `IconButtonMetrics` directly whenever a theme customizes `metrics.icon_button`
                // or sets `DialogMetrics::close_button_size`.
                let use_icon_button_metrics = dm.close_button_size.is_some()
                    || k.metrics.icon_button.is_some_and(|ib| {
                        let scale = k.text_scale();
                        let def = crate::IconButtonMetrics::kit(k).regular;
                        let expected_icon = (def.icon as f64 * scale as f64) as f32;
                        let expected_size = (def.size as f64 + (expected_icon as f64 - def.icon as f64)) as f32;
                        (ib.regular.size - expected_size).abs() > 1e-3
                            || (ib.regular.icon - expected_icon).abs() > 1e-3
                            || (ib.regular.radius - def.radius).abs() > 1e-3
                    });
                let raw_ib = k.raw_icon_button_metrics(close_size);
                let touch_visual = if !k.touch_controls() {
                    None
                } else if !use_icon_button_metrics {
                    Some(k.text_size(20.0))
                } else if raw_ib.size < crate::tokens::metrics::TOUCH_TARGET_MIN {
                    Some(raw_ib.size)
                } else {
                    None
                };
                let dismiss = if let Some(visual_side) = touch_visual {
                    build_touch_close(TouchClose {
                        k,
                        metrics: raw_ib,
                        visual_side,
                        variant: self.close_variant,
                        label: close_label,
                        disabled: self.close_disabled,
                        is_movable,
                        close,
                    })
                } else {
                    let d = IconButton::new(k.glyph.close).variant(self.close_variant)
                        .control_size(close_size).label(close_label).disabled(self.close_disabled)
                        .build(k).key("close");
                    if self.close_disabled {
                        if is_movable { d.hit() } else { d }
                    } else {
                        d.on_press(close.clone())
                    }
                };
                (dismiss, use_icon_button_metrics, touch_visual)
            });
            if has_header_actions {
                let actions = self.header_actions.into_iter().map(|action| {
                    if is_movable { action.hit() } else { action }
                });
                let mut trailing = row().gap(4.0).items_center().children(actions);
                if let Some((dismiss, use_icon_button_metrics, touch_visual)) = close_el {
                    if let Some(visual) = touch_visual {
                        let pad = ((k.touch_floor(visual) - visual) * 0.5).max(0.0);
                        let opt_outset = if use_icon_button_metrics { 0.0 } else { 2.0 };
                        let edge_mr = (pad + opt_outset).min(dm.padding);
                        let edge_my = pad.min(dm.padding);
                        trailing = trailing.child(dismiss.mt(-edge_my).mb(-edge_my).mr(-edge_mr));
                    } else if use_icon_button_metrics {
                        trailing = trailing.child(dismiss);
                    } else {
                        let side = k.text_size(20.0);
                        trailing = trailing
                            .mt(-2.0)
                            .mr(-2.0)
                            .child(dismiss.size(side, side).hit_slop(((24.0 - side) * 0.5).max(0.0)));
                    }
                }
                header = header.child(trailing);
            } else if let Some((dismiss, use_icon_button_metrics, touch_visual)) = close_el {
                let dismiss = if let Some(visual) = touch_visual {
                    let pad = ((k.touch_floor(visual) - visual) * 0.5).max(0.0);
                    let opt_outset = if use_icon_button_metrics { 0.0 } else { 2.0 };
                    let edge = (pad + opt_outset).min(dm.padding);
                    let inner = pad.min(dm.padding);
                    dismiss.mt(-edge).mb(-inner).mr(-edge).ml(-inner)
                } else if use_icon_button_metrics {
                    dismiss
                } else {
                    let side = k.text_size(20.0);
                    dismiss.size(side, side).hit_slop(((24.0 - side) * 0.5).max(0.0)).mt(-2.0).mr(-2.0)
                };
                header = header.child(dismiss);
            }
            panel = panel.child(header);
        }
        panel = panel.child(body);
        if let Some(footer) = self.footer {
            let mut band = row()
                .key("footer")
                .w_full()
                .padding(dm.padding)
                .items_center()
                .justify_end()
                .border_sides([k.divider_thickness(), 0.0, 0.0, 0.0], k.c.border_base)
                .child(footer);
            if let Some(fill) = self.footer_fill {
                band = band.fill(fill).corners([0.0, 0.0, dm.radius, dm.radius]);
            }
            panel = panel.child(band);
        }
        if let (Some(resizable), Some(start_size)) = (self.resizable, resize_start) {
            let mut handle = icon(&RESIZE_GRIP, RESIZE_HANDLE_SIZE)
                .key("resize")
                .pin(None, None, Some(0.0), Some(0.0))
                .color(k.c.icon_muted)
                .cursor(Cursor::ResizeNwse)
                .mirror_in_rtl()
                .a11y_hidden();
            if self.preserve_focus_on_body_press {
                handle = handle.preserve_focus_on_press(true);
            }
            let resize_layer = layer_rect.map(|lr| (lr, self.layer_margin));
            panel = panel.child((resizable.attach)(handle, start_size, movable_state, resize_layer));
        }
        let panel_fill = dm.fill.unwrap_or(k.c.layer_01);
        let mut panel_el = panel
            .w_full()
            .max_w(width)
            .shrink()
            .min_h(0.0)
            .radius(dm.radius)
            .fill(panel_fill)
            .token_motion(k.motion.overlay);
        if dm.border_width > 0.0 {
            let bc = dm.border_color.unwrap_or(k.c.border_base);
            if bc.a > 0.0 {
                panel_el = panel_el.border(dm.border_width, bc);
            }
        }
        let mut panel = k.elevate(panel_el, &k.elevation.overlay);
        if let Some([ox, oy]) = offset {
            panel = panel.offset(ox, oy).offset_motion(Anim::INSTANT);
        }
        let mut dialog = crate::headless::Dialog::new(self.key)
            .open(true)
            .modal(self.modal)
            .role(self.role)
            .click_outside(self.outside)
            .close_disabled(self.close_disabled)
            .label(self.title)
            .description(self.description.unwrap_or_default())
            .scrim(el().fill(k.c.scrim).token_motion(k.motion.overlay))
            .layer_box(col().padding(self.layer_margin).center())
            .content(panel);
        if let Some(content_key) = self.content_key {
            dialog = dialog.content_key(content_key);
        }
        if let Some(focus_return) = self.focus_return {
            dialog = dialog.focus_return(focus_return);
        }
        if let Some(modal_scope) = self.modal_scope {
            dialog = dialog.modal_scope(modal_scope);
        }
        if let Some(on_key) = self.on_key {
            dialog = dialog.on_key_handler(on_key);
        }
        if let Some(close) = self.close {
            dialog = dialog.on_close_handler(close);
        }
        dialog.build(layer);
    }
}

fn close_button_skin(k: &Kit, variant: IconButtonVariant) -> crate::ButtonSkin {
    use crate::{ButtonSkin, ButtonVariant};
    match variant {
        IconButtonVariant::Neutral => ButtonSkin::for_variant(k, ButtonVariant::Neutral),
        IconButtonVariant::Danger => ButtonSkin {
            fill: k.c.danger.bg,
            ring: Some((1.0, k.c.danger.border)),
            ink: k.c.danger.fg,
            icon: k.c.danger.fg,
            ..ButtonSkin::for_variant(k, ButtonVariant::Ghost)
        },
        IconButtonVariant::GhostDanger => ButtonSkin {
            hover: k.c.danger.bg,
            pressed: crate::over(k.c.pressed, k.c.danger.bg),
            icon: k.c.icon_muted,
            ..ButtonSkin::for_variant(k, ButtonVariant::Ghost)
        },
        IconButtonVariant::Outline => ButtonSkin::for_variant(k, ButtonVariant::Outline),
        IconButtonVariant::Contrast | IconButtonVariant::Submit => ButtonSkin {
            icon: k.c.submit_icon,
            ..ButtonSkin::for_variant(k, ButtonVariant::Submit)
        },
        IconButtonVariant::Ghost => ButtonSkin::for_variant(k, ButtonVariant::Ghost),
        IconButtonVariant::GhostMuted => ButtonSkin {
            icon: k.c.icon_muted,
            ..ButtonSkin::for_variant(k, ButtonVariant::Ghost)
        },
    }
}

struct TouchClose<'a> {
    k: &'a Kit,
    metrics: crate::IconButtonMetrics,
    visual_side: f32,
    variant: IconButtonVariant,
    label: String,
    disabled: bool,
    is_movable: bool,
    close: &'a TxHandler,
}

fn build_touch_close(spec: TouchClose<'_>) -> El {
    let TouchClose { k, metrics: m, visual_side, variant, label, disabled, is_movable, close } = spec;
    let hit_side = k.touch_floor(visual_side);
    let s = close_button_skin(k, variant);
    let enabled = !disabled;
    let hover_ink = if enabled {
        match variant {
            IconButtonVariant::GhostDanger => Some(k.c.danger.fg),
            IconButtonVariant::GhostMuted if s.hover.a > 0.0 && s.icon != k.c.icon_base => Some(k.c.icon_base),
            _ => None,
        }
    } else {
        None
    };
    let mut glyph = icon(k.glyph.close, m.icon).key("icon").color(s.icon).a11y_hidden();
    if let Some(hi) = hover_ink {
        glyph = glyph.group_color(hi);
    }
    let mut vis = row()
        .key("close-visual")
        .size(visual_side, visual_side)
        .center()
        .radius(m.radius)
        .fill(s.fill)
        .a11y_hidden();
    if enabled {
        vis = k.apply_interaction_motion(vis.group_fill(crate::over(s.hover, s.fill)));
    }
    if let Some([top, bottom]) = s.sheen {
        vis = vis.gradient(top, bottom);
    }
    if let Some((w, c)) = s.ring {
        vis = vis.box_shadow(rune::Shadow { spread: w, color: c, inset: true, ..rune::Shadow::default() });
    }
    let vis = k.elevate(vis, &s.shadows).child(glyph);
    let fr = k.focus_ring_metrics();
    let mut outer = row()
        .key("close")
        .size(hit_side, hit_side)
        .center()
        .radius(m.radius)
        .hover_group_pointer()
        .child(vis);
    if enabled {
        outer = k.focus_ring(outer, fr.width, fr.offset);
    }
    outer = k.disabled_dim_alpha(outer, disabled, s.disabled_opacity);
    let dismiss = crate::headless::Button::new(outer)
        .label(label)
        .disabled(disabled)
        .press_on_return(false)
        .build();
    if disabled {
        if is_movable { dismiss.hit() } else { dismiss }
    } else {
        dismiss.on_press(close.clone())
    }
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "dialog_footer_resize_tests.rs"]
mod footer_resize_tests;

#[cfg(test)]
#[path = "dialog_focus_tests.rs"]
mod focus_tests;

#[cfg(test)]
#[path = "dialog_cursor_tests.rs"]
mod cursor_tests;

#[cfg(test)]
#[path = "dialog_layout_tests.rs"]
mod layout_tests;

#[cfg(test)]
#[path = "dialog_movable_clamp_tests.rs"]
mod movable_clamp_tests;

#[cfg(test)]
#[path = "dialog_header_actions_tests.rs"]
mod header_actions_tests;

#[cfg(test)]
#[path = "dialog_parity_tests.rs"]
mod parity_tests;
