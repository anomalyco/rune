//! COM [`PlatformNode`] implementing UI Automation element, fragment, fragment-root, and
//! control-pattern provider interfaces.

#![allow(non_upper_case_globals)]

use std::sync::{Arc, Weak, atomic::Ordering};

use windows::{
    Win32::{
        Foundation::*,
        System::{Com::*, Variant::*},
        UI::Accessibility::*,
    },
    core::*,
};

use crate::{
    A11yTree, Action, ActionData, ActionRequest, FilterResult, NodeId, NodeRef, Point, Role,
    TreeId, common_filter as filter,
    common_filter_with_root_exception as filter_with_root_exception,
};

use super::context::Context;
use super::table_scroll::{
    cell_column_headers, cell_row_headers, containing_grid, grid_item, providers_safe_array,
    table_headers,
};
use super::util::{
    QueuedEvent, StrWrapper, StringBuffer, element_not_available, element_not_enabled,
    invalid_operation, not_implemented, not_supported, safe_array_from_com_slice,
    safe_array_from_i32_slice, toolkit_description, window_title,
};
use super::wrapper::{NodeWrapper, enqueue_property_change, long_value_unchanged};

const RUNTIME_ID_SIZE: usize = 4;

fn runtime_id_from_node_id(tree_id: TreeId, id: NodeId) -> [i32; RUNTIME_ID_SIZE] {
    [
        UiaAppendRuntimeId as i32,
        tree_id.0.cast_signed(),
        ((id.0 >> 32) & 0xFFFF_FFFF) as i32,
        (id.0 & 0xFFFF_FFFF) as i32,
    ]
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IToggleProvider,
    IInvokeProvider,
    IValueProvider,
    IRangeValueProvider,
    IScrollProvider,
    IScrollItemProvider,
    ISelectionItemProvider,
    ISelectionProvider,
    ITextProvider,
    ITextProvider2,
    IExpandCollapseProvider,
    IWindowProvider,
    IGridItemProvider,
    IGridProvider,
    ITableItemProvider,
    ITableProvider
)]
pub(crate) struct PlatformNode {
    pub(crate) context: Weak<Context>,
    pub(crate) node_id: Option<NodeId>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PlatformNode>();
};

impl PlatformNode {
    pub(crate) fn new(context: &Arc<Context>, node_id: NodeId) -> ComObject<Self> {
        Self {
            context: Arc::downgrade(context),
            node_id: Some(node_id),
        }
        .into_object()
    }

    pub(crate) fn unspecified_root(context: &Arc<Context>) -> ComObject<Self> {
        Self {
            context: Arc::downgrade(context),
            node_id: None,
        }
        .into_object()
    }

    pub(crate) fn upgrade_context(&self) -> Result<Arc<Context>> {
        Context::upgrade(&self.context)
    }

    pub(crate) fn with_tree_and_context<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&A11yTree, &Arc<Context>) -> Result<T>,
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            f(&tree, &context)
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    pub(crate) fn node<'a>(&self, tree: &'a A11yTree) -> Result<NodeRef<'a>> {
        if let Some(id) = self.node_id {
            tree.node_by_id(id).ok_or_else(element_not_available)
        } else {
            Ok(tree.root())
        }
    }

    pub(crate) fn node_with_location<'a>(
        &self,
        tree: &'a A11yTree,
    ) -> Result<(NodeRef<'a>, NodeId, TreeId)> {
        let node = self.node(tree)?;
        let (local_id, tree_id) = tree
            .locate_node(node.id())
            .ok_or_else(element_not_available)?;
        Ok((node, local_id, tree_id))
    }

    pub(crate) fn resolve_with_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &Arc<Context>) -> Result<T>,
    {
        self.with_tree_and_context(|tree, context| {
            let node = self.node(tree)?;
            f(node, context)
        })
    }

    fn resolve_with_tree_and_context<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &A11yTree, &Arc<Context>) -> Result<T>,
    {
        self.with_tree_and_context(|tree, context| {
            let node = self.node(tree)?;
            f(node, tree, context)
        })
    }

    fn resolve<F, T>(&self, f: F) -> Result<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> Result<T>,
    {
        self.resolve_with_context(|node, _| f(node))
    }

    fn do_complex_action<F>(&self, f: F) -> Result<()>
    where
        for<'a> F: FnOnce(NodeRef<'a>, NodeId, TreeId) -> Result<Option<ActionRequest>>,
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            if context.is_placeholder.load(Ordering::SeqCst) {
                return Err(element_not_enabled());
            }
            let tree = context.read_tree();
            let (node, target_node, target_tree) = self.node_with_location(&tree)?;
            if let Some(request) = f(node, target_node, target_tree)? {
                drop(tree);
                context.do_action(request);
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    fn do_action<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce() -> (Action, Option<ActionData>),
    {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let (action, data) = f();
            Ok(Some(ActionRequest {
                action,
                target_tree,
                target_node,
                data,
            }))
        })
    }

    fn click(&self) -> Result<()> {
        self.do_action(|| (Action::Click, None))
    }

    fn set_expanded(&self, expanded: bool) -> Result<()> {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let Some(current) = node.data().is_expanded() else {
                return Err(invalid_operation());
            };
            if current == expanded {
                return Err(invalid_operation());
            }
            Ok(Some(ActionRequest {
                action: if expanded {
                    Action::Expand
                } else {
                    Action::Collapse
                },
                target_tree,
                target_node,
                data: None,
            }))
        })
    }

    fn set_selected(&self, selected: bool) -> Result<()> {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let mut buffer = StringBuffer::acquire();
            let wrapper = NodeWrapper {
                node: &node,
                string_buffer: &mut buffer,
            };
            if selected == wrapper.is_selected() {
                return Ok(None);
            }
            Ok(Some(ActionRequest {
                action: Action::Click,
                target_tree,
                target_node,
                data: None,
            }))
        })
    }

    fn is_root(&self, tree: &A11yTree) -> bool {
        self.node_id.is_some_and(|id| id == tree.root_id())
    }
}

#[allow(non_snake_case)]
impl IRawElementProviderSimple_Impl for PlatformNode_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, pattern_id: UIA_PATTERN_ID) -> Result<IUnknown> {
        self.pattern_provider(pattern_id)
    }

    fn GetPropertyValue(&self, property_id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        self.resolve_with_tree_and_context(|node, tree, context| {
            if !node.is_root() {
                context.mark_tree_traversed();
            }
            let mut buffer = StringBuffer::acquire();
            let mut wrapper = NodeWrapper {
                node: &node,
                string_buffer: &mut buffer,
            };
            let mut result = wrapper.get_property_value(property_id);
            if result.is_empty() {
                if node.is_root() {
                    match property_id {
                        UIA_NamePropertyId => {
                            result = window_title(context.hwnd, &mut buffer).into();
                        }
                        UIA_NativeWindowHandlePropertyId => {
                            result = (context.hwnd.0.0.addr() as i32).into();
                        }
                        _ => (),
                    }
                }
                match property_id {
                    UIA_FrameworkIdPropertyId => {
                        let toolkit = tree.tree_info().toolkit_name.as_deref().unwrap_or("");
                        result = StrWrapper::new(toolkit, &mut buffer).into();
                    }
                    UIA_ProviderDescriptionPropertyId => {
                        result = toolkit_description(tree, &mut buffer).into();
                    }
                    UIA_ControllerForPropertyId => {
                        let mut controlled = Vec::new();
                        for target in node
                            .controls()
                            .filter(|controlled| filter(controlled) == FilterResult::Include)
                        {
                            let provider: IRawElementProviderSimple = context
                                .get_or_create_platform_node(target.id())?
                                .into_interface();
                            if let Ok(unk) = provider.cast::<IUnknown>() {
                                controlled.push(unk);
                            }
                        }
                        result = controlled.into();
                    }
                    _ => (),
                }
            }
            Ok(result.into())
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        self.with_tree_and_context(|tree, context| {
            if self.is_root(tree) {
                // SAFETY: returns UIA's default HWND host provider for this live window.
                unsafe { UiaHostProviderFromHwnd(context.hwnd.0) }
            } else {
                Err(Error::empty())
            }
        })
    }
}

#[allow(non_snake_case)]
impl IRawElementProviderFragment_Impl for PlatformNode_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        self.resolve_with_context(|node, context| {
            if matches!(
                direction,
                NavigateDirection_FirstChild
                    | NavigateDirection_LastChild
                    | NavigateDirection_NextSibling
                    | NavigateDirection_PreviousSibling
            ) {
                context.mark_tree_traversed();
            }
            let result = match direction {
                NavigateDirection_Parent => node.filtered_parent(&filter_with_root_exception),
                NavigateDirection_NextSibling => node.following_filtered_siblings(&filter).next(),
                NavigateDirection_PreviousSibling => {
                    node.preceding_filtered_siblings(&filter).next()
                }
                NavigateDirection_FirstChild => node.filtered_children(&filter).next(),
                NavigateDirection_LastChild => node.filtered_children(&filter).next_back(),
                _ => None,
            };
            match result {
                Some(result) => Ok(context
                    .get_or_create_platform_node(result.id())?
                    .into_interface()),
                None => Err(Error::empty()),
            }
        })
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let Some(node_id) = self.node_id else {
            return Err(not_implemented());
        };
        let tree_id = self.with_tree_and_context(|tree, _| Ok(tree.tree_id()))?;
        let runtime_id = runtime_id_from_node_id(tree_id, node_id);
        safe_array_from_i32_slice(&runtime_id)
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        self.resolve_with_context(|node, context| {
            if !node.is_root() {
                context.mark_tree_traversed();
            }
            let rect = node.bounding_box().map_or(UiaRect::default(), |rect| {
                let client_top_left = context.client_top_left();
                UiaRect {
                    left: rect.x0 + client_top_left.x,
                    top: rect.y0 + client_top_left.y,
                    width: rect.width(),
                    height: rect.height(),
                }
            });
            Ok(rect)
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        self.do_action(|| (Action::Focus, None))
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        self.with_tree_and_context(|tree, context| {
            if self.is_root(tree) {
                Ok(self.to_interface())
            } else {
                let root_id = tree.root_id();
                Ok(context
                    .get_or_create_platform_node(root_id)?
                    .into_interface())
            }
        })
    }
}

#[allow(non_snake_case)]
impl IRawElementProviderFragmentRoot_Impl for PlatformNode_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            let client_top_left = context.client_top_left();
            let point = Point::new(x - client_top_left.x, y - client_top_left.y);
            let point = node.transform().inverse() * point;
            node.node_at_point(point, &filter).map_or_else(
                || Err(Error::empty()),
                |node| {
                    Ok(context
                        .get_or_create_platform_node(node.id())?
                        .into_interface())
                },
            )
        })
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.with_tree_and_context(|tree, context| {
            if let Some(node) = tree.focus() {
                let id = node.id();
                let self_id = self.node_id.unwrap_or_else(|| tree.root_id());
                if id != self_id {
                    return Ok(context.get_or_create_platform_node(id)?.into_interface());
                }
            }
            Err(Error::empty())
        })
    }
}

macro_rules! patterns {
    ($(($pattern_id:ident, $provider_interface:ident, $provider_interface_impl:ident, $is_supported:ident, (
        $(($property_id:ident, $com_getter:ident, $getter:ident, $com_type:ident)),*
    ), (
        $($extra_trait_method:item),*
    ))),+) => {
        impl PlatformNode_Impl {
            fn pattern_provider(&self, pattern_id: UIA_PATTERN_ID) -> Result<IUnknown> {
                self.resolve_with_context(|node, context| {
                    if !node.is_root() {
                        context.mark_tree_traversed();
                    }
                    let mut buffer = StringBuffer::acquire();
                    let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
                    match pattern_id {
                        $($pattern_id if wrapper.$is_supported() => {
                            let intermediate: $provider_interface = self.to_interface();
                            return intermediate.cast();
                        })*
                        _ => (),
                    }
                    Err(Error::empty())
                })
            }
        }
        impl NodeWrapper<'_> {
            pub(crate) fn enqueue_pattern_property_changes(
                &mut self,
                queue: &mut Vec<QueuedEvent>,
                element: &IRawElementProviderSimple,
                old: &mut NodeWrapper<'_>,
            ) {
                $(if self.$is_supported() && old.$is_supported() {
                    $(
                    if !(stringify!($getter) == "value" && long_value_unchanged(self.node, old.node)) {
                        let old_value = old.$getter();
                        let new_value = self.$getter();
                        if old_value != new_value {
                            enqueue_property_change(
                                queue,
                                element,
                                $property_id,
                                old_value.into(),
                                new_value.into(),
                            );
                        }
                    })*
                })*
            }
        }
        $(#[allow(non_snake_case)]
        impl $provider_interface_impl for PlatformNode_Impl {
            $(fn $com_getter(&self) -> Result<$com_type> {
                self.resolve_with_context(|node, context| {
                    if !node.is_root() || matches!($pattern_id, UIA_ScrollPatternId) {
                        context.mark_tree_traversed();
                    }
                    let mut buffer = StringBuffer::acquire();
                    #[allow(unused_mut)]
                    let mut wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
                    Ok(wrapper.$getter().into())
                })
            })*
            $($extra_trait_method)*
        })*
    };
}

patterns! {
    (UIA_TableItemPatternId, ITableItemProvider, ITableItemProvider_Impl, is_table_item_pattern_supported, (), (
        fn GetRowHeaderItems(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                providers_safe_array(context, cell_row_headers(&node).into_iter().map(|n| n.id()))
            })
        },
        fn GetColumnHeaderItems(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                providers_safe_array(context, cell_column_headers(&node).into_iter().map(|n| n.id()))
            })
        }
    )),
    (UIA_TablePatternId, ITableProvider, ITableProvider_Impl, is_table_pattern_supported, (
        (UIA_TableRowOrColumnMajorPropertyId, RowOrColumnMajor, table_row_or_column_major, RowOrColumnMajor)
    ), (
        fn GetRowHeaders(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                providers_safe_array(context, table_headers(&node, Role::RowHeader).into_iter().map(|n| n.id()))
            })
        },
        fn GetColumnHeaders(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                providers_safe_array(context, table_headers(&node, Role::ColumnHeader).into_iter().map(|n| n.id()))
            })
        }
    )),
    (UIA_GridItemPatternId, IGridItemProvider, IGridItemProvider_Impl, is_grid_item_pattern_supported, (
        (UIA_GridItemRowPropertyId, Row, grid_row, i32),
        (UIA_GridItemColumnPropertyId, Column, grid_column, i32),
        (UIA_GridItemRowSpanPropertyId, RowSpan, grid_row_span, i32),
        (UIA_GridItemColumnSpanPropertyId, ColumnSpan, grid_column_span, i32)
    ), (
        fn ContainingGrid(&self) -> Result<IRawElementProviderSimple> {
            self.resolve_with_context(|node, context| match containing_grid(&node) {
                Some(grid) => Ok(context.get_or_create_platform_node(grid.id())?.into_interface()),
                None => Err(E_FAIL.into()),
            })
        }
    )),
    (UIA_GridPatternId, IGridProvider, IGridProvider_Impl, is_grid_pattern_supported, (
        (UIA_GridRowCountPropertyId, RowCount, grid_row_count, i32),
        (UIA_GridColumnCountPropertyId, ColumnCount, grid_column_count, i32)
    ), (
        fn GetItem(&self, row: i32, column: i32) -> Result<IRawElementProviderSimple> {
            self.resolve_with_context(|node, context| {
                let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) else {
                    return Err(E_INVALIDARG.into());
                };
                match grid_item(&node, row, column) {
                    Some(cell) => Ok(context.get_or_create_platform_node(cell.id())?.into_interface()),
                    None => Err(E_INVALIDARG.into()),
                }
            })
        }
    )),
    (UIA_TogglePatternId, IToggleProvider, IToggleProvider_Impl, is_toggle_pattern_supported, (
        (UIA_ToggleToggleStatePropertyId, ToggleState, toggle_state, ToggleState)
    ), (
        fn Toggle(&self) -> Result<()> { self.click() }
    )),
    (UIA_InvokePatternId, IInvokeProvider, IInvokeProvider_Impl, is_invoke_pattern_supported, (), (
        fn Invoke(&self) -> Result<()> { self.click() }
    )),
    (UIA_ValuePatternId, IValueProvider, IValueProvider_Impl, is_value_pattern_supported, (
        (UIA_ValueValuePropertyId, Value, value, BSTR),
        (UIA_ValueIsReadOnlyPropertyId, IsReadOnly, is_read_only, BOOL)
    ), (
        fn SetValue(&self, value: &PCWSTR) -> Result<()> {
            self.do_action(|| {
                // SAFETY: COM passes a valid null-terminated UTF-16 \`PCWSTR\` to \`SetValue\`.
                let value = unsafe { value.to_string() }.unwrap();
                (Action::SetValue, Some(ActionData::Value(value.into())))
            })
        }
    )),
    (UIA_RangeValuePatternId, IRangeValueProvider, IRangeValueProvider_Impl, is_range_value_pattern_supported, (
        (UIA_RangeValueValuePropertyId, Value, numeric_value, f64),
        (UIA_RangeValueIsReadOnlyPropertyId, IsReadOnly, is_read_only, BOOL),
        (UIA_RangeValueMinimumPropertyId, Minimum, min_numeric_value, f64),
        (UIA_RangeValueMaximumPropertyId, Maximum, max_numeric_value, f64),
        (UIA_RangeValueSmallChangePropertyId, SmallChange, numeric_value_step, f64),
        (UIA_RangeValueLargeChangePropertyId, LargeChange, numeric_value_jump, f64)
    ), (
        fn SetValue(&self, value: f64) -> Result<()> {
            self.do_action(|| (Action::SetValue, Some(ActionData::NumericValue(value))))
        }
    )),
    (UIA_ScrollPatternId, IScrollProvider, IScrollProvider_Impl, is_scroll_pattern_supported, (
        (UIA_ScrollHorizontalScrollPercentPropertyId, HorizontalScrollPercent, horizontal_scroll_percent, f64),
        (UIA_ScrollVerticalScrollPercentPropertyId, VerticalScrollPercent, vertical_scroll_percent, f64),
        (UIA_ScrollHorizontalViewSizePropertyId, HorizontalViewSize, horizontal_view_size, f64),
        (UIA_ScrollVerticalViewSizePropertyId, VerticalViewSize, vertical_view_size, f64),
        (UIA_ScrollHorizontallyScrollablePropertyId, HorizontallyScrollable, is_horizontally_scrollable, BOOL),
        (UIA_ScrollVerticallyScrollablePropertyId, VerticallyScrollable, is_vertically_scrollable, BOOL)
    ), (
        fn Scroll(&self, horizontal_amount: ScrollAmount, vertical_amount: ScrollAmount) -> Result<()> {
            self.scroll(horizontal_amount, vertical_amount)
        },
        fn SetScrollPercent(&self, horizontal_percent: f64, vertical_percent: f64) -> Result<()> {
            self.set_scroll_percent(horizontal_percent, vertical_percent)
        }
    )),
    (UIA_ScrollItemPatternId, IScrollItemProvider, IScrollItemProvider_Impl, is_scroll_item_pattern_supported, (), (
        fn ScrollIntoView(&self) -> Result<()> {
            self.do_complex_action(|_node, target_node, target_tree| {
                Ok(Some(ActionRequest {
                    action: Action::ScrollIntoView,
                    target_tree,
                    target_node,
                    data: None,
                }))
            })
        }
    )),
    (UIA_SelectionItemPatternId, ISelectionItemProvider, ISelectionItemProvider_Impl, is_selection_item_pattern_supported, (), (
        fn IsSelected(&self) -> Result<BOOL> {
            self.resolve(|node| {
                let mut buffer = StringBuffer::acquire();
                let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
                Ok(wrapper.is_selected().into())
            })
        },
        fn Select(&self) -> Result<()> { self.set_selected(true) },
        fn AddToSelection(&self) -> Result<()> { self.set_selected(true) },
        fn RemoveFromSelection(&self) -> Result<()> { self.set_selected(false) },
        fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
            self.resolve_with_context(|node, context| match node.selection_container(&filter) {
                Some(container) => Ok(context.get_or_create_platform_node(container.id())?.into_interface()),
                None => Err(E_FAIL.into()),
            })
        }
    )),
    (UIA_SelectionPatternId, ISelectionProvider, ISelectionProvider_Impl, is_selection_pattern_supported, (
        (UIA_SelectionCanSelectMultiplePropertyId, CanSelectMultiple, is_multiselectable, BOOL),
        (UIA_SelectionIsSelectionRequiredPropertyId, IsSelectionRequired, is_required, BOOL)
    ), (
        fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
            self.resolve_with_context(|node, context| {
                let mut selection = Vec::new();
                for item in node.items(&filter).filter(|i| i.is_selected() == Some(true)) {
                    let provider: IRawElementProviderSimple =
                        context.get_or_create_platform_node(item.id())?.into_interface();
                    if let Ok(unk) = provider.cast::<IUnknown>() {
                        selection.push(unk);
                    }
                }
                safe_array_from_com_slice(&selection)
            })
        }
    )),
    (UIA_TextPatternId, ITextProvider, ITextProvider_Impl, is_text_pattern_supported, (), (
        fn GetSelection(&self) -> Result<*mut SAFEARRAY> { self.text_get_selection() },
        fn GetVisibleRanges(&self) -> Result<*mut SAFEARRAY> { Ok(std::ptr::null_mut()) },
        fn RangeFromChild(&self, _child: Ref<IRawElementProviderSimple>) -> Result<ITextRangeProvider> {
            Err(not_implemented())
        },
        fn RangeFromPoint(&self, point: &UiaPoint) -> Result<ITextRangeProvider> {
            self.text_range_from_point(point)
        },
        fn DocumentRange(&self) -> Result<ITextRangeProvider> { self.text_document_range() },
        fn SupportedTextSelection(&self) -> Result<SupportedTextSelection> {
            self.text_supported_selection()
        }
    )),
    (UIA_TextPattern2Id, ITextProvider2, ITextProvider2_Impl, is_text_pattern_supported, (), (
        fn RangeFromAnnotation(&self, _annotation: Ref<IRawElementProviderSimple>) -> Result<ITextRangeProvider> {
            Err(not_supported())
        },
        fn GetCaretRange(&self, is_active: *mut BOOL) -> Result<ITextRangeProvider> {
            self.text_get_caret_range(is_active)
        }
    )),
    (UIA_ExpandCollapsePatternId, IExpandCollapseProvider, IExpandCollapseProvider_Impl, is_expand_collapse_pattern_supported, (
        (UIA_ExpandCollapseExpandCollapseStatePropertyId, ExpandCollapseState, expand_collapse_state, ExpandCollapseState)
    ), (
        fn Expand(&self) -> Result<()> { self.set_expanded(true) },
        fn Collapse(&self) -> Result<()> { self.set_expanded(false) }
    )),
    (UIA_WindowPatternId, IWindowProvider, IWindowProvider_Impl, is_window_pattern_supported, (
        (UIA_WindowIsModalPropertyId, IsModal, is_modal, BOOL)
    ), (
        fn SetVisualState(&self, _: WindowVisualState) -> Result<()> { Err(invalid_operation()) },
        fn Close(&self) -> Result<()> { Err(not_supported()) },
        fn WaitForInputIdle(&self, _: i32) -> Result<BOOL> { Err(not_supported()) },
        fn CanMaximize(&self) -> Result<BOOL> { Err(not_supported()) },
        fn CanMinimize(&self) -> Result<BOOL> { Err(not_supported()) },
        fn WindowVisualState(&self) -> Result<WindowVisualState> { Err(not_supported()) },
        fn WindowInteractionState(&self) -> Result<WindowInteractionState> {
            Ok(WindowInteractionState_ReadyForUserInteraction)
        },
        fn IsTopmost(&self) -> Result<BOOL> { Err(not_supported()) }
    ))
}