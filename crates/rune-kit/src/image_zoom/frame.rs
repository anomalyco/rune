//! Full-window preview frame ([`PreviewFrame`]) for arbitrary content (text, PDFs, loading states)
//! sharing [`super::Preview`]'s modal root, focus, Escape, backdrop click-outside, keys and bottom
//! bar styling.

use std::rc::Rc;

use rune::{Color, El, Icon, Key, KeyEvent, Tx, col, el};

use super::controls::{ControlsBind, ControlsConfig, KEY, PAD, band};
use crate::{Button, IconButton, Kit};

type OnAction<S> = Rc<dyn Fn(&mut S, &mut Tx)>;
type OnKey<S> = Rc<dyn Fn(&mut S, &KeyEvent, &mut Tx) -> bool>;

trait FrameBind: ControlsBind {
    fn root(&self, e: El) -> El;
    fn backdrop(&self, e: El) -> El;
}

struct FrameZoomHandlers<S> {
    zoom_out: OnAction<S>,
    fit: OnAction<S>,
    zoom_in: OnAction<S>,
}

struct FrameHandlers<S> {
    close: Option<OnAction<S>>,
    key: Option<OnKey<S>>,
    zoom: Option<FrameZoomHandlers<S>>,
}

impl<S> Default for FrameHandlers<S> {
    fn default() -> Self {
        Self { close: None, key: None, zoom: None }
    }
}

impl<S: 'static> ControlsBind for FrameHandlers<S> {
    fn zoom_out(&self, b: IconButton) -> IconButton {
        match &self.zoom {
            Some(z) => {
                let f = z.zoom_out.clone();
                b.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
            }
            None => b,
        }
    }

    fn zoom_in(&self, b: IconButton) -> IconButton {
        match &self.zoom {
            Some(z) => {
                let f = z.zoom_in.clone();
                b.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
            }
            None => b,
        }
    }

    fn fit(&self, b: Button) -> Button {
        match &self.zoom {
            Some(z) => {
                let f = z.fit.clone();
                b.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
            }
            None => b,
        }
    }

    fn close(&self, b: IconButton) -> IconButton {
        let close = self.close.clone();
        b.on_press_tx(move |s: &mut S, tx: &mut Tx| {
            if let Some(c) = &close {
                c(s, tx);
            }
        })
    }
}

impl<S: 'static> FrameBind for FrameHandlers<S> {
    fn backdrop(&self, e: El) -> El {
        let backdrop_close = self.close.clone();
        e.on_background_press_tx(move |s: &mut S, tx: &mut Tx| {
            tx.focus(KEY, false);
            if let Some(c) = &backdrop_close {
                c(s, tx);
            }
        })
    }

    fn root(&self, e: El) -> El {
        let (dismiss, key_close) = (self.close.clone(), self.close.clone());
        let first = self.key.clone();
        let (key_out, key_fit, key_in) = match &self.zoom {
            Some(z) => (Some(z.zoom_out.clone()), Some(z.fit.clone()), Some(z.zoom_in.clone())),
            None => (None, None, None),
        };
        e.modal_tx(false, move |s: &mut S, tx: &mut Tx| {
            if let Some(c) = &dismiss {
                c(s, tx);
            }
        })
        .on_wheel(|_: &mut S, _, _: &mut Tx| true)
        .on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if first.as_ref().is_some_and(|f| f(s, ev, tx)) {
                return true;
            }
            let m = ev.mods;
            match &ev.key {
                Key::Escape => {
                    if let Some(c) = &key_close {
                        c(s, tx);
                    }
                    true
                }
                Key::Command(c) if !m.alt => match c {
                    '=' | '+' => {
                        if let Some(f) = &key_in {
                            f(s, tx);
                            true
                        } else {
                            false
                        }
                    }
                    '-' | '_' => {
                        if let Some(f) = &key_out {
                            f(s, tx);
                            true
                        } else {
                            false
                        }
                    }
                    '0' => {
                        if let Some(f) = &key_fit {
                            f(s, tx);
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                },
                _ => false,
            }
        })
    }
}

struct PreviewFrameCore {
    content: El,
    level: Option<String>,
    controls: ControlsConfig,
}

impl PreviewFrameCore {
    fn new(content: El) -> Self {
        Self { content, level: None, controls: ControlsConfig::default() }
    }

    fn build(self, k: &Kit, bind: &dyn FrameBind) -> El {
        let bar_row = self.controls.build_row(self.level, k, bind);
        // A sibling backdrop catches outside clicks behind `body` and `bar_row`, so selectable
        // text inside `content` never resolves up to the backdrop handler. Marking `content` with
        // `no_window_drag` makes it a primary hit target without wrapping it (preserving
        // `w_full`/`h_full` sizing) and without overwriting any `on_press` on `content` itself.
        let backdrop = bind.backdrop(el().key("image-preview-backdrop").absolute(0.0, 0.0).w_full().h_full());
        let body = col()
            .key("image-preview-body")
            .pin(Some(PAD), Some(band(k)), Some(PAD), Some(band(k)))
            .center()
            .child(self.content.no_window_drag());
        bind.root(el().key(KEY).absolute(0.0, 0.0).w_full().h_full().focusable(true).no_focus_ring())
            .child(backdrop)
            .child(body)
            .child(bar_row)
    }
}

/// A full-window preview frame over the app's scrim for arbitrary content (text files, PDF pages,
/// loading states): shares [`super::Preview`]'s modal root ([`KEY`]), focus, Escape, backdrop
/// click-outside, close button ([`super::CLOSE_KEY`]) and bottom bar styling, with optional zoom
/// controls.
///
/// ```
/// # use rune::{el, text};
/// # use rune_kit::{Kit, PreviewFrame};
/// # struct App { open: bool, zoom: u32 }
/// # let kit = Kit::neutral(true);
/// # let _ =
/// PreviewFrame::new(el().size(480.0, 360.0).child(text("Document")))
///     .zoom(
///         "100%",
///         |s: &mut App, _| s.zoom = s.zoom.saturating_sub(25),
///         |s: &mut App, _| s.zoom = 100,
///         |s: &mut App, _| s.zoom += 25,
///     )
///     .on_close(|s: &mut App, _| s.open = false)
///     .build(&kit)
/// # ;
/// ```
pub struct PreviewFrame<S> {
    core: PreviewFrameCore,
    handlers: FrameHandlers<S>,
}

impl<S: 'static> PreviewFrame<S> {
    /// Wraps `content` in the preview modal frame, centred between the top and bottom bands.
    pub fn new(content: El) -> PreviewFrame<S> {
        PreviewFrame { core: PreviewFrameCore::new(content), handlers: FrameHandlers::default() }
    }

    /// Shows the −, `level` (fit) and + zoom controls beside the close button, matching
    /// [`super::Preview`]'s zoom bar, and binds ⌘ −, ⌘ 0 and ⌘ + to them. Without this call, the
    /// bar shows only the close button.
    pub fn zoom(
        mut self,
        level: impl Into<String>,
        on_zoom_out: impl Fn(&mut S, &mut Tx) + 'static,
        on_fit: impl Fn(&mut S, &mut Tx) + 'static,
        on_zoom_in: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        self.core.level = Some(level.into());
        self.handlers.zoom = Some(FrameZoomHandlers {
            zoom_out: Rc::new(on_zoom_out),
            fit: Rc::new(on_fit),
            zoom_in: Rc::new(on_zoom_in),
        });
        self
    }

    /// How the bottom controls pill and any [`Self::leading`] / [`Self::trailing`] elements come
    /// and go.
    pub fn controls_transition(mut self, t: rune::Transition) -> Self {
        self.core.controls.controls = Some(t);
        self
    }

    /// An element flanking the controls pill on its leading side at an 8-point gap while the pill
    /// stays centred in the window. Shares [`Self::controls_transition`].
    pub fn leading(mut self, el: El) -> Self {
        self.core.controls.leading = Some(el);
        self
    }

    /// An element flanking the controls pill on its trailing side at an 8-point gap while the pill
    /// stays centred in the window. Shares [`Self::controls_transition`].
    pub fn trailing(mut self, el: El) -> Self {
        self.core.controls.trailing = Some(el);
        self
    }

    /// Overrides the controls pill's fill colour (`Kit.c.layer_01` by default).
    pub fn bar_fill(mut self, color: Color) -> Self {
        self.core.controls.bar_fill = Some(color);
        self
    }

    /// Called when the close button is pressed, Escape is pressed (and not consumed by
    /// [`Self::on_key`]), or the backdrop outside the content and controls is clicked.
    pub fn on_close(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.handlers.close = Some(Rc::new(f));
        self
    }

    /// Handle a key before the frame's own (Escape and, when [`Self::zoom`] is set, ⌘ +, ⌘ − and
    /// ⌘ 0). Return true to consume it.
    pub fn on_key(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.handlers.key = Some(Rc::new(f));
        self
    }

    /// The − and + glyphs when [`Self::zoom`] is set (the close button takes the kit's).
    pub fn icons(mut self, minus: &'static Icon, plus: &'static Icon) -> Self {
        self.core.controls.icons = Some([minus, plus]);
        self
    }

    /// Accessible names: zoom out, zoom to fit (also the level's tooltip), zoom in and close.
    pub fn labels(
        mut self,
        zoom_out: impl Into<String>,
        fit: impl Into<String>,
        zoom_in: impl Into<String>,
        close: impl Into<String>,
    ) -> Self {
        self.core.controls.set_labels(zoom_out, fit, zoom_in, close);
        self
    }

    /// Accessible name for the close button (handy when [`Self::zoom`] is omitted).
    pub fn close_label(mut self, close: impl Into<String>) -> Self {
        self.core.controls.set_close_label(close);
        self
    }

    /// Builds the preview frame using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        self.core.build(k, &self.handlers)
    }
}