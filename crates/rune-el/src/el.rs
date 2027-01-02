//! The element tree that view functions return. Plain data plus type-erased handlers.

use std::rc::Rc;

use rune_motion::{Anim, Spring, Transition};
use rune_layout::prelude::*;

use crate::color::Color;
use crate::edit::TextEdit;
use crate::growth::{GROWTH, StreamEdge, edge};
use crate::shape::Shape;
use crate::states::downcast;
use crate::text::{IconSource, Link, Span};
use crate::tok::TextStyle;

mod a11y;
#[doc(hidden)] pub mod anchor;
mod backdrop;
pub use backdrop::BackdropBlur;
mod child_exit;
#[doc(hidden)] pub mod data;
mod direction;
#[doc(hidden)] pub mod drop;
pub mod effect;

/// An effect slot (`El::effect`): size it like any box.
pub fn effect(mark: u32) -> El {
    base(FlexDirection::Row).effect(mark)
}
#[doc(hidden)] pub mod element_info;
mod enter_delay;
mod focus;
#[doc(hidden)] pub mod grid;
mod growth;
mod handler_set;
#[doc(hidden)] pub mod handlers;
mod help;
mod highlight_texts;
#[doc(hidden)] pub mod input;
mod isolates;
#[doc(hidden)] pub mod items;
#[doc(hidden)] pub mod layout;
#[doc(hidden)] pub mod layout_watch;
mod live_colors;
pub mod motion;
mod paragraphs;
#[doc(hidden)] pub mod pills;
mod pixel_snap;
#[doc(hidden)] pub mod portal;
mod rare;
mod ride_trailing;
#[doc(hidden)] pub mod scroll;
mod selection_scope;
mod selection_style;
mod shader;
mod sticky;
mod text;

#[inline]
pub fn text(content: impl IntoTextStr) -> El {
    text_inner(content.into_text_str())
}
#[inline] #[doc(hidden)] pub fn text_inner(content: TextStr) -> El {
    let mut e = base(FlexDirection::Row);
    e.role = RoleTag::TEXT;
    e.text = Some(pool::alloc_text_spec(content));
    e
}
#[doc(hidden)] pub mod text_spec;
#[doc(hidden)] pub mod tx;
#[doc(hidden)] pub mod used;
pub mod virtual_list;
#[doc(hidden)] pub mod virtual_rows;
mod visual;
#[doc(hidden)] pub mod visuals;

pub use crate::a11y::A11yTextAction;
pub use a11y::{AutoComplete, Current, HasPopup, LargeContentSpec, LiveRegion, Orientation};
#[doc(hidden)] pub use a11y::{A11y, A11yIndex, A11yMore, A11yMoreBox, Checked};
pub use anchor::{Anchor, Side, anchor_rect, anchor_rect_in};
#[doc(hidden)] pub use crate::clipboard::tx::{
    CopyImageCallback, CopyImageFn, FormatReadFn, FormatsFn, PendingClipboardRead, PrimaryReadFn,
    ReadFn,
};
pub use crate::cursor::{Cursor, CursorImage};
pub use crate::states::{StateAccess, StateRef};
pub use direction::Direction;
#[doc(hidden)] pub use direction::{DirEffect, DirEvent, Flow, Pin, mirror_anchor, mirror_shadows, mirror_side, mirror_visual, step as step_direction};
#[cfg(any(feature = "a11y-tree", feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use direction::{flatten_lang_ranges, flatten_mark_ranges, has_marked_highlight};
pub use drop::{DropDescription, DropDescriptionKind, DropFeedback, DropInfo, DropOffer, DropReadError, DropReadRequest, FileDragId};
#[doc(hidden)] pub use drop::{DropHoverFn, DropSpec};
pub use focus::{FocusGroupAxis, FocusGroupMove};
#[doc(hidden)] pub use focus::{FocusFollows, FocusSpec, ModalSpec, PressFocus};
pub use handler_set::{CustomA11yAction, FarFromBottomBasis, Handlers, HandlersMid, HandlersRare, IntersectionObserver, ModifiedPress};
pub use grid::{GridRow, grid};
pub use handlers::{
    A11yActionHandler, AcceptsDragHandler, AcceptsPayloadHandler, ActionHandler, AnyPressHandler,
    BackGestureHandler, BoolHandler, ButtonHandler, Drag, DragActionHandler, DragEndHandler, DragHandler,
    DragPayloadHandler, DragPreviewHandler, DropFileHandlesHandler, DropFilesHandler,
    DropTextHandler, EditLens, FieldMenuBuildHandler, FieldMenuPickHandler, GestureArenaHandler,
    HoverOffsetHandler, InputCopyHandler, InputPasteHandler, InputPressHandler, IntoPressHandler,
    KeyHandler, LayoutHandler, LinkFocusHandler, LinkHandler, LinkHoverHandler,
    LinkSecondaryHandler, MagicTapHandler, MagnifyHandler, PasteContentHandler, PasteHandler,
    PayloadDragEndHandler, PayloadDragStartHandler, PayloadDropHandler, PayloadHoverHandler, Phase,
    PhysicalInputHandler, PillPressHandler, PointerEvent, PointerHandler, PointerKind,
    PointerLockHandler, PointerMetrics, PointerPress, RotateHandler, ScrollBoolHandler,
    ScrollSnapHandler, SecretEditLens, SelectionChangeHandler, SelectionMenuBuildHandler,
    SelectionMenuPickHandler, SmartMagnifyHandler, SpellcheckLanguagesHandler, StepHandler,
    SwipeEdge, SystemContextMenuActionHandler, SystemContextMenuBuildHandler, TouchHandler,
    TxHandler, ValueHandler, VisibleRowsDetailHandler, VisibleRowsHandler, WheelHandler,
};
#[doc(hidden)] pub use handlers::{A11yActionFn, A11yTextActionFn, ActionFn, AnimCompleteFn, AnyPressFn, BackGestureFn, DragActionFn, DragEndFn, DragFn, DragOutFn, InputKeyFn, MagicTapFn, PointerFn, PointerMotionFn, PointerTelemetry, PressFn, SelectionMenuBuildFn, SelectionMenuPickFn, SetValueFn, StepFn, StepLimitFn, SystemContextMenuActionFn, SystemContextMenuBuildFn, WindowDrag, merge_chain_flags, take_chain_flags};
#[cfg(any(any(test, feature = "test-helpers"), target_os = "ios"))]
#[doc(hidden)] pub use handlers::altitude_azimuth_to_tilt;
#[cfg(any(any(test, feature = "test-helpers"), target_os = "android"))]
#[doc(hidden)] pub use handlers::android_tilt_orientation_to_tilt;
pub use help::{HelpKey, TextHelp};
#[doc(hidden)] pub use help::{HELP_KEY, HELP_ROW, HelpKeyIcon, help_words};
pub use input::{AdaptiveGlyph, Autocapitalize, Autofill, EnterKeyHint, ImePurpose, InputMode, InputSpec, MultiCaretClick, OptionAsAlt, TextGeometryLine, WritingTools, auto_grow, edit_access, text_input};
pub use text::{InputPress, edit_access_opt, rich_shared, secret_edit_access, secret_edit_access_opt, secret_input, text_fmt, text_static};
#[doc(hidden)] pub use input::InputModelFlags;
pub use items::VirtualItems;
pub use layout::{AlignContent, GridAutoFlow, GridTrack, JustifyItems, JustifySelf, col_reverse, row_reverse};
#[doc(hidden)]
pub use layout::PathBind;
pub use pills::{InlineIcon, InlineImage};
pub use portal::{EscapeBand, OverlayTarget};
#[doc(hidden)] pub use portal::{ElPortalCold, NodePortalCold, PortalMeta, PortalSlot};
pub use rare::AsHostedNativeView;
#[doc(hidden)] pub use rare::{HostedNativeView, HostedNativeViewSlot};
#[doc(hidden)] pub use rare::{ElCold, ElColdSlot, ElColdSlotInner, ElFlags, ElKey, ElRare, RoleTag, RowBottom, VirtualFlat};
pub use rune_motion::Cycle;
pub use scroll::{DragAutoScroll, FocusReveal, HostMomentum, HostTrackpadScrollPhysics, KeyScroll, KeyboardDismissMode, MaintainVisibleContentPosition, OverscrollBehavior, ScrollFade, ScrollMotion, ScrollPhysics, ScrollPhysicsBounds, ScrollSnapAlign, ScrollSnapAxis, ScrollSnapStop, ScrollSnapType, ScrollSpec, SharedScrollPhysics, TouchScrollPhysics, TrackpadScrollPhysics, VisibleRows, WebTrackpadScrollPhysics};
#[doc(hidden)] pub use scroll::{AtBottomFn, FadeStyle, ScrollAxes, ScrollEdges, ScrollSnapFn, ScrollSnapSpec, VisibleRowsDetailFn, VisibleRowsFn};
pub use selection_scope::{apply_selection_off, freeze_selected, selection_off};
pub use selection_style::{CaretShape, CaretStyle, SelectionStyle};
pub use shader::{ElementShader, MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, ShaderPending, ShaderSpec, ShaderStatus, ShaderUniforms};
#[doc(hidden)] pub use sticky::{Sticky, StickyEdge};
pub use text_spec::{Elide, Extract, InlineAnchor, LinkIds, RichCopySpec, TextCold, TextDir, TextDirEvent, TextExtra, TextFlags, TextRare, TrailingLastLine, sort_dedup_a11y_replacements, spans_already_flat, step_text_dir, wipe_links, wipe_string};
pub use text_spec::{InlineTextStr, IntoTextStr, LineFill, RevealUnit, SealedSpanProof, SharedSpans, TextAnchor, TextPath, TextShadow, TextSpec, TextStr, TextStroke};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use tx::PreparedRequest;
#[doc(hidden)]
pub use tx::{SharedWindowOpen, SharedWindowRequest, WindowTxRequest};
#[doc(hidden)] pub use tx::{Commit, ElementsReadFn, FocusAsk, FrameDamageReadFn, GpuResourcesRead, LayoutReadFn, LinksReadFn, MenuReturnFocusOp, FullScreenRequest, HoverSnapshot, InputVisualGuard, InputVisualSnapshot, InputVisualSource, KeyedWake, KeyedWakeOp, KeymapSnapshot, KeymapTxOp, MotionSource, PickRead, PresentedReadFn, RemoteNotificationsRequest, SelectRequest, SubtreeCaptureFn, SubtreeCaptureRequest, SubtreeCaptureTarget, TraceCalls, innermost_hover_key, normalize_wake_deadline};
pub use tx::{AppHideRequest, DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, InputCause, PressActivation, ScrollAlign, ScrollFling, ScrollGlide, Shell, StandardUndoItem, StandardUndoState, SubtreeCaptureOptions, Tx, WakeKey, WheelForward};
#[cfg(feature = "test-support")]
pub use tx::{FocusKind, FocusRequest, KeyedWakeKind, KeyedWakeRequest, Requested, RevealRequest};
pub use virtual_list::{ScrollAnchor, VirtualFill};
pub use virtual_rows::{GridSection, GridSectionItem};
#[doc(hidden)] pub use visual::{ClipAxes, DEFAULT_PERSPECTIVE_PT, PaintContain, PassiveShapeMode, ShapeBuilder, SubtreeTransform, Transform3d, VisualColdSlot, VisualFlags, shape_has_unquantized_op, shape_has_unshiftable_ops};
pub use visual::{Visual, VisualCold, VisualRare, VisualRareExtra};
#[doc(hidden)] pub use visuals::{GradientGeometry, LinearMask, RadialGradient, ScreenUnitOverride};
pub use visuals::{BlurStyle, ColorFilter, DotCycle, DotCycleDot, GlyphRun, LayerFilter, Outline, RadialRadius, RenderEffect, RenderEffectChain, ScaleMode, ScreenScale, Shadow, TileMode, glyph_run, lottie, lottie_fit, lottie_static, radius_to_sigma, sigma_to_radius};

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
/// # Accessibility-only layer over an app-drawn editor
///
/// When a surface draws its own caret and selection, call `.selectable(false)` to turn off Rune's
/// selection, copy, and synthesized [`Cursor::Text`] (inline [`Link`] spans still handle pointer
/// presses when attached; without links or handlers, pointer input passes through to the surface
/// underneath).
///
/// On AccessKit, `.selectable(false)` drops `Role::TextRun` children by default while keeping the
/// node in the tree with its plain text value. To keep `Role::TextRun` geometry (for non-empty,
/// non-secure, non-redacted text up to 64 KiB when a screen reader or text-pattern client enables
/// static text-run expansion) without competing selection, wrap the layer in an ancestor with
/// `.role("document")` outside leaf controls, text inputs, and terminals. On the web DOM mirror,
/// per-line positioned runs remain published with `.selectable(false)`.
///
/// Alternatively, leaving `selectable(true)` and adding [`El::inert`] passes all pointer and
/// keyboard input (including inline links) through while keeping `Role::TextRun` children, at the
/// cost of reporting the node as disabled/inert and omitting accessibility actions such as
/// `SetTextSelection` and `Focus`.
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
    e.text = Some(pool::alloc_text_spec_box(TextSpec::new_positioned(text.clone())));
    e
}

#[doc(hidden)] pub type EditFn = Rc<dyn for<'a> Fn(crate::states::States<'a>) -> Option<&'a mut TextEdit>>;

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
#[doc(hidden)] pub const DEFAULT_SELECTION: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.2 };

pub use rune_image::Align;

macro_rules! link_fn_newtype {
    ($($(#[$meta:meta])* $name:ident ($alias:ident) = $ty:ty;)*) => {$(
        $(#[$meta])*
        #[derive(Clone)]
        #[doc(hidden)] pub struct $name(pub $alias);
        #[allow(clippy::type_complexity)]
        #[doc(hidden)] pub type $alias = $ty;
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(stringify!($name))
            }
        }
    )*};
}

link_fn_newtype! {
    /// [`El::on_link`]'s handler.
    LinkFn(LinkHandlerFn) = Rc<dyn Fn(crate::states::States<'_>, &str, &mut Tx)>;
    /// [`El::on_link_secondary`]'s handler.
    LinkSecondaryFn(LinkSecondaryHandlerFn) = Rc<dyn Fn(crate::states::States<'_>, &str, PointerPress, &mut Tx)>;
    /// [`El::on_link_hover`]'s handler.
    LinkHoverFn(LinkHoverHandlerFn) = Rc<dyn Fn(crate::states::States<'_>, Option<&str>, Option<[f32; 4]>, &mut Tx)>;
    /// [`El::on_link_focus`]'s handler.
    LinkFocusFn(LinkFocusHandlerFn) = Rc<dyn Fn(crate::states::States<'_>, Option<&str>, Option<[f32; 4]>, &mut Tx)>;
    /// [`El::on_hover_offset`]'s handler.
    HoverOffsetFn(HoverOffsetHandlerFn) = Rc<dyn Fn(crate::states::States<'_>, Option<usize>, &mut Tx)>;
}

/// Default `truncate_fade` edge, in ems.
#[doc(hidden)] pub const TRUNCATE_FADE_EM: f32 = 1.5;

/// A root paste handler; `rich` is true only for [`El::on_paste_content`], so a plain
/// [`El::on_paste`] never asks the OS clipboard for HTML or RTF.
#[derive(Clone)]
#[doc(hidden)] pub struct PasteFn {
    pub rich: bool,
    #[doc(hidden)] pub call: InputPasteFn,
}
/// A pill's leading icon by its id; see [`El::pill_icon`].
#[doc(hidden)] pub type PillIconFn = Rc<dyn Fn(&str) -> Option<&'static crate::Icon>>;
/// A pill's leading full-colour image by its id; see [`El::pill_image`].
#[doc(hidden)] pub type PillImageFn = Rc<dyn Fn(&str) -> Option<crate::Pixels>>;
/// A pill's replacing inline image by its id; see [`El::pill_inline_image`].
#[doc(hidden)] pub type PillInlineImageFn = Rc<dyn Fn(&str) -> Option<InlineImage>>;
/// A pill's look by its id; see [`El::pill_style`].
#[doc(hidden)] pub type PillStyleFn = Rc<dyn Fn(&str) -> PillStyle>;
/// A pill's plain-text copy payload by its id; see [`El::pill_copy_text`].
#[doc(hidden)] pub type PillCopyTextFn = Rc<dyn Fn(&str) -> Option<String>>;
pub type PillPressFn = Rc<dyn Fn(crate::states::States<'_>, &str, PointerPress, &mut Tx) -> bool>;
#[doc(hidden)] pub type PillSecondaryFn = PillPressFn;

/// How one [`Mark::Pill`](crate::Mark::Pill) chip looks: any part left unset falls back to
/// [`El::pill_colors`] and [`El::pill_icon`], then the field's defaults. Build one with
/// `PillStyle::new().bg(..).ring(..).radius(..).pad_x(..).margin_x(..)`.
///
/// For a full-colour leading logo ([`Pixels`](crate::Pixels)) without giving up `Copy` or
/// `const` construction on `PillStyle`, attach [`El::pill_image`] on a `text_input` or
/// [`El::pill_with_image`] on static text.
#[derive(Clone, Copy, Debug, Default)]
pub struct PillStyle {
    #[doc(hidden)] pub bg: Option<Color>,
    pub fg: Option<Color>,
    #[doc(hidden)] pub icon: Option<&'static crate::Icon>,
    pub icon_anim_rate: Option<crate::AnimRate>,
    #[doc(hidden)] pub icon_playback: Option<crate::AnimPlayback>,
    pub ring: Option<(Color, f32)>,
    #[doc(hidden)] pub radius: Option<f32>,
    pub pad_x: Option<f32>,
    #[doc(hidden)] pub margin_x: Option<f32>,
}

macro_rules! pill_style_setters {
    () => {};
    ($(#[$meta:meta])* @non_neg $name:ident ($arg:ident); $($rest:tt)*) => {
        $(#[$meta])*
        pub const fn $name(mut self, $arg: f32) -> Self { self.$name = Self::non_neg_opt($arg); self }
        pill_style_setters!($($rest)*);
    };
    ($(#[$meta:meta])* @map $name:ident -> $field:ident ($arg:ident: $ty:ty) = $val:expr; $($rest:tt)*) => {
        $(#[$meta])*
        pub const fn $name(mut self, $arg: $ty) -> Self { self.$field = Some($val); self }
        pill_style_setters!($($rest)*);
    };
    ($(#[$meta:meta])* $name:ident ($arg:ident: $ty:ty); $($rest:tt)*) => {
        $(#[$meta])*
        pub const fn $name(mut self, $arg: $ty) -> Self { self.$name = Some($arg); self }
        pill_style_setters!($($rest)*);
    };
}

impl PillStyle {
    pub const fn new() -> Self {
        Self { bg: None, fg: None, icon: None, icon_anim_rate: None, icon_playback: None, ring: None, radius: None, pad_x: None, margin_x: None }
    }

    #[inline]
    const fn non_neg_opt(points: f32) -> Option<f32> {
        Some(if points.is_finite() && points > 0.0 { points } else { 0.0 })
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

    pill_style_setters! {
        /// The chip's colour.
        bg(bg: Color);
        /// The label and icon colour.
        fg(fg: Color);
        /// The leading icon, in the label's colour.
        icon(icon: &'static crate::Icon);
        /// Animation sampling frequency in Hz for an animated monochrome leading icon (default
        /// `30.0` Hz, or the enclosing element's [`El::icon_anim_fps`]). Pass
        /// [`Cycle::DISPLAY_RATE`](crate::Cycle::DISPLAY_RATE) (`0.0`) to follow the display refresh
        /// rate while active, or a positive rate (clamped to `>= 1.0` Hz) for timer-paced sampling.
        @map icon_anim_fps -> icon_anim_rate (fps: f32) = crate::AnimRate::from_fps(fps);
        /// Application-controlled playback for an animated monochrome leading icon (default
        /// [`AnimPlayback::AUTO`](crate::AnimPlayback::AUTO), or the enclosing element's [`El::icon_playback`]).
        icon_playback(playback: crate::AnimPlayback);
        /// Holds an animated monochrome leading icon at normalized `progress` in `0.0..=1.0`
        /// (shorthand for `self.icon_playback(AnimPlayback::progress(progress))`).
        @map icon_progress -> icon_playback (progress: f32) = crate::AnimPlayback::progress(progress);
        /// Corner radius of the chip in points (default `5.0`), clamped to half the chip's height
        /// at paint time as CSS `border-radius` does. Non-finite or negative values become `0.0`.
        /// Pass a large value such as `999.0` for a full capsule shape.
        ///
        /// ```
        /// use rune::PillStyle;
        ///
        /// const CAPSULE: PillStyle = PillStyle::new().radius(999.0);
        /// ```
        @non_neg radius(points);
        /// Horizontal padding inside the chip in points on each side of its label (and before any
        /// leading icon or image). Unset, defaults to `(font_size * 0.36).max(3.0)`. Non-finite or
        /// negative values become `0.0`.
        ///
        /// ```
        /// use rune::PillStyle;
        ///
        /// const TIGHT: PillStyle = PillStyle::new().pad_x(2.0).margin_x(0.0);
        /// ```
        @non_neg pad_x(points);
        /// Horizontal outer margin outside the chip in points on each side, separating the chip from
        /// surrounding text. Unset, defaults to `(font_size * 0.12).max(1.5)`. Non-finite or negative
        /// values become `0.0`.
        ///
        /// ```
        /// use rune::PillStyle;
        ///
        /// const FLUSH: PillStyle = PillStyle::new().margin_x(0.0);
        /// ```
        @non_neg margin_x(points);
    }
}
#[doc(hidden)] pub type InputPressFn = Rc<dyn Fn(crate::states::States<'_>, &InputPress, &mut Tx) -> bool>;
pub type InputPasteFn = Rc<dyn Fn(crate::states::States<'_>, &crate::ClipboardContent, &mut Tx) -> bool>;
#[doc(hidden)] pub type InputCopyFn = Rc<dyn Fn(crate::states::States<'_>, bool, &mut Tx) -> Option<crate::ClipboardContent>>;
#[doc(hidden)] pub type InputAdaptiveGlyphFn = Rc<dyn Fn(crate::states::States<'_>, AdaptiveGlyph, &mut Tx)>;
pub type FieldMenuBuildFn = Rc<dyn Fn(crate::states::States<'_>, &crate::FieldMenuContext, crate::PopupMenu) -> crate::PopupMenu>;
#[doc(hidden)] pub type FieldMenuPickFn = Rc<dyn Fn(crate::states::States<'_>, &str, &crate::FieldMenuContext, &mut Tx)>;
/// What an `El::selection_copy` element copies for a selection inside it.
#[doc(hidden)] pub type SelectionCopy = Rc<dyn Fn(&crate::TextSelection) -> Option<String>>;
/// `El::selection_drag_image`.
#[doc(hidden)] pub type SelectionDragImageFn = Rc<dyn Fn(crate::states::StatesRef<'_>, &crate::TextSelection) -> Option<crate::DragImage>>;
/// What an `El::virtual_document_copy` element copies from logical virtual-row endpoints.
#[doc(hidden)] pub type VirtualDocumentCopyFn = Rc<dyn Fn(&crate::VirtualDocumentCopyRange) -> Option<String>>;
/// `El::virtual_document_copy` registration: the caller's backing-document revision plus its
/// endpoint-based copy callback.
#[derive(Clone)]
#[doc(hidden)] pub struct VirtualDocumentCopy {
    pub revision: u64,
    #[doc(hidden)] pub call: VirtualDocumentCopyFn,
}
/// `El::on_selection_change`.
#[doc(hidden)] pub type SelectionChangeFn = Rc<dyn Fn(crate::states::States<'_>, &crate::SelectionChange, &mut Tx)>;

#[doc(hidden)] pub type LayoutTxFn = Rc<dyn Fn(crate::states::States<'_>, [f32; 4], &mut Tx)>;
pub type ScrollOffsetFn = Rc<dyn Fn(crate::ScrollPos)>;
#[doc(hidden)] pub type ScrollOffsetTxFn = Rc<dyn Fn(crate::states::States<'_>, crate::ScrollPos, &mut Tx)>;
#[doc(hidden)] pub type WindowFocusFn = Rc<dyn Fn(crate::states::States<'_>, bool, &mut Tx)>;
pub type LanguagesFn = Rc<dyn Fn(crate::states::States<'_>, Vec<String>, &mut Tx)>;

/// An element: layout, paint, children and handlers. Hot fields sit inline in 160 bytes on
/// 64-bit; cold metadata and cached [`memo`](crate::memo) subtrees share `cold`.
#[derive(Clone)]
pub struct El {
    #[doc(hidden)] pub style: CompactStyle,
    #[doc(hidden)] pub vis: Visual,
    #[doc(hidden)] pub children: Vec<El>,
    #[doc(hidden)] pub key: ElKey,
    #[doc(hidden)] pub text: Option<crate::cold::SharedBox<TextSpec>>,
    #[doc(hidden)] pub handlers: crate::cold::Cold<Handlers>,
    /// Combined cold element metadata and cached [`memo`](crate::memo) subtree placeholder.
    #[doc(hidden)] pub cold: ElColdSlot,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub flags: ElFlags,
    #[doc(hidden)] pub role: RoleTag,
    #[doc(hidden)] pub vis_flags: VisualFlags,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<El>() == 160);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Option<El>>() == 160);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Visual>() == 32);

#[inline]
#[doc(hidden)] pub fn base(dir: FlexDirection) -> El {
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
        cold: ElColdSlot::NONE,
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
#[inline]
pub fn rich(content: impl IntoTextStr, spans: Vec<Span>) -> El {
    rich_inner(content.into_text_str(), spans)
}

fn rich_inner(content: TextStr, spans: Vec<Span>) -> El {
    let mut e = text_inner(content);
    if let Some(t) = &mut e.text {
        let flat = if spans_already_flat(&spans) { spans } else { crate::text::flatten_spans(&spans) };
        t.spans = SharedSpans::from_vec(flat);
        t.wrap = true;
    }
    e
}

/// An SVG icon from a static catalog (`&'static Icon`) or runtime-owned [`crate::OwnedIcon`] /
/// [`IconSource`], `size` points square (or what [`crate::text::set_icon_swap_size`] gives a
/// swapped static icon), tinted with `.color()`.
#[inline]
pub fn icon(i: impl Into<IconSource>, size: f32) -> El {
    icon_inner(i.into(), size)
}

fn icon_inner(source: IconSource, size: f32) -> El {
    crate::el::used::mark_icon();
    let size = match &source {
        IconSource::Static(ic) => crate::text::icon::swapped_size(ic, size),
        IconSource::Dynamic(_) => size,
    };
    let mut e = base(FlexDirection::Row).size(size, size);
    e.role = RoleTag::ICON;
    e.vis.cold_mut().icon = Some((source, Color::WHITE));
    e
}

#[inline]
fn image_el(mut e: El) -> El {
    e.role = RoleTag::IMAGE;
    e
}

/// An element that paints `shape`; size it like any element.
pub fn canvas(shape: Shape) -> El {
    image_el(base(FlexDirection::Row).shape(shape))
}

/// An element whose [`Shape`] is built from its laid-out size `[width, height]` (in points)
/// and the window's device `scale` on the frame it paints; size it like any element.
pub fn canvas_with(build: impl Fn([f32; 2], f32) -> Shape + 'static) -> El {
    image_el(base(FlexDirection::Row).shape_with(build))
}

/// An element whose [`Shape`] follows a live, thread-safe [`LiveShape`](crate::LiveShape)
/// handle without rebuilding or laying out the view; size it like any element.
pub fn canvas_live(shape: &crate::LiveShape) -> El {
    image_el(base(FlexDirection::Row).live_shape(shape))
}

/// An element whose [`Shape`] is built from its laid-out size `[width, height]` (in points),
/// device `scale`, and a cleared, capacity-recycled [`Shape`] buffer whenever `(size, scale)`
/// changes or `rev` is bumped via [`LiveRev::bump`](crate::LiveRev::bump); size it like any
/// element.
pub fn canvas_with_live(
    rev: &crate::LiveRev,
    build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static,
) -> El {
    image_el(base(FlexDirection::Row).shape_with_live(rev, build))
}

/// Paints a retained [`VectorScene`](crate::VectorScene) sampled at `time_secs` with its `view_box`.
pub fn canvas_vector(scene: &crate::VectorScene, time_secs: f64) -> El {
    canvas(scene.sample_shape(time_secs))
}

/// Paints a retained [`VectorScene`](crate::VectorScene) sampled at `time_secs` fitted to layout bounds.
pub fn canvas_vector_fit(scene: std::sync::Arc<crate::VectorScene>, time_secs: f64, fit: crate::VectorFit) -> El {
    canvas_with(move |size, _| scene.sample_shape_in(size, time_secs, fit))
}

macro_rules! live_binding_setters {
    (@reg) => {}; (@reg layer) => { rune_core::render_used::mark_layer_isolation(); }; (@reg layer_iso_warm) => { rune_core::render_used::mark_layer_isolation(); rune_core::render_used::mark_effect_warm(); };
    (@reg layer_warm) => { rune_core::render_used::mark_layer_effects(); rune_core::render_used::mark_effect_warm(); };
    (@reg layer_warm_vector) => { rune_core::render_used::mark_layer_isolation(); rune_core::render_used::mark_effect_warm(); crate::el::used::mark_vector(); };
    ($($(#[$meta:meta])* $name:ident ($ty:ty => $prop:ident $(, $hook:ident)?);)*) => {$(
        $(#[$meta])*
        pub fn $name(mut self, value: impl Into<crate::live::Binding<$ty>>) -> Self {
            live_binding_setters!(@reg $($hook)?);
            self.bind_live(crate::live::Bound::new(value, crate::live::Property::$prop));
            self
        }
    )*};
}

impl El {
    live_binding_setters! {
        /// Bind opacity directly to a latest-wins value, without rebuilding or laying out the view.
        live_opacity(f32 => Opacity, layer_iso_warm);
        /// Bind a subtree's Gaussian blur (sigma in points), optionally smoothed with `Live::smooth`.
        live_blur(f32 => Blur, layer_warm);
        /// Bind an additive parent-space offset in points. Descendants and hit tests follow it.
        live_offset([f32; 2] => Offset);
        /// Bind uniform scale about the element's [`origin`](Self::origin) (default centre
        /// `(0.5, 0.5)`); layout remains at its target size, and hit testing follows the drawn rect
        /// in paint order. Text, icons and images in the subtree scale with it, as under
        /// [`El::scale`]. While changing, text rasterizes at logarithmic 2^(1/4) scale buckets so a
        /// zoom gesture doesn't fill the glyph atlas, then re-rasterizes crisp at the exact resting
        /// scale after holding still for 0.1 s. Scaling does not clip to the parent: put
        /// [`El::clip_soft`] (e.g. `.clip_soft(0.0)`) or [`El::clip_rounded`] on an unscaled parent
        /// viewport wrapping this element—not on the scaled element itself, whose own clip scales
        /// with its drawn rect—or the scaled subtree will paint over siblings and take their presses.
        live_scale(f32 => Scale, layer);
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
        live_w_frac(f32 => WidthFrac);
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
        live_h_frac(f32 => HeightFrac);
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
        live_rotation(f32 => Rotation, layer_warm_vector);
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
        live_rotate_y(f32 => RotateY, layer_warm);
        /// Bind perspective rotation about the horizontal axis (`rotateX`) in radians about
        /// [`origin`](Self::origin), without rebuilding or laying out the view. Positive angles
        /// tip the top edge away and the bottom edge nearer using [`El::perspective`]; faces at or
        /// past ±90° are culled. Non-finite values normalize to `0.0`.
        live_rotate_x(f32 => RotateX, layer_warm);
        /// Bind the [start, end] span of a shape's strokes that draws, as fractions (0 to 1) of
        /// their combined length, as [`Shape::trimmed`](crate::Shape::trimmed) cuts them. A
        /// [`Tween`](crate::Tween) runs a countdown ring or a travelling dash without rebuilding.
        live_trim([f32; 2] => Trim);
        /// Live normalized progress (`0.0..=1.0`) scrubbing a monochrome animated SVG [`icon`] at
        /// display rate without rebuilding views (compatible with [`Tx::live_only`],
        /// [`Live::smooth`](crate::Live::smooth), and [`Tween`](crate::Tween)). Takes precedence
        /// over [`El::icon_playback`] while bound, and is honored even under reduced motion.
        live_icon_progress(f32 => IconProgress);
        live_fill(Color => Fill);
        /// Bind presentation [x, y, width, height] in parent points. Does not reflow siblings or
        /// rewrap text; use ordinary layout for those changes. Width/height clamp at zero.
        live_rect([f32; 4] => Rect);
    }
    #[doc(hidden)] pub fn bind_live(&mut self, bound: crate::live::Bound) {
        if let Some(old) = self.cold_mut().live.iter_mut().find(|b| b.property == bound.property) { *old = bound; }
        else { self.cold_mut().live.push(bound); }
    }

    #[doc(hidden)] pub fn key_location(&self) -> String {
        #[cfg(debug_assertions)]
        if let Some(source) = self.key.source() { return source.to_string(); }
        "unknown (build with debug assertions for source locations)".into()
    }

    /// Identity among siblings. Siblings need unique keys: when two share one, the first keeps
    /// it, each later one is renamed `key#dup1`, `key#dup2`, ... and Rune prints a warning naming
    /// both call sites once per key.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn key(mut self, key: impl crate::memo::IntoMemoKey) -> Self {
        self.set_key(key);
        self
    }
    /// [`El::key`] in place.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn set_key(&mut self, key: impl crate::memo::IntoMemoKey) -> &mut Self {
        self.key.set_from_memo_key(key);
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
        self.flags.set(ElFlags::MEMO_EXTENDED, self.cold.has_memo());
        self.flags.propagate_from(child.flags);
        pool::push_child(&mut self.children, child);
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
        self.flags.set(ElFlags::MEMO_EXTENDED, self.cold.has_memo());
        let start = self.children.len();
        pool::extend_children(&mut self.children, children);
        for child in &self.children[start..] {
            self.flags.propagate_from(child.flags);
        }
        self
    }
}

#[doc(hidden)] pub mod pool;

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use text_spec::StyleRef;
