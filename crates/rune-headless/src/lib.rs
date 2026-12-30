//! Composable headless behavioural primitives and reusable interaction utilities for Rune.
//!
//! Everything in `rune-headless` depends only on [`rune`] and carries zero default visual chrome
//! or design tokens: apps building custom design systems supply any [`rune::El`] appearance while
//! reusing WAI-ARIA roles and attributes, disabled-safe handler wiring, roving keyboard
//! navigation, floating placement math, disclosure state machines, and outside-press / Escape
//! dismissal.
//!
//! `rune-kit` re-exports this crate at `rune_kit::headless` along with top-level helper paths
//! (`Acts`, `Grip`, `grip`, `list_nav`, `Placement`, `root`, `scrim`, `scrim_tx`) for full
//! backwards compatibility.

#![forbid(unsafe_code)]

pub mod app_bar;
pub mod color_picker;
mod combobox;
mod controls;
pub mod date_time;
mod dialog;
pub mod diff;
mod disclosure;
mod dismiss;
pub mod dock;
pub mod drawer;
mod floating;
pub mod grip;
pub mod hover_gate;
pub mod list_nav;
pub mod listbox;
pub mod markdown;
pub mod menu;
pub mod menu_aim;
pub mod navigation_stack;
#[cfg(feature = "node-graph")]
pub mod node_graph;
pub mod number_field;
pub mod number_pad;
mod overlay;
mod popover;
pub mod pull_to_refresh;
mod radio;
mod roving;
pub mod scroll_bar;
mod segmented;
mod select;
pub mod sheet;
pub mod shortcut;
pub mod slider;
pub mod sortable;
pub mod split;
pub mod split_drag;
pub mod swipe_row;
pub mod tab_strip;
pub mod table;
mod tabs;
pub mod text_field;
pub mod toast;
mod tooltip;
pub mod tree;
pub mod zoom_pan;

pub use app_bar::AppBarConfig;
pub use app_bar::AppBarEffect;
pub use app_bar::AppBarEvent;
pub use app_bar::AppBarMode;
pub use app_bar::AppBarState;
pub use app_bar::DEFAULT_APP_BAR_HEIGHT;
pub use app_bar::DEFAULT_HIDE_THRESHOLD;
pub use app_bar::DEFAULT_SHOW_THRESHOLD;
pub use app_bar::DEFAULT_SNAP_THRESHOLD;
pub use app_bar::attach_app_bar_header;
pub use app_bar::attach_app_bar_scroll;
pub use color_picker::ColorFormat;
pub use color_picker::ColorOutcome;
pub use color_picker::ColorPicker;
pub use color_picker::ColorPickerLabel;
pub use color_picker::Hsv;
pub use color_picker::Hsva;
pub use combobox::Combobox;
pub use combobox::ComboboxChipKeyOutcome;
pub use combobox::ComboboxChipRemove;
pub use combobox::ComboboxChipState;
pub use combobox::ComboboxEffect;
pub use combobox::ComboboxEvent;
pub use combobox::ComboboxFilter;
pub use combobox::ComboboxFilterFn;
pub use combobox::ComboboxKeyOutcome;
pub use combobox::ComboboxLabels;
pub use combobox::ComboboxOption;
pub use combobox::ComboboxOptionState;
pub use combobox::ComboboxPhase;
pub use combobox::ComboboxSearchKeyConfig;
pub use combobox::ComboboxSearchKeyOutcome;
pub use combobox::ComboboxState;
pub use combobox::ErasedCombobox;
pub use combobox::combobox_chip_key;
pub use combobox::combobox_chip_remove_key;
pub use combobox::combobox_dir_probe;
pub use combobox::combobox_option_key;
pub use combobox::combobox_search_label;
pub use combobox::filter_combobox_options;
pub use combobox::handle_combobox_chip_key;
pub use combobox::handle_combobox_chip_key_with;
pub use combobox::handle_combobox_search_key;
pub use combobox::handle_combobox_search_key_with;
pub use combobox::handle_combobox_search_preview_key;
pub use combobox::handle_combobox_trigger_chip_key;
pub use combobox::handle_combobox_trigger_chip_key_with;
pub use combobox::on_combobox_option_hover;
pub use combobox::on_combobox_search_change;
pub use combobox::resolve_combobox_multi_trigger_value;
pub use combobox::resolve_combobox_selected_labels;
pub use combobox::resolve_combobox_trigger_label;
pub use combobox::score_combobox_match;
pub use combobox::toggle_combobox;
pub use controls::Button;
pub use controls::Checkbox;
pub use controls::Switch;
pub use controls::Toggle;
pub use date_time::*;
pub use dialog::AlertDialog;
pub use dialog::Dialog;
pub use dialog::dialog_focus_shield;
pub use dialog::dialog_key;
pub use dialog::dialog_layer_key;
pub use diff::DiffActionHandler;
pub use diff::DiffBacking;
pub use diff::DiffHighlight;
pub use diff::DiffKeyAction;
pub use diff::DiffLineRange;
pub use diff::DiffLineRef;
pub use diff::DiffMode;
pub use diff::DiffOptions;
pub use diff::DiffRowRender;
pub use diff::DiffState;
pub use diff::DiffStateRef;
pub use diff::DiffVisibleRow;
pub use diff::FileDiff;
pub use diff::FileStatus;
pub use diff::HeadlessDiff;
pub use diff::Hunk;
pub use diff::Line;
pub use diff::LineKind;
pub use diff::LineRef;
pub use diff::Side;
pub use diff::SplitRow;
pub use diff::aria_diff_file;
pub use diff::aria_diff_line;
pub use diff::aria_diff_region;
pub use diff::pair_lines;
pub use diff::{word_diff, word_diff_ranges};
pub use disclosure::Disclosure;
pub use disclosure::DisclosureEffect;
pub use disclosure::DisclosureEvent;
pub use disclosure::DisclosurePhase;
pub use disclosure::DisclosureState;
pub use dismiss::Dismiss;
pub use dismiss::escape_dismiss;
pub use dismiss::escape_dismiss_handler;
pub use dismiss::escape_dismiss_tx;
pub use dismiss::modal_dismiss;
pub use dismiss::modal_dismiss_handler;
pub use dismiss::modal_dismiss_tx;
pub use dismiss::outside_dismiss;
pub use dismiss::outside_dismiss_handler;
pub use dismiss::outside_dismiss_tx;
pub use dock::DEFAULT_EDGE_FRACTION;
pub use dock::DEFAULT_LEAF_SPLIT_RATIO;
pub use dock::DEFAULT_MAX_RATIO;
pub use dock::DEFAULT_MIN_RATIO;
pub use dock::DEFAULT_OUTER_EDGE_FRACTION;
pub use dock::DEFAULT_SPLIT_RATIO;
pub use dock::DockAxis;
pub use dock::DockBranch;
pub use dock::DockDropTarget;
pub use dock::DockEdge;
pub use dock::DockLayout;
pub use dock::DockNode;
pub use dock::DockOutcome;
pub use dock::DockPath;
pub use dock::DockZoneConfig;
pub use dock::MAX_DOCK_DEPTH;
pub use dock::clamp_dock_ratio;
pub use dock::hit_test_leaf;
pub use dock::hit_test_outer_edge;
pub use dock::preview_rect;
pub use dock::resolve_drop_target;
pub use floating::DEFAULT_MARGIN;
pub use floating::FloatingPlacement;
pub use floating::FloatingRect;
pub use grip::Grip;
pub use hover_gate::HoverGate;
pub use listbox::Listbox;
pub use listbox::ListboxItem;
pub use listbox::ListboxItemState;
pub use listbox::MenuItem;
pub use listbox::aria_listbox;
pub use listbox::aria_option;
pub use markdown::CodeBlockCtx;
pub use markdown::CodeBlockSlot;
pub use markdown::DiagramBlockCtx;
pub use markdown::DiagramSlot;
pub use markdown::HeadingSlot;
pub use markdown::InlineImageCtx;
pub use markdown::InlineImageSlot;
pub use markdown::MarkdownAlignment;
pub use markdown::MarkdownBlock;
pub use markdown::MarkdownDocument;
pub use markdown::MarkdownHighlight;
pub use markdown::MarkdownHighlightState;
pub use markdown::MarkdownInline;
pub use markdown::MarkdownListItem;
pub use markdown::MarkdownSlots;
pub use markdown::MarkdownTaskState;
pub use markdown::MathBlockCtx;
pub use markdown::MathSlot;
pub use markdown::ParagraphSlot;
pub use markdown::TaskBoxSlot;
pub use markdown::TaskToggleHandler;
pub use markdown::apply_task_toggle;
pub use markdown::aria_markdown_document;
pub use markdown::aria_markdown_heading;
pub use markdown::aria_markdown_task;
pub use markdown::find_source_ranges;
pub use markdown::markdown_highlight_key;
pub use menu::Menu;
pub use menu::MenuEntry;
pub use menu::MenuEvent;
pub use menu::MenuPhase;
pub use menu::MenuState;
pub use menu::SubmenuKeyAction;
pub use menu::context_menu;
pub use menu::decode_submenu_key;
pub use menu::is_submenu_close_key;
pub use menu::is_submenu_open_key;
pub use menu::submenu_arrows;
pub use menu_aim::AimMoveIntent;
pub use menu_aim::MenuAimConfig;
pub use menu_aim::MenuAimTracker;
pub use menu_aim::evaluate_aim_move;
pub use menu_aim::resolve_submenu_side;
pub use navigation_stack::DEFAULT_COMMIT_PROGRESS;
pub use navigation_stack::DEFAULT_COMMIT_VELOCITY;
pub use navigation_stack::DEFAULT_EDGE_WIDTH;
pub use navigation_stack::DEFAULT_MAX_SCRIM_OPACITY;
pub use navigation_stack::DEFAULT_MIN_FLICK_PROGRESS;
pub use navigation_stack::DEFAULT_TRANSITION_SECS;
pub use navigation_stack::DEFAULT_UNDERLAY_PARALLAX;
pub use navigation_stack::NavigationDirection;
pub use navigation_stack::NavigationEffect;
pub use navigation_stack::NavigationEvent;
pub use navigation_stack::NavigationKeyAction;
pub use navigation_stack::NavigationOffsets;
pub use navigation_stack::NavigationPhase;
pub use navigation_stack::NavigationStackState;
pub use navigation_stack::NavigationSwipeConfig;
pub use navigation_stack::decode_navigation_key;
pub use navigation_stack::page_offsets;
#[cfg(feature = "node-graph")]
pub use node_graph::{
    ArrowKeys, COARSE_NUDGE_MULTIPLIER, ChangePhase, ConnectionError, ConnectionRequest,
    ConnectionRules, DEFAULT_EDGE_HIT_TOLERANCE, DEFAULT_EDGE_MARKER_SIZE, DEFAULT_GRID_SPACING,
    DEFAULT_GROUP_SIZE, DEFAULT_NODE_SIZE, DEFAULT_NUDGE_STEP, DEFAULT_PARALLEL_EDGE_SPACING,
    DEFAULT_PORT_HIT_SIZE, DEFAULT_PORT_RADIUS, DEFAULT_PORT_SNAP_RADIUS, DEFAULT_REVEAL_MARGIN,
    DEFAULT_SELF_LOOP_RADIUS, EdgeLabelCtx, EdgeMarker, EdgeMarkerKind, EdgeMarkers, EdgeRouter,
    EdgeRouting, EdgeStroke, EdgeStyle, ErasedNodeGraph, GraphEdge, GraphEdgeId, GraphNode,
    GraphNodeId, GraphPortId, GridStyle, GroupLayout, GroupPadding, HeadlessNodeGraph, HitSpace,
    NodeGraph, NodeGraphChange, NodeGraphChangeHandler, NodeGraphConnectionValidator,
    NodeGraphEdgeLabelPressHandler, NodeGraphEffect, NodeGraphEvent, NodeGraphKeyAction,
    NodeGraphLabel, NodeGraphLabelsFn, NodeGraphLook, NodeGraphNodeActivateHandler, NodeGraphPhase,
    NodeGraphReparentValidator, NodeGraphState, NodeMove, NodeRenderCtx, PortDirection,
    PortEndpoint, PortRenderCtx, PortShape, PortSide, PortSpec, PortStyle, PortTone,
    ViewportSnapshot, connection_count, cubic_bezier_controls, decode_node_graph_key,
    decode_node_graph_key_with, default_node_graph_label, distance_to_edge, distance_to_path,
    distance_to_segment, edge_el_key, edge_label_el_key, edge_midpoint, edge_path, eval_cubic,
    has_cycle, node_el_key, normalize_rect, path_midpoint, port_el_key, port_local_anchor,
    rects_intersect, resolve_node_graph_label, snap_point, snap_point_xy, step_edge_points,
    step_phase, validate_connection, validate_connection_with_self_loops, would_create_cycle,
};
pub use number_field::CodecCommitOutcome;
pub use number_field::CodecDraft;
pub use number_field::CodecScrubContext;
pub use number_field::CodecScrubEffect;
pub use number_field::CodecScrubState;
pub use number_field::CommitOutcome;
pub use number_field::DecimalSymbols;
pub use number_field::Draft;
pub use number_field::DraftEffect;
pub use number_field::DraftEvent;
pub use number_field::DraftState;
pub use number_field::FixedDecimalCodec;
pub use number_field::FixedDecimalError;
pub use number_field::Int64Codec;
pub use number_field::NumberField;
pub use number_field::NumberFieldCodec;
pub use number_field::NumberFieldLens;
pub use number_field::NumberFieldScrubHandler;
pub use number_field::NumberFieldScrubTextHandler;
pub use number_field::NumberFieldSpec;
pub use number_field::NumberFieldState;
pub use number_field::NumberFieldTextHandler;
pub use number_field::NumberFieldValueHandler;
pub use number_field::NumberFieldWiring;
pub use number_field::ScrubContext;
pub use number_field::ScrubEffect;
pub use number_field::ScrubEvent;
pub use number_field::ScrubPhase;
pub use number_field::ScrubState;
pub use number_field::Uint64Codec;
pub use number_pad::BackspaceHold;
pub use number_pad::DEFAULT_CLEAR_DELAY;
pub use number_pad::DEFAULT_REPEAT_DELAY;
pub use number_pad::DEFAULT_REPEAT_INTERVAL;
pub use number_pad::DatePadBuffer;
pub use number_pad::DateTimePadBuffer;
pub use number_pad::NumberPadEffect;
pub use number_pad::NumberPadEvent;
pub use number_pad::NumberPadHoldConfig;
pub use number_pad::NumberPadPhase;
pub use number_pad::NumberPadState;
pub use number_pad::NumericEntryConfig;
pub use number_pad::PadEntryOutcome;
pub use number_pad::PadKey;
pub use number_pad::StringEditOutcome;
pub use number_pad::TimePadBuffer;
pub use number_pad::apply_pad_key_to_string;
pub use number_pad::date_disabled_digits;
pub use number_pad::date_time_disabled_digits;
pub use number_pad::key_event_to_pad_key;
pub use number_pad::pad_key_to_key_event;
pub use number_pad::time_disabled_digits;
pub use overlay::Modal;
pub use overlay::Placement;
pub use overlay::anchor_trigger;
pub use overlay::content_key;
pub use overlay::dismissal;
pub use overlay::dismissal_handler;
pub use overlay::dismissal_tx;
pub use overlay::scrim;
pub use overlay::scrim_handler;
pub use overlay::scrim_key;
pub use overlay::scrim_tx;
pub use overlay::trigger_key;
pub use popover::Popover;
pub use pull_to_refresh::DEFAULT_PULL_THRESHOLD;
pub use pull_to_refresh::DEFAULT_REFRESH_ACTION_ID;
pub use pull_to_refresh::DEFAULT_REFRESH_ACTION_LABEL;
pub use pull_to_refresh::PullToRefreshConfig;
pub use pull_to_refresh::PullToRefreshEffect;
pub use pull_to_refresh::PullToRefreshEvent;
pub use pull_to_refresh::PullToRefreshPhase;
pub use pull_to_refresh::PullToRefreshState;
pub use pull_to_refresh::attach_pull_to_refresh;
pub use radio::RadioGroup;
pub use radio::RadioItem;
pub use radio::RadioItemState;
pub use roving::ListNav;
pub use roving::RovingAxis;
pub use roving::RovingFocus;
pub use roving::RovingOutcome;
pub use rune::A11yAuditOptions;
pub use rune::A11yAuditRule;
pub use rune::A11yIssue;
pub use rune::A11ySourceLocation;
pub use scroll_bar::ScrollBarAria;
pub use scroll_bar::ThumbGeometry;
pub use scroll_bar::TrackPressAction;
pub use scroll_bar::aria_scroll_bar;
pub use scroll_bar::thumb_geometry;
pub use segmented::Segmented;
pub use segmented::SegmentedItem;
pub use segmented::SegmentedItemState;
pub use segmented::SegmentedMode;
pub use select::Select;
pub use select::SelectEvent;
pub use select::SelectOption;
pub use select::SelectOptionState;
pub use select::SelectPhase;
pub use select::SelectState;
pub use select::select_option_key;
pub use select::step_select_option;
pub use drawer::{
    DEFAULT_DRAWER_EDGE_WIDTH, DEFAULT_DRAWER_FRACTION, DEFAULT_DRAWER_MAX_FRACTION,
    DEFAULT_DRAWER_MIN_FLICK_DISTANCE, DEFAULT_DRAWER_VELOCITY, DEFAULT_DRAWER_WIDTH,
    DrawerConfig, DrawerEffect, DrawerEvent, DrawerPhase, DrawerState, drawer_edge_strip_key,
    drawer_key, drawer_layer_key,
};
pub use sheet::DEFAULT_DESKTOP_BREAKPOINT;
pub use sheet::DEFAULT_DISMISS_FRACTION;
pub use sheet::DEFAULT_DISMISS_VELOCITY;
pub use sheet::DEFAULT_LARGE_FRACTION;
pub use sheet::DEFAULT_MEDIUM_FRACTION;
pub use sheet::DEFAULT_SNAP_VELOCITY;
pub use sheet::DEFAULT_TOP_MARGIN;
pub use sheet::SheetConfig;
pub use sheet::SheetDesktopPresentation;
pub use sheet::SheetDetent;
pub use sheet::SheetEffect;
pub use sheet::SheetEvent;
pub use sheet::SheetLayout;
pub use sheet::SheetMetrics;
pub use sheet::SheetPhase;
pub use sheet::SheetPresentation;
pub use sheet::SheetState;
pub use sheet::sheet_grabber_key;
pub use sheet::sheet_key;
pub use sheet::sheet_layer_key;
pub use shortcut::ErasedShortcutRecorder;
pub use shortcut::ShortcutRecorder;
pub use shortcut::ShortcutRecorderState;
pub use shortcut::ShortcutRejection;
pub use shortcut::ShortcutStep;
pub use shortcut::shortcut_error_message;
pub use shortcut::shortcut_rejection_message;
pub use slider::RangeHandle;
pub use slider::RangeSlider;
pub use slider::RangeSliderChangeHandler;
pub use slider::RangeSliderSpec;
pub use slider::Slider;
pub use slider::SliderChangeHandler;
pub use slider::SliderChangeHandler64;
pub use slider::SliderChangePhase;
pub use slider::SliderChangePhaseHandler;
pub use slider::SliderSpec;
pub use sortable::AutoScrollConfig;
pub use sortable::AutoScrollStep;
pub use sortable::DEFAULT_EDGE_ZONE;
pub use sortable::DEFAULT_INTERVAL;
pub use sortable::DEFAULT_MAX_SPEED;
pub use sortable::DEFAULT_MIN_SPEED;
pub use sortable::MAX_AUTO_SCROLL_DT;
pub use sortable::SORTABLE_DRAG_SLOP;
pub use sortable::SortableAnnounceFn;
pub use sortable::SortableAnnouncement;
pub use sortable::SortableAxis;
pub use sortable::SortableDropOnto;
pub use sortable::SortableEffect;
pub use sortable::SortableEvent;
pub use sortable::SortableGroupBounds;
pub use sortable::SortableItemBounds;
pub use sortable::SortableKeyboardMode;
pub use sortable::SortableMove;
pub use sortable::SortableMultiMove;
pub use sortable::SortablePhase;
pub use sortable::SortableState;
pub use sortable::SortableTarget;
pub use sortable::announce_sortable;
pub use sortable::apply_multi_move;
pub use sortable::apply_single_move;
pub use sortable::aria_sortable_item;
pub use sortable::aria_sortable_list;
pub use sortable::compute_auto_scroll;
pub use sortable::compute_auto_scroll_axis;
pub use sortable::default_sortable_announcement;
pub use sortable::is_multi_move_noop;
pub use sortable::resolve_sortable_target;
pub use sortable::resolve_sortable_target_in_groups;
pub use sortable::step_keyboard_in_groups;
pub use split::SplitScope;
pub use split_drag::DragAnchor;
pub use split_drag::DragDirection;
pub use split_drag::SplitDragConfig;
pub use split_drag::SplitDragEffect;
pub use split_drag::SplitDragEffects;
pub use split_drag::SplitDragEvent;
pub use split_drag::SplitDragState;
pub use split_drag::SplitKeyAxis;
pub use split_drag::SplitKeyConfig;
pub use split_drag::SplitKeyOutcome;
pub use split_drag::clamp_ratio;
pub use split_drag::clamp_value;
pub use split_drag::is_primary_click;
pub use split_drag::ratio_bounds;
pub use split_drag::snap_value;
pub use split_drag::step as step_split_drag;
pub use split_drag::step_key as step_split_key;
pub use swipe_row::DEFAULT_ACTION_WIDTH;
pub use swipe_row::DEFAULT_FULL_SWIPE_FRACTION;
pub use swipe_row::DEFAULT_FULL_SWIPE_HYSTERESIS;
pub use swipe_row::DEFAULT_OVERSWIPE_LIMIT;
pub use swipe_row::DEFAULT_REVEAL_THRESHOLD;
pub use swipe_row::DEFAULT_SWIPE_VELOCITY;
pub use swipe_row::SwipeConfig;
pub use swipe_row::SwipeContextMenu;
pub use swipe_row::SwipeEffect;
pub use swipe_row::SwipeEvent;
pub use swipe_row::SwipePhase;
pub use swipe_row::SwipeRowBounds;
pub use swipe_row::SwipeSide;
pub use swipe_row::SwipeState;
pub use swipe_row::swipe_action_key;
pub use swipe_row::swipe_content_key;
pub use swipe_row::swipe_menu_key;
pub use tab_strip::aria_tab;
pub use tab_strip::aria_tab_list;
pub use tab_strip::next_active_after_close;
pub use tab_strip::TAB_DRAG_SLOP;
pub use tab_strip::TabClosePlacement;
pub use tab_strip::TabDragCommit;
pub use tab_strip::TabDragOptions;
pub use tab_strip::TabDragOutcome;
pub use tab_strip::TabDragPhase;
pub use tab_strip::TabDragState;
pub use tab_strip::TabDropOnto;
pub use tab_strip::TabDropOntoHandler;
pub use tab_strip::TabReorderHandler;
pub use tab_strip::TabStrip;
pub use tab_strip::TabStripItem;
pub use tab_strip::TabStripItemMeta;
pub use tab_strip::TabStripItemState;
pub use tab_strip::TabTearMove;
pub use tab_strip::TabTearMoveHandler;
pub use tab_strip::TabTearOut;
pub use tab_strip::TabTearOutHandler;
pub use tab_strip::TearOutSpec;
pub use tab_strip::aria_tab_close;
pub use tab_strip::next_active_after_close_id;
pub use tab_strip::resolve_drop_onto_slot;
pub use tab_strip::tab_partition_for_groups;
pub use tab_strip::tab_strip_drag_auto_scroll;
pub use table::CellCoord;
pub use table::CellSelection;
pub use table::ColumnResizeDrag;
pub use table::GridCellEdit;
pub use table::GridCommitKind;
pub use table::GridCommitOutcome;
pub use table::GridEditEffect;
pub use table::GridEditEvent;
pub use table::GridEditKeyAction;
pub use table::GridEditPhase;
pub use table::GridEditState;
pub use table::GridEditorKeyOutcome;
pub use table::GridMove;
pub use table::SortDir;
pub use table::TableRole;
pub use table::TableRowNesting;
pub use table::Table;
pub use table::TableCellSelectHandler;
pub use table::TableColumnSpec;
pub use table::TableHeaderRender;
pub use table::TableHeaderRenderState;
pub use table::TableRowIdFn;
pub use table::TableRowNestingFn;
pub use table::TableRowRender;
pub use table::TableRowRenderState;
pub use table::TableSortHandler;
pub use table::TableState;
pub use table::TableStateRef;
pub use table::TreeGridKeyAction;
pub use table::aria_cell_selected;
pub use table::aria_row_header;
pub use table::format_tsv;
pub use table::format_tsv_range;
pub use table::parse_tsv;
pub use table::plan_tsv_paste;
pub use table::plan_tsv_paste_in_range;
pub use table::step_cell_coord;
pub use table::step_grid_edit;
pub use table::table_cell_key;
pub use table::table_row_key;
pub use tabs::TabActivation;
pub use tabs::TabItem;
pub use tabs::TabState;
pub use tabs::Tabs;
pub use text_field::EditActs;
pub use text_field::FieldGroup;
pub use text_field::TextField;
pub use text_field::join_description;
pub use text_field::name_field;
pub use toast::Toast;
pub use toast::ToastEffect;
pub use toast::ToastEntry;
pub use toast::ToastEvent;
pub use toast::ToastPage;
pub use toast::ToastPlacement;
pub use toast::ToastRegion;
pub use toast::ToastStack;
pub use toast::ToastStackState;
pub use toast::ToastTimer;
pub use tooltip::DEFAULT_HOVER_CARD_CLOSE_DELAY;
pub use tooltip::DEFAULT_HOVER_CARD_OPEN_DELAY;
pub use tooltip::DEFAULT_TOOLTIP_OPEN_DELAY;
pub use tooltip::DEFAULT_TOOLTIP_SKIP_DELAY;
pub use tooltip::HoverCard;
pub use tooltip::Tooltip;
pub use tooltip::TooltipEffect;
pub use tooltip::TooltipEvent;
pub use tooltip::TooltipPhase;
pub use tooltip::TooltipState;
pub use tooltip::hover_card_key;
pub use tooltip::tooltip_key;
pub use tree::{TreeItemAria, TreeItemAriaExt, aria_tree_item_extra};
pub use tree::TreeKey;
pub use tree::TreeNavAction;
pub use tree::TreeNodeState;
pub use tree::TreeRow;
pub use tree::TreeState;
pub use tree::VisibleTreeRow;
pub use tree::DEFAULT_TREE_DROP_EDGE_FRACTION;
pub use tree::Tree;
pub use tree::TreeDropPosition;
pub use tree::TreeDropTarget;
pub use tree::TreeRowRender;
pub use tree::TreeRowRenderState;
pub use tree::TreeStateRef;
pub use tree::TreeToggleHandler;
pub use tree::can_drop_tree_node;
pub use tree::flatten_visible;
pub use tree::resolve_tree_drop;
pub use tree::resolve_tree_reparent;
pub use tree::tree_item_key;
pub use zoom_pan::CanvasBounds;
pub use zoom_pan::DEFAULT_NOTCH_ZOOM_STEP;
pub use zoom_pan::PanDragPolicy;
pub use zoom_pan::QuarterTurn;
pub use zoom_pan::WheelMode;
pub use zoom_pan::ZoomFitMode;
pub use zoom_pan::ZoomPan;
pub use zoom_pan::ZoomPanEffect;
pub use zoom_pan::ZoomPanEvent;
pub use zoom_pan::ZoomPanGeom;
pub use zoom_pan::ZoomPanGesture;
pub use zoom_pan::ZoomPanKeyAction;
pub use zoom_pan::ZoomPanView;
pub use zoom_pan::magnify_event_zoom_factor;

use std::rc::Rc;

use rune::{El, IntoPressHandler, StateAccess, Tx, TxHandler};

/// Type-erased notification callback taking `(state, value, tx)`.
pub type Notify<T> = Rc<dyn Fn(StateAccess<'_>, T, &mut Tx)>;
/// Type-erased callback taking a borrowed string slice `(state, value, tx)`.
pub type StrHandler = Rc<dyn Fn(StateAccess<'_>, &str, &mut Tx)>;
/// Type-erased group/list item callback taking `(state, index, id, tx)`.
pub type ItemHandler = Rc<dyn Fn(StateAccess<'_>, usize, &str, &mut Tx)>;
/// Type-erased mutable projection from [`StateAccess`] to `&mut T`.
pub type Lens<T> = Rc<dyn for<'a> Fn(StateAccess<'a>) -> &'a mut T>;
/// Type-erased optional mutable projection from [`StateAccess`] to `Option<&mut T>`.
pub type OptionalLens<T> = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut T>>;
/// Type-erased shortcut change/validation callback for [`ErasedShortcutRecorder`].
pub type ShortcutChangeHandler =
    Rc<dyn Fn(StateAccess<'_>, Option<&rune::Shortcut>, &mut Tx) -> Result<(), rune::ShortcutError>>;
/// Type-erased shortcut validation/registration callback returning [`ShortcutRejection`] for
/// [`ErasedShortcutRecorder`].
pub type ShortcutValidateHandler =
    Rc<dyn Fn(StateAccess<'_>, Option<&rune::Shortcut>, &mut Tx) -> Result<(), ShortcutRejection>>;

pub(crate) fn pin_lens<T, F: for<'a> Fn(StateAccess<'a>) -> &'a mut T + 'static>(f: F) -> F {
    f
}

pub(crate) fn pin_opt_lens<T, F: for<'a> Fn(StateAccess<'a>) -> Option<&'a mut T> + 'static>(
    f: F,
) -> F {
    f
}

/// Handlers collected by a builder and attached to its root once built (unless disabled).
#[derive(Default)]
pub struct Acts(Vec<TxHandler>);

impl Acts {
    /// Creates an empty handler collection.
    pub fn new() -> Self {
        Self(Vec::new())
    }
    /// Returns whether no handlers have been registered.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Queues a state-typed press handler.
    pub fn press<S: 'static>(&mut self, f: impl Fn(&mut S) + 'static) {
        self.0.push(f.into_tx_handler());
    }
    /// Queues a state-typed press handler receiving [`Tx`].
    pub fn press_tx<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.0.push(TxHandler::new(f));
    }
    /// Queues a state-independent press handler receiving [`Tx`].
    pub fn press_tx_any(&mut self, f: impl Fn(&mut Tx) + 'static) {
        self.0.push(TxHandler::any(f));
    }
    /// Queues a pre-erased [`TxHandler`] press handler (dropped when disabled).
    pub fn press_handler(&mut self, handler: TxHandler) {
        self.0.push(handler);
    }
    /// Attaches all queued handlers to `e` when `enabled` is true; drops them when disabled.
    pub fn apply(self, mut e: El, enabled: bool) -> El {
        if enabled {
            for handler in self.0 {
                e = e.on_press(handler);
            }
        }
        e
    }
}

/// `s` when it says something after trimming, else `None`: one rule for every accessible name a
/// builder takes, where a blank title means "unnamed".
pub fn nonblank(s: impl Into<String>) -> Option<String> {
    let s = s.into();
    (!s.trim().is_empty()).then_some(s)
}

/// An accelerator as a menu shows it, the same key on every layout; any other text as given.
pub fn format_shortcut(s: &str) -> String {
    let s = s.trim();
    if let Ok(sc) = s.parse::<rune::Shortcut>() {
        sc.menu_keycaps().join(if cfg!(target_os = "macos") { "" } else { "+" })
    } else {
        s.to_owned()
    }
}

/// Mounts overlays above `base`: `base` fills the window and each overlay follows it in paint
/// and hit order. Place dialog/popover/menu/select/tooltip contents and toast regions here.
pub fn root(base: El, overlays: impl IntoIterator<Item = El>) -> El {
    let within = base.hover_within_curves();
    let root = rune::el().key("kit-root").w_full().h_full().child(base.w_full().h_full()).children(overlays);
    match within {
        Some((enter, exit)) => root.hover_motion_within(enter, exit),
        None => root,
    }
}

#[cfg(test)]
mod erased_tests;

#[cfg(test)]
#[path = "headless_tests.rs"]
mod tests;
