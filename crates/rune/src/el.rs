//! The element tree that view functions return. Plain data plus type-erased handlers.

use std::rc::Rc;

use rune_motion::{Anim, Spring, Transition};
use rune_taffy::prelude::*;

use crate::color::Color;
use crate::edit::TextEdit;
use crate::growth::{GROWTH, StreamEdge, edge};
use crate::shape::Shape;
use crate::states::{downcast, edit_fn};
use crate::text::{IconSource, Link, Span};
use crate::tok::TextStyle;

mod a11y;
mod anchor;
mod backdrop;
mod child_exit;
pub(crate) mod data;
mod direction;
pub(crate) mod drop;
pub(crate) mod effect;

/// An effect slot (`El::effect`): size it like any box.
pub fn effect(mark: u32) -> El {
    base(FlexDirection::Row).effect(mark)
}
mod element_info;
mod enter_delay;
mod focus;
pub(crate) mod grid;
mod growth;
mod handler_set;
mod handlers;
mod help;
mod highlight_texts;
mod input;
mod isolates;
pub(crate) mod items;
mod layout;
pub(crate) mod layout_watch;
mod live_colors;
pub mod motion;
mod paragraphs;
mod pills;
mod pixel_snap;
pub(crate) mod portal;
mod rare;
mod ride_trailing;
mod scroll;
mod selection_scope;
mod selection_style;
mod shader;
mod sticky;
mod text;

pub fn text(content: impl Into<String>) -> El {
    let mut e = base(FlexDirection::Row);
    e.role = RoleTag::TEXT;
    e.text = Some(crate::cold::SharedBox::new(TextSpec::new(content.into())));
    e
}
mod text_spec;
mod tx;
pub(crate) mod virtual_list;
pub(crate) mod virtual_rows;
mod visual;
mod visuals;

pub use a11y::{AutoComplete, Current, HasPopup, LiveRegion, Orientation};
pub(crate) use a11y::{A11y, Checked};
pub use anchor::{Anchor, Side, anchor_rect, anchor_rect_in};
pub(crate) use crate::clipboard::tx::{
    ClipboardFormatRead, ClipboardFormatsRead, ClipboardRead, CopyImageCallback, CopyImageFn,
    FormatReadFn, FormatsFn, PrimaryReadFn, PrimarySelectionRead, ReadFn,
};
pub use crate::cursor::{Cursor, CursorImage};
pub use crate::states::{StateAccess, StateRef};
pub use direction::Direction;
pub(crate) use direction::{DirEffect, DirEvent, Flow, Pin, mirror_anchor, mirror_side, mirror_visual, step as step_direction};
pub use drop::{DropDescription, DropDescriptionKind, DropFeedback, DropInfo, FileDragId};
pub(crate) use drop::{DropHoverFn, DropSpec};
pub(crate) use focus::{FocusSpec, ModalSpec, PressFocus};
pub(crate) use handlers::ActionFn;
pub(crate) use handler_set::{CustomA11yAction, FarFromBottomBasis, Handlers, IntersectionObserver};
pub use grid::{GridRow, grid};
pub use handlers::{
    A11yActionHandler, AcceptsDragHandler, AcceptsPayloadHandler, ActionHandler, AnyPressHandler, BoolHandler,
    ButtonHandler, Drag, DragEndHandler, DragHandler, DragPayloadHandler, DragPreviewHandler,
    DropFileHandlesHandler, DropFilesHandler, DropTextHandler, EditLens, FieldMenuBuildHandler,
    FieldMenuPickHandler, GestureArenaHandler, InputCopyHandler, InputPasteHandler, InputPressHandler, IntoPressHandler, KeyHandler,
    LayoutHandler, LinkHandler, LinkHoverHandler, LinkSecondaryHandler, MagnifyHandler,
    PasteContentHandler, PasteHandler, PayloadDragEndHandler, PayloadDragStartHandler,
    PayloadDropHandler, PayloadHoverHandler, Phase, PhysicalInputHandler, PillPressHandler,
    PointerEvent, PointerHandler, PointerKind, PointerMetrics, PointerPress, RotateHandler, ScrollBoolHandler, ScrollSnapHandler,
    SelectionChangeHandler, SmartMagnifyHandler, SpellcheckLanguagesHandler, StepHandler, SwipeEdge,
    TouchHandler, TxHandler, ValueHandler, VisibleRowsHandler, WheelHandler,
};
pub(crate) use handlers::{A11yActionFn, AnimCompleteFn, AnyPressFn, DragEndFn, DragFn, DragOutFn, InputKeyFn, PointerFn, PointerMotionFn, PointerTelemetry, PressFn, SetValueFn, StepFn, StepLimitFn, WindowDrag, merge_chain_flags, take_chain_flags};
#[cfg(any(test, target_os = "ios"))]
pub(crate) use handlers::altitude_azimuth_to_tilt;
#[cfg(any(test, target_os = "android"))]
pub(crate) use handlers::android_tilt_orientation_to_tilt;
pub use help::{HelpKey, TextHelp};
pub(crate) use help::{HELP_KEY, HELP_ROW, HelpKeyIcon, help_words};
pub use input::{Autofill, InputMode, InputSpec, TextGeometryLine, auto_grow, edit_access, text_input};
pub use text::{InputPress, edit_access_opt, secret_edit_access, secret_edit_access_opt, secret_input};
pub(crate) use input::InputModelFlags;
pub use items::VirtualItems;
pub use layout::{AlignContent, GridAutoFlow, GridTrack, JustifyItems, JustifySelf};
#[doc(hidden)]
pub use layout::PathBind;
pub use pills::{InlineIcon, InlineImage};
pub use portal::{EscapeBand, OverlayTarget};
pub(crate) use portal::{ElPortalCold, NodePortalCold, PortalEntry, PortalMeta, PortalSlot};
pub use rare::{ImePurpose, OptionAsAlt};
pub(crate) use rare::{ElCold, ElFlags, ElKey, RoleTag, VirtualFlat};
pub use rune_motion::Cycle;
pub use scroll::DragAutoScroll;
pub(crate) use scroll::FadeStyle;
pub use scroll::ScrollFade;
pub use scroll::{ScrollSnapAlign, ScrollSnapAxis, ScrollSnapStop, ScrollSnapType, ScrollSpec};
pub(crate) use scroll::{AtBottomFn, ScrollAxes, ScrollEdges, ScrollSnapFn, ScrollSnapSpec, VisibleRowsFn};
pub(crate) use selection_scope::{apply_selection_off, freeze_selected, selection_off};
pub use selection_style::{CaretStyle, SelectionStyle};
pub use shader::ElementShader;
pub use shader::MAX_SHADER_UNIFORM_BYTES;
pub use shader::MAX_SHADER_UNIFORM_FLOATS;
pub use shader::ShaderSpec;
pub use shader::ShaderUniforms;
pub(crate) use sticky::{Sticky, StickyEdge};
pub(crate) use text_spec::{Elide, Extract, InlineAnchor, LinkIds, TextCold, TextDir, TextDirEvent, TextFlags, TextRare, TrailingLastLine, sort_dedup_a11y_replacements, step_text_dir, wipe_links, wipe_string};
pub use text_spec::{LineFill, RevealUnit, TextShadow, TextSpec, TextStroke};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use tx::PreparedRequest;
pub(crate) use tx::{Commit, FocusAsk, GpuResourcesRead, MenuReturnFocusOp, FullScreenRequest, HoverSnapshot, InputVisualSnapshot, InputVisualSource, KeyedWake, KeyedWakeOp, KeymapSnapshot, KeymapTxOp, MotionSource, SelectRequest, SharedWindowRequest, SubtreeCaptureFn, SubtreeCaptureRequest, TraceCalls, innermost_hover_key, normalize_wake_deadline};
pub use tx::{PressActivation, ScrollGlide, Shell, Tx, WakeKey};
#[cfg(feature = "test-support")]
pub use tx::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
pub use virtual_list::ScrollAnchor;
pub(crate) use visual::{ClipAxes, DEFAULT_PERSPECTIVE_PT, PaintContain, PassiveShapeMode, ShapeBuilder, SubtreeTransform, VisualFlags};
pub use visual::{Visual, VisualCold};
pub(crate) use visuals::{GradientGeometry, LinearMask, MAX_GRADIENT_STOPS, RadialGradient, ScreenUnitOverride};
pub use visuals::{DotCycle, DotCycleDot, Outline, RadialRadius, ScaleMode, ScreenScale, Shadow, lottie, lottie_fit, lottie_static};

/// Transparent glyph-less text layer backed by app-placed character boxes
/// ([`PositionedText`](crate::PositionedText)), for selectable, copyable, and accessible text over
/// an externally painted page bitmap (such as a PDF).
///
/// Defaults to [`El::selectable`](El::selectable)`(true)` with [`Cursor::Text`]; draws zero
/// glyphs and paints only selection highlights, [`El::caret_browsing`] carets,
/// [`El::text_highlight`] / [`El::highlight_texts`], and [`Cx::mark_texts`](crate::Cx::mark_texts).
/// Participates in [`El::selection_group`], plain and HTML copy, [`Cx::selection_rects`](crate::Cx::selection_rects),
/// [`Runtime::text_offset_at`](crate::Runtime::text_offset_at), inline [`Link`] spans, AccessKit
/// `Role::TextRun` / `SetTextSelection` publication (AT-SPI, UI Automation, NSAccessibility), and
/// positioned web DOM mirror runs.
///
/// ```
/// use rune::{PositionedText, col, el, positioned_text};
///
/// let page = PositionedText::new(
///     "Hi\n",
///     vec![[10.0, 20.0, 8.0, 12.0], [18.0, 20.0, 4.0, 12.0], [0.0; 4]],
/// )
/// .view_box(612.0, 792.0);
/// let _view = col().selection_group(true).child(
///     el().size(612.0, 792.0).child(positioned_text(&page).w_full().h_full()),
/// );
/// ```
pub fn positioned_text(text: &crate::text::PositionedText) -> El {
    let mut e = base(FlexDirection::Row);
    e.role = RoleTag::TEXT;
    e.text = Some(crate::cold::SharedBox::new(TextSpec::new_positioned(text.clone())));
    e
}

pub(crate) type EditFn = Rc<dyn for<'a> Fn(crate::states::States<'a>) -> Option<&'a mut TextEdit>>;

/// A growth stack (the session timeline): children are rows whose heights ease on `spring`
/// with per-second speed limits; positions derive from the presented heights above. Rows an
/// animated commit puts in a new order slide from where they were drawn into their new places.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrowthSpec {
    pub spring: Spring,
    pub edge: StreamEdge,
}

impl Default for GrowthSpec {
    fn default() -> Self {
        GrowthSpec { spring: GROWTH, edge: edge::FEATHER }
    }
}

/// The selection highlight until [`El::selection_color`] or [`El::caret`] sets one.
pub(crate) const DEFAULT_SELECTION: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.2 };

pub use rune_image::Align;

/// [`El::on_link`]'s handler.
#[derive(Clone)]
pub(crate) struct LinkFn(pub LinkHandlerFn);
pub(crate) type LinkHandlerFn = Rc<dyn Fn(crate::states::States<'_>, &str, &mut Tx)>;

impl std::fmt::Debug for LinkFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LinkFn")
    }
}
/// [`El::on_link_secondary`]'s handler.
#[derive(Clone)]
pub(crate) struct LinkSecondaryFn(pub LinkSecondaryHandlerFn);
#[allow(clippy::type_complexity)]
pub(crate) type LinkSecondaryHandlerFn = Rc<dyn Fn(crate::states::States<'_>, &str, PointerPress, &mut Tx)>;
impl std::fmt::Debug for LinkSecondaryFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("LinkSecondaryFn") }
}
/// [`El::on_link_hover`]'s handler.
#[derive(Clone)]
pub(crate) struct LinkHoverFn(pub LinkHoverHandlerFn);
#[allow(clippy::type_complexity)]
pub(crate) type LinkHoverHandlerFn = Rc<dyn Fn(crate::states::States<'_>, Option<&str>, Option<[f32; 4]>, &mut Tx)>;
impl std::fmt::Debug for LinkHoverFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("LinkHoverFn") }
}

/// Default `truncate_fade` edge, in ems.
pub(crate) const TRUNCATE_FADE_EM: f32 = 1.5;

/// A root paste handler; `rich` is true only for [`El::on_paste_content`], so a plain
/// [`El::on_paste`] never asks the OS clipboard for HTML or RTF.
#[derive(Clone)]
pub(crate) struct PasteFn {
    pub(crate) rich: bool,
    pub(crate) call: InputPasteFn,
}
/// A pill's leading icon by its id; see [`El::pill_icon`].
pub(crate) type PillIconFn = Rc<dyn Fn(&str) -> Option<&'static crate::Icon>>;
/// A pill's leading full-colour image by its id; see [`El::pill_image`].
pub(crate) type PillImageFn = Rc<dyn Fn(&str) -> Option<crate::Pixels>>;
/// A pill's replacing inline image by its id; see [`El::pill_inline_image`].
pub(crate) type PillInlineImageFn = Rc<dyn Fn(&str) -> Option<InlineImage>>;
/// A pill's look by its id; see [`El::pill_style`].
pub(crate) type PillStyleFn = Rc<dyn Fn(&str) -> PillStyle>;
/// A pill's plain-text copy payload by its id; see [`El::pill_copy_text`].
pub(crate) type PillCopyTextFn = Rc<dyn Fn(&str) -> Option<String>>;
pub(crate) type PillPressFn = Rc<dyn Fn(crate::states::States<'_>, &str, PointerPress, &mut Tx) -> bool>;
pub(crate) type PillSecondaryFn = PillPressFn;

/// How one [`Mark::Pill`](crate::Mark::Pill) chip looks: any part left unset falls back to
/// [`El::pill_colors`] and [`El::pill_icon`], then the field's defaults. Build one with
/// `PillStyle::new().bg(..).ring(..).radius(..).pad_x(..).margin_x(..)`.
///
/// For a full-colour leading logo ([`Pixels`](crate::Pixels)) without giving up `Copy` or
/// `const` construction on `PillStyle`, attach [`El::pill_image`] on a `text_input` or
/// [`El::pill_with_image`] on static text.
#[derive(Clone, Copy, Debug, Default)]
pub struct PillStyle {
    pub(crate) bg: Option<Color>,
    pub(crate) fg: Option<Color>,
    pub(crate) icon: Option<&'static crate::Icon>,
    pub(crate) icon_anim_rate: Option<crate::AnimRate>,
    pub(crate) icon_playback: Option<crate::AnimPlayback>,
    pub(crate) ring: Option<(Color, f32)>,
    pub(crate) radius: Option<f32>,
    pub(crate) pad_x: Option<f32>,
    pub(crate) margin_x: Option<f32>,
}

impl PillStyle {
    pub const fn new() -> Self {
        Self { bg: None, fg: None, icon: None, icon_anim_rate: None, icon_playback: None, ring: None, radius: None, pad_x: None, margin_x: None }
    }
    /// The chip's colour.
    pub const fn bg(mut self, bg: Color) -> Self {
        self.bg = Some(bg);
        self
    }
    /// The label and icon colour.
    pub const fn fg(mut self, fg: Color) -> Self {
        self.fg = Some(fg);
        self
    }
    /// The leading icon, in the label's colour.
    pub const fn icon(mut self, icon: &'static crate::Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    /// Animation sampling frequency in Hz for an animated monochrome leading icon (default
    /// `30.0` Hz, or the enclosing element's [`El::icon_anim_fps`]). Pass
    /// [`Cycle::DISPLAY_RATE`](crate::Cycle::DISPLAY_RATE) (`0.0`) to follow the display refresh
    /// rate while active, or a positive rate (clamped to `>= 1.0` Hz) for timer-paced sampling.
    pub const fn icon_anim_fps(mut self, fps: f32) -> Self {
        self.icon_anim_rate = Some(crate::AnimRate::from_fps(fps));
        self
    }
    /// Application-controlled playback for an animated monochrome leading icon (default
    /// [`AnimPlayback::AUTO`](crate::AnimPlayback::AUTO), or the enclosing element's [`El::icon_playback`]).
    pub const fn icon_playback(mut self, playback: crate::AnimPlayback) -> Self {
        self.icon_playback = Some(playback);
        self
    }
    /// Holds an animated monochrome leading icon at normalized `progress` in `0.0..=1.0`
    /// (shorthand for `self.icon_playback(AnimPlayback::progress(progress))`).
    pub const fn icon_progress(mut self, progress: f32) -> Self {
        self.icon_playback = Some(crate::AnimPlayback::progress(progress));
        self
    }
    /// An inset `color` border ring `width` points wide around the chip (ignored when `width`
    /// is not finite and positive), matching [`LinkPaint::ring`](crate::text::LinkPaint::ring)
    /// and [`TextHighlight::ring`](crate::text::TextHighlight::ring).
    ///
    /// ```
    /// use rune::{Color, PillStyle};
    ///
    /// const MENTION: PillStyle = PillStyle::new()
    ///     .bg(Color { r: 0.2, g: 0.4, b: 0.9, a: 0.15 })
    ///     .ring(Color { r: 0.2, g: 0.4, b: 0.9, a: 0.6 }, 1.0)
    ///     .radius(999.0);
    /// ```
    pub const fn ring(mut self, color: Color, width: f32) -> Self {
        self.ring = if width > 0.0 && width.is_finite() { Some((color, width)) } else { None };
        self
    }
    /// Corner radius of the chip in points (default `5.0`), clamped to half the chip's height
    /// at paint time as CSS `border-radius` does. Non-finite or negative values become `0.0`.
    /// Pass a large value such as `999.0` for a full capsule shape.
    ///
    /// ```
    /// use rune::PillStyle;
    ///
    /// const CAPSULE: PillStyle = PillStyle::new().radius(999.0);
    /// ```
    pub const fn radius(mut self, points: f32) -> Self {
        self.radius = Some(if points.is_finite() && points > 0.0 { points } else { 0.0 });
        self
    }
    /// Horizontal padding inside the chip in points on each side of its label (and before any
    /// leading icon or image). Unset, defaults to `(font_size * 0.36).max(3.0)`. Non-finite or
    /// negative values become `0.0`.
    ///
    /// ```
    /// use rune::PillStyle;
    ///
    /// const TIGHT: PillStyle = PillStyle::new().pad_x(2.0).margin_x(0.0);
    /// ```
    pub const fn pad_x(mut self, points: f32) -> Self {
        self.pad_x = Some(if points.is_finite() && points > 0.0 { points } else { 0.0 });
        self
    }
    /// Horizontal outer margin outside the chip in points on each side, separating the chip from
    /// surrounding text. Unset, defaults to `(font_size * 0.12).max(1.5)`. Non-finite or negative
    /// values become `0.0`.
    ///
    /// ```
    /// use rune::PillStyle;
    ///
    /// const FLUSH: PillStyle = PillStyle::new().margin_x(0.0);
    /// ```
    pub const fn margin_x(mut self, points: f32) -> Self {
        self.margin_x = Some(if points.is_finite() && points > 0.0 { points } else { 0.0 });
        self
    }
}
pub(crate) type InputPressFn = Rc<dyn Fn(crate::states::States<'_>, &InputPress, &mut Tx) -> bool>;
pub(crate) type InputPasteFn = Rc<dyn Fn(crate::states::States<'_>, &crate::ClipboardContent, &mut Tx) -> bool>;
pub(crate) type InputCopyFn = Rc<dyn Fn(crate::states::States<'_>, bool, &mut Tx) -> Option<crate::ClipboardContent>>;
pub(crate) type FieldMenuBuildFn = Rc<dyn Fn(crate::states::States<'_>, &crate::FieldMenuContext, crate::PopupMenu) -> crate::PopupMenu>;
pub(crate) type FieldMenuPickFn = Rc<dyn Fn(crate::states::States<'_>, &str, &crate::FieldMenuContext, &mut Tx)>;
pub(crate) type PickFn = Box<dyn FnOnce(crate::states::States<'_>, Option<crate::Picked>, &mut Tx)>;
pub(crate) type PickStackFn = Box<dyn FnOnce(crate::states::States<'_>, Vec<crate::Picked>, &mut Tx)>;
pub(crate) type TextOffsetFn = Box<dyn FnOnce(crate::states::States<'_>, Option<usize>, &mut Tx)>;
pub(crate) type TextLineFn = Box<dyn FnOnce(crate::states::States<'_>, Option<crate::TextLine>, &mut Tx)>;
pub(crate) type ElementsReadFn = Box<dyn FnOnce(crate::states::States<'_>, &[crate::ElementInfo], &mut Tx)>;
pub(crate) type FrameDamageReadFn = Box<dyn FnOnce(crate::states::States<'_>, &crate::FrameDamage, &mut Tx)>;
pub(crate) type LayoutReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<[f32; 4]>, &mut Tx)>;
pub(crate) type PresentedReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<([f32; 4], f32)>, &mut Tx)>;
pub(crate) type AnchorReadFn = Box<dyn FnOnce(crate::states::States<'_>, Option<(String, f32)>, &mut Tx)>;

#[derive(Clone)]
pub(crate) enum PickRead {
    Element {
        within: Option<String>,
        x: f32,
        y: f32,
        pick: crate::Pick,
        f: Rc<std::cell::Cell<Option<PickFn>>>,
    },
    Stack {
        within: Option<String>,
        x: f32,
        y: f32,
        pick: crate::Pick,
        f: Rc<std::cell::Cell<Option<PickStackFn>>>,
    },
    TextOffset {
        key: String,
        x: f32,
        y: f32,
        f: Rc<std::cell::Cell<Option<TextOffsetFn>>>,
    },
    TextLine {
        key: String,
        byte: usize,
        f: Rc<std::cell::Cell<Option<TextLineFn>>>,
    },
    Elements {
        f: Rc<std::cell::Cell<Option<ElementsReadFn>>>,
    },
    FrameDamage {
        f: Rc<std::cell::Cell<Option<FrameDamageReadFn>>>,
    },
    Layout {
        key: String,
        f: Rc<std::cell::Cell<Option<LayoutReadFn>>>,
    },
    Presented {
        key: String,
        f: Rc<std::cell::Cell<Option<PresentedReadFn>>>,
    },
    RevealCaret { key: String, f: Rc<std::cell::Cell<Option<LayoutReadFn>>> },
    Anchor {
        key: String,
        f: Rc<std::cell::Cell<Option<AnchorReadFn>>>,
    },
}
impl std::fmt::Debug for PickRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Element { .. } => f.write_str("PickRead::Element"),
            Self::Stack { .. } => f.write_str("PickRead::Stack"),
            Self::TextOffset { .. } => f.write_str("PickRead::TextOffset"),
            Self::TextLine { .. } => f.write_str("PickRead::TextLine"),
            Self::Elements { .. } => f.write_str("PickRead::Elements"),
            Self::FrameDamage { .. } => f.write_str("PickRead::FrameDamage"),
            Self::Layout { .. } => f.write_str("PickRead::Layout"),
            Self::Presented { .. } => f.write_str("PickRead::Presented"),
            Self::RevealCaret { .. } => f.write_str("PickRead::RevealCaret"),
            Self::Anchor { .. } => f.write_str("PickRead::Anchor"),
        }
    }
}

/// What an `El::selection_copy` element copies for a selection inside it.
pub(crate) type SelectionCopy = Rc<dyn Fn(&crate::TextSelection) -> Option<String>>;
/// What an `El::virtual_document_copy` element copies from logical virtual-row endpoints.
pub(crate) type VirtualDocumentCopyFn = Rc<dyn Fn(&crate::VirtualDocumentCopyRange) -> Option<String>>;
/// `El::virtual_document_copy` registration: the caller's backing-document revision plus its
/// endpoint-based copy callback.
#[derive(Clone)]
pub(crate) struct VirtualDocumentCopy {
    pub(crate) revision: u64,
    pub(crate) call: VirtualDocumentCopyFn,
}
/// `El::on_selection_change`.
pub(crate) type SelectionChangeFn = Rc<dyn Fn(crate::states::States<'_>, &crate::SelectionChange, &mut Tx)>;

pub(crate) type LayoutTxFn = Rc<dyn Fn(crate::states::States<'_>, [f32; 4], &mut Tx)>;
pub(crate) type ScrollOffsetFn = Rc<dyn Fn(crate::ScrollPos)>;
pub(crate) type WindowFocusFn = Rc<dyn Fn(crate::states::States<'_>, bool, &mut Tx)>;
pub(crate) type LanguagesFn = Rc<dyn Fn(crate::states::States<'_>, Vec<String>, &mut Tx)>;

/// An element: layout, paint, children and handlers. Hot fields sit inline in three cache lines;
/// the rest wait behind `cold`, allocated on the first write.
#[derive(Clone)]
pub struct El {
    pub(crate) style: CompactStyle,
    pub(crate) vis: Visual,
    pub(crate) children: Vec<El>,
    pub(crate) key: ElKey,
    pub(crate) text: Option<crate::cold::SharedBox<TextSpec>>,
    pub(crate) handlers: crate::cold::Cold<Handlers>,
    /// The cached [`memo`](crate::memo) subtree this placeholder came from. Its children come
    /// before `children`; once the placeholder is expanded or given extra children,
    /// `ElFlags::MEMO_EXTENDED` says it is no longer that subtree itself.
    pub(crate) memo: Option<Rc<crate::memo::Built>>,
    pub(crate) cold: crate::cold::Cold<ElCold>,
    pub(crate) scale: f32,
    pub(crate) flags: ElFlags,
    pub(crate) role: RoleTag,
    pub(crate) vis_flags: VisualFlags,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<El>() == 192);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Option<El>>() == 192);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Visual>() == 40);

#[inline]
fn base(dir: FlexDirection) -> El {
    El {
        // Relative makes every element the containing block for its absolute children, so they
        // size and pin against their parent's padding box. Taffy's default (static) hands them
        // to the window instead, as CSS does.
        style: CompactStyle::rune_base(dir),
        vis: Visual::default(),
        children: Vec::new(),
        key: ElKey::NONE,
        text: None,
        handlers: crate::cold::Cold::NONE,
        memo: None,
        cold: crate::cold::Cold::NONE,
        scale: 1.0,
        flags: ElFlags::default(),
        role: RoleTag::GROUP,
        vis_flags: VisualFlags::default(),
    }
}

#[inline]
pub fn row() -> El {
    base(FlexDirection::Row)
}

#[inline]
pub fn col() -> El {
    base(FlexDirection::Column)
}

/// A plain box.
#[inline]
pub fn el() -> El {
    base(FlexDirection::Row)
}

/// Takes the free space along its parent's main axis.
#[inline]
pub fn spacer() -> El {
    base(FlexDirection::Row).grow(1.0)
}

/// A 1 pt horizontal divider scaled vertically by half at paint time (`height: 1px; transform:
/// scaleY(0.5)`), matching Chromium's sub-pixel hairline coverage at 1x, 1.5x and 2x while taking
/// 1 pt of layout height.
pub fn hairline(c: Color) -> El {
    el().h(1.0).fill(c).hairline()
}

/// A horizontal rule as a CSS `border-top: <width>px` on an empty box draws and lays out: its
/// width snapped to device pixels as a border's is (one whole pixel under a pixel), and that
/// many pixels of room in its column. So `rule(0.5, c)` between two rows takes 1 point at 1x,
/// 0.8 at 1.25x and 0.667 at 1.5x, where `el().h(0.5)` takes 0.5 at every scale, and a list of
/// rows split by Desktop's `border-bottom: 0.5px` ends where Chromium's does. It stretches
/// across its column; give it `w_full` or margins as a `<div>` takes them.
pub fn rule(width: f32, c: Color) -> El {
    base(FlexDirection::Row).border_sides([width, 0.0, 0.0, 0.0], c).border_layout()
}

/// Text with styled byte ranges; wraps at its width.
pub fn rich(content: impl Into<String>, spans: Vec<Span>) -> El {
    let mut e = text(content);
    if let Some(t) = &mut e.text {
        t.spans = if spans.len() <= 1 || spans.windows(2).all(|w| w[0].start < w[0].end && w[0].end <= w[1].start) {
            spans
        } else {
            crate::text::flatten_spans(&spans)
        };
        t.wrap = true;
    }
    e
}

/// An SVG icon from a static catalog (`&'static Icon`) or runtime-owned [`crate::OwnedIcon`] /
/// [`IconSource`], `size` points square (or what [`crate::text::set_icon_swap_size`] gives a
/// swapped static icon), tinted with `.color()`.
pub fn icon(i: impl Into<IconSource>, size: f32) -> El {
    let source = i.into();
    let size = match &source {
        IconSource::Static(ic) => crate::text::icon::swapped_size(ic, size),
        IconSource::Dynamic(_) => size,
    };
    let mut e = base(FlexDirection::Row).size(size, size);
    e.role = RoleTag::ICON;
    e.vis.cold_mut().icon = Some((source, Color::WHITE));
    e
}

/// An element that paints `shape`; size it like any element.
pub fn canvas(shape: Shape) -> El {
    let mut e = base(FlexDirection::Row).shape(shape);
    e.role = RoleTag::IMAGE;
    e
}

/// An element whose [`Shape`] is built from its laid-out size `[width, height]` (in points)
/// and the window's device `scale` on the frame it paints; size it like any element.
pub fn canvas_with(build: impl Fn([f32; 2], f32) -> Shape + 'static) -> El {
    let mut e = base(FlexDirection::Row).shape_with(build);
    e.role = RoleTag::IMAGE;
    e
}

/// An element whose [`Shape`] follows a live, thread-safe [`LiveShape`](crate::LiveShape)
/// handle without rebuilding or laying out the view; size it like any element.
pub fn canvas_live(shape: &crate::LiveShape) -> El {
    let mut e = base(FlexDirection::Row).live_shape(shape);
    e.role = RoleTag::IMAGE;
    e
}

/// An element whose [`Shape`] is built from its laid-out size `[width, height]` (in points),
/// device `scale`, and a cleared, capacity-recycled [`Shape`] buffer whenever `(size, scale)`
/// changes or `rev` is bumped via [`LiveRev::bump`](crate::LiveRev::bump); size it like any
/// element.
pub fn canvas_with_live(
    rev: &crate::LiveRev,
    build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static,
) -> El {
    let mut e = base(FlexDirection::Row).shape_with_live(rev, build);
    e.role = RoleTag::IMAGE;
    e
}

/// Paints a retained [`VectorScene`](crate::VectorScene) sampled at `time_secs` with its `view_box`.
pub fn canvas_vector(scene: &crate::VectorScene, time_secs: f64) -> El {
    canvas(scene.sample_shape(time_secs))
}

/// Paints a retained [`VectorScene`](crate::VectorScene) sampled at `time_secs` fitted to layout bounds.
pub fn canvas_vector_fit(scene: std::sync::Arc<crate::VectorScene>, time_secs: f64, fit: crate::VectorFit) -> El {
    canvas_with(move |size, _| scene.sample_shape_in(size, time_secs, fit))
}

impl El {

    /// Bind opacity directly to a latest-wins value, without rebuilding or laying out the view.
    pub fn live_opacity(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Opacity)); self
    }

    /// Bind a subtree's Gaussian blur (sigma in points), optionally smoothed with `Live::smooth`.
    pub fn live_blur(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Blur));
        self
    }
    /// Bind an additive parent-space offset in points. Descendants and hit tests follow it.
    pub fn live_offset(mut self, value: impl Into<crate::live::Binding<[f32; 2]>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Offset)); self
    }
    /// Bind uniform scale about the element's [`origin`](Self::origin) (default centre
    /// `(0.5, 0.5)`); layout remains at its target size, and hit testing follows the drawn rect
    /// in paint order. Text, icons and images in the subtree scale with it, as under
    /// [`El::scale`]. While changing, text rasterizes at logarithmic 2^(1/4) scale buckets so a
    /// zoom gesture doesn't fill the glyph atlas, then re-rasterizes crisp at the exact resting
    /// scale after holding still for 0.1 s. Scaling does not clip to the parent: put
    /// [`El::clip_soft`] (e.g. `.clip_soft(0.0)`) or [`El::clip_rounded`] on an unscaled parent
    /// viewport wrapping this element—not on the scaled element itself, whose own clip scales
    /// with its drawn rect—or the scaled subtree will paint over siblings and take their presses.
    pub fn live_scale(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Scale)); self
    }
    /// Bind the element's own presented width as a fraction of its laid-out width (clamped
    /// `>= 0.0`, default `1.0`), anchored by [`origin`](Self::origin) (default centre
    /// `(0.5, 0.5)`; use `(0.0, 0.5)` for left-anchored progress bars), without rebuilding,
    /// reflowing siblings, or allocating offscreen layers.
    ///
    /// Unlike uniform [`live_scale`](Self::live_scale), height and descendants stay untouched and
    /// corner [`radius`](Self::radius) stays circular (clamped to half the shorter side as in CSS
    /// `border-radius`). Accepts `&Live<f32>`, [`Live::smooth`](crate::Live::smooth) /
    /// [`Live::smooth_with`](crate::Live::smooth_with) / [`Binding::rest`](crate::live::Binding::rest),
    /// and [`&Tween<f32>`](crate::Tween); composes with `scale` / `live_scale` / `rotate` /
    /// `live_offset`, and keeps hit testing and reported drawn rects aligned with the presented
    /// box.
    pub fn live_w_frac(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::WidthFrac)); self
    }
    /// Bind the element's own presented height as a fraction of its laid-out height (clamped
    /// `>= 0.0`, default `1.0`), anchored by [`origin`](Self::origin) (default centre
    /// `(0.5, 0.5)` for symmetric waveforms; use `(0.5, 1.0)` for bottom-up VU meters), without
    /// rebuilding, reflowing siblings, or allocating offscreen layers.
    ///
    /// Unlike uniform [`live_scale`](Self::live_scale), width and descendants stay untouched and
    /// corner [`radius`](Self::radius) stays circular (clamped to half the shorter side as in CSS
    /// `border-radius`), so narrow pill bars (e.g. `3 × 22 pt` with `.radius(1.5)`) keep round
    /// caps down to a dot at low levels. Accepts `&Live<f32>`,
    /// [`Live::smooth`](crate::Live::smooth) / [`Live::smooth_with`](crate::Live::smooth_with) /
    /// [`Binding::rest`](crate::live::Binding::rest), and [`&Tween<f32>`](crate::Tween);
    /// composes with `scale` / `live_scale` / `rotate` / `live_offset`, and keeps hit testing
    /// and reported drawn rects aligned with the presented box.
    pub fn live_h_frac(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::HeightFrac)); self
    }
    /// Bind clockwise rotation in radians about the element's [`origin`](Self::origin) (default
    /// centre `(0.5, 0.5)`), without rebuilding or laying out the view.
    ///
    /// Layout keeps the upright box, so siblings don't move; while turned, the subtree draws into
    /// its own layer and hit testing follows the turned box, as under [`El::rotate`]. Accepts a
    /// `&Live<f32>`, a smoothed [`Live::smooth`](crate::Live::smooth) binding, or a
    /// [`Tween<f32>`](crate::Tween).
    ///
    /// ```no_run
    /// # use rune::{Color, Live, el};
    /// let angle = Live::new(0.0_f32);
    /// let needle = el().size(4.0, 48.0).fill(Color::WHITE).origin(0.5, 1.0).live_rotation(&angle);
    /// angle.set(std::f32::consts::FRAC_PI_4);
    /// ```
    pub fn live_rotation(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Rotation)); self
    }
    /// Bind perspective rotation about the vertical axis (`rotateY`) in radians about the
    /// element's [`origin`](Self::origin) (default centre `(0.5, 0.5)`), without rebuilding or
    /// laying out the view.
    ///
    /// Positive angles turn the right edge away and the left edge nearer, using
    /// [`El::perspective`] (default `1000.0` pt). Layout keeps the upright box; while turned,
    /// the subtree composites through an isolated perspective layer and hit testing follows the
    /// inverse homography, culling faces turned to or past ±90°. Accepts a `&Live<f32>`, a
    /// smoothed [`Live::smooth`](crate::Live::smooth) binding, or a [`Tween<f32>`](crate::Tween).
    /// Non-finite values normalize to `0.0`.
    pub fn live_rotate_y(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::RotateY)); self
    }
    /// Bind the [start, end] span of a shape's strokes that draws, as fractions (0 to 1) of
    /// their combined length, as [`Shape::trimmed`](crate::Shape::trimmed) cuts them. A
    /// [`Tween`](crate::Tween) runs a countdown ring or a travelling dash without rebuilding.
    pub fn live_trim(mut self, value: impl Into<crate::live::Binding<[f32; 2]>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Trim)); self
    }
    /// Live normalized progress (`0.0..=1.0`) scrubbing a monochrome animated SVG [`icon`] at
    /// display rate without rebuilding views (compatible with [`Tx::live_only`],
    /// [`Live::smooth`](crate::Live::smooth), and [`Tween`](crate::Tween)). Takes precedence
    /// over [`El::icon_playback`] while bound, and is honored even under reduced motion.
    pub fn live_icon_progress(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::IconProgress)); self
    }
    pub fn live_fill(mut self, value: impl Into<crate::live::Binding<Color>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Fill)); self
    }
    /// Bind presentation [x, y, width, height] in parent points. Does not reflow siblings or
    /// rewrap text; use ordinary layout for those changes. Width/height clamp at zero.
    pub fn live_rect(mut self, value: impl Into<crate::live::Binding<[f32; 4]>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Rect)); self
    }
    pub(crate) fn bind_live(&mut self, bound: crate::live::Bound) {
        if let Some(old) = self.cold_mut().live.iter_mut().find(|b| b.property == bound.property) { *old = bound; }
        else { self.cold_mut().live.push(bound); }
    }

    pub(crate) fn key_location(&self) -> String {
        #[cfg(debug_assertions)]
        if let Some(source) = self.key.source() { return source.to_string(); }
        "unknown (build with debug assertions for source locations)".into()
    }

    /// Identity among siblings. Siblings need unique keys: when two share one, the first keeps
    /// it, each later one is renamed `key#dup1`, `key#dup2`, ... and Rune prints a warning naming
    /// both call sites once per key.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.set_key(key);
        self
    }
    /// [`El::key`] in place.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn set_key(&mut self, key: impl Into<String>) -> &mut Self {
        self.key.set(key.into());
        self
    }
    /// The explicit key set by [`El::key`] or [`El::set_key`], or `None` if none was set.
    ///
    /// Reads the unmounted element's own key without ancestor path prefixes or commit-time
    /// duplicate suffixes.
    #[inline]
    pub fn key_ref(&self) -> Option<&str> {
        self.key.as_deref()
    }
    #[inline]
    pub fn child(mut self, child: El) -> Self {
        self.push_child(child);
        self
    }
    /// [`El::child`] in place.
    #[inline]
    pub fn push_child(&mut self, child: El) -> &mut Self {
        self.flags.set(ElFlags::MEMO_EXTENDED, self.memo.is_some());
        if child.flags.has(ElFlags::HAS_VIRTUAL) {
            self.flags.set(ElFlags::HAS_VIRTUAL, true);
        }
        self.children.push(child);
        self
    }
    #[inline]
    pub fn children(mut self, children: impl IntoIterator<Item = El>) -> Self {
        self.extend_children(children);
        self
    }
    /// [`El::children`] in place.
    #[inline]
    pub fn extend_children(&mut self, children: impl IntoIterator<Item = El>) -> &mut Self {
        self.flags.set(ElFlags::MEMO_EXTENDED, self.memo.is_some());
        let start = self.children.len();
        self.children.extend(children);
        if self.children[start..].iter().any(|c| c.flags.has(ElFlags::HAS_VIRTUAL)) {
            self.flags.set(ElFlags::HAS_VIRTUAL, true);
        }
        self
    }
}

#[cfg(test)]
mod chain_tests;
#[cfg(test)]
mod key_tests;
