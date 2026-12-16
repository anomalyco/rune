//! First-party `#[repr(C)]` COM interface definitions and vtable layouts for the 20 Windows UI
//! Automation server and pattern interfaces implemented by `rune-a11y`.
//!
//! Built directly on `rune_core::com` and `windows-sys` with compile-time vtable slot-count locks.

#![allow(non_snake_case)]

use core::ffi::c_void;
use core::mem::size_of;

use rune_core::com::{ComInterface, Guid, HResult, IUnknownVtbl};
use windows_sys::Win32::System::Com::SAFEARRAY;
use windows_sys::Win32::System::Variant::VARIANT;
use windows_sys::Win32::UI::Accessibility::{
    ExpandCollapseState, NavigateDirection, ProviderOptions, RowOrColumnMajor, ScrollAmount,
    SupportedTextSelection, TextPatternRangeEndpoint, TextUnit, ToggleState, UIA_PATTERN_ID,
    UIA_PROPERTY_ID, UIA_TEXTATTRIBUTE_ID, UiaPoint, UiaRect, WindowInteractionState,
    WindowVisualState,
};
use windows_sys::core::{BOOL, BSTR, PCWSTR};

use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use rune_core::com::{ComServer, base_from_slot, ffi_guard, iunknown_vtbl_for_slot};
use windows_sys::Win32::System::Com::CoCreateFreeThreadedMarshaler;

/// `IAgileObject` zero-method marker IID signaling STA/MTA free-threaded agility.
pub(crate) const IID_IAGILE_OBJECT: Guid =
    Guid::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
/// `IMarshal` IID delegated to the lazily aggregated free-threaded marshaler.
pub(crate) const IID_IMARSHAL: Guid = Guid::from_u128(0x00000003_0000_0000_c000_000000000046);

/// Extension of [`ComServer`] for COM objects that aggregate Windows' free-threaded marshaler
/// (matching `windows::core::implement` STA-to-MTA agility).
///
/// # Safety
/// - `Self` must satisfy [`ComServer`] and be safe to invoke concurrently from any apartment.
/// - `ftm_slot` must point to an `AtomicPtr<c_void>` initialized to null and released in `Drop`
///   via [`drop_ftm`].
pub(crate) unsafe trait AgileComServer: ComServer {
    fn ftm_slot(&self) -> &AtomicPtr<c_void>;
}

/// Releases a lazily aggregated free-threaded marshaler during `Drop` after refcount reached 0.
///
/// Stabilizes `refs` to a non-dropping sentinel before invoking the FTM's non-delegating `Release`
/// so a re-entrant `AddRef`/`Release` on the controlling outer `IUnknown` cannot observe
/// `prev == 1` and double-free the enclosing COM object.
pub(crate) fn drop_ftm(ftm: &mut AtomicPtr<c_void>, refs: &AtomicU32) {
    let raw = *ftm.get_mut();
    if !raw.is_null() {
        *ftm.get_mut() = ptr::null_mut();
        refs.store(1 << 30, Ordering::Relaxed);
        // SAFETY: `raw` is the owned non-delegating `IUnknown` returned by
        // `CoCreateFreeThreadedMarshaler` for this object.
        unsafe {
            let unk = &*(*raw.cast::<*const IUnknownVtbl>());
            (unk.Release)(raw);
        }
    }
}

/// # Safety
/// `outer` must be the canonical slot-0 controlling `IUnknown` of a live COM object owning `slot`;
/// `riid` and `ppv` must be valid non-null pointers.
unsafe fn query_ftm(
    outer: *mut c_void,
    slot: &AtomicPtr<c_void>,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HResult {
    let mut ftm = slot.load(Ordering::Acquire);
    if ftm.is_null() {
        let mut created = ptr::null_mut();
        // SAFETY: `outer` is the live canonical slot-0 controlling `IUnknown`.
        let hr = HResult(unsafe { CoCreateFreeThreadedMarshaler(outer, &mut created) });
        if hr.is_err() {
            return hr;
        }
        if created.is_null() {
            return HResult::E_OUTOFMEMORY;
        }
        match slot.compare_exchange(ptr::null_mut(), created, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => ftm = created,
            Err(existing) => {
                // SAFETY: `created` is a duplicate non-delegating FTM `IUnknown` owned uniquely
                // by this call after losing the initialization race.
                unsafe {
                    let unk = &*(*created.cast::<*const IUnknownVtbl>());
                    (unk.Release)(created);
                }
                ftm = existing;
            }
        }
    }
    // SAFETY: `ftm` is the aggregated FTM's non-delegating `IUnknown` cached for `outer`'s
    // lifetime; its `QueryInterface(IID_IMarshal)` delegates `AddRef` directly to `outer` once.
    unsafe {
        let unk = &*(*ftm.cast::<*const IUnknownVtbl>());
        (unk.QueryInterface)(ftm, riid, ppv)
    }
}

/// Builds an [`IUnknownVtbl`] for vtable slot `SLOT` of an [`AgileComServer`], delegating
/// `IID_IMarshal` directly to the lazily aggregated free-threaded marshaler (without double
/// `AddRef`ing the outer object) and forwarding all other IIDs to [`iunknown_vtbl_for_slot`].
pub(crate) const fn agile_iunknown_vtbl_for_slot<T: AgileComServer, const SLOT: usize>()
-> IUnknownVtbl {
    let base_vtbl = iunknown_vtbl_for_slot::<T, SLOT>();

    unsafe extern "system" fn qi<T: AgileComServer, const SLOT: usize>(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult {
        if ppv.is_null() {
            return HResult::E_POINTER;
        }
        if !this.is_null() && !riid.is_null() {
            // SAFETY: `riid` was checked non-null and points to the caller's `Guid`.
            if unsafe { *riid } == IID_IMARSHAL {
                // SAFETY: `ppv` was checked non-null; zero before delegating to the FTM.
                unsafe { ppv.write(ptr::null_mut()) };
                return ffi_guard(|| {
                    // SAFETY: `this` is a non-null slot-`SLOT` pointer inside a live `T`.
                    let base = unsafe { base_from_slot::<T, SLOT>(this) };
                    // SAFETY: `base` is valid for the duration of this `QueryInterface` call.
                    let slot = unsafe { (*base).ftm_slot() };
                    // SAFETY: `base` is canonical slot 0; `riid` and `ppv` were checked non-null.
                    let hr = unsafe { query_ftm(base.cast(), slot, riid, ppv) };
                    hr.ok()
                });
            }
        }
        // SAFETY: Delegates `IUnknown`, `IAgileObject`, all provider IIDs, and null checks to
        // `rune_core::com::iunknown_vtbl_for_slot`.
        unsafe { (iunknown_vtbl_for_slot::<T, SLOT>().QueryInterface)(this, riid, ppv) }
    }

    IUnknownVtbl {
        QueryInterface: qi::<T, SLOT>,
        AddRef: base_vtbl.AddRef,
        Release: base_vtbl.Release,
    }
}

macro_rules! uia_interface {
    ($name:ident, $vtbl:ident, $iid:expr, $slots:expr, { $($field:ident : $ty:ty),* $(,)? }) => {
        pub(crate) struct $name;

        #[repr(C)]
        pub(crate) struct $vtbl {
            pub(crate) base: IUnknownVtbl,
            $(pub(crate) $field: $ty,)*
        }

        const _: () = assert!(size_of::<$vtbl>() == $slots * size_of::<usize>());

        // SAFETY: `$vtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and exact Windows UIA
        // vtable slot order for `$iid`.
        unsafe impl ComInterface for $name {
            type Vtbl = $vtbl;
            const IID: Guid = Guid::from_u128($iid);
        }
    };
}

// 1. IRawElementProviderSimple (7 slots)
uia_interface!(
    IRawElementProviderSimple,
    IRawElementProviderSimpleVtbl,
    0xd6dd68d1_86fd_4332_8666_9abedea2d24c,
    7,
    {
        ProviderOptions: unsafe extern "system" fn(*mut c_void, *mut ProviderOptions) -> HResult,
        GetPatternProvider: unsafe extern "system" fn(
            *mut c_void,
            UIA_PATTERN_ID,
            *mut *mut c_void,
        ) -> HResult,
        GetPropertyValue: unsafe extern "system" fn(
            *mut c_void,
            UIA_PROPERTY_ID,
            *mut VARIANT,
        ) -> HResult,
        HostRawElementProvider: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    }
);

// 2. IRawElementProviderFragment (9 slots)
uia_interface!(
    IRawElementProviderFragment,
    IRawElementProviderFragmentVtbl,
    0xf7063da8_8359_439c_9297_bbc5299a7d87,
    9,
    {
        Navigate: unsafe extern "system" fn(
            *mut c_void,
            NavigateDirection,
            *mut *mut c_void,
        ) -> HResult,
        GetRuntimeId: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        BoundingRectangle: unsafe extern "system" fn(*mut c_void, *mut UiaRect) -> HResult,
        GetEmbeddedFragmentRoots:
            unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        SetFocus: unsafe extern "system" fn(*mut c_void) -> HResult,
        FragmentRoot: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    }
);

// 3. IRawElementProviderFragmentRoot (5 slots)
uia_interface!(
    IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRootVtbl,
    0x620ce2a5_ab8f_40a9_86cb_de3c75599b58,
    5,
    {
        ElementProviderFromPoint:
            unsafe extern "system" fn(*mut c_void, f64, f64, *mut *mut c_void) -> HResult,
        GetFocus: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    }
);

// 4. IToggleProvider (5 slots)
uia_interface!(
    IToggleProvider,
    IToggleProviderVtbl,
    0x56d00bd0_c4f4_433c_a836_1a52a57e0892,
    5,
    {
        Toggle: unsafe extern "system" fn(*mut c_void) -> HResult,
        ToggleState: unsafe extern "system" fn(*mut c_void, *mut ToggleState) -> HResult,
    }
);

// 5. IInvokeProvider (4 slots)
uia_interface!(
    IInvokeProvider,
    IInvokeProviderVtbl,
    0x54fcb24b_e18e_47a2_b4d3_eccbe77599a2,
    4,
    {
        Invoke: unsafe extern "system" fn(*mut c_void) -> HResult,
    }
);

// 6. IValueProvider (6 slots)
uia_interface!(
    IValueProvider,
    IValueProviderVtbl,
    0xc7935180_6fb3_4201_b174_7df73adbf64a,
    6,
    {
        SetValue: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
        Value: unsafe extern "system" fn(*mut c_void, *mut BSTR) -> HResult,
        IsReadOnly: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
    }
);

// 7. IRangeValueProvider (10 slots)
uia_interface!(
    IRangeValueProvider,
    IRangeValueProviderVtbl,
    0x36dc7aef_33e6_4691_afe1_2be7274b3d33,
    10,
    {
        SetValue: unsafe extern "system" fn(*mut c_void, f64) -> HResult,
        Value: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        IsReadOnly: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
        Maximum: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        Minimum: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        LargeChange: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        SmallChange: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
    }
);

// 8. IScrollProvider (11 slots)
uia_interface!(
    IScrollProvider,
    IScrollProviderVtbl,
    0xb38b8077_1fc3_42a5_8cae_d40c2215055a,
    11,
    {
        Scroll: unsafe extern "system" fn(*mut c_void, ScrollAmount, ScrollAmount) -> HResult,
        SetScrollPercent: unsafe extern "system" fn(*mut c_void, f64, f64) -> HResult,
        HorizontalScrollPercent: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        VerticalScrollPercent: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        HorizontalViewSize: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        VerticalViewSize: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
        HorizontallyScrollable: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
        VerticallyScrollable: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
    }
);

// 9. IScrollItemProvider (4 slots)
uia_interface!(
    IScrollItemProvider,
    IScrollItemProviderVtbl,
    0x2360c714_4bf1_4b26_ba65_9b21316127eb,
    4,
    {
        ScrollIntoView: unsafe extern "system" fn(*mut c_void) -> HResult,
    }
);

// 10. ISelectionItemProvider (8 slots)
uia_interface!(
    ISelectionItemProvider,
    ISelectionItemProviderVtbl,
    0x2acad808_b2d4_452d_a407_91ff1ad167b2,
    8,
    {
        Select: unsafe extern "system" fn(*mut c_void) -> HResult,
        AddToSelection: unsafe extern "system" fn(*mut c_void) -> HResult,
        RemoveFromSelection: unsafe extern "system" fn(*mut c_void) -> HResult,
        IsSelected: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
        SelectionContainer: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    }
);

// 11. ISelectionProvider (6 slots)
uia_interface!(
    ISelectionProvider,
    ISelectionProviderVtbl,
    0xfb8b03af_3bdf_48d4_bd36_1a65793be168,
    6,
    {
        GetSelection: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        CanSelectMultiple: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
        IsSelectionRequired: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
    }
);

// 12. ITextProvider (9 slots)
uia_interface!(
    ITextProvider,
    ITextProviderVtbl,
    0x3589c92c_63f3_4367_99bb_ada653b77cf2,
    9,
    {
        GetSelection: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        GetVisibleRanges: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        RangeFromChild: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *mut *mut c_void,
        ) -> HResult,
        RangeFromPoint:
            unsafe extern "system" fn(*mut c_void, UiaPoint, *mut *mut c_void) -> HResult,
        DocumentRange: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
        SupportedTextSelection:
            unsafe extern "system" fn(*mut c_void, *mut SupportedTextSelection) -> HResult,
    }
);

// 13. ITextProvider2 (11 slots — inherits ITextProvider, so one slot serves both IIDs)
pub(crate) struct ITextProvider2;

#[repr(C)]
pub(crate) struct ITextProvider2Vtbl {
    pub(crate) base: ITextProviderVtbl,
    pub(crate) RangeFromAnnotation:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
    pub(crate) GetCaretRange:
        unsafe extern "system" fn(*mut c_void, *mut BOOL, *mut *mut c_void) -> HResult,
}

const _: () = assert!(size_of::<ITextProvider2Vtbl>() == 11 * size_of::<usize>());

// SAFETY: `ITextProvider2Vtbl` embeds `ITextProviderVtbl` (and therefore `IUnknownVtbl`) at offset
// 0 and matches the exact 11-slot Windows UIA `ITextProvider2` ABI.
unsafe impl ComInterface for ITextProvider2 {
    type Vtbl = ITextProvider2Vtbl;
    const IID: Guid = Guid::from_u128(0x0dc5e6ed_3e16_4bf1_8f9a_a979878bc195);
}

// 14. ITextRangeProvider (21 slots)
uia_interface!(
    ITextRangeProvider,
    ITextRangeProviderVtbl,
    0x5347ad7b_c355_46f8_aff5_909033582f63,
    21,
    {
        Clone: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
        Compare: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut BOOL) -> HResult,
        CompareEndpoints: unsafe extern "system" fn(
            *mut c_void,
            TextPatternRangeEndpoint,
            *mut c_void,
            TextPatternRangeEndpoint,
            *mut i32,
        ) -> HResult,
        ExpandToEnclosingUnit: unsafe extern "system" fn(*mut c_void, TextUnit) -> HResult,
        FindAttribute: unsafe extern "system" fn(
            *mut c_void,
            UIA_TEXTATTRIBUTE_ID,
            VARIANT,
            BOOL,
            *mut *mut c_void,
        ) -> HResult,
        FindText: unsafe extern "system" fn(
            *mut c_void,
            BSTR,
            BOOL,
            BOOL,
            *mut *mut c_void,
        ) -> HResult,
        GetAttributeValue: unsafe extern "system" fn(
            *mut c_void,
            UIA_TEXTATTRIBUTE_ID,
            *mut VARIANT,
        ) -> HResult,
        GetBoundingRectangles:
            unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        GetEnclosingElement: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
        GetText: unsafe extern "system" fn(*mut c_void, i32, *mut BSTR) -> HResult,
        Move: unsafe extern "system" fn(*mut c_void, TextUnit, i32, *mut i32) -> HResult,
        MoveEndpointByUnit: unsafe extern "system" fn(
            *mut c_void,
            TextPatternRangeEndpoint,
            TextUnit,
            i32,
            *mut i32,
        ) -> HResult,
        MoveEndpointByRange: unsafe extern "system" fn(
            *mut c_void,
            TextPatternRangeEndpoint,
            *mut c_void,
            TextPatternRangeEndpoint,
        ) -> HResult,
        Select: unsafe extern "system" fn(*mut c_void) -> HResult,
        AddToSelection: unsafe extern "system" fn(*mut c_void) -> HResult,
        RemoveFromSelection: unsafe extern "system" fn(*mut c_void) -> HResult,
        ScrollIntoView: unsafe extern "system" fn(*mut c_void, BOOL) -> HResult,
        GetChildren: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
    }
);

// 15. IExpandCollapseProvider (6 slots)
uia_interface!(
    IExpandCollapseProvider,
    IExpandCollapseProviderVtbl,
    0xd847d3a5_cab0_4a98_8c32_ecb45c59ad24,
    6,
    {
        Expand: unsafe extern "system" fn(*mut c_void) -> HResult,
        Collapse: unsafe extern "system" fn(*mut c_void) -> HResult,
        ExpandCollapseState:
            unsafe extern "system" fn(*mut c_void, *mut ExpandCollapseState) -> HResult,
    }
);

// 16. IWindowProvider (12 slots)
uia_interface!(
    IWindowProvider,
    IWindowProviderVtbl,
    0x987df77b_db06_4d77_8f8a_86a9c3bb90b9,
    12,
    {
        SetVisualState: unsafe extern "system" fn(*mut c_void, WindowVisualState) -> HResult,
        Close: unsafe extern "system" fn(*mut c_void) -> HResult,
        WaitForInputIdle: unsafe extern "system" fn(*mut c_void, i32, *mut BOOL) -> HResult,
        CanMaximize: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
        CanMinimize: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
        IsModal: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
        WindowVisualState:
            unsafe extern "system" fn(*mut c_void, *mut WindowVisualState) -> HResult,
        WindowInteractionState:
            unsafe extern "system" fn(*mut c_void, *mut WindowInteractionState) -> HResult,
        IsTopmost: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
    }
);

// 17. IGridItemProvider (8 slots)
uia_interface!(
    IGridItemProvider,
    IGridItemProviderVtbl,
    0xd02541f1_fb81_4d64_ae32_f520f8a6dbd1,
    8,
    {
        Row: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
        Column: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
        RowSpan: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
        ColumnSpan: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
        ContainingGrid: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    }
);

// 18. IGridProvider (6 slots)
uia_interface!(
    IGridProvider,
    IGridProviderVtbl,
    0xb17d6187_0907_464b_a168_0ef17a1572b1,
    6,
    {
        GetItem: unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> HResult,
        RowCount: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
        ColumnCount: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
    }
);

// 19. ITableItemProvider (5 slots)
uia_interface!(
    ITableItemProvider,
    ITableItemProviderVtbl,
    0xb9734fa6_771f_4d78_9c90_2517999349cd,
    5,
    {
        GetRowHeaderItems: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        GetColumnHeaderItems:
            unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
    }
);

// 20. ITableProvider (6 slots)
uia_interface!(
    ITableProvider,
    ITableProviderVtbl,
    0x9c860395_97b3_490a_b52a_858cc22af166,
    6,
    {
        GetRowHeaders: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        GetColumnHeaders: unsafe extern "system" fn(*mut c_void, *mut *mut SAFEARRAY) -> HResult,
        RowOrColumnMajor: unsafe extern "system" fn(*mut c_void, *mut RowOrColumnMajor) -> HResult,
    }
);

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
pub(crate) mod test_client {
    use super::*;
    use core::ptr;
    use rune_core::com::{BStr, ComPtr, ComResult, IUnknown, Variant};

    pub(crate) struct IAgileObject;
    // SAFETY: `IAgileObject` is a zero-method marker interface derived from `IUnknown`.
    unsafe impl ComInterface for IAgileObject {
        type Vtbl = IUnknownVtbl;
        const IID: Guid = IID_IAGILE_OBJECT;
    }

    pub(crate) struct IMarshal;
    // SAFETY: `IMarshal` begins with `IUnknownVtbl` at offset 0 (tests only inspect QI/identity/refcount).
    unsafe impl ComInterface for IMarshal {
        type Vtbl = IUnknownVtbl;
        const IID: Guid = IID_IMARSHAL;
    }

    pub(crate) unsafe fn value_set_value(el: &ComPtr<IValueProvider>, raw: PCWSTR) -> ComResult<()> {
        unsafe { (el.vtbl().SetValue)(el.as_raw(), raw) }.ok()
    }

    pub(crate) unsafe fn provider_options(
        el: &ComPtr<IRawElementProviderSimple>,
    ) -> ComResult<ProviderOptions> {
        let mut out = 0;
        unsafe { (el.vtbl().ProviderOptions)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn get_pattern_provider(
        el: &ComPtr<IRawElementProviderSimple>,
        id: UIA_PATTERN_ID,
    ) -> ComResult<Option<ComPtr<IUnknown>>> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().GetPatternProvider)(el.as_raw(), id, &mut out) }.ok()?;
        Ok(unsafe { ComPtr::from_raw(out) })
    }

    pub(crate) unsafe fn get_property_value(
        el: &ComPtr<IRawElementProviderSimple>,
        id: UIA_PROPERTY_ID,
    ) -> ComResult<Variant> {
        let mut out = Variant::empty();
        unsafe { (el.vtbl().GetPropertyValue)(el.as_raw(), id, out.out_ptr()) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn navigate(
        el: &ComPtr<IRawElementProviderFragment>,
        dir: NavigateDirection,
    ) -> ComResult<Option<ComPtr<IRawElementProviderFragment>>> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().Navigate)(el.as_raw(), dir, &mut out) }.ok()?;
        Ok(unsafe { ComPtr::from_raw(out) })
    }

    pub(crate) unsafe fn bounding_rectangle(
        el: &ComPtr<IRawElementProviderFragment>,
    ) -> ComResult<UiaRect> {
        let mut out = UiaRect::default();
        unsafe { (el.vtbl().BoundingRectangle)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn element_provider_from_point(
        el: &ComPtr<IRawElementProviderFragmentRoot>,
        x: f64,
        y: f64,
    ) -> ComResult<Option<ComPtr<IRawElementProviderFragment>>> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().ElementProviderFromPoint)(el.as_raw(), x, y, &mut out) }.ok()?;
        Ok(unsafe { ComPtr::from_raw(out) })
    }

    pub(crate) unsafe fn get_focus(
        el: &ComPtr<IRawElementProviderFragmentRoot>,
    ) -> ComResult<Option<ComPtr<IRawElementProviderFragment>>> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().GetFocus)(el.as_raw(), &mut out) }.ok()?;
        Ok(unsafe { ComPtr::from_raw(out) })
    }

    pub(crate) unsafe fn scroll(
        el: &ComPtr<IScrollProvider>,
        h: ScrollAmount,
        v: ScrollAmount,
    ) -> ComResult<()> {
        unsafe { (el.vtbl().Scroll)(el.as_raw(), h, v) }.ok()
    }

    pub(crate) unsafe fn set_scroll_percent(
        el: &ComPtr<IScrollProvider>,
        h: f64,
        v: f64,
    ) -> ComResult<()> {
        unsafe { (el.vtbl().SetScrollPercent)(el.as_raw(), h, v) }.ok()
    }

    pub(crate) unsafe fn horizontal_scroll_percent(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
        let mut out = 0.0;
        unsafe { (el.vtbl().HorizontalScrollPercent)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn vertical_scroll_percent(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
        let mut out = 0.0;
        unsafe { (el.vtbl().VerticalScrollPercent)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn horizontal_view_size(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
        let mut out = 0.0;
        unsafe { (el.vtbl().HorizontalViewSize)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn vertical_view_size(el: &ComPtr<IScrollProvider>) -> ComResult<f64> {
        let mut out = 0.0;
        unsafe { (el.vtbl().VerticalViewSize)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn horizontally_scrollable(el: &ComPtr<IScrollProvider>) -> ComResult<bool> {
        let mut out = 0;
        unsafe { (el.vtbl().HorizontallyScrollable)(el.as_raw(), &mut out) }.ok()?;
        Ok(out != 0)
    }

    pub(crate) unsafe fn vertically_scrollable(el: &ComPtr<IScrollProvider>) -> ComResult<bool> {
        let mut out = 0;
        unsafe { (el.vtbl().VerticallyScrollable)(el.as_raw(), &mut out) }.ok()?;
        Ok(out != 0)
    }

    pub(crate) unsafe fn row_or_column_major(
        el: &ComPtr<ITableProvider>,
    ) -> ComResult<RowOrColumnMajor> {
        let mut out = 0;
        unsafe { (el.vtbl().RowOrColumnMajor)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn get_column_headers(
        el: &ComPtr<ITableProvider>,
    ) -> ComResult<*mut SAFEARRAY> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().GetColumnHeaders)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn get_row_headers(el: &ComPtr<ITableProvider>) -> ComResult<*mut SAFEARRAY> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().GetRowHeaders)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn get_column_header_items(
        el: &ComPtr<ITableItemProvider>,
    ) -> ComResult<*mut SAFEARRAY> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().GetColumnHeaderItems)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn get_row_header_items(
        el: &ComPtr<ITableItemProvider>,
    ) -> ComResult<*mut SAFEARRAY> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().GetRowHeaderItems)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn grid_row(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
        let mut out = 0;
        unsafe { (el.vtbl().Row)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn grid_column(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
        let mut out = 0;
        unsafe { (el.vtbl().Column)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn grid_row_span(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
        let mut out = 0;
        unsafe { (el.vtbl().RowSpan)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn grid_column_span(el: &ComPtr<IGridItemProvider>) -> ComResult<i32> {
        let mut out = 0;
        unsafe { (el.vtbl().ColumnSpan)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn grid_row_count(el: &ComPtr<IGridProvider>) -> ComResult<i32> {
        let mut out = 0;
        unsafe { (el.vtbl().RowCount)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn grid_column_count(el: &ComPtr<IGridProvider>) -> ComResult<i32> {
        let mut out = 0;
        unsafe { (el.vtbl().ColumnCount)(el.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn grid_get_item(
        el: &ComPtr<IGridProvider>,
        row: i32,
        col: i32,
    ) -> ComResult<Option<ComPtr<IRawElementProviderSimple>>> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().GetItem)(el.as_raw(), row, col, &mut out) }.ok()?;
        Ok(unsafe { ComPtr::from_raw(out) })
    }

    pub(crate) unsafe fn document_range(
        el: &ComPtr<ITextProvider>,
    ) -> ComResult<ComPtr<ITextRangeProvider>> {
        let mut out = ptr::null_mut();
        unsafe { (el.vtbl().DocumentRange)(el.as_raw(), &mut out) }.ok()?;
        unsafe { ComPtr::from_raw(out) }.ok_or(HResult::E_FAIL)
    }

    pub(crate) unsafe fn range_compare(
        el: &ComPtr<ITextRangeProvider>,
        other: &ComPtr<ITextRangeProvider>,
    ) -> ComResult<bool> {
        let mut out = 0;
        unsafe { (el.vtbl().Compare)(el.as_raw(), other.as_raw(), &mut out) }.ok()?;
        Ok(out != 0)
    }

    pub(crate) unsafe fn range_compare_endpoints(
        el: &ComPtr<ITextRangeProvider>,
        ep: TextPatternRangeEndpoint,
        other: &ComPtr<ITextRangeProvider>,
        other_ep: TextPatternRangeEndpoint,
    ) -> ComResult<i32> {
        let mut out = 0;
        unsafe { (el.vtbl().CompareEndpoints)(el.as_raw(), ep, other.as_raw(), other_ep, &mut out) }
            .ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn range_move_endpoint_by_range(
        el: &ComPtr<ITextRangeProvider>,
        ep: TextPatternRangeEndpoint,
        other: &ComPtr<ITextRangeProvider>,
        other_ep: TextPatternRangeEndpoint,
    ) -> ComResult<()> {
        unsafe { (el.vtbl().MoveEndpointByRange)(el.as_raw(), ep, other.as_raw(), other_ep) }.ok()
    }

    pub(crate) unsafe fn range_expand_to_enclosing_unit(
        el: &ComPtr<ITextRangeProvider>,
        unit: TextUnit,
    ) -> ComResult<()> {
        unsafe { (el.vtbl().ExpandToEnclosingUnit)(el.as_raw(), unit) }.ok()
    }

    pub(crate) unsafe fn range_get_attribute_value(
        el: &ComPtr<ITextRangeProvider>,
        id: UIA_TEXTATTRIBUTE_ID,
    ) -> ComResult<Variant> {
        let mut out = Variant::empty();
        unsafe { (el.vtbl().GetAttributeValue)(el.as_raw(), id, out.out_ptr()) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn range_get_text(
        el: &ComPtr<ITextRangeProvider>,
        max_len: i32,
    ) -> ComResult<BStr> {
        let mut out = ptr::null();
        unsafe { (el.vtbl().GetText)(el.as_raw(), max_len, &mut out) }.ok()?;
        Ok(unsafe { BStr::from_raw(out) })
    }
}