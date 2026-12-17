#![forbid(unsafe_code)]
#![cfg_attr(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    allow(dead_code)
)]
//! Minimal self-contained element builders and POD types for `flat-core` builds.
//!
//! Covers the exact surface consumed by `flat_core` and `examples/hello-400k` without depending on
//! `rune-el`.

use std::any::Any;
use std::marker::PhantomData;
use std::rc::Rc;

use rune_core::Color;
use rune_core::cold::SharedBox;
pub use rune_core::keys::KeyEvent;
use rune_core::tok::{TextStyle, type_};
use rune_layout::length::{Dimension, LengthPercentageAuto};
use rune_layout::types::{AlignItems, FlexDirection, JustifyContent};
use rune_layout::{CompactStyle, Rect};
use rune_motion::Spring;

/// Type-erased press callback invoked with mutable app state and a transaction handle.
pub type PressFn = Rc<dyn Fn(&mut dyn Any, &mut Tx)>;

/// Minimal view-building context for `flat-core` builds.
pub struct Cx<S>(PhantomData<fn(&mut S)>);

impl<S> Cx<S> {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

/// Minimal transaction handle passed to `flat-core` callbacks.
#[derive(Default)]
pub struct Tx;

/// Horizontal text alignment within a text element's content box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// Axis-specific clip mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ClipAxes {
    #[default]
    Both,
    X,
    Y,
}

impl ClipAxes {
    #[inline(always)]
    pub(crate) fn intersect(self, outer: [f32; 4], rect: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Both => [
                outer[0].max(rect[0]),
                outer[1].max(rect[1]),
                outer[2].min(rect[2]),
                outer[3].min(rect[3]),
            ],
            Self::X => [outer[0].max(rect[0]), outer[1], outer[2].min(rect[2]), outer[3]],
            Self::Y => [outer[0], outer[1].max(rect[1]), outer[2], outer[3].min(rect[3])],
        }
    }
}

/// Box shadow parameters for `flat-core` elements.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shadow {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) blur: f32,
    pub(crate) spread: f32,
    pub(crate) color: Color,
    pub(crate) inset: bool,
}

/// Plain text specification stored on text elements.
#[derive(Clone)]
pub(crate) struct TextSpec {
    pub(crate) content: String,
    pub(crate) style: TextStyle,
    pub(crate) color: Color,
    pub(crate) align: Align,
    pub(crate) wrap: bool,
    pub(crate) max_lines: u32,
}

/// Conversion into a sibling key string for [`El::key`].
pub trait IntoMemoKey {
    /// Converts `self` into an owned key string.
    fn into_key(self) -> String;
}

impl IntoMemoKey for &str {
    #[inline]
    fn into_key(self) -> String {
        self.to_owned()
    }
}

impl IntoMemoKey for String {
    #[inline]
    fn into_key(self) -> String {
        self
    }
}

impl IntoMemoKey for &String {
    #[inline]
    fn into_key(self) -> String {
        self.clone()
    }
}

/// Conversion into plain text content for [`text`].
pub trait IntoTextStr {
    /// Converts `self` into an owned UTF-8 string.
    fn into_text_str(self) -> String;
}

impl IntoTextStr for &str {
    #[inline]
    fn into_text_str(self) -> String {
        self.to_owned()
    }
}

impl IntoTextStr for String {
    #[inline]
    fn into_text_str(self) -> String {
        self
    }
}

impl IntoTextStr for &String {
    #[inline]
    fn into_text_str(self) -> String {
        self.clone()
    }
}

mod sealed {
    use std::marker::PhantomData;

    use super::PressFn;

    pub struct StateOnly<S>(PhantomData<fn(&mut S)>);
    pub struct StateTx<S>(PhantomData<fn(&mut S)>);

    pub trait Sealed<M> {
        fn into_press_fn(self) -> PressFn;
    }
}

/// Sealed conversion into an [`El::on_press`] callback (`Fn(&mut S)` or `Fn(&mut S, &mut Tx)`).
pub trait IntoPressHandler<M>: sealed::Sealed<M> {}

impl<S: 'static, F: Fn(&mut S) + 'static> sealed::Sealed<sealed::StateOnly<S>> for F {
    #[inline]
    fn into_press_fn(self) -> PressFn {
        Rc::new(move |any: &mut dyn Any, _tx: &mut Tx| {
            if let Some(s) = any.downcast_mut::<S>() {
                self(s);
            }
        })
    }
}

impl<S: 'static, F: Fn(&mut S) + 'static> IntoPressHandler<sealed::StateOnly<S>> for F {}

impl<S: 'static, F: Fn(&mut S, &mut Tx) + 'static> sealed::Sealed<sealed::StateTx<S>> for F {
    #[inline]
    fn into_press_fn(self) -> PressFn {
        Rc::new(move |any: &mut dyn Any, tx: &mut Tx| {
            if let Some(s) = any.downcast_mut::<S>() {
                self(s, tx);
            }
        })
    }
}

impl<S: 'static, F: Fn(&mut S, &mut Tx) + 'static> IntoPressHandler<sealed::StateTx<S>> for F {}

/// Minimal element node for `flat-core` builds.
pub struct El {
    pub(crate) style: CompactStyle,
    pub(crate) children: Vec<El>,
    key: Option<String>,
    role: Option<&'static str>,
    pub(crate) text: Option<SharedBox<TextSpec>>,
    pub(crate) fill: Color,
    pub(crate) hover: Color,
    pub(crate) hover_fill: Option<Color>,
    pub(crate) focus_fill: Option<Color>,
    pub(crate) border: Color,
    pub(crate) border_width: f32,
    pub(crate) radii: [f32; 4],
    pub(crate) opacity: f32,
    pub(crate) shadows: Vec<Shadow>,
    pub(crate) clip_axes: Option<ClipAxes>,
    pub(crate) motion: Option<Spring>,
    pub(crate) on_press: Option<PressFn>,
    pub(crate) focusable: bool,
    pub(crate) inert: bool,
    pub(crate) disabled: bool,
    pub(crate) instant_geom: bool,
    pub(crate) animated_changes: bool,
}

fn base(dir: FlexDirection) -> El {
    El {
        style: CompactStyle::rune_base(dir),
        children: Vec::new(),
        key: None,
        role: None,
        text: None,
        fill: Color::TRANSPARENT,
        hover: Color::TRANSPARENT,
        hover_fill: None,
        focus_fill: None,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radii: [0.0; 4],
        opacity: 1.0,
        shadows: Vec::new(),
        clip_axes: None,
        motion: None,
        on_press: None,
        focusable: false,
        inert: false,
        disabled: false,
        instant_geom: false,
        animated_changes: false,
    }
}

/// A plain box.
#[inline]
pub fn el() -> El {
    base(FlexDirection::Row)
}

/// A horizontal flex container.
#[inline]
pub fn row() -> El {
    base(FlexDirection::Row)
}

/// A vertical flex container.
#[inline]
pub fn col() -> El {
    base(FlexDirection::Column)
}

/// A plain text element.
#[inline]
pub fn text(content: impl IntoTextStr) -> El {
    let mut e = base(FlexDirection::Row);
    e.role = Some("text");
    e.text = Some(SharedBox::new(TextSpec {
        content: content.into_text_str(),
        style: type_::BODY,
        color: Color::WHITE,
        align: Align::Start,
        wrap: false,
        max_lines: 0,
    }));
    e
}

impl El {
    #[inline]
    pub(crate) fn key_ref(&self) -> Option<&str> {
        self.key.as_deref()
    }

    #[inline]
    pub(crate) fn role_name(&self) -> &'static str {
        self.role.unwrap_or("group")
    }

    #[inline]
    pub fn key(mut self, key: impl IntoMemoKey) -> Self {
        self.key = Some(key.into_key());
        self
    }

    #[inline]
    pub fn role(mut self, role: &'static str) -> Self {
        self.role = Some(role);
        self
    }

    #[inline]
    pub fn label(self, label: impl Into<String>) -> Self {
        let _ = label;
        self
    }

    #[inline]
    pub fn checked(self, on: bool) -> Self {
        let _ = on;
        self
    }

    #[inline]
    pub fn focusable(mut self, enabled: bool) -> Self {
        self.focusable = enabled && !self.disabled;
        self
    }

    #[inline]
    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.style.set_width(Dimension::length(w));
        self.style.set_height(Dimension::length(h));
        self
    }

    #[inline]
    pub fn w_full(mut self) -> Self {
        self.style.set_width(Dimension::percent(1.0));
        self
    }

    #[inline]
    pub fn h_full(mut self) -> Self {
        self.style.set_height(Dimension::percent(1.0));
        self
    }

    #[inline]
    pub fn px(mut self, p: f32) -> Self {
        self.style.set_pad_left(p);
        self.style.set_pad_right(p);
        self
    }

    #[inline]
    pub fn py(mut self, p: f32) -> Self {
        self.style.set_pad_top(p);
        self.style.set_pad_bottom(p);
        self
    }

    #[inline]
    pub fn gap(mut self, g: f32) -> Self {
        self.style.set_gap(g, g);
        self
    }

    #[inline]
    pub fn center(mut self) -> Self {
        self.style.set_align_items(AlignItems::CENTER);
        self.style.set_justify_content(JustifyContent::CENTER);
        self
    }

    #[inline]
    pub fn center_y(mut self) -> Self {
        self.style.set_align_items(AlignItems::CENTER);
        self
    }

    #[inline]
    pub fn absolute(mut self, left: f32, top: f32) -> Self {
        self.style.set_absolute_inset(Rect {
            left: LengthPercentageAuto::length(left),
            right: LengthPercentageAuto::AUTO,
            top: LengthPercentageAuto::length(top),
            bottom: LengthPercentageAuto::AUTO,
        });
        self
    }

    #[inline]
    pub fn radius(mut self, r: f32) -> Self {
        self.radii = [r; 4];
        self
    }

    #[inline]
    pub fn fill(mut self, c: Color) -> Self {
        self.fill = c;
        self
    }

    #[inline]
    pub fn hover(mut self, c: Color) -> Self {
        self.hover = c;
        self
    }

    #[inline]
    pub fn border(mut self, width: f32, c: Color) -> Self {
        self.border_width = width;
        self.border = c;
        self
    }

    #[inline]
    pub fn shadow(mut self, y: f32, blur: f32, color: Color) -> Self {
        self.shadows.push(Shadow {
            x: 0.0,
            y,
            blur,
            spread: 0.0,
            color,
            inset: false,
        });
        self
    }

    #[inline]
    pub fn motion(mut self, s: Spring) -> Self {
        self.motion = Some(s);
        self
    }

    #[inline]
    pub fn font(mut self, s: TextStyle) -> Self {
        if let Some(t) = &mut self.text {
            t.style = s;
        }
        self
    }

    #[inline]
    pub fn color(mut self, c: Color) -> Self {
        if let Some(t) = &mut self.text {
            t.color = c;
        }
        self
    }

    #[inline]
    pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
        self.on_press = Some(handler.into_press_fn());
        self.role.get_or_insert("button");
        self
    }

    #[inline]
    pub fn child(mut self, child: El) -> Self {
        self.children.push(child);
        self
    }
}
