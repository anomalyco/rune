//! [`Canvas`]: the pane that draws content in a [`ZoomPan`] view.

use std::borrow::Cow;

use rune::{Cursor, El, el};

use super::{CanvasBounds, WheelMode, ZoomPan, ZoomPanGeom, bind_canvas_with_wheel_mode};

type Lens<S> = std::rc::Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ZoomPan>;

fn sanitize_extent(v: f32) -> f32 {
    if v.is_finite() { v.max(1.0) } else { 1.0 }
}

enum Body {
    El(El),
    Scaled(Box<dyn FnOnce(f32) -> El>),
}

/// A pane of the size the app measured, clipping `content` (laid out at `content_size` points)
/// drawn at the [`ZoomPan`]'s view, with drag, wheel, pinch, double-click and keys wired.
///
/// ```
/// # use rune::{El, el};
/// # use rune_kit_core::{Canvas, ZoomPan};
/// # struct App { zoom: ZoomPan }
/// # fn tree(_detail: bool) -> El { el() }
/// # let s = App { zoom: ZoomPan::new() };
/// # let pane = [320.0, 480.0];
/// # let _ =
/// Canvas::scaled(|s: &mut App| &mut s.zoom, [784.0, 600.0], |scale| tree(scale >= 0.5))
///     .min_scale(0.35)
///     .padding(12.0)
///     .label("Chain of command")
///     .build(&s.zoom, pane)
/// # ;
/// ```
pub struct Canvas<S> {
    lens: Lens<S>,
    content: [f32; 2],
    body: Body,
    key: Cow<'static, str>,
    label: Option<String>,
    padding: f32,
    min_scale: f32,
    max_scale: f32,
    grows: bool,
    bounds: CanvasBounds,
    wheel_mode: Option<WheelMode>,
}

impl<S: 'static> Canvas<S> {
    /// `content` laid out at `content_size` points.
    pub fn new(lens: impl for<'a> Fn(&'a mut S) -> &'a mut ZoomPan + 'static, content_size: [f32; 2], content: El) -> Canvas<S> {
        Canvas::with_body(std::rc::Rc::new(lens), content_size, Body::El(content))
    }

    /// Content built for the scale it draws at in this build, so it can drop detail (labels,
    /// edges' arrowheads) that would be unreadable when zoomed out.
    pub fn scaled(lens: impl for<'a> Fn(&'a mut S) -> &'a mut ZoomPan + 'static, content_size: [f32; 2], content: impl FnOnce(f32) -> El + 'static) -> Canvas<S> {
        Canvas::with_body(std::rc::Rc::new(lens), content_size, Body::Scaled(Box::new(content)))
    }

    fn with_body(lens: Lens<S>, content_size: [f32; 2], body: Body) -> Canvas<S> {
        let g = ZoomPanGeom::default();
        Canvas {
            lens,
            content: content_size,
            body,
            key: Cow::Borrowed("zoom-pan-canvas"),
            label: None,
            padding: g.padding,
            min_scale: g.min_scale,
            max_scale: g.max_scale,
            grows: g.grows,
            bounds: g.bounds,
            wheel_mode: None,
        }
    }

    /// The pane's key, which a press focuses so its keys work. Give each canvas in a window its own.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Cow::Owned(key.into());
        self
    }

    /// The pane's accessible name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Points a fitted content keeps from the pane's edges, and a panned one can show past its
    /// own. 0 by default.
    pub fn padding(mut self, points: f32) -> Self {
        if points.is_finite() { self.padding = points.max(0.0); }
        self
    }

    /// The smallest scale, fit included: below it the content no longer fits and pans instead.
    /// 0.25 by default.
    pub fn min_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() && scale > 0.0 { self.min_scale = scale; }
        self
    }

    /// The largest scale. 8 by default.
    pub fn max_scale(mut self, scale: f32) -> Self {
        if scale.is_finite() && scale > 0.0 { self.max_scale = scale; }
        self
    }

    /// Whether a fit may draw content smaller than the pane larger than its own size. Off by
    /// default, so small content keeps its size.
    pub fn grows(mut self, on: bool) -> Self {
        self.grows = on;
        self
    }

    /// Controls how panning and overflow are clamped relative to the pane and padding
    /// ([`CanvasBounds::Bounded`] by default).
    pub fn bounds(mut self, bounds: CanvasBounds) -> Self {
        self.bounds = bounds;
        self
    }

    /// Sets how a plain mouse wheel behaves on this canvas (default defers to [`ZoomPan::wheel_mode`],
    /// which defaults to [`WheelMode::Pan`]).
    pub fn wheel_mode(mut self, mode: WheelMode) -> Self {
        self.wheel_mode = Some(mode);
        self
    }

    /// The pane, `size` points (as the app measured it, e.g. with `Cx::layout_size`). It fills
    /// its parent's width and grows in a column.
    pub fn build(self, zoom: &ZoomPan, size: [f32; 2]) -> El {
        let [cw, ch] = [sanitize_extent(self.content[0]), sanitize_extent(self.content[1])];
        let (scale, [x, y]) = zoom.measure(ZoomPanGeom {
            content: [cw, ch],
            viewport: size,
            padding: self.padding,
            min_scale: self.min_scale,
            max_scale: self.max_scale.max(self.min_scale),
            grows: self.grows,
            bounds: self.bounds,
        });
        let content = match self.body {
            Body::El(e) => e,
            Body::Scaled(f) => f(scale),
        };
        let content = content.absolute(x, y).unmirrored().size(cw, ch).origin(0.0, 0.0).scale(scale).live_offset(zoom.pan_live_binding());
        let cursor = match (zoom.panning(), zoom.overflows()) {
            (true, _) => Cursor::Grabbing,
            (false, true) => Cursor::Grab,
            _ => Cursor::Default,
        };
        let key = self.key.into_owned();
        let mut pane = el()
            .key(key.clone())
            .role("group")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .clip_soft(0.0)
            .focusable(true)
            .cursor(cursor);
        if let Some(label) = self.label { pane = pane.label(label); }
        bind_canvas_with_wheel_mode(pane, self.lens, key, self.wheel_mode).child(content)
    }
}
