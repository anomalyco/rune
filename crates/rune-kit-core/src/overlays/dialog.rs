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

use rune::{Anim, Color, Cursor, Direction, Drag, El, Phase, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use crate::{ControlSize, IconButton, IconButtonVariant, Kit};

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
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self { key: key.into(), title: title.into(), description: None, body: Vec::new(), open: false,
            modal: true, outside: true, width: DEFAULT_WIDTH, height: DialogHeight::Fixed(DEFAULT_HEIGHT),
            layer_margin: DEFAULT_LAYER_MARGIN, body_padded: false, body_scrollable: false, header: true,
            close_label: None, close_disabled: false, close: None, button: None,
            close_button: true, close_variant: IconButtonVariant::Ghost,
            footer: None, footer_fill: None, preserve_focus_on_body_press: true,
            movable: None, resizable: None }
    }
    pub fn open(mut self, open: bool) -> Self { self.open = open; self }
    /// Whether the dialog opens as a modal (`true` by default). With `false`, it opens without a
    /// scrim or focus trap so the window behind it stays interactive, and presses outside leave
    /// it open ([`Self::click_outside`] does not apply). Escape still closes it through
    /// [`Self::on_close`] (as an [`El::on_escape`] surface) unless [`Self::close_disabled`] is
    /// set.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("issues", "Import issues")
    ///     .open(s.open)
    ///     .modal(false)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn modal(mut self, modal: bool) -> Self { self.modal = modal; self }
    /// Draws the panel `offset` points from its centred place and lets the user drag it by its
    /// header. Non-finite components of `offset` count as `0.0`.
    ///
    /// The draggable header area shows [`Cursor::Grab`] when idle and switches to
    /// [`Cursor::Grabbing`] while a drag is held (leaving the header's close button with the
    /// normal button cursor when not dragging); dragging it calls `on_move` with the offset at
    /// the press plus pointer travel (`[start_x + dx, start_y + dy]`), and the panel moves there
    /// immediately without a spring. A cancelled drag (Escape, window focus loss) calls `on_move`
    /// with the offset the drag began at. The app owns the offset (and may clamp it to the
    /// viewport) and passes it back on the next build. Works on both modal and non-modal dialogs.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool, at: [f32; 2] }
    /// # let s = App { open: true, at: [0.0, 0.0] };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("issues", "Import issues")
    ///     .open(s.open)
    ///     .modal(false)
    ///     .movable(s.at, |s: &mut App, at| s.at = at)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn movable<S: 'static>(
        mut self,
        offset: [f32; 2],
        on_move: impl Fn(&mut S, [f32; 2]) + 'static,
    ) -> Self {
        let start = sanitize_offset(offset);
        let on_move = Rc::new(on_move);
        let move_header = Rc::clone(&on_move);
        let move_any: MoveFn = Rc::new(move |any: &mut dyn Any, at| {
            if let Some(s) = any.downcast_mut::<S>() {
                on_move(s, at);
            }
        });
        self.movable = Some(Movable {
            offset: start,
            on_move: move_any,
            attach: Box::new(move |handle, drags, key| {
                let cursor = if is_dragging(&drags, &key) { Cursor::Grabbing } else { Cursor::Grab };
                handle.cursor(cursor).on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        set_dragging(&drags, &key, true);
                        d.set_data_xy(start);
                    }
                    Phase::Move => {
                        let [ox, oy] = d.data_xy();
                        tx.instant();
                        move_header(s, sanitize_offset([ox + d.dx, oy + d.dy]));
                    }
                    Phase::Up if d.cancelled() => {
                        set_dragging(&drags, &key, false);
                        tx.instant();
                        move_header(s, d.data_xy());
                    }
                    Phase::Up => {
                        set_dragging(&drags, &key, false);
                    }
                })
            }),
        });
        self
    }
    /// Sizes the panel to `size` (`[width, height]` in points) and places a 16×16 corner grip in
    /// the bottom-right corner (mirrored to bottom-left in RTL) painted in `k.c.icon_muted` with
    /// [`Cursor::ResizeNwse`] ([`Cursor::ResizeNesw`] in RTL). Negative components clamp to
    /// `0.0`, and non-finite components fall back to the dialog's configured width/height (480×368
    /// by default).
    ///
    /// `on_resize` receives the proposed `[width, height]` (clamped at `0.0`) and returns the
    /// clamped `[width, height]` stored by the app. When [`Self::movable`] is also set (in
    /// either call order), the drag pins the top-left corner (top-right in RTL) by shifting
    /// `movable`'s offset by half the clamped size delta so the panel does not drift past
    /// min/max bounds, and a cancelled drag (Escape, window focus loss, cancelled touch) restores
    /// both size and offset immediately. Without [`Self::movable`], the dialog resizes
    /// symmetrically around its centre (`start + 2 * delta`) so the dragged corner tracks the
    /// pointer 1:1.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool, at: [f32; 2], size: [f32; 2] }
    /// # let s = App { open: true, at: [0.0, 0.0], size: [480.0, 360.0] };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("issues", "Import issues")
    ///     .open(s.open)
    ///     .modal(false)
    ///     .movable(s.at, |s: &mut App, at| s.at = at)
    ///     .resizable(s.size, |s: &mut App, next| {
    ///         s.size = [next[0].clamp(280.0, 900.0), next[1].clamp(200.0, 700.0)];
    ///         s.size
    ///     })
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn resizable<S: 'static>(
        mut self,
        size: [f32; 2],
        on_resize: impl Fn(&mut S, [f32; 2]) -> [f32; 2] + 'static,
    ) -> Self {
        self.resizable = Some(Resizable {
            size,
            attach: Box::new(move |handle, start_size, movable| {
                let start_offset = movable.as_ref().map_or([0.0, 0.0], |(o, _)| *o);
                let move_fn = movable.map(|(_, f)| f);
                handle.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        d.set_data_rect([start_size[0], start_size[1], start_offset[0], start_offset[1]]);
                    }
                    Phase::Move => {
                        let [sw, sh, ox, oy] = d.data_rect();
                        let rtl = d.direction() == Direction::Rtl;
                        let dx = if rtl { -d.dx } else { d.dx };
                        let scale = if move_fn.is_some() { 1.0 } else { 2.0 };
                        let proposed = [
                            sanitize_dim(sw + dx * scale, sw),
                            sanitize_dim(sh + d.dy * scale, sh),
                        ];
                        tx.instant();
                        let clamped = sanitize_size(on_resize(s, proposed), [sw, sh]);
                        if let Some(on_move) = move_fn.as_ref() {
                            let dw = clamped[0] - sw;
                            let dh = clamped[1] - sh;
                            let next_ox = if rtl { ox - dw * 0.5 } else { ox + dw * 0.5 };
                            let next_oy = oy + dh * 0.5;
                            on_move(s, sanitize_offset([next_ox, next_oy]));
                        }
                    }
                    Phase::Up if d.cancelled() => {
                        let [sw, sh, ox, oy] = d.data_rect();
                        tx.instant();
                        on_resize(s, [sw, sh]);
                        if let Some(on_move) = move_fn.as_ref() {
                            on_move(s, [ox, oy]);
                        }
                    }
                    Phase::Up => {}
                })
            }),
        });
        self
    }
    pub fn description(mut self, description: impl Into<String>) -> Self { self.description = Some(description.into()); self }
    pub fn child(mut self, body: El) -> Self { self.body.push(body); self }
    pub fn width(mut self, width: f32) -> Self { self.width = width; self }
    /// Fixes the panel height in points in place of the standard 368 point height, clamped to
    /// the window's height less its layer margin (`16.0` points by default; see
    /// [`Self::layer_margin`]) just like the default. The body grows to fill the remaining height;
    /// enable [`Self::body_scrollable`] or give a scrolling child `.grow(1.0).shrink().min_h(0.0)`.
    /// Mutually exclusive with [`Self::fit`] (the last call wins); non-finite values are
    /// ignored and negative values clamp to `0.0`.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("browser", "Browse")
    ///     .open(s.open)
    ///     .width(680.0)
    ///     .height(520.0)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn height(mut self, height: f32) -> Self {
        if height.is_finite() {
            self.height = DialogHeight::Fixed(height.max(0.0));
        }
        self
    }
    /// Sizes the panel to its header and body instead of a fixed height (368 points by default),
    /// for short dialogs such as a confirmation. The panel is capped at the window's height less
    /// its layer margin (`16.0` points by default; see [`Self::layer_margin`]) and its body
    /// shrinks; enable [`Self::body_scrollable`] or give a growing child a scroll view with
    /// `.shrink().min_h(0.0)` so it takes what is left and scrolls. Mutually exclusive with
    /// [`Self::height`] (the last call wins).
    pub fn fit(mut self) -> Self { self.height = DialogHeight::Fit; self }
    /// Sets the uniform outer viewport edge margin in points around the dialog panel (`16.0` by
    /// default). Non-finite values are ignored (preserving the previous margin) and negative
    /// values clamp to `0.0`.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("compact", "Preferences")
    ///     .open(s.open)
    ///     .layer_margin(8.0)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn layer_margin(mut self, margin: f32) -> Self {
        if margin.is_finite() {
            self.layer_margin = if margin > 0.0 { margin } else { 0.0 };
        }
        self
    }
    /// Applies standard header-aligned padding from
    /// [`DialogMetrics::padding`](crate::DialogMetrics::padding) to the dialog's built-in body
    /// container (`false` by default, leaving callers edge-to-edge control).
    ///
    /// When the built-in header is shown ([`Self::header`] is `true`), the header already carries
    /// `DialogMetrics::padding` on every side, so the body adds horizontal and bottom padding
    /// (`px` and `pb`) without doubling the vertical gap beneath the header. When
    /// [`Self::header`] is `false`, all four sides are padded with `DialogMetrics::padding`.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("prefs", "Preferences")
    ///     .open(s.open)
    ///     .body_padded(true)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn body_padded(mut self, padded: bool) -> Self {
        self.body_padded = padded;
        self
    }
    /// Turns the dialog's built-in body container into a vertical scroll viewport
    /// (`ScrollSpec { stick_bottom: false }`; `false` by default). Keeps the header and any
    /// [`Self::footer`] pinned while overflowing body content scrolls in both fixed-height
    /// ([`Self::height`]) and [`Self::fit`] dialogs. Composes cleanly with [`Self::body_padded`].
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("notes", "Release notes")
    ///     .open(s.open)
    ///     .fit()
    ///     .body_padded(true)
    ///     .body_scrollable(true)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn body_scrollable(mut self, scrollable: bool) -> Self {
        self.body_scrollable = scrollable;
        self
    }
    /// Shows the built-in header row (title, optional description, and close button) — the
    /// default. `false` omits the header row (and its [`Self::movable`] drag handle, while still
    /// applying the panel offset) so the body starts at the panel's top edge, keeping `title`
    /// (and any [`Self::description`]) as the dialog's accessible name and description and
    /// preserving the scrim, modal focus trap, Escape/outside-click dismissal, and panel chrome.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("custom", "Confirm action")
    ///     .open(s.open)
    ///     .header(false)
    ///     .fit()
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn header(mut self, shown: bool) -> Self { self.header = shown; self }
    pub fn click_outside(mut self, close: bool) -> Self { self.outside = close; self }
    /// The accessible name for the header's close button (the web's `aria-label`), `"Close"` by
    /// default. Accessibility-only (not drawn); blank values fall back to `"Close"`.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("confirm", "Confirmer")
    ///     .open(s.open)
    ///     .close_label("Fermer")
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn close_label(mut self, label: impl Into<String>) -> Self { self.close_label = Some(label.into()); self }
    /// Disables dismissal while an action is in flight (such as saving): when `true` and
    /// [`Self::on_close`] is set, the header's close button stays visible in its disabled state
    /// and Escape and outside clicks are ignored. Without [`Self::on_close`], the close button
    /// stays omitted and dismissal remains disabled.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool, saving: bool }
    /// # let s = App { open: true, saving: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("save", "Saving changes")
    ///     .open(s.open)
    ///     .close_disabled(s.saving)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn close_disabled(mut self, disabled: bool) -> Self { self.close_disabled = disabled; self }
    /// Shows the header's close button (the default). `false` leaves it out while Escape and
    /// outside clicks still request dismissal through [`Self::on_close`]: for a dialog whose own
    /// Cancel already says no, so there aren't two ways to.
    pub fn close_button(mut self, shown: bool) -> Self { self.close_button = shown; self }
    /// Visual variant for the header's close button ([`IconButtonVariant::Ghost`] by default).
    /// Applies alongside [`Self::close_label`] and [`Self::close_disabled`] whenever the close
    /// button is shown.
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, IconButtonVariant, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("rename", "Rename layer")
    ///     .open(s.open)
    ///     .close_variant(IconButtonVariant::Danger)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn close_variant(mut self, variant: IconButtonVariant) -> Self { self.close_variant = variant; self }
    /// Places a non-shrinking action band below the body, separated by a `k.c.border_base` top
    /// divider (`k.divider_thickness()`) and padded with [`DialogMetrics::padding`](crate::DialogMetrics::padding),
    /// with `footer` aligned to the logical end. The band keeps its height while the body shrinks
    /// and scrolls in both fixed-height ([`Self::height`]) and [`Self::fit`] dialogs.
    ///
    /// ```
    /// # use rune_kit_core::{Button, ButtonVariant, Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("rename", "Rename layer")
    ///     .open(s.open)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .footer(rune::row().gap(8.0)
    ///         .child(Button::new("Cancel").on_press(|s: &mut App| s.open = false).build(&kit))
    ///         .child(Button::new("Rename").variant(ButtonVariant::Submit).build(&kit)))
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn footer(mut self, footer: El) -> Self { self.footer = Some(footer); self }
    /// Fills the [`Self::footer`] band out to the panel's rounded bottom corners
    /// ([`DialogMetrics::radius`](crate::DialogMetrics::radius)). Ignored when no footer is set;
    /// without it the band shows the panel's own fill.
    pub fn footer_fill(mut self, fill: Color) -> Self { self.footer_fill = Some(fill); self }
    /// Keeps the currently focused control (such as a [`TextInput`](crate::TextInput)) focused when
    /// pressing non-interactive areas of the dialog panel, header, body, or footer — `true` by
    /// default, so clicking static labels or whitespace inside a modal dialog does not blur the
    /// field and trigger modal focus rescue onto the header's close button. Also preserves focus
    /// when dragging a [`Self::movable`] header or [`Self::resizable`] grip. Focusable controls,
    /// `on_key` containers, focusable scroll views, and selectable text inside the dialog still
    /// take focus and selection normally.
    ///
    /// Pass `false` to restore blur-on-empty-press (which triggers modal focus rescue on modal
    /// dialogs, or clears focus on non-modal dialogs).
    ///
    /// ```
    /// # use rune_kit_core::{Dialog, Kit};
    /// # struct App { open: bool }
    /// # let s = App { open: true };
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Dialog::new("rename", "Rename layer")
    ///     .open(s.open)
    ///     .preserve_focus_on_body_press(false)
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn preserve_focus_on_body_press(mut self, preserve: bool) -> Self {
        self.preserve_focus_on_body_press = preserve;
        self
    }
    /// Requests to dismiss the dialog: the header's close button, Escape, and outside clicks
    /// (when [`Self::modal`] and [`Self::click_outside`] are true). Without it a modal dialog
    /// still opens with its focus trap, leaves out the close button, and closes only from its
    /// own controls; a non-modal dialog omits the close button and ignores Escape.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + Clone + 'static) -> Self {
        let button = f.clone();
        self.button = Some(Box::new(move |e| e.on_press(button)));
        // The modal vs non-modal policy is applied at build time, regardless of builder call order.
        self.close = Some(Box::new(move |d| d.on_close(f)));
        self
    }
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
                    || match (k.metrics.icon_button, k.metrics.text_scale) {
                        (Some(_), None) => true,
                        (Some(ib), Some(scale)) => {
                            let def = crate::IconButtonMetrics::kit(k).regular;
                            let expected_icon = (def.icon as f64 * scale as f64) as f32;
                            let expected_size = (def.size as f64 + (expected_icon as f64 - def.icon as f64)) as f32;
                            (ib.regular.size - expected_size).abs() > 1e-3
                                || (ib.regular.icon - expected_icon).abs() > 1e-3
                                || (ib.regular.radius - def.radius).abs() > 1e-3
                        }
                        (None, _) => false,
                    };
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
