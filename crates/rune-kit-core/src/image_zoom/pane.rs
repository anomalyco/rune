//! Embedded app-pane image zoom surface ([`ImagePane`]): displays and zooms an image inside any
//! pane using [`ImageZoom`], without modal trapping, scrim, or preview bar chrome.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Color, Cursor, Drag, El, KeyEvent, Tx, el};

use super::ImageZoom;
use super::controls::PAD;
use crate::Kit;

const DEFAULT_KEY: &str = "image-zoom-pane";

type Lens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ImageZoom>;
type OnKey<S> = Rc<dyn Fn(&mut S, &KeyEvent, &mut Tx) -> bool>;

trait PaneBind {
    fn pane(&self, e: El, focus_key: String) -> El;
    fn layout(&self, e: El) -> El;
}

struct PaneHandlers<S> {
    lens: Lens<S>,
    key: Option<OnKey<S>>,
}

impl<S: 'static> PaneBind for PaneHandlers<S> {
    fn pane(&self, e: El, focus_key: String) -> El {
        let drag_lens = self.lens.clone();
        let wheel_lens = self.lens.clone();
        let magnify_lens = self.lens.clone();
        let key_lens = self.lens.clone();
        let first = self.key.clone();
        e.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            drag_lens(s).press_pane(d, &focus_key, tx);
        })
        .on_wheel(move |s: &mut S, ev, tx| {
            let z = wheel_lens(s);
            let pinch = (ev.mods.ctrl || ev.mods.cmd) && !ev.mods.alt;
            if !pinch && !z.zoomed() {
                if ev.touch {
                    tx.live_only();
                }
                return ev.touch;
            }
            z.wheel(ev, tx)
        })
        .on_magnify(move |s: &mut S, ev, tx| magnify_lens(s).magnify(ev, tx))
        .on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            if first.as_ref().is_some_and(|f| f(s, ev, tx)) {
                return true;
            }
            key_lens(s).pane_key(ev, tx)
        })
    }

    fn layout(&self, e: El) -> El {
        let lens = self.lens.clone();
        e.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            lens(s).observe_layout(r, tx);
        })
    }
}

struct ImagePaneCore {
    natural: [f32; 2],
    image: El,
    key: Cow<'static, str>,
    inset: [f32; 4],
    radius: f32,
    backdrop_fill: Option<Color>,
    pan_cursors: bool,
    label: Option<String>,
}

impl ImagePaneCore {
    fn new(natural: [f32; 2], image: El) -> ImagePaneCore {
        ImagePaneCore {
            natural,
            image,
            key: Cow::Borrowed(DEFAULT_KEY),
            inset: [PAD; 4],
            radius: 0.0,
            backdrop_fill: None,
            pan_cursors: true,
            label: None,
        }
    }

    fn build(
        self,
        zoom: &ImageZoom,
        _k: &Kit,
        size: Option<[f32; 2]>,
        reduced_motion: bool,
        bind: &dyn PaneBind,
    ) -> El {
        zoom.set_reduced_motion(reduced_motion);
        let auto = size.is_none();
        let pane_size = size.or_else(|| zoom.measured_size()).unwrap_or([0.0, 0.0]);
        let (body, fitted) = zoom.measure_in(pane_size, self.inset, self.natural);
        let [x, y, w, h] = zoom.image_base_rect(body, fitted);
        let scale = zoom.view().scale;
        let mut image = self
            .image
            .absolute(x, y)
            .size(w, h)
            .live_offset(zoom.pan_live())
            .instant_changes();
        if self.radius > 0.0 {
            image = image.radius(self.radius * scale);
        }
        let key = self.key.into_owned();
        let mut pane = el()
            .key(key.as_str())
            .role("group")
            .w_full()
            .h_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .clip_soft(0.0)
            .focusable(true);
        if let Some(fill) = self.backdrop_fill {
            pane = pane.fill(fill);
        }
        if let Some(label) = self.label {
            pane = pane.label(label);
        }
        if zoom.zoomed() && self.pan_cursors {
            pane = pane.cursor(if zoom.dragging() { Cursor::Grabbing } else { Cursor::Grab });
        }
        if auto {
            pane = bind.layout(pane);
        }
        bind.pane(pane, key).child(image)
    }
}

/// An embedded app-pane image zoom surface driven by [`ImageZoom`]: fits the image inside
/// configurable fit-only insets, pans edge-to-edge across the pane when zoomed, and clips softly
/// at the pane bounds without modal focus trapping, scrims, or preview bar chrome.
///
/// ```
/// # use rune::{Color, el};
/// # use rune_kit_core::{ImageZoom, Kit, Preview};
/// # struct App { zoom: ImageZoom }
/// # let s = App { zoom: ImageZoom::new() };
/// # let kit = Kit::neutral(true);
/// # let _ =
/// Preview::pane(|s: &mut App| &mut s.zoom, [1600.0, 1200.0], el().fill(Color::WHITE))
///     .key("inspector-image")
///     .inset([12.0, 12.0, 56.0, 12.0])
///     .label("Asset preview")
///     .build_auto(&s.zoom, &kit, false)
/// # ;
/// ```
pub struct ImagePane<S> {
    core: ImagePaneCore,
    handlers: PaneHandlers<S>,
}

impl<S: 'static> ImagePane<S> {
    /// Creates an embedded image zoom pane for `image` with natural pixel dimensions `natural`.
    pub fn new(
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut ImageZoom + 'static,
        natural: [f32; 2],
        image: El,
    ) -> ImagePane<S> {
        ImagePane {
            core: ImagePaneCore::new(natural, image),
            handlers: PaneHandlers { lens: Rc::new(lens), key: None },
        }
    }

    /// Element key for the pane (focused on pointer press so keyboard shortcuts reach it).
    /// Defaults to `"image-zoom-pane"`. Blank values leave the key unchanged.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        if let Some(key) = crate::nonblank(key) {
            self.core.key = Cow::Owned(key);
        }
        self
    }

    /// Fit-only `[top, right, bottom, left]` margins in points. Negative or non-finite sides clamp
    /// to `0.0`. Zoomed images pan edge-to-edge across the full pane. Defaults to `[12.0; 4]`.
    pub fn inset(mut self, inset: [f32; 4]) -> Self {
        self.core.inset = inset.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        self
    }

    /// Uniform fit-only padding in points on all four sides (`12.0` by default). Negative or
    /// non-finite values clamp to `0.0`.
    pub fn padding(mut self, points: f32) -> Self {
        let p = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self.core.inset = [p; 4];
        self
    }

    /// Corner radius of the image at fit (`0.0` by default), scaled with the current zoom level.
    pub fn radius(mut self, radius: f32) -> Self {
        self.core.radius = if radius.is_finite() { radius.max(0.0) } else { 0.0 };
        self
    }

    /// Optional background fill for the pane (transparent by default).
    pub fn backdrop_fill(mut self, color: Color) -> Self {
        self.core.backdrop_fill = Some(color);
        self
    }

    /// Whether a zoomed image shows `grab` / `grabbing` cursors (`true` by default).
    pub fn pan_cursors(mut self, on: bool) -> Self {
        self.core.pan_cursors = on;
        self
    }

    /// Optional accessible name (`aria-label`) on the pane group. Blank values leave it unset.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.core.label = crate::nonblank(label);
        self
    }

    /// Handles a key before [`ImageZoom::pane_key`]. Return `true` to consume it.
    pub fn on_key(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.handlers.key = Some(Rc::new(f));
        self
    }

    /// Builds the pane for an explicitly measured `size` in points. `reduced_motion` snaps eased
    /// zoom actions immediately.
    pub fn build(self, zoom: &ImageZoom, k: &Kit, size: [f32; 2], reduced_motion: bool) -> El {
        self.core.build(zoom, k, Some(size), reduced_motion, &self.handlers)
    }

    /// Builds the pane filling its parent container and measuring its laid-out size automatically
    /// via layout feedback (`on_layout_tx`). `reduced_motion` snaps eased zoom actions immediately.
    pub fn build_auto(self, zoom: &ImageZoom, k: &Kit, reduced_motion: bool) -> El {
        self.core.build(zoom, k, None, reduced_motion, &self.handlers)
    }
}
