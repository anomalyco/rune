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

#[cfg(feature = "ansi-log")]
pub mod ansi_log;
mod budget;
#[cfg(feature = "chart")]
mod chart;
#[cfg(feature = "code-editor")]
pub mod code_editor;
mod containers;
mod controls;
pub mod diff;
mod feedback;
pub mod fx;
pub mod image_zoom;
pub mod line_selection;
#[cfg(feature = "markdown")]
pub mod markdown;
#[cfg(feature = "math")]
pub mod math;
#[cfg(feature = "media-viewer")]
pub mod media_viewer;
#[cfg(feature = "mermaid")]
pub mod mermaid;
#[cfg(feature = "node-graph")]
pub mod node_graph;
#[cfg(feature = "markdown")]
pub mod notes;
#[cfg(feature = "number-pad")]
pub mod number_pad;
mod overlays;
mod scroll_bar;
mod scroll_overflow;
pub mod search;
pub mod shell;
#[cfg(feature = "sortable")]
pub mod sortable;
#[cfg(feature = "swipe-row")]
pub mod swipe_row;
pub mod syntax;
#[cfg(feature = "timeline")]
pub mod timeline;
mod tokens;
mod tree;
#[cfg(test)]
#[path = "math/wasm_hash_tests.rs"]
mod wasm_hash_tests;
#[cfg(feature = "wheel-picker")]
pub mod wheel_picker;
#[cfg(feature = "zoom-pan")]
pub mod zoom_pan;

#[cfg(feature = "ansi-log")]
pub use ansi_log::{
    AnsiColor, AnsiLine, AnsiLink, AnsiLog, AnsiLogView, AnsiMatch, AnsiPalette, AnsiResolved, AnsiRun, AnsiStyle,
    AnsiUnderline, FilePathSpan, LogLevel, LogView, detect_file_paths, detect_log_level, detect_timestamp,
};
#[cfg(feature = "chart")]
pub use chart::{BarChart, LineChart};
#[cfg(feature = "code-editor")]
pub use code_editor::{
    CodeEditor, CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot, CodeView, FOLD_LANE_WIDTH, FoldByteMap,
    FoldLabel, FoldMap, FoldRange, GutterEvent, GutterLineFill, GutterMarker, GutterPhase, IndentStyle,
    LineNumberGutter, MARKER_LANE_WIDTH, MarkerEvent, MarkerTone,
    SourceAnchor, VisibleLineMetrics, VisualRow,
};
pub use containers::accordion::Accordion;
pub use containers::accordion::AccordionItem;
pub use containers::badge::Badge;
pub use containers::badge::BadgeVariant;
pub use containers::badge::Divider;
pub use containers::callout::{Callout, CalloutAppearance, CalloutVariant};
pub use containers::card::Card;
pub use containers::collapsible::Collapsible;
pub use containers::description_list::DescriptionList;
pub use containers::description_list::DescriptionListLayout;
pub use containers::editable_grid::{
    CellCoord, CellSelection, EditableGrid, EditableGridStyle, GridCellEdit, GridColumn,
    GridCommitKind, GridCommitOutcome, GridEditEffect, GridEditEvent, GridEditKeyAction,
    GridEditPhase, GridEditState, GridEditorKeyOutcome, GridMove, format_tsv, format_tsv_range,
    parse_tsv, plan_tsv_paste, plan_tsv_paste_in_range, step_cell_coord, step_grid_edit,
};
pub use containers::keybind::Keybind;
pub use containers::keybind::KeybindVariant;
pub use containers::list::List;
pub use containers::list::ListItem;
pub use containers::list_row::ListRow;
pub use containers::rolling_text::{Cascade, RollingText};
pub use containers::table::Cell;
pub use containers::table::ColumnFit;
pub use containers::table::ColumnResizeMode;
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
pub use controls::date_picker::CalendarRangeState;
pub use controls::date_picker::DateField;
pub use controls::date_picker::DateFieldState;
pub use controls::date_picker::DateLabels;
pub use controls::date_picker::DatePicker;
pub use controls::date_picker::DatePickerEffect;
pub use controls::date_picker::DatePickerEvent;
pub use controls::date_picker::DatePickerPhase;
pub use controls::date_picker::DatePickerState;
pub use controls::date_picker::DatePopoverPhase;
pub use controls::date_picker::DateRange;
pub use controls::date_picker::DateSegment;
pub use controls::date_picker::DateSelectionMode;
pub use controls::date_picker::MonthGrid;
pub use controls::date_picker::RangeRole;
pub use controls::date_picker::SegmentEditPhase;
pub use controls::field::Field;
pub use controls::find_bar::FindBar;
pub use controls::find_bar::FindBarAppearance;
pub use controls::find_bar::FindBarStatusPlacement;
pub use controls::link::Link;
pub use controls::link::LinkUnderline;
pub use controls::link::LinkVariant;
pub use controls::number_field::CodecDraft;
pub use controls::number_field::DecimalSymbols;
pub use controls::number_field::FixedDecimalCodec;
pub use controls::number_field::FixedDecimalError;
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
pub use controls::time_field::DateFieldFormat;
pub use controls::time_field::DateOrder;
pub use controls::time_field::DateSep;
pub use controls::time_field::DateTimeField;
pub use controls::time_field::DateTimeFieldState;
pub use controls::time_field::DateTimeSegment;
pub use controls::time_field::DateTimeValue;
pub use controls::time_field::DateValue;
pub use controls::time_field::HourCycle;
pub use controls::time_field::ParseDateTimeError;
pub use controls::time_field::TimeField;
pub use controls::time_field::TimeFieldState;
pub use controls::time_field::TimeSegment;
pub use controls::time_field::TimeValue;
pub use controls::time_field::Weekday;
pub use feedback::Loader;
pub use feedback::Progress;
pub use feedback::ProgressCircle;
pub use feedback::Skeleton;
pub use feedback::Spinner;
pub use fx::{Fx, FxClient, FxFn, SharedFx};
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
#[cfg(feature = "markdown")]
pub use markdown::{
    Case, CodeFrame, DiagramFrame, DiagramPaint, DiffFrame, FenceContext, Highlight, ImageFrame,
    InlineBlockKind, InlineBoxItem, InlineBoxPlacement, InlineDecorations, InlineMathContext,
    InlineTextCtx, InputEdit, InputTransform, Markdown, MarkdownRenderers, MarkdownStyle,
    MissingImage, QuoteFrame, TableShrink, TaskActiveMark, TextLink,
};
#[cfg(feature = "media-viewer")]
pub use media_viewer::{
    AnnotationId, AnnotationKind, AnnotationStroke, AnnotationTool, AspectRatio, DEFAULT_ERASER_RADIUS,
    DEFAULT_GHOST_MAX_OPACITY, DEFAULT_GHOST_MIN_OPACITY, DEFAULT_MAX_ZOOM, DEFAULT_MIN_ZOOM, DEFAULT_STROKE_WIDTH,
    DEFAULT_TWO_UP_GAP, DEFAULT_WIPE_HIT_SLOP, DEFAULT_WIPE_POSITION, EraseMode, GhostConfig, GhostFrameLayer,
    GhostKind, GhostVisibility, MediaRect, MediaSlot, MediaViewer, MediaViewerEffect, MediaViewerEvent,
    MediaViewerKeyAction, MediaViewerPhase, MediaViewerState, NormPoint, PaneLayout, ViewerCamera, ViewerLayout,
    ViewerMode, WipeOrientation, aspect_distance, clamp_camera, compute_viewer_layout, decode_media_viewer_key,
    displayed_media_rect, distance_to_segment_aspect, erase_annotations_along_segment, evaluate_ghost_visibility,
    export_px_to_media, fit_aspect_rect, hit_test_wipe_handle, letterbox_bars, max_camera_pan, media_to_export_px,
    media_to_screen, pan_camera_by, pane_at_point, screen_to_media, screen_to_media_clamped, screen_to_wipe_position,
    slot_matches, step_media_viewer_phase, visible_annotations_for_frame, zoom_camera_at,
};
#[cfg(feature = "node-graph")]
pub use node_graph::{
    ArrowKeys, COARSE_NUDGE_MULTIPLIER, ChangePhase, ConnectionError, ConnectionRequest,
    ConnectionRules, DEFAULT_EDGE_HIT_TOLERANCE, DEFAULT_EDGE_MARKER_SIZE, DEFAULT_EDGE_WIDTH,
    DEFAULT_GRID_SPACING, DEFAULT_GROUP_SIZE, DEFAULT_NODE_SIZE, DEFAULT_NUDGE_STEP,
    DEFAULT_PARALLEL_EDGE_SPACING, DEFAULT_PORT_HIT_SIZE, DEFAULT_PORT_RADIUS,
    DEFAULT_PORT_SNAP_RADIUS, DEFAULT_REVEAL_MARGIN, DEFAULT_SELF_LOOP_RADIUS, EdgeLabelCtx,
    EdgeMarker, EdgeMarkerKind, EdgeMarkers, EdgeRouter, EdgeRouting, EdgeStroke, EdgeStyle,
    GraphEdge, GraphEdgeId, GraphNode, GraphNodeId, GraphPortId, GridStyle, GroupLayout,
    GroupPadding, HeadlessNodeGraph, HitSpace, NodeGraph, NodeGraphChange, NodeGraphEffect,
    NodeGraphEvent, NodeGraphKeyAction, NodeGraphLook, NodeGraphPhase, NodeGraphState, NodeMove,
    NodeRenderCtx, PortDirection, PortEndpoint, PortRenderCtx, PortShape, PortSide, PortSpec,
    PortStyle, PortTone, ViewportSnapshot, connection_count, cubic_bezier_controls,
    decode_node_graph_key, decode_node_graph_key_with, distance_to_edge, distance_to_path,
    distance_to_segment, edge_el_key, edge_label_el_key, edge_midpoint, edge_path, eval_cubic,
    has_cycle, look_from_kit, node_el_key, normalize_rect, path_midpoint, port_el_key,
    port_local_anchor, rects_intersect, snap_point, snap_point_xy, step_edge_points, step_phase,
    validate_connection, validate_connection_with_self_loops, would_create_cycle,
};
#[cfg(feature = "markdown")]
pub use notes::Note;
#[cfg(feature = "number-pad")]
pub use number_pad::{
    BackspaceHold, DatePadBuffer, DateTimePadBuffer, NumberPad, NumberPadEffect, NumberPadEvent, NumberPadHaptics,
    NumberPadHoldConfig, NumberPadPhase, NumberPadState, NumericEntryConfig, PadActionPlacement, PadAppearance,
    PadEntryOutcome, PadKey, StringEditOutcome, TimePadBuffer, apply_pad_key_to_string, date_disabled_digits,
    date_time_disabled_digits, key_event_to_pad_key, pad_key_to_key_event, time_disabled_digits,
};
pub use overlays::combobox::Combobox;
pub use overlays::combobox::ComboboxChipRemove;
pub use overlays::combobox::ComboboxChipState;
pub use overlays::combobox::ComboboxEffect;
pub use overlays::combobox::ComboboxEvent;
pub use overlays::combobox::ComboboxLabels;
pub use overlays::combobox::ComboboxOption;
pub use overlays::combobox::ComboboxPhase;
pub use overlays::combobox::ComboboxState;
pub use overlays::dialog::Dialog;
pub use overlays::hover_card::HoverCard;
pub use overlays::menu::Menu;
pub use overlays::menu::MenuEntry;
pub use overlays::menu::MenuEvent;
pub use overlays::menu::MenuItem;
pub use overlays::menu::MenuPhase;
pub use overlays::menu::MenuState;
pub use overlays::menu::Menubar;
pub use overlays::menu::MenubarMenu;
pub use overlays::menu::MenubarState;
pub use overlays::menu::native_menu_bar;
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
pub use overlays::select::SelectOptionState;
pub use overlays::select::SelectPhase;
pub use overlays::select::SelectState;
pub use overlays::drawer::{
    Drawer, DrawerConfig, DrawerEffect, DrawerEvent, DrawerPhase, DrawerState,
    drawer_edge_strip_key, drawer_key, drawer_layer_key,
};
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
pub use rune_headless as headless;
pub use rune_headless::Acts;
pub use rune_headless::Grip;
pub use rune_headless::grip;
pub use rune_headless::list_nav;
pub(crate) use rune_headless::nonblank;
pub use rune_headless::root;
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
pub use shell::MasterDetail;
pub use shell::MinApplies;
pub use shell::NAV_BAR_HEIGHT;
pub use shell::NavigationDirection;
pub use shell::NavigationEffect;
pub use shell::NavigationEvent;
pub use shell::NavigationKeyAction;
pub use shell::NavigationOffsets;
pub use shell::NavigationPage;
pub use shell::NavigationPhase;
pub use shell::NavigationSizing;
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
pub use shell::TabDropOnto;
pub use shell::TabStrip;
pub use shell::Toolbar;
pub use shell::WindowTitlebar;
#[cfg(feature = "sortable")]
pub use sortable::{
    AutoScrollConfig, AutoScrollStep, DEFAULT_FLAT_LIFT_OPACITY, KeyboardStep, SortableCancelXPolicy,
    SortableDragPresentation, SortableDropOnto, SortableEffect, SortableEvent, SortableGroup, SortableGroupLayout,
    SortableHandle, SortableHitPolicy, SortableItem, SortableItemLayout, SortableItemRole, SortableKeyboardMode,
    SortableLabel, SortableLayout, SortableLiftStyle, SortableList, SortableMove, SortableMultiMove, SortablePhase,
    SortableReveal, SortableState, SortableTarget, watch_ghost_host, watch_scroll_viewport,
};
#[cfg(feature = "swipe-row")]
pub use swipe_row::{
    SwipeAction, SwipeActionTone, SwipeActions, SwipeConfig, SwipeContextMenu, SwipeEffect, SwipeEvent, SwipePhase,
    SwipeRow, SwipeRowBounds, SwipeSide, SwipeState, swipe_context_menu,
};
#[cfg(feature = "timeline")]
pub use timeline::{
    ClipDiff, ClipId, ClipSnapshot, ClipTone, DEFAULT_FPS, DEFAULT_HEADER_WIDTH, DEFAULT_MAX_PX_PER_FRAME,
    DEFAULT_MIN_CLIP_DURATION, DEFAULT_MIN_PX_PER_FRAME, DEFAULT_PX_PER_FRAME, DEFAULT_RULER_HEIGHT,
    DEFAULT_SNAP_THRESHOLD_PX, DEFAULT_TRACK_HEIGHT, DEFAULT_TRIM_HANDLE_PX, DragValidator, Frame, FrameDelta,
    MarkerId, RippleScope, RulerTick, SnapCandidate, SnapConfig, SnapMatch, SnapSource, Timeline, TimelineClip,
    TimelineDragKind, TimelineDragPreview, TimelineDragTransaction, TimelineEffect, TimelineEvent, TimelineHit,
    TimelineKeyAction, TimelineMarker, TimelinePhase, TimelineRejectReason, TimelineState, TimelineTrack,
    TimelineViewport, TrackId, compute_ruler_ticks, decode_timeline_key, find_best_snap, format_frame_delta,
    format_timecode, frame_to_x, quantize_delta, quantize_frame, ruler_major_step_frames, ruler_minor_step_frames,
    step_timeline_phase, track_header_el_key, visible_frame_range, x_to_frame, x_to_frame_f64, zoom_around_x,
};
pub use tokens::contrast::TextShortfall;
pub use tokens::css;
pub use tokens::ext::KitExt;
pub use tokens::ext::KitExtensions;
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
pub use tokens::metrics::{
    AccordionMetrics, BadgeMetrics, ButtonMetrics, BySize, CalloutMetrics, CheckboxColors, CheckboxMetrics,
    DialogMetrics, FieldMetrics, FocusRingMetrics, IconButtonLook, IconButtonMetrics, ImageZoomMetrics, KeybindMetrics,
    MenuCheckPlacement, MenuMetrics, Metrics, PopoverMetrics, PopupBackdrop, PopupRowMetrics, ProgressMetrics,
    RadioLook, SegmentedLook, SegmentedMetrics, SelectMetrics, StandardSwitchMetrics, SwitchLook, SwitchMetrics,
    TabStripMetrics, TextAreaMetrics,
};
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
pub use tree::TreeSelectCause;
pub use tree::TreeStyle;
pub use tree::file_icon;
pub use tree::natural_cmp;
#[cfg(feature = "wheel-picker")]
pub use wheel_picker::{
    DateWheel, DateWheelState, RowLook, TimeWheel, TimeWheelState, WheelIndicatorStyle, WheelOption, WheelPhase,
    WheelPicker, WheelPickerState, WheelRole,
};
#[cfg(feature = "zoom-pan")]
pub use zoom_pan::{Canvas, WheelMode, ZoomPan};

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

/// Horizontal padding inside a line-number gutter (left and right of the digits, in points).
#[cfg(any(feature = "ansi-log", feature = "code-editor"))]
pub(crate) const GUTTER_PAD_X: f32 = 10.0;

/// Computes the outer gutter width in points for a `digits`-wide digit lane in `style`
/// (clamped to at least 1 digit) without formatting or allocating line-number text.
#[cfg(any(feature = "ansi-log", feature = "code-editor"))]
pub(crate) fn gutter_width_for_digits(digits: usize, style: rune::TextStyle) -> f32 {
    const EIGHTS: &str = "88888888888888888888";
    let probe = &EIGHTS[..digits.clamp(1, EIGHTS.len())];
    let digits_w = rune::text::measure(probe, &[], style, None).0;
    (digits_w + 2.0 * GUTTER_PAD_X).ceil()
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
