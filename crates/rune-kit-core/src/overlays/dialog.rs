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

use rune::{Anim, Color, Cursor, El, ScrollSpec, TextStyle, col, el, icon, row, text};
#[cfg(test)]
use rune::Tx;
use crate::{ControlSize, IconButton, IconButtonVariant, Kit};

mod builder;

type CloseAttach = Box<dyn FnOnce(crate::headless::Dialog) -> crate::headless::Dialog>;
type MoveFn = Rc<dyn Fn(&mut dyn Any, [f32; 2])>;
type MoveAttach = Box<dyn FnOnce(El, Rc<RefCell<ActiveDrags>>, String) -> El>;
type ResizeAttach = Box<dyn FnOnce(El, [f32; 2], Option<([f32; 2], MoveFn)>) -> El>;

const MAX_ACTIVE_DRAGS: usize = 64;

#[derive(Default)]
struct ActiveDrags(Vec<String>);

fn active_drags() -> Rc<RefCell<ActiveDrags>> {
    rune::runtime_slot(ActiveDrags::default, None)
}

fn is_dragging(drags: &RefCell<ActiveDrags>, key: &str) -> bool {
    drags.borrow().0.iter().any(|k| k == key)
}

fn set_dragging(drags: &RefCell<ActiveDrags>, key: &str, active: bool) {
    let mut drags = drags.borrow_mut();
    if active {
        if drags.0.len() >= MAX_ACTIVE_DRAGS {
            drags.0.clear();
        }
        if !drags.0.iter().any(|k| k == key) {
            drags.0.push(key.to_owned());
        }
    } else {
        drags.0.retain(|k| k != key);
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

fn sanitize_dim(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { fallback }
}

fn sanitize_size([w, h]: [f32; 2], fallback: [f32; 2]) -> [f32; 2] {
    [sanitize_dim(w, fallback[0]), sanitize_dim(h, fallback[1])]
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
    width: f32,
    height: DialogHeight,
    layer_margin: f32,
    body_padded: bool,
    body_scrollable: bool,
    header: bool,
    close_label: Option<String>,
    close_disabled: bool,
    close: Option<CloseAttach>,
    button: Option<Box<dyn FnOnce(El) -> El>>,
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
            None => (self.width, self.height, None),
        };
        let pad_body = |el: El| {
            let el = el.px(dm.padding).pb(dm.padding);
            if self.header { el } else { el.pt(dm.padding) }
        };
        let body = col().key("body").w_full().shrink().min_h(0.0);
        let body = match (self.body_padded, self.body_scrollable) {
            (false, false) => body.children(self.body),
            (true, false) => pad_body(body).children(self.body),
            (false, true) => body.scroll(ScrollSpec { stick_bottom: false }).children(self.body),
            // Keep padding on an inner column so bottom padding is included in the scroll extent
            // and reachable at max scroll, while wheel events over the side gutters still scroll.
            (true, true) => body
                .scroll(ScrollSpec { stick_bottom: false })
                .child(pad_body(col().w_full()).children(self.body)),
        };
        let (mut panel, body) = match height {
            DialogHeight::Fit => (col(), body),
            DialogHeight::Fixed(h) => (col().h(h), body.grow(1.0)),
        };
        if self.preserve_focus_on_body_press {
            // Full-panel sibling shield below header/body/footer (shared headless primitive from #3857).
            panel = panel.child(crate::headless::Dialog::focus_shield());
        }
        let movable_state = self.movable.as_ref().map(|m| (m.offset, Rc::clone(&m.on_move)));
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
            let mut header = row().key("header").w_full().padding(dm.padding).items_start();
            if let Some(movable) = self.movable {
                if self.preserve_focus_on_body_press {
                    header = header.preserve_focus_on_press(true);
                }
                // Full-header sibling below title and close button: covers title, description, and
                // header padding as the drag handle without making `close` inherit its `Grab`
                // cursor, so `close` keeps normal button cursor rules (including `Cx::press_cursor`
                // and `Cx::disabled_cursor`).
                let handle = el()
                    .key("header-drag")
                    .role("none")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .a11y_hidden()
                    .focusable(false);
                header = header.child((movable.attach)(handle, drags, self.key.clone()));
            }
            header = header.child(title);
            if let Some(button) = self.button.filter(|_| self.close_button) {
                let close_label = self.close_label
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| rune::labels::label(rune::Label::Close));
                let close_size = dm.close_button_size.unwrap_or(ControlSize::Regular);
                let dismiss = IconButton::new(k.glyph.close).variant(self.close_variant)
                    .control_size(close_size).label(close_label).disabled(self.close_disabled)
                    .build(k).key("close");
                let dismiss = if self.close_disabled {
                    if is_movable { dismiss.hit() } else { dismiss }
                } else {
                    button(dismiss)
                };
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
                let dismiss = if use_icon_button_metrics {
                    dismiss
                } else {
                    dismiss.size(k.text_size(20.0), k.text_size(20.0)).mt(-2.0).mr(-2.0)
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
            panel = panel.child((resizable.attach)(handle, start_size, movable_state));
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
            .click_outside(self.outside)
            .close_disabled(self.close_disabled)
            .label(self.title)
            .description(self.description.unwrap_or_default())
            .scrim(el().fill(k.c.scrim).token_motion(k.motion.overlay))
            .layer_box(col().padding(self.layer_margin).center())
            .content(panel);
        if let Some(close) = self.close {
            dialog = close(dialog);
        }
        dialog.build(layer);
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
