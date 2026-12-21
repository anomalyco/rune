//! COM [`PlatformNodeCom`] implementing UI Automation element, fragment, fragment-root, and
//! control-pattern provider interfaces over 19 contiguous vtable slots (20 UIA interfaces,
//! with `ITextProvider2` serving both `ITextProvider` and `ITextProvider2` from slot 11).

#![allow(non_upper_case_globals)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Weak};

use rune_core::com::{
    ComInterface, ComPtr, ComResult, ComServer, Guid, HResult, IUnknown, base_from_slot,
    ffi_guard_or,
};
use rune_win32::Win32::{
    System::{Com::SAFEARRAY, Variant::VARIANT},
    UI::Accessibility::*,
};

use crate::{
    A11yTree, Action, ActionData, ActionRequest, FilterResult, NodeId, NodeRef, Point, TreeId,
    common_filter as filter, common_filter_with_root_exception as filter_with_root_exception,
};

use super::com::*;
use super::context::Context;
use super::patterns;
use super::util::{
    StrWrapper, StringBuffer, Variant, element_not_available, element_not_enabled, invalid_operation,
    chrome_document_framework_enabled, framework_id_for, not_implemented,
    safe_array_from_i32_slice, toolkit_description, window_title,
};
use super::wrapper::NodeWrapper;

struct Once<F, T>(Option<F>, Option<T>);
trait TreeContextCb { fn call(&mut self, tree: &A11yTree, context: &Arc<Context>) -> ComResult<()>; }
impl<F: FnOnce(&A11yTree, &Arc<Context>) -> ComResult<T>, T> TreeContextCb for Once<F, T> {
    fn call(&mut self, tree: &A11yTree, context: &Arc<Context>) -> ComResult<()> { self.1 = Some(self.0.take().unwrap()(tree, context)?); Ok(()) }
}
trait ActionCb { fn call(&mut self, node: NodeRef<'_>, target_node: NodeId, target_tree: TreeId) -> ComResult<Option<ActionRequest>>; }
impl<F: for<'a> FnOnce(NodeRef<'a>, NodeId, TreeId) -> ComResult<Option<ActionRequest>>> ActionCb for Option<F> {
    fn call(&mut self, node: NodeRef<'_>, target_node: NodeId, target_tree: TreeId) -> ComResult<Option<ActionRequest>> { self.take().unwrap()(node, target_node, target_tree) }
}

pub(crate) const RUNTIME_ID_SIZE: usize = 4;

pub(crate) fn runtime_id_from_node_id(tree_id: TreeId, id: NodeId) -> [i32; RUNTIME_ID_SIZE] {
    [
        UiaAppendRuntimeId as i32,
        tree_id.0.cast_signed(),
        ((id.0 >> 32) & 0xFFFF_FFFF) as i32,
        (id.0 & 0xFFFF_FFFF) as i32,
    ]
}

pub(crate) struct PlatformNode {
    pub(crate) context: Weak<Context>,
    pub(crate) node_id: Option<NodeId>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PlatformNode>();
};

/// Multi-interface COM server for a UI Automation node (19 contiguous vtable pointers serving
/// all 20 UIA interfaces; slot 0 is canonical `IUnknown` and `IRawElementProviderSimple`).
#[repr(C)]
pub(crate) struct PlatformNodeCom {
    pub(crate) vtbl_simple: *const IRawElementProviderSimpleVtbl, // SLOT 0 (canonical IUnknown)
    pub(crate) vtbl_fragment: *const IRawElementProviderFragmentVtbl, // SLOT 1
    pub(crate) vtbl_fragment_root: *const IRawElementProviderFragmentRootVtbl, // SLOT 2
    pub(crate) vtbl_toggle: *const IToggleProviderVtbl,           // SLOT 3
    pub(crate) vtbl_invoke: *const IInvokeProviderVtbl,           // SLOT 4
    pub(crate) vtbl_value: *const IValueProviderVtbl,             // SLOT 5
    pub(crate) vtbl_range_value: *const IRangeValueProviderVtbl,  // SLOT 6
    pub(crate) vtbl_scroll: *const IScrollProviderVtbl,           // SLOT 7
    pub(crate) vtbl_scroll_item: *const IScrollItemProviderVtbl,  // SLOT 8
    pub(crate) vtbl_selection_item: *const ISelectionItemProviderVtbl, // SLOT 9
    pub(crate) vtbl_selection: *const ISelectionProviderVtbl,     // SLOT 10
    pub(crate) vtbl_text2: *const ITextProvider2Vtbl,             // SLOT 11 (ITextProvider & 2)
    pub(crate) vtbl_expand_collapse: *const IExpandCollapseProviderVtbl, // SLOT 12
    pub(crate) vtbl_window: *const IWindowProviderVtbl,           // SLOT 13
    pub(crate) vtbl_grid_item: *const IGridItemProviderVtbl,      // SLOT 14
    pub(crate) vtbl_grid: *const IGridProviderVtbl,               // SLOT 15
    pub(crate) vtbl_table_item: *const ITableItemProviderVtbl,    // SLOT 16
    pub(crate) vtbl_table: *const ITableProviderVtbl,             // SLOT 17
    pub(crate) vtbl_text_child: *const ITextChildProviderVtbl,    // SLOT 18
    pub(crate) refs: AtomicU32,
    pub(crate) ftm: AtomicPtr<c_void>,
    pub(crate) inner: PlatformNode,
}

const _: () = assert!(offset_of!(PlatformNodeCom, vtbl_text_child) == 18 * size_of::<usize>());

// SAFETY: `PlatformNodeCom` is `#[repr(C)]` with 19 contiguous vtable pointer fields at offsets
// `0..19 * size_of::<usize>()`, allocated via `Box::into_raw` with initial refcount 1.
unsafe impl ComServer for PlatformNodeCom {
    #[inline]
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        // SAFETY: Caller guarantees `this` points to a live `PlatformNodeCom`; projecting each
        // sub-vtable pointer via `&raw mut` requires no intermediate reference.
        let ptr: *mut c_void = unsafe {
            match *iid {
                IRawElementProviderSimple::IID | IID_IAGILE_OBJECT => {
                    (&raw mut (*this).vtbl_simple).cast()
                }
                IRawElementProviderFragment::IID => (&raw mut (*this).vtbl_fragment).cast(),
                IRawElementProviderFragmentRoot::IID => (&raw mut (*this).vtbl_fragment_root).cast(),
                IToggleProvider::IID => (&raw mut (*this).vtbl_toggle).cast(),
                IInvokeProvider::IID => (&raw mut (*this).vtbl_invoke).cast(),
                IValueProvider::IID => (&raw mut (*this).vtbl_value).cast(),
                IRangeValueProvider::IID => (&raw mut (*this).vtbl_range_value).cast(),
                IScrollProvider::IID => (&raw mut (*this).vtbl_scroll).cast(),
                IScrollItemProvider::IID => (&raw mut (*this).vtbl_scroll_item).cast(),
                ISelectionItemProvider::IID => (&raw mut (*this).vtbl_selection_item).cast(),
                ISelectionProvider::IID => (&raw mut (*this).vtbl_selection).cast(),
                ITextProvider::IID | ITextProvider2::IID => (&raw mut (*this).vtbl_text2).cast(),
                IExpandCollapseProvider::IID => (&raw mut (*this).vtbl_expand_collapse).cast(),
                IWindowProvider::IID => (&raw mut (*this).vtbl_window).cast(),
                IGridItemProvider::IID => (&raw mut (*this).vtbl_grid_item).cast(),
                IGridProvider::IID => (&raw mut (*this).vtbl_grid).cast(),
                ITableItemProvider::IID => (&raw mut (*this).vtbl_table_item).cast(),
                ITableProvider::IID => (&raw mut (*this).vtbl_table).cast(),
                ITextChildProvider::IID => (&raw mut (*this).vtbl_text_child).cast(),
                _ => return None,
            }
        };
        Some(ptr)
    }
}

// SAFETY: `PlatformNode` is `Send + Sync`, `refs` is atomic, and `ftm` is initialized to null and
// released in `Drop` via `drop_ftm`.
unsafe impl AgileComServer for PlatformNodeCom {
    #[inline]
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl Drop for PlatformNodeCom {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

/// Owning thread-safe handle to a heap-allocated [`PlatformNodeCom`] COM object.
#[repr(transparent)]
pub(crate) struct PlatformNodeHandle {
    ptr: NonNull<PlatformNodeCom>,
}

// SAFETY: `PlatformNode` is `Send + Sync` and `PlatformNodeCom` uses atomic COM refcounting.
unsafe impl Send for PlatformNodeHandle {}
// SAFETY: Shared references only perform atomic refcount operations or read-only COM dispatch.
unsafe impl Sync for PlatformNodeHandle {}

impl PlatformNodeHandle {
    fn create(inner: PlatformNode) -> Self {
        let raw = Box::into_raw(Box::new(PlatformNodeCom {
            vtbl_simple: &VTBL_SIMPLE,
            vtbl_fragment: &VTBL_FRAGMENT,
            vtbl_fragment_root: &VTBL_FRAGMENT_ROOT,
            vtbl_toggle: &patterns::VTBL_TOGGLE,
            vtbl_invoke: &patterns::VTBL_INVOKE,
            vtbl_value: &patterns::VTBL_VALUE,
            vtbl_range_value: &patterns::VTBL_RANGE_VALUE,
            vtbl_scroll: &patterns::VTBL_SCROLL,
            vtbl_scroll_item: &patterns::VTBL_SCROLL_ITEM,
            vtbl_selection_item: &patterns::VTBL_SELECTION_ITEM,
            vtbl_selection: &patterns::VTBL_SELECTION,
            vtbl_text2: &patterns::VTBL_TEXT2,
            vtbl_expand_collapse: &patterns::VTBL_EXPAND_COLLAPSE,
            vtbl_window: &patterns::VTBL_WINDOW,
            vtbl_grid_item: &patterns::VTBL_GRID_ITEM,
            vtbl_grid: &patterns::VTBL_GRID,
            vtbl_table_item: &patterns::VTBL_TABLE_ITEM,
            vtbl_table: &patterns::VTBL_TABLE,
            vtbl_text_child: &super::document::VTBL_TEXT_CHILD,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(ptr::null_mut()),
            inner,
        }));
        // SAFETY: `Box::into_raw` never returns null.
        Self { ptr: unsafe { NonNull::new_unchecked(raw) } }
    }

    #[inline]
    pub(crate) fn com_ref_count(&self) -> u32 {
        // SAFETY: `self.ptr` owns a live `PlatformNodeCom`.
        unsafe { self.ptr.as_ref().refs.load(Ordering::Acquire) }
    }

    #[inline]
    pub(crate) fn is_reference_count_one(&self) -> bool {
        self.com_ref_count() == 1
    }

    #[inline]
    pub(crate) fn into_simple(self) -> ComPtr<IRawElementProviderSimple> {
        let raw = self.ptr.as_ptr().cast::<c_void>();
        core::mem::forget(self);
        // SAFETY: Slot 0 is `*const IRawElementProviderSimpleVtbl`; ownership transfers here.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    #[inline]
    pub(crate) fn into_unknown(self) -> ComPtr<IUnknown> {
        let raw = self.ptr.as_ptr().cast::<c_void>();
        core::mem::forget(self);
        // SAFETY: Slot 0 starts with `IUnknownVtbl`; ownership transfers here.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    #[inline]
    pub(crate) fn into_fragment(self) -> ComPtr<IRawElementProviderFragment> {
        let base = self.ptr.as_ptr();
        core::mem::forget(self);
        // SAFETY: Slot 1 is `*const IRawElementProviderFragmentVtbl`; ownership transfers here.
        unsafe { ComPtr::from_raw((&raw mut (*base).vtbl_fragment).cast()).unwrap_unchecked() }
    }

    #[inline]
    pub(crate) fn into_fragment_root(self) -> ComPtr<IRawElementProviderFragmentRoot> {
        let base = self.ptr.as_ptr();
        core::mem::forget(self);
        // SAFETY: Slot 2 is `*const IRawElementProviderFragmentRootVtbl`; ownership transfers here.
        unsafe {
            ComPtr::from_raw((&raw mut (*base).vtbl_fragment_root).cast()).unwrap_unchecked()
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn to_simple(&self) -> ComPtr<IRawElementProviderSimple> {
        self.clone().into_simple()
    }
}

impl Clone for PlatformNodeHandle {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` is live; slot 0 `AddRef` performs checked atomic increment.
        unsafe { (VTBL_SIMPLE.base.AddRef)(self.ptr.as_ptr().cast()) };
        Self { ptr: self.ptr }
    }
}

impl Drop for PlatformNodeHandle {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self.ptr` owns one reference count released via slot 0 `Release`.
        unsafe { (VTBL_SIMPLE.base.Release)(self.ptr.as_ptr().cast()) };
    }
}

impl PlatformNode {
    #[allow(clippy::new_ret_no_self)]
    pub(crate) fn new(context: &Arc<Context>, node_id: NodeId) -> PlatformNodeHandle {
        PlatformNodeHandle::create(Self {
            context: Arc::downgrade(context),
            node_id: Some(node_id),
        })
    }

    pub(crate) fn unspecified_root(context: &Arc<Context>) -> PlatformNodeHandle {
        PlatformNodeHandle::create(Self {
            context: Arc::downgrade(context),
            node_id: None,
        })
    }

    pub(crate) fn upgrade_context(&self) -> ComResult<Arc<Context>> {
        Context::upgrade(&self.context)
    }

    #[inline]
    pub(crate) fn with_tree_and_context<F, T>(&self, f: F) -> ComResult<T>
    where
        F: FnOnce(&A11yTree, &Arc<Context>) -> ComResult<T>,
    { let mut state = Once(Some(f), None); self.with_tree_and_context_dyn(&mut state)?; Ok(state.1.unwrap()) }
    #[inline(never)]
    fn with_tree_and_context_dyn(&self, cb: &mut dyn TreeContextCb) -> ComResult<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            let tree = context.read_tree();
            cb.call(&tree, &context)
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    pub(crate) fn node<'a>(&self, tree: &'a A11yTree) -> ComResult<NodeRef<'a>> {
        if let Some(id) = self.node_id {
            tree.node_by_id(id).ok_or_else(element_not_available)
        } else {
            Ok(tree.root())
        }
    }

    pub(crate) fn node_with_location<'a>(
        &self,
        tree: &'a A11yTree,
    ) -> ComResult<(NodeRef<'a>, NodeId, TreeId)> {
        let node = self.node(tree)?;
        let (local_id, tree_id) = tree
            .locate_node(node.id())
            .ok_or_else(element_not_available)?;
        Ok((node, local_id, tree_id))
    }

    #[inline]
    pub(crate) fn resolve_with_context<F, T>(&self, f: F) -> ComResult<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &Arc<Context>) -> ComResult<T>,
    { self.with_tree_and_context(|tree, context| f(self.node(tree)?, context)) }

    #[inline]
    pub(crate) fn resolve_with_tree_and_context<F, T>(&self, f: F) -> ComResult<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>, &A11yTree, &Arc<Context>) -> ComResult<T>,
    { self.with_tree_and_context(|tree, context| f(self.node(tree)?, tree, context)) }

    #[inline]
    pub(crate) fn resolve<F, T>(&self, f: F) -> ComResult<T>
    where
        for<'a> F: FnOnce(NodeRef<'a>) -> ComResult<T>,
    { self.resolve_with_context(|node, _| f(node)) }

    #[inline]
    pub(crate) fn do_complex_action<F>(&self, f: F) -> ComResult<()>
    where
        for<'a> F: FnOnce(NodeRef<'a>, NodeId, TreeId) -> ComResult<Option<ActionRequest>>,
    { self.do_complex_action_dyn(&mut Some(f)) }
    #[inline(never)]
    fn do_complex_action_dyn(&self, cb: &mut dyn ActionCb) -> ComResult<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let context = self.upgrade_context()?;
            if context.is_placeholder.load(Ordering::SeqCst) { return Err(element_not_enabled()); }
            let tree = context.read_tree();
            let (node, target_node, target_tree) = self.node_with_location(&tree)?;
            if let Some(request) = cb.call(node, target_node, target_tree)? { context.submit_action(tree, request); }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(element_not_available()))
    }

    #[inline]
    pub(crate) fn do_action<F>(&self, f: F) -> ComResult<()>
    where
        F: FnOnce() -> (Action, Option<ActionData>),
    {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() { return Err(element_not_enabled()); }
            let (action, data) = f();
            Ok(Some(ActionRequest { action, target_tree, target_node, data }))
        })
    }

    pub(crate) fn click(&self) -> ComResult<()> {
        self.do_action(|| (Action::Click, None))
    }

    pub(crate) fn set_expanded(&self, expanded: bool) -> ComResult<()> {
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
                action: if expanded { Action::Expand } else { Action::Collapse },
                target_tree,
                target_node,
                data: None,
            }))
        })
    }

    pub(crate) fn set_selected(&self, selected: bool) -> ComResult<()> {
        self.do_complex_action(|node, target_node, target_tree| {
            if node.is_disabled() {
                return Err(element_not_enabled());
            }
            let mut buffer = StringBuffer::acquire();
            let wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
            if selected == wrapper.is_selected() {
                return Ok(None);
            }
            Ok(Some(ActionRequest { action: Action::Click, target_tree, target_node, data: None }))
        })
    }

    pub(super) fn bounding_rectangle(&self) -> ComResult<UiaRect> {
        self.resolve_with_context(|node, context| {
            if !node.is_root() {
                context.mark_tree_traversed();
            }
            let Some(rect) = node.bounding_box() else {
                return Ok(UiaRect::default());
            };
            let origin = context.client_top_left()?;
            let (left, top) = (rect.x0 + origin.x, rect.y0 + origin.y);
            let (width, height) = (rect.width(), rect.height());
            if left.is_finite()
                && top.is_finite()
                && width.is_finite()
                && height.is_finite()
                && width >= 0.0
                && height >= 0.0
            {
                Ok(UiaRect { left, top, width, height })
            } else {
                Ok(UiaRect::default())
            }
        })
    }

    pub(super) fn element_provider_from_point(
        &self,
        x: f64,
        y: f64,
    ) -> ComResult<Option<ComPtr<IRawElementProviderFragment>>> {
        self.resolve_with_context(|node, context| {
            context.mark_tree_traversed();
            if !x.is_finite() || !y.is_finite() {
                return Ok(None);
            }
            let origin = context.client_top_left()?;
            let pt = node.transform().inverse() * Point::new(x - origin.x, y - origin.y);
            if !pt.x.is_finite() || !pt.y.is_finite() {
                return Ok(None);
            }
            match node.node_at_point(pt, &filter) {
                Some(hit) => Ok(Some(context.get_or_create_platform_node(hit.id())?.into_fragment())),
                None => Ok(None),
            }
        })
    }

    fn is_root(&self, tree: &A11yTree) -> bool {
        self.node_id.is_none_or(|id| id == tree.root_id())
    }
}

/// Checks `ret_val` non-null (zeroing it with `init`) and `this` non-null, then runs `f` inside
/// `ffi_guard_or(element_not_available(), ...)`.
///
/// # Safety
/// If `ret_val` is non-null, it must be properly aligned and valid for writes of `T` for the
/// duration of this call.
#[inline]
pub(crate) unsafe fn com_out_ptr<T: Copy>(
    this: *mut c_void,
    ret_val: *mut T,
    init: T,
    f: impl FnOnce() -> ComResult<T>,
) -> HResult {
    if ret_val.is_null() {
        return HResult::E_POINTER;
    }
    // SAFETY: Caller guarantees non-null `ret_val` is aligned and writable for `T`.
    unsafe { ret_val.write(init) };
    if this.is_null() {
        return HResult::E_POINTER;
    }
    ffi_guard_or(element_not_available(), || {
        let val = f()?;
        // SAFETY: Caller guarantees non-null `ret_val` is aligned and writable for `T`.
        unsafe { ret_val.write(val) };
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Slot 0: IRawElementProviderSimple
// ---------------------------------------------------------------------------

pub(super) static VTBL_SIMPLE: IRawElementProviderSimpleVtbl = IRawElementProviderSimpleVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 0>(),
    ProviderOptions: simple_provider_options,
    GetPatternProvider: simple_get_pattern_provider,
    GetPropertyValue: simple_get_property_value,
    HostRawElementProvider: simple_host_raw_element_provider,
};

unsafe extern "system" fn simple_provider_options(
    this: *mut c_void,
    ret_val: *mut ProviderOptions,
) -> HResult {
    // SAFETY: `com_out_ptr` validates `this` (live slot 0) and `ret_val` before calling the closure;
    // both `PlatformNodeCom` and `PlatformRangeCom` are `Send + Sync` (FTM-agile). Omit
    // `ProviderOptions_UseComThreading` so UIA dispatches server calls on its own RPC/MTA thread
    // instead of marshaling `WM_GETOBJECT` providers onto the UI STA thread and failing
    // `RangeFromChild` with `E_FAIL` when mixed with MTA `UiaRaiseAutomationEvent` elements.
    unsafe {
        com_out_ptr(this, ret_val, 0, || {
            (*base_from_slot::<PlatformNodeCom, 0>(this)).inner.upgrade_context().ok();
            Ok(ProviderOptions_ServerSideProvider)
        })
    }
}

unsafe extern "system" fn simple_get_pattern_provider(
    this: *mut c_void,
    pattern_id: UIA_PATTERN_ID,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 0 of a live `PlatformNodeCom`.
        let base = unsafe { base_from_slot::<PlatformNodeCom, 0>(this) };
        // SAFETY: `base` is valid for the duration of this COM call.
        if unsafe { (*base).inner.pattern_supported(pattern_id)? } {
            // SAFETY: Increment refcount via canonical slot 0 `AddRef` and return canonical `IUnknown`.
            unsafe { (VTBL_SIMPLE.base.AddRef)(base.cast()) };
            return Ok(base.cast());
        }
        Ok(ptr::null_mut())
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn simple_get_property_value(
    this: *mut c_void,
    property_id: UIA_PROPERTY_ID,
    ret_val: *mut VARIANT,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 0 of a live `PlatformNodeCom`.
        let node = unsafe { &(*base_from_slot::<PlatformNodeCom, 0>(this)).inner };
        let (variant, title_hwnd) = node.resolve_with_tree_and_context(|node, tree, context| {
            if !node.is_root() {
                context.mark_tree_traversed();
            }
            let mut buffer = StringBuffer::acquire();
            let mut wrapper = NodeWrapper { node: &node, string_buffer: &mut buffer };
            let mut result = wrapper.get_property_value(property_id);
            if result.is_empty() {
                if node.is_root() {
                    match property_id {
                        UIA_NamePropertyId => return Ok((result, Some(context.hwnd))),
                        UIA_NativeWindowHandlePropertyId => {
                            result = (context.hwnd.0.addr() as i32).into();
                        }
                        _ => (),
                    }
                }
                match property_id {
                    UIA_FrameworkIdPropertyId => {
                        let toolkit = tree.tree_info().toolkit_name.unwrap_or("");
                        let fw =
                            framework_id_for(&node, toolkit, chrome_document_framework_enabled());
                        result = StrWrapper::new(fw, &mut buffer).into();
                    }
                    UIA_ProviderDescriptionPropertyId => {
                        result = toolkit_description(tree, &mut buffer).into();
                    }
                    UIA_LabeledByPropertyId => {
                        if let Some(target_id) = super::wrapper::labeled_by_id(&node) {
                            result = context
                                .get_or_create_platform_node(target_id)?
                                .into_unknown()
                                .into();
                        }
                    }
                    UIA_ControllerForPropertyId => {
                        let mut controlled = Vec::new();
                        for target in node
                            .controls()
                            .filter(|controlled| filter(controlled) == FilterResult::Include)
                        {
                            controlled.push(
                                context.get_or_create_platform_node(target.id())?.into_unknown(),
                            );
                        }
                        result = controlled.into();
                    }
                    _ => (),
                }
            }
            Ok((result, None))
        })?;
        // Tree read lock is dropped before `window_title` invokes `DefWindowProcW`.
        if let Some(hwnd) = title_hwnd {
            let mut buffer = StringBuffer::acquire();
            return Ok(Variant::from(window_title(hwnd, &mut buffer)).into_raw());
        }
        Ok(variant.into_raw())
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, VARIANT::default(), body) }
}

unsafe extern "system" fn simple_host_raw_element_provider(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 0 of a live `PlatformNodeCom`.
        let node = unsafe { &(*base_from_slot::<PlatformNodeCom, 0>(this)).inner };
        let Some(hwnd) =
            node.with_tree_and_context(|tree, context| Ok(node.is_root(tree).then_some(context.hwnd.0)))?
        else {
            return Ok(ptr::null_mut());
        };
        let mut out = ptr::null_mut();
        // SAFETY: returns UIA's default HWND host provider outside the `SharedA11yTree` read lock.
        HResult(unsafe { UiaHostProviderFromHwnd(hwnd, &mut out) }).ok()?;
        Ok(out)
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

// ---------------------------------------------------------------------------
// Slot 1: IRawElementProviderFragment
// ---------------------------------------------------------------------------

static VTBL_FRAGMENT: IRawElementProviderFragmentVtbl = IRawElementProviderFragmentVtbl {
    base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 1>(),
    Navigate: fragment_navigate,
    GetRuntimeId: fragment_get_runtime_id,
    BoundingRectangle: fragment_bounding_rectangle,
    GetEmbeddedFragmentRoots: fragment_get_embedded_fragment_roots,
    SetFocus: fragment_set_focus,
    FragmentRoot: fragment_root,
};

unsafe extern "system" fn fragment_navigate(
    this: *mut c_void,
    direction: NavigateDirection,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 1 of a live `PlatformNodeCom`.
        let node = unsafe { &(*base_from_slot::<PlatformNodeCom, 1>(this)).inner };
        node.resolve_with_context(|node, context| {
            if matches!(
                direction,
                NavigateDirection_FirstChild
                    | NavigateDirection_LastChild
                    | NavigateDirection_NextSibling
                    | NavigateDirection_PreviousSibling
            ) {
                context.mark_tree_traversed();
            }
            let target = match direction {
                NavigateDirection_Parent => node.filtered_parent(&filter_with_root_exception),
                NavigateDirection_NextSibling => node.following_filtered_siblings(&filter).next(),
                NavigateDirection_PreviousSibling => {
                    node.preceding_filtered_siblings(&filter).next()
                }
                NavigateDirection_FirstChild => node.filtered_children(&filter).next(),
                NavigateDirection_LastChild => node.filtered_children(&filter).next_back(),
                _ => None,
            };
            match target {
                Some(t) => Ok(context.get_or_create_platform_node(t.id())?.into_fragment().into_raw()),
                None => Ok(ptr::null_mut()),
            }
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn fragment_get_runtime_id(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 1 of a live `PlatformNodeCom`.
        let node = unsafe { &(*base_from_slot::<PlatformNodeCom, 1>(this)).inner };
        let Some(node_id) = node.node_id else {
            return Err(not_implemented());
        };
        let tree_id = node.with_tree_and_context(|tree, _| Ok(tree.tree_id()))?;
        safe_array_from_i32_slice(&runtime_id_from_node_id(tree_id, node_id))
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn fragment_bounding_rectangle(
    this: *mut c_void,
    ret_val: *mut UiaRect,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 1 of a live `PlatformNodeCom`.
        let node = unsafe { &(*base_from_slot::<PlatformNodeCom, 1>(this)).inner };
        node.bounding_rectangle()
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, UiaRect::default(), body) }
}

unsafe extern "system" fn fragment_get_embedded_fragment_roots(
    this: *mut c_void,
    ret_val: *mut *mut SAFEARRAY,
) -> HResult {
    // SAFETY: `com_out_ptr` validates `this` (live slot 1) and `ret_val` before calling the closure.
    unsafe {
        com_out_ptr(this, ret_val, ptr::null_mut(), || {
            (*base_from_slot::<PlatformNodeCom, 1>(this)).inner.upgrade_context().ok();
            Ok(ptr::null_mut())
        })
    }
}

unsafe extern "system" fn fragment_set_focus(this: *mut c_void) -> HResult {
    if this.is_null() {
        return HResult::E_POINTER;
    }
    ffi_guard_or(element_not_available(), || {
        // SAFETY: `this` is non-null slot 1 of a live `PlatformNodeCom`.
        unsafe { &(*base_from_slot::<PlatformNodeCom, 1>(this)).inner }.set_focus()
    })
}

unsafe extern "system" fn fragment_root(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 1 of a live `PlatformNodeCom`.
        let base = unsafe { base_from_slot::<PlatformNodeCom, 1>(this) };
        // SAFETY: `base` is valid for the duration of this COM call.
        let node = unsafe { &(*base).inner };
        node.with_tree_and_context(|tree, context| {
            if node.is_root(tree) {
                // SAFETY: Increment refcount via slot 0 `AddRef` and return slot 2 (`FragmentRoot`).
                unsafe {
                    (VTBL_SIMPLE.base.AddRef)(base.cast());
                    Ok((&raw mut (*base).vtbl_fragment_root).cast())
                }
            } else {
                let root_id = tree.root_id();
                Ok(context
                    .get_or_create_platform_node(root_id)?
                    .into_fragment_root()
                    .into_raw())
            }
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

// ---------------------------------------------------------------------------
// Slot 2: IRawElementProviderFragmentRoot
// ---------------------------------------------------------------------------

static VTBL_FRAGMENT_ROOT: IRawElementProviderFragmentRootVtbl =
    IRawElementProviderFragmentRootVtbl {
        base: agile_iunknown_vtbl_for_slot::<PlatformNodeCom, 2>(),
        ElementProviderFromPoint: froot_element_provider_from_point,
        GetFocus: froot_get_focus,
    };

unsafe extern "system" fn froot_element_provider_from_point(
    this: *mut c_void,
    x: f64,
    y: f64,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 2 of a live `PlatformNodeCom`.
        let node = unsafe { &(*base_from_slot::<PlatformNodeCom, 2>(this)).inner };
        Ok(node.element_provider_from_point(x, y)?.map_or(ptr::null_mut(), ComPtr::into_raw))
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}

unsafe extern "system" fn froot_get_focus(
    this: *mut c_void,
    ret_val: *mut *mut c_void,
) -> HResult {
    let body = || {
        // SAFETY: `this` is non-null slot 2 of a live `PlatformNodeCom`.
        let node = unsafe { &(*base_from_slot::<PlatformNodeCom, 2>(this)).inner };
        node.with_tree_and_context(|tree, context| {
            if let Some(focused) = tree.focus() {
                let id = focused.id();
                let self_id = node.node_id.unwrap_or_else(|| tree.root_id());
                if id != self_id {
                    return Ok(context.get_or_create_platform_node(id)?.into_fragment().into_raw());
                }
            }
            Ok(ptr::null_mut())
        })
    };
    // SAFETY: COM caller provides a valid aligned writable out-pointer when non-null.
    unsafe { com_out_ptr(this, ret_val, ptr::null_mut(), body) }
}