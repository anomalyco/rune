//! Dialog surface: modal by default, or non-modal via [`Dialog::modal`] (`false`), and optionally
//! draggable by its header via [`Dialog::movable`]. Whether it's open is the app's; a modal
//! dialog's focus lifecycle is Rune's modal stack (`runtime/input/modal_focus.rs`), as Desktop's
//! dialog stack has it (`ui/src/context/dialog-machine.ts`): the top modal holds the trap, opens
//! on its content and hands focus back to where it was before it opened.
use rune::{Anim, Cursor, Drag, El, Phase, TextStyle, Tx, col, el, row, text};
use super::overlay::scrim_key;
use crate::{ControlSize, IconButton, IconButtonVariant, Kit};

type ClosePolicy = Box<dyn FnOnce(El, bool, bool) -> El>;

struct Movable {
    offset: [f32; 2],
    attach: Box<dyn FnOnce(El) -> El>,
}

fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn sanitize_offset([x, y]: [f32; 2]) -> [f32; 2] {
    [finite_or_zero(x), finite_or_zero(y)]
}

const DEFAULT_HEIGHT: f32 = 368.0;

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
    header: bool,
    close_label: Option<String>,
    close_disabled: bool,
    close: Option<ClosePolicy>,
    button: Option<Box<dyn FnOnce(El) -> El>>,
    close_button: bool,
    close_variant: IconButtonVariant,
    movable: Option<Movable>,
}
impl Dialog {
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self { key: key.into(), title: title.into(), description: None, body: Vec::new(), open: false,
            modal: true, outside: true, width: 480.0, height: DialogHeight::Fixed(DEFAULT_HEIGHT), header: true,
            close_label: None, close_disabled: false, close: None, button: None,
            close_button: true, close_variant: IconButtonVariant::Ghost, movable: None }
    }
    pub fn open(mut self, open: bool) -> Self { self.open = open; self }
    /// Whether the dialog opens as a modal (`true` by default). With `false`, it opens without a
    /// scrim or focus trap so the window behind it stays interactive, and presses outside leave
    /// it open ([`Self::click_outside`] does not apply). Escape still closes it through
    /// [`Self::on_close`] (as an [`El::on_escape`] surface) unless [`Self::close_disabled`] is
    /// set.
    ///
    /// ```
    /// # use rune_kit::{Dialog, Kit};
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
    /// The header shows [`Cursor::Grab`]; dragging it calls `on_move` with the offset at the press
    /// plus pointer travel (`[start_x + dx, start_y + dy]`), and the panel moves there immediately
    /// without a spring. A cancelled drag (Escape, window focus loss) calls `on_move` with the
    /// offset the drag began at. The app owns the offset (and may clamp it to the viewport) and
    /// passes it back on the next build. Works on both modal and non-modal dialogs.
    ///
    /// ```
    /// # use rune_kit::{Dialog, Kit};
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
        self.movable = Some(Movable {
            offset: start,
            attach: Box::new(move |header| {
                header.cursor(Cursor::Grab).on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => d.set_data_xy(start),
                    Phase::Move => {
                        let [ox, oy] = d.data_xy();
                        tx.instant();
                        on_move(s, sanitize_offset([ox + d.dx, oy + d.dy]));
                    }
                    Phase::Up if d.cancelled() => {
                        tx.instant();
                        on_move(s, d.data_xy());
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
    /// the window's height less its 16 point margin just like the default. The body grows to
    /// fill the remaining height; give a scrolling child `.grow(1.0).shrink().min_h(0.0)`.
    /// Mutually exclusive with [`Self::fit`] (the last call wins); non-finite values are
    /// ignored and negative values clamp to `0.0`.
    ///
    /// ```
    /// # use rune_kit::{Dialog, Kit};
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
    /// its 16 point margin and its body shrinks; give a growing child a scroll view with
    /// `.shrink().min_h(0.0)` so it takes what is left and scrolls. Mutually exclusive with
    /// [`Self::height`] (the last call wins).
    pub fn fit(mut self) -> Self { self.height = DialogHeight::Fit; self }
    /// Shows the built-in header row (title, optional description, and close button) — the
    /// default. `false` omits the header row (and its [`Self::movable`] drag handle, while still
    /// applying the panel offset) so the body starts at the panel's top edge, keeping `title`
    /// (and any [`Self::description`]) as the dialog's accessible name and description and
    /// preserving the scrim, modal focus trap, Escape/outside-click dismissal, and panel chrome.
    ///
    /// ```
    /// # use rune_kit::{Dialog, Kit};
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
    /// # use rune_kit::{Dialog, Kit};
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
    /// # use rune_kit::{Dialog, Kit};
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
    /// # use rune_kit::{Dialog, IconButtonVariant, Kit};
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
    /// Requests to dismiss the dialog: the header's close button, Escape, and outside clicks
    /// (when [`Self::modal`] and [`Self::click_outside`] are true). Without it a modal dialog
    /// still opens with its focus trap, leaves out the close button, and closes only from its
    /// own controls; a non-modal dialog omits the close button and ignores Escape.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + Clone + 'static) -> Self {
        let button = f.clone();
        self.button = Some(Box::new(move |e| e.on_press(button)));
        // The modal vs non-modal policy is applied at build time, regardless of builder call order.
        self.close = Some(Box::new(move |e, modal, outside| {
            if modal {
                e.modal(outside, f)
            } else {
                e.on_escape(move |s: &mut S, _: &mut Tx| f(s))
            }
        }));
        self
    }
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) {
        if !self.open { return; }
        let dm = k.dialog_metrics();
        let body = col().key("body").w_full().shrink().min_h(0.0).children(self.body);
        let (mut panel, body) = match self.height {
            DialogHeight::Fit => (col(), body),
            DialogHeight::Fixed(h) => (col().h(h), body.grow(1.0)),
        };
        let offset = self.movable.as_ref().map(|m| m.offset);
        if self.header {
            let title_font = dm.title.unwrap_or_else(|| {
                if self.description.is_some() { TextStyle { size: 15.0, tracking: -0.13, ..k.ty.ui_medium }.lh(20.0) }
                else { k.ty.ui_medium.lh(16.0) }
            });
            // The title wraps, as the description does: a long one (a translation, a file's name) takes
            // a second line instead of running under the close button beside it.
            let mut title = col().grow(1.0).shrink().gap(4.0).child(text(self.title.clone())
                .font(title_font).color(k.c.text_base).wrap().w_full());
            if let Some(description) = self.description.clone() {
                title = title.child(text(description).font(k.ty.ui.lh(20.0)).color(k.c.text_muted).wrap().w_full());
            }
            let is_movable = self.movable.is_some();
            let mut header = row().key("header").w_full().padding(dm.padding).items_start().child(title);
            if let Some(button) = self.button.filter(|_| self.close_button) {
                let close_label = self.close_label
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| rune::labels::label(rune::Label::Close));
                let dismiss = IconButton::new(k.glyph.close).variant(self.close_variant)
                    .control_size(ControlSize::Regular).label(close_label).disabled(self.close_disabled)
                    .build(k).key("close");
                let dismiss = if self.close_disabled {
                    if is_movable { dismiss.hit() } else { dismiss }
                } else {
                    button(dismiss)
                }
                .size(20.0, 20.0).mt(-2.0).mr(-2.0);
                header = header.child(dismiss);
            }
            if let Some(movable) = self.movable {
                header = (movable.attach)(header);
            }
            panel = panel.child(header);
        }
        panel = panel.description(self.description.unwrap_or_default());
        let mut panel = k.elevate(panel.key(format!("{}-dialog", self.key)).role("dialog").label(self.title)
            .w_full().max_w(self.width).shrink().min_h(0.0).radius(dm.radius).fill(k.c.layer_01)
            .child(body)
            .token_motion(k.motion.overlay), &k.elevation.overlay);
        if let Some([ox, oy]) = offset {
            panel = panel.offset(ox, oy).offset_motion(Anim::INSTANT);
        }
        if self.modal {
            panel = match (self.close, self.close_disabled) {
                (Some(close), false) => close(panel, true, self.outside),
                _ => panel.modal_trap(),
            };
            layer.push(el().key(scrim_key(&self.key)).absolute(0.0, 0.0).w_full().h_full()
                .fill(k.c.scrim).token_motion(k.motion.overlay).a11y_hidden());
        } else {
            panel = panel.hit();
            if let (Some(close), false) = (self.close, self.close_disabled) {
                panel = close(panel, false, false);
            }
        }
        layer.push(col().key(format!("{}-layer", self.key)).absolute(0.0, 0.0).w_full().h_full().padding(16.0).center().child(panel));
    }
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
mod tests;
