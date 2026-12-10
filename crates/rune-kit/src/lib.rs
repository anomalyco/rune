//! rune-kit: generic, themable components for Rune.
//!
//! Components mirror `@opencode/ui`'s names, variants, sizes and states so screens port from
//! the Solid app by name, but they read only semantic tokens from a [`Kit`]. The OpenCode
//! look is one theme (`rune-theme-opencode`), supplied as data; [`Kit::neutral`] renders the
//! same components on Rune's core neutral tokens.
//!
//! Each component is a builder that ends in `.build(&kit) -> El`. Handlers attach through the
//! builder (`.on_press(|s: &mut S| ..)`) so disabled components drop them. `.state(State::Hover)`
//! forces a visual state for galleries and stories; live hover and press come from the runtime.
//!
//! Overlays (popover, menu, select, tooltip, hover card, toast) return their trigger in place
//! and their content as a separate `El` that the view mounts at the root with [`root`], so it
//! draws above later siblings and escapes clipping ancestors.

#![forbid(unsafe_code)]

pub mod ansi_log;
mod budget;
mod chart;
pub mod code_editor;
mod containers;
mod controls;
pub mod diff;
mod feedback;
pub mod image_zoom;
pub mod line_selection;
#[cfg(feature = "markdown")]
pub mod markdown;
#[cfg(feature = "math")]
pub mod math;
pub mod media_viewer;
#[cfg(feature = "mermaid")]
pub mod mermaid;
pub mod node_graph;
#[cfg(feature = "markdown")]
pub mod notes;
pub mod number_pad;
mod overlays;
mod scroll_bar;
mod scroll_overflow;
pub mod search;
pub mod shell;
pub mod sortable;
pub mod swipe_row;
pub mod syntax;
pub mod timeline;
mod tokens;
mod tree;
pub mod wheel_picker;
pub mod zoom_pan;

pub use ansi_log::AnsiColor;
pub use ansi_log::AnsiLine;
pub use ansi_log::AnsiLog;
pub use ansi_log::AnsiLogView;
pub use ansi_log::AnsiMatch;
pub use ansi_log::AnsiPalette;
pub use ansi_log::AnsiResolved;
pub use ansi_log::AnsiRun;
pub use ansi_log::AnsiStyle;
pub use ansi_log::AnsiUnderline;
pub use ansi_log::LogView;
pub use chart::BarChart;
pub use chart::LineChart;
pub use code_editor::CodeEditor;
pub use code_editor::CodeLayoutHandle;
pub use code_editor::CodeLayoutOptions;
pub use code_editor::CodeLayoutSnapshot;
pub use code_editor::CodeView;
pub use code_editor::FOLD_LANE_WIDTH;
pub use code_editor::FoldMap;
pub use code_editor::FoldRange;
pub use code_editor::IndentStyle;
pub use code_editor::LineNumberGutter;
pub use code_editor::SourceAnchor;
pub use code_editor::VisibleLineMetrics;
pub use code_editor::VisualRow;
pub use containers::accordion::Accordion;
pub use containers::accordion::AccordionItem;
pub use containers::badge::Badge;
pub use containers::badge::BadgeVariant;
pub use containers::badge::Divider;
pub use containers::callout::Callout;
pub use containers::callout::CalloutVariant;
pub use containers::card::Card;
pub use containers::collapsible::Collapsible;
pub use containers::description_list::DescriptionList;
pub use containers::description_list::DescriptionListLayout;
pub use containers::keybind::Keybind;
pub use containers::keybind::KeybindVariant;
pub use containers::list::List;
pub use containers::list::ListItem;
pub use containers::list_row::ListRow;
pub use containers::rolling_text::{Cascade, RollingText};
pub use containers::table::Cell;
pub use containers::table::SortDir;
pub use containers::table::Table;
pub use containers::table::TableColumn;
pub use containers::table::TableRowNesting;
pub use containers::table::TableState;
pub use containers::table::TableStyle;
pub use controls::actions::Button;
#[allow(deprecated)]
pub use controls::actions::ButtonSize;
pub use controls::actions::ButtonSkin;
pub use controls::actions::ButtonVariant;
pub use controls::actions::IconButton;
pub use controls::actions::IconButtonVariant;
pub use controls::checkbox::Checkbox;
pub use controls::color_picker::ColorFormat;
pub use controls::color_picker::ColorInputState;
pub use controls::color_picker::ColorPicker;
pub use controls::color_picker::ColorPickerLabel;
pub use controls::color_picker::Hsv;
pub use controls::copy_button::CopyButton;
pub use controls::copy_button::CopyButtonEffect;
pub use controls::copy_button::CopyButtonEvent;
pub use controls::copy_button::CopyButtonPhase;
pub use controls::copy_button::CopyButtonState;
pub use controls::date_picker::CalendarDay;
pub use controls::date_picker::CalendarMonth;
pub use controls::date_picker::DateField;
pub use controls::date_picker::DateFieldState;
pub use controls::date_picker::DatePicker;
pub use controls::date_picker::DatePickerEffect;
pub use controls::date_picker::DatePickerEvent;
pub use controls::date_picker::DatePickerPhase;
pub use controls::date_picker::DatePickerState;
pub use controls::date_picker::DatePopoverPhase;
pub use controls::date_picker::MonthGrid;
pub use controls::field::Field;
pub use controls::find_bar::FindBar;
pub use controls::find_bar::FindBarAppearance;
pub use controls::link::Link;
pub use controls::link::LinkUnderline;
pub use controls::link::LinkVariant;
pub use controls::number_field::CodecDraft;
pub use controls::number_field::FixedDecimalCodec;
pub use controls::number_field::Int64Codec;
pub use controls::number_field::NumberField;
pub use controls::number_field::NumberFieldCodec;
pub use controls::number_field::NumberFieldScrubTextHandler;
pub use controls::number_field::NumberFieldState;
pub use controls::number_field::NumberFieldTextHandler;
pub use controls::number_field::ScrubPhase;
pub use controls::number_field::Uint64Codec;
pub use controls::radio::RadioGroup;
pub use controls::radio::RadioItem;
pub use controls::radio::RadioSurface;
pub use controls::range_slider::RangeHandle;
pub use controls::range_slider::RangeSlider;
pub use controls::segmented::SegmentedControl;
pub use controls::shortcut_recorder::ShortcutRecorder;
pub use controls::shortcut_recorder::ShortcutRecorderState;
pub use controls::shortcut_recorder::ShortcutRejection;
pub use controls::shortcut_recorder::shortcut_error_message;
pub use controls::shortcut_recorder::shortcut_rejection_message;
pub use controls::slider::Slider;
pub use controls::switch::Switch;
pub use controls::text_input::TextArea;
pub use controls::text_input::TextField;
pub use controls::text_input::TextInput;
pub use controls::time_field::DateOrder;
pub use controls::time_field::DateTimeField;
pub use controls::time_field::DateTimeFieldState;
pub use controls::time_field::DateTimeValue;
pub use controls::time_field::DateValue;
pub use controls::time_field::HourCycle;
pub use controls::time_field::ParseDateTimeError;
pub use controls::time_field::TimeField;
pub use controls::time_field::TimeFieldState;
pub use controls::time_field::TimeValue;
pub use controls::time_field::Weekday;
pub use feedback::Loader;
pub use feedback::Progress;
pub use feedback::ProgressCircle;
pub use feedback::Skeleton;
pub use feedback::Spinner;
pub use rune_headless as headless;
pub use rune_headless::Acts;
pub use rune_headless::Grip;
pub use rune_headless::grip;
pub use rune_headless::list_nav;
pub use rune_headless::root;
pub(crate) use rune_headless::nonblank;
pub use headless::DisclosureEffect;
pub use headless::DisclosureEvent;
pub use headless::DisclosurePhase;
pub use headless::DisclosureState;
pub use headless::Dismiss;
pub use headless::FloatingPlacement;
pub use headless::FloatingRect;
pub use headless::ListNav;
pub use headless::RovingAxis;
pub use headless::RovingFocus;
pub use headless::RovingOutcome;
pub use image_zoom::ImageZoom;
pub use image_zoom::Preview;
pub use image_zoom::PreviewFrame;
pub use image_zoom::Stage;
pub use image_zoom::StageZoom;
#[cfg(feature = "mermaid")]
pub use markdown::DiagramFrame;
#[cfg(feature = "markdown")]
pub use markdown::{
    Case, CodeFrame, DiffFrame, Highlight, ImageFrame, InlineBlockKind, InlineBoxItem,
    InlineBoxPlacement, InlineDecorations, InlineTextCtx, InputEdit, InputTransform, Markdown,
    MarkdownStyle, MissingImage, QuoteFrame, TableShrink, TaskActiveMark, TextLink,
};
pub use media_viewer::{
    AnnotationId, AnnotationKind, AnnotationStroke, AnnotationTool, AspectRatio,
    DEFAULT_ERASER_RADIUS, DEFAULT_GHOST_MAX_OPACITY, DEFAULT_GHOST_MIN_OPACITY, DEFAULT_MAX_ZOOM,
    DEFAULT_MIN_ZOOM, DEFAULT_STROKE_WIDTH, DEFAULT_TWO_UP_GAP, DEFAULT_WIPE_HIT_SLOP,
    DEFAULT_WIPE_POSITION, EraseMode, GhostConfig, GhostFrameLayer, GhostKind, GhostVisibility,
    MediaRect, MediaSlot, MediaViewer, MediaViewerEffect, MediaViewerEvent, MediaViewerKeyAction,
    MediaViewerPhase, MediaViewerState, NormPoint, PaneLayout, ViewerCamera, ViewerLayout,
    ViewerMode, WipeOrientation, aspect_distance, clamp_camera, compute_viewer_layout,
    decode_media_viewer_key, displayed_media_rect, distance_to_segment_aspect,
    erase_annotations_along_segment, evaluate_ghost_visibility, export_px_to_media,
    fit_aspect_rect, hit_test_wipe_handle, letterbox_bars, max_camera_pan, media_to_export_px,
    media_to_screen, pan_camera_by, pane_at_point, screen_to_media, screen_to_media_clamped,
    screen_to_wipe_position, slot_matches, step_media_viewer_phase, visible_annotations_for_frame,
    zoom_camera_at,
};
pub use node_graph::COARSE_NUDGE_MULTIPLIER;
pub use node_graph::ChangePhase;
pub use node_graph::ConnectionError;
pub use node_graph::ConnectionRequest;
pub use node_graph::ConnectionRules;
pub use node_graph::DEFAULT_EDGE_HIT_TOLERANCE;
pub use node_graph::DEFAULT_GRID_SPACING;
pub use node_graph::DEFAULT_NODE_SIZE;
pub use node_graph::DEFAULT_NUDGE_STEP;
pub use node_graph::DEFAULT_PORT_RADIUS;
pub use node_graph::DEFAULT_PORT_SNAP_RADIUS;
pub use node_graph::EdgeStyle;
pub use node_graph::GraphEdge;
pub use node_graph::GraphEdgeId;
pub use node_graph::GraphNode;
pub use node_graph::GraphNodeId;
pub use node_graph::GraphPortId;
pub use node_graph::GridStyle;
pub use node_graph::NodeGraph;
pub use node_graph::NodeGraphChange;
pub use node_graph::NodeGraphEffect;
pub use node_graph::NodeGraphEvent;
pub use node_graph::NodeGraphKeyAction;
pub use node_graph::NodeGraphPhase;
pub use node_graph::NodeGraphState;
pub use node_graph::NodeMove;
pub use node_graph::NodeRenderCtx;
pub use node_graph::PortDirection;
pub use node_graph::PortEndpoint;
pub use node_graph::PortSide;
pub use node_graph::PortSpec;
pub use node_graph::PortTone;
pub use node_graph::ViewportSnapshot;
pub use node_graph::connection_count;
pub use node_graph::cubic_bezier_controls;
pub use node_graph::decode_node_graph_key;
pub use node_graph::distance_to_edge;
pub use node_graph::distance_to_segment;
pub use node_graph::edge_midpoint;
pub use node_graph::edge_path;
pub use node_graph::eval_cubic;
pub use node_graph::has_cycle;
pub use node_graph::node_el_key;
pub use node_graph::normalize_rect;
pub use node_graph::port_el_key;
pub use node_graph::port_local_anchor;
pub use node_graph::rects_intersect;
pub use node_graph::snap_point;
pub use node_graph::step_edge_points;
pub use node_graph::step_phase;
pub use node_graph::validate_connection;
pub use node_graph::would_create_cycle;
#[cfg(feature = "markdown")]
pub use notes::Note;
pub use number_pad::{
    BackspaceHold, DatePadBuffer, DateTimePadBuffer, NumberPad, NumberPadEffect, NumberPadEvent,
    NumberPadHaptics, NumberPadHoldConfig, NumberPadPhase, NumberPadState, NumericEntryConfig,
    PadActionPlacement, PadAppearance, PadEntryOutcome, PadKey, StringEditOutcome, TimePadBuffer,
    apply_pad_key_to_string, date_disabled_digits, date_time_disabled_digits, key_event_to_pad_key,
    pad_key_to_key_event, time_disabled_digits,
};
pub use overlays::combobox::Combobox;
pub use overlays::combobox::ComboboxEffect;
pub use overlays::combobox::ComboboxEvent;
pub use overlays::combobox::ComboboxOption;
pub use overlays::combobox::ComboboxPhase;
pub use overlays::combobox::ComboboxState;
pub use overlays::dialog::Dialog;
pub use overlays::hover_card::HoverCard;
pub use overlays::menu::Menu;
pub use overlays::menu::MenuEntry;
pub use overlays::menu::MenuItem;
pub use overlays::menu::Menubar;
pub use overlays::menu::MenubarMenu;
pub use overlays::menu::context_menu;
pub use overlays::overlay::Placement;
pub use overlays::overlay::Popover;
pub use overlays::overlay::Tooltip;
pub use overlays::overlay::TooltipAppearance;
pub use overlays::overlay::TooltipStyle;
pub use overlays::overlay::body_text;
pub use overlays::overlay::overlay_text;
pub use overlays::overlay::scrim;
pub use overlays::overlay::scrim_tx;
pub use overlays::popover;
pub use overlays::popup_list::PopupItem;
pub use overlays::popup_list::PopupList;
pub use overlays::select::Select;
pub use overlays::select::SelectAppearance;
pub use overlays::select::SelectEvent;
pub use overlays::select::SelectOption;
pub use overlays::select::SelectPhase;
pub use overlays::select::SelectState;
pub use overlays::sheet::Sheet;
pub use overlays::sheet::SheetConfig;
pub use overlays::sheet::SheetDesktopPresentation;
pub use overlays::sheet::SheetDetent;
pub use overlays::sheet::SheetEffect;
pub use overlays::sheet::SheetEvent;
pub use overlays::sheet::SheetLayout;
pub use overlays::sheet::SheetMetrics;
pub use overlays::sheet::SheetPhase;
pub use overlays::sheet::SheetPresentation;
pub use overlays::sheet::SheetState;
pub use overlays::toast::Toast;
pub use overlays::toast::ToastRegion;
pub use overlays::toast::stack as toast_stack;
pub use overlays::toast::stack::ToastEffect;
pub use overlays::toast::stack::ToastEntry;
pub use overlays::toast::stack::ToastEvent;
pub use overlays::toast::stack::ToastPage;
pub use overlays::toast::stack::ToastPlacement;
pub use overlays::toast::stack::ToastStack;
pub use overlays::toast::stack::ToastStackState;
pub use overlays::toast::stack::ToastTimer;
pub use scroll_bar::ScrollBar;
pub use scroll_bar::ScrollBarStyle;
pub use scroll_bar::scroll_bar;
pub use scroll_overflow::ScrollOverflow;
pub use shell::Dock;
pub use shell::DockAxis;
pub use shell::DockBranch;
pub use shell::DockDropPreview;
pub use shell::DockDropTarget;
pub use shell::DockEdge;
pub use shell::DockLayout;
pub use shell::DockNode;
pub use shell::DockOutcome;
pub use shell::DockPath;
pub use shell::DockZoneConfig;
pub use shell::MinApplies;
pub use shell::NAV_BAR_HEIGHT;
pub use shell::NavigationDirection;
pub use shell::NavigationEffect;
pub use shell::NavigationEvent;
pub use shell::NavigationKeyAction;
pub use shell::NavigationOffsets;
pub use shell::NavigationPage;
pub use shell::NavigationPhase;
pub use shell::NavigationStack;
pub use shell::NavigationStackState;
pub use shell::NavigationSwipeConfig;
pub use shell::Page;
pub use shell::PaneState;
pub use shell::Reorder;
pub use shell::ReorderLanding;
pub use shell::Sidebar;
pub use shell::SidebarHeader;
pub use shell::SidebarRow;
pub use shell::SidebarSection;
pub use shell::SplitAxis;
pub use shell::SplitPane;
pub use shell::SplitView;
pub use shell::TabStrip;
pub use shell::Toolbar;
pub use shell::WindowTitlebar;
pub use sortable::AutoScrollConfig;
pub use sortable::AutoScrollStep;
pub use sortable::KeyboardStep;
pub use sortable::SortableDragPresentation;
pub use sortable::SortableDropOnto;
pub use sortable::SortableEffect;
pub use sortable::SortableEvent;
pub use sortable::SortableGroup;
pub use sortable::SortableGroupLayout;
pub use sortable::SortableItem;
pub use sortable::SortableItemLayout;
pub use sortable::SortableKeyboardMode;
pub use sortable::SortableLabel;
pub use sortable::SortableLayout;
pub use sortable::SortableList;
pub use sortable::SortableMove;
pub use sortable::SortableMultiMove;
pub use sortable::SortablePhase;
pub use sortable::SortableReveal;
pub use sortable::SortableState;
pub use sortable::SortableTarget;
pub use sortable::watch_scroll_viewport;
pub use swipe_row::SwipeAction;
pub use swipe_row::SwipeActionTone;
pub use swipe_row::SwipeActions;
pub use swipe_row::SwipeConfig;
pub use swipe_row::SwipeContextMenu;
pub use swipe_row::SwipeEffect;
pub use swipe_row::SwipeEvent;
pub use swipe_row::SwipePhase;
pub use swipe_row::SwipeRow;
pub use swipe_row::SwipeRowBounds;
pub use swipe_row::SwipeSide;
pub use swipe_row::SwipeState;
pub use swipe_row::swipe_context_menu;
pub use timeline::ClipDiff;
pub use timeline::ClipId;
pub use timeline::ClipSnapshot;
pub use timeline::ClipTone;
pub use timeline::DEFAULT_FPS;
pub use timeline::DEFAULT_HEADER_WIDTH;
pub use timeline::DEFAULT_MAX_PX_PER_FRAME;
pub use timeline::DEFAULT_MIN_CLIP_DURATION;
pub use timeline::DEFAULT_MIN_PX_PER_FRAME;
pub use timeline::DEFAULT_PX_PER_FRAME;
pub use timeline::DEFAULT_RULER_HEIGHT;
pub use timeline::DEFAULT_SNAP_THRESHOLD_PX;
pub use timeline::DEFAULT_TRACK_HEIGHT;
pub use timeline::DEFAULT_TRIM_HANDLE_PX;
pub use timeline::DragValidator;
pub use timeline::Frame;
pub use timeline::FrameDelta;
pub use timeline::MarkerId;
pub use timeline::RippleScope;
pub use timeline::RulerTick;
pub use timeline::SnapCandidate;
pub use timeline::SnapConfig;
pub use timeline::SnapMatch;
pub use timeline::SnapSource;
pub use timeline::Timeline;
pub use timeline::TimelineClip;
pub use timeline::TimelineDragKind;
pub use timeline::TimelineDragPreview;
pub use timeline::TimelineDragTransaction;
pub use timeline::TimelineEffect;
pub use timeline::TimelineEvent;
pub use timeline::TimelineHit;
pub use timeline::TimelineKeyAction;
pub use timeline::TimelineMarker;
pub use timeline::TimelinePhase;
pub use timeline::TimelineRejectReason;
pub use timeline::TimelineState;
pub use timeline::TimelineTrack;
pub use timeline::TimelineViewport;
pub use timeline::TrackId;
pub use timeline::compute_ruler_ticks;
pub use timeline::decode_timeline_key;
pub use timeline::find_best_snap;
pub use timeline::format_frame_delta;
pub use timeline::format_timecode;
pub use timeline::frame_to_x;
pub use timeline::quantize_delta;
pub use timeline::quantize_frame;
pub use timeline::ruler_major_step_frames;
pub use timeline::ruler_minor_step_frames;
pub use timeline::step_timeline_phase;
pub use timeline::track_header_el_key;
pub use timeline::visible_frame_range;
pub use timeline::x_to_frame;
pub use timeline::x_to_frame_f64;
pub use timeline::zoom_around_x;
pub use tokens::contrast::TextShortfall;
pub use tokens::css;
pub use tokens::find_highlight::FindHighlightColors;
pub use tokens::glyphs;
pub use tokens::kit;
pub use tokens::kit::Elevation;
pub use tokens::kit::Glyphs;
pub use tokens::kit::Kit;
pub use tokens::kit::Motion;
pub use tokens::kit::Palette;
pub use tokens::kit::Radius;
pub use tokens::kit::StateColors;
pub use tokens::kit::TextRole;
pub use tokens::kit::TextRoles;
pub use tokens::kit::Type;
pub use tokens::legible::legible;
pub use tokens::legible::legible_on_all;
pub use tokens::metrics::ButtonMetrics;
pub use tokens::metrics::BySize;
pub use tokens::metrics::CheckboxColors;
pub use tokens::metrics::DialogMetrics;
pub use tokens::metrics::FieldMetrics;
pub use tokens::metrics::IconButtonMetrics;
pub use tokens::metrics::KeybindMetrics;
pub use tokens::metrics::MenuMetrics;
pub use tokens::metrics::Metrics;
pub use tokens::metrics::PopoverMetrics;
pub use tokens::metrics::PopupBackdrop;
pub use tokens::metrics::PopupRowMetrics;
pub use tokens::metrics::ProgressMetrics;
pub use tokens::metrics::SegmentedMetrics;
pub use tokens::metrics::SelectMetrics;
pub use tokens::metrics::StandardSwitchMetrics;
pub use tokens::metrics::SwitchLook;
pub use tokens::metrics::SwitchMetrics;
pub use tokens::metrics::TextAreaMetrics;
pub use tokens::palette::PaletteFocus;
pub use tokens::palette::PaletteSeed;
pub use tokens::text_scale::TEXT_SCALES;
pub use tokens::theme::KitCx;
pub use tokens::theme::KitEnv;
pub use tokens::theme::KitTheme;
pub use tree::FileNode;
pub use tree::FileTree;
pub use tree::Tree;
pub use tree::TreeItem;
pub use tree::TreeKey;
pub use tree::TreeModel;
pub use tree::TreeRow;
pub use tree::TreeStyle;
pub use tree::file_icon;
pub use tree::natural_cmp;
pub use wheel_picker::DateWheel;
pub use wheel_picker::DateWheelState;
pub use wheel_picker::RowLook;
pub use wheel_picker::TimeWheel;
pub use wheel_picker::TimeWheelState;
pub use wheel_picker::WheelIndicatorStyle;
pub use wheel_picker::WheelOption;
pub use wheel_picker::WheelPhase;
pub use wheel_picker::WheelPicker;
pub use wheel_picker::WheelPickerState;
pub use wheel_picker::WheelRole;
pub use zoom_pan::Canvas;
pub use zoom_pan::ZoomPan;

use rune::{Color, El, Shadow};

/// A forced visual state (Storybook's `data-state`). `Rest` lets the runtime drive hover/press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Rest,
    Hover,
    Pressed,
    Focus,
    Disabled,
}

/// A control's size, named and measured as AppKit's `NSControl.ControlSize` on macOS 27. A
/// push button is 16, 20, 24, 28 or 36 points tall; a switch's track 16, 20, 24, 28 or 36.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
#[non_exhaustive]
pub enum ControlSize {
    Mini,
    Small,
    #[default]
    Regular,
    Large,
    ExtraLarge,
}

/// Paints a list of box-shadow layers on `e`.
pub(crate) fn shadows(k: &Kit, mut e: El, list: &[Shadow]) -> El {
    for s in k.shadow_layers(list) {
        e = e.box_shadow(s);
    }
    e
}

/// The press overlay that, composited over the hover overlay the runtime already shows, gives
/// `pressed` over the fill (the web swaps hover for pressed rather than stacking them).
pub fn press_over(hover: Color, pressed: Color) -> Color {
    if hover.a >= 0.999 {
        return pressed;
    }
    let a = ((pressed.a - hover.a) / (1.0 - hover.a)).clamp(0.0, 1.0);
    // Same hue overlays (black or white ramps) composite exactly; mixed hues come out close.
    pressed.alpha(a)
}

/// Source-over of straight-alpha colours (for forced states and static layering), mixed as the
/// window blends the same layers: in sRGB, as a browser does, in a window that blends in sRGB
/// (the default), else in linear light.
pub fn over(top: Color, bottom: Color) -> Color {
    let a = top.a + bottom.a * (1.0 - top.a);
    if a <= 0.0 {
        return Color::TRANSPARENT;
    }
    let srgb = rune::theme::blends_srgb();
    type ChannelOp = fn(f32) -> f32;
    let (enc, dec): (ChannelOp, ChannelOp) =
        if srgb { (rune::theme::srgb_encode, rune::theme::srgb_decode) } else { (|c| c, |c| c) };
    let mix = |t: f32, b: f32| dec((enc(t) * top.a + enc(b) * bottom.a * (1.0 - top.a)) / a);
    Color { r: mix(top.r, bottom.r), g: mix(top.g, bottom.g), b: mix(top.b, bottom.b), a }
}

#[cfg(test)]
#[path = "headless_parity_tests.rs"]
mod headless_parity_tests;

#[cfg(test)]
#[path = "runtime_isolation_tests.rs"]
mod runtime_isolation_tests;
