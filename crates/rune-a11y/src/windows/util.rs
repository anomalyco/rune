//! Win32/UIA conversion utilities, `VARIANT`/`SAFEARRAY` builders, pooled UTF-16 scratch buffers,
//! and queued UIA event payloads.

use std::{
    cell::RefCell,
    fmt::{self, Write},
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    sync::{Arc, Weak},
};

use windows::{
    Win32::{
        Foundation::*,
        Globalization::*,
        Graphics::Gdi::*,
        System::{Com::*, Ole::*, Variant::*},
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::*,
};

use crate::text::TextRangePropertyValue;
use crate::{A11yTree, Color, Point, TextAlign, TextDecorationStyle};

use super::context::WindowHandle;

thread_local! {
    static STRING_SCRATCH: RefCell<Vec<Vec<u16>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) const MAX_RETAINED_SCRATCH_CAPACITY: usize = 4096;
pub(crate) const MAX_POOLED_BUFFERS: usize = 2;

/// A scratch buffer for wide-string conversion, leased from a thread-local pool.
pub(crate) struct StringBuffer(Vec<u16>);

impl StringBuffer {
    pub(crate) fn acquire() -> Self {
        Self(STRING_SCRATCH.with(|c| c.borrow_mut().pop().unwrap_or_default()))
    }
}

impl Drop for StringBuffer {
    fn drop(&mut self) {
        let mut buf = std::mem::take(&mut self.0);
        if buf.capacity() > MAX_RETAINED_SCRATCH_CAPACITY {
            buf.clear();
            buf.shrink_to(MAX_RETAINED_SCRATCH_CAPACITY);
        }
        STRING_SCRATCH.with(|c| {
            let mut pool = c.borrow_mut();
            if pool.len() < MAX_POOLED_BUFFERS {
                pool.push(buf);
            }
        });
    }
}

impl Deref for StringBuffer {
    type Target = Vec<u16>;
    fn deref(&self) -> &Vec<u16> {
        &self.0
    }
}

impl DerefMut for StringBuffer {
    fn deref_mut(&mut self) -> &mut Vec<u16> {
        &mut self.0
    }
}

pub(crate) struct WideString<'a>(&'a mut Vec<u16>);

impl<'a> WideString<'a> {
    pub(crate) fn new(buffer: &'a mut Vec<u16>) -> Self {
        buffer.clear();
        Self(buffer)
    }

    pub(crate) fn as_slice(&self) -> &[u16] {
        self.0.as_slice()
    }
}

/// Strips leading/trailing whitespace and zero-width space (`U+200B`, used by Rune's
/// `Announcement` to force a name delta on repeated identical announcements) before sending
/// `displayString` to UIA.
pub(crate) fn trim_notification_wide(wide: &[u16]) -> &[u16] {
    const ZERO_WIDTH_SPACE: u16 = 0x200B;
    let is_trim = |&u: &u16| {
        u == ZERO_WIDTH_SPACE || char::from_u32(u32::from(u)).is_some_and(char::is_whitespace)
    };
    let start = wide.iter().position(|u| !is_trim(u)).unwrap_or(wide.len());
    let end = wide[start..]
        .iter()
        .rposition(|u| !is_trim(u))
        .map_or(start, |i| start + i + 1);
    &wide[start..end]
}

impl Write for WideString<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.extend(s.encode_utf16());
        Ok(())
    }

    fn write_char(&mut self, c: char) -> fmt::Result {
        self.0.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        Ok(())
    }
}

impl PartialEq for WideString<'_> {
    fn eq(&self, other: &Self) -> bool {
        *self.0 == *other.0
    }
}

impl From<WideString<'_>> for BSTR {
    fn from(value: WideString<'_>) -> Self {
        Self::from_wide(value.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LocaleName<'a>(pub(crate) &'a str);

impl From<LocaleName<'_>> for Variant {
    fn from(value: LocaleName<'_>) -> Self {
        let name = HSTRING::from(value.0);
        // SAFETY: `name` is a valid null-terminated UTF-16 `HSTRING` for the duration of the call.
        let lcid = unsafe { LocaleNameToLCID(&name, LOCALE_ALLOW_NEUTRAL_NAMES) };
        (lcid != 0).then_some(lcid.cast_signed()).into()
    }
}

pub(crate) struct Variant(VARIANT);

impl From<Variant> for VARIANT {
    fn from(variant: Variant) -> Self {
        variant.0
    }
}

impl Variant {
    pub(crate) fn empty() -> Self {
        Self(VARIANT::default())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<BSTR> for Variant {
    fn from(value: BSTR) -> Self {
        Self(value.into())
    }
}

impl From<WideString<'_>> for Variant {
    fn from(value: WideString<'_>) -> Self {
        BSTR::from(value).into()
    }
}

#[derive(Debug)]
pub(crate) struct StrWrapper<'a> {
    value: &'a str,
    buffer: &'a mut Vec<u16>,
}

impl<'a> StrWrapper<'a> {
    pub(crate) fn new(value: &'a str, buffer: &'a mut Vec<u16>) -> Self {
        Self { value, buffer }
    }
}

impl PartialEq for StrWrapper<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl From<StrWrapper<'_>> for Variant {
    fn from(w: StrWrapper<'_>) -> Self {
        let mut result = WideString::new(w.buffer);
        result.write_str(w.value).ok();
        result.into()
    }
}

impl From<IUnknown> for Variant {
    fn from(value: IUnknown) -> Self {
        Self(value.into())
    }
}

impl From<i32> for Variant {
    fn from(value: i32) -> Self {
        Self(value.into())
    }
}

impl From<f64> for Variant {
    fn from(value: f64) -> Self {
        Self(value.into())
    }
}

impl From<ToggleState> for Variant {
    fn from(value: ToggleState) -> Self {
        Self(value.0.into())
    }
}

impl From<ExpandCollapseState> for Variant {
    fn from(value: ExpandCollapseState) -> Self {
        Self(value.0.into())
    }
}

impl From<LiveSetting> for Variant {
    fn from(value: LiveSetting) -> Self {
        Self(value.0.into())
    }
}

impl From<CaretPosition> for Variant {
    fn from(value: CaretPosition) -> Self {
        Self(value.0.into())
    }
}

impl From<UIA_CONTROLTYPE_ID> for Variant {
    fn from(value: UIA_CONTROLTYPE_ID) -> Self {
        Self(value.0.into())
    }
}

impl From<OrientationType> for Variant {
    fn from(value: OrientationType) -> Self {
        Self(value.0.into())
    }
}

impl From<RowOrColumnMajor> for Variant {
    fn from(value: RowOrColumnMajor) -> Self {
        Self::from(value.0)
    }
}

impl From<Color> for Variant {
    fn from(value: Color) -> Self {
        let rgb: i32 = i32::from(value.red)
            | (i32::from(value.green) << 8)
            | (i32::from(value.blue) << 16);
        Self(rgb.into())
    }
}

impl From<TextDecorationStyle> for Variant {
    fn from(value: TextDecorationStyle) -> Self {
        let value = match value {
            TextDecorationStyle::Solid => TextDecorationLineStyle_Single,
            TextDecorationStyle::Dotted => TextDecorationLineStyle_Dot,
            TextDecorationStyle::Dashed => TextDecorationLineStyle_Dash,
            TextDecorationStyle::Double => TextDecorationLineStyle_Double,
            TextDecorationStyle::Wavy => TextDecorationLineStyle_Wavy,
        };
        Self::from(value.0)
    }
}

impl From<TextAlign> for Variant {
    fn from(value: TextAlign) -> Self {
        let value = match value {
            TextAlign::Left => HorizontalTextAlignment_Left,
            TextAlign::Right => HorizontalTextAlignment_Right,
            TextAlign::Center => HorizontalTextAlignment_Centered,
            TextAlign::Justify => HorizontalTextAlignment_Justified,
        };
        Self::from(value.0)
    }
}

impl From<bool> for Variant {
    fn from(value: bool) -> Self {
        Self(value.into())
    }
}

impl<T: Into<Variant>> From<Option<T>> for Variant {
    fn from(value: Option<T>) -> Self {
        value.map_or_else(Self::empty, T::into)
    }
}

impl<T: Into<Variant> + fmt::Debug + PartialEq> From<TextRangePropertyValue<T>> for Variant {
    fn from(value: TextRangePropertyValue<T>) -> Self {
        match value {
            TextRangePropertyValue::Single(value) => value.into(),
            // SAFETY: returns UIA's process-global sentinel `IUnknown` for mixed text attributes.
            TextRangePropertyValue::Mixed => unsafe { UiaGetReservedMixedAttributeValue() }
                .unwrap()
                .into(),
        }
    }
}

/// UIA `UIA_AnnotationTypesAttributeId` carries a `SAFEARRAY` of `VT_I4` annotation type IDs
/// (for example `AnnotationType_SpellingError`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AnnotationTypes(pub(crate) i32);

impl From<AnnotationTypes> for Variant {
    fn from(value: AnnotationTypes) -> Self {
        let Ok(parray) = safe_array_from_i32_slice(&[value.0]) else {
            return Variant::empty();
        };
        Self(VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_ARRAY | VT_I4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { parray },
                }),
            },
        })
    }
}

impl From<Vec<IUnknown>> for Variant {
    fn from(value: Vec<IUnknown>) -> Self {
        if value.is_empty() {
            return Variant::empty();
        }
        let Ok(parray) = safe_array_from_com_slice(&value) else {
            return Variant::empty();
        };
        Self(VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_ARRAY | VT_UNKNOWN,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { parray },
                }),
            },
        })
    }
}

/// RAII owner for a Win32 `SAFEARRAY` under construction; calls `SafeArrayDestroy` on drop so
/// partial insertions (including AddRef'd COM `IUnknown` pointers) never leak on error or panic.
pub(crate) struct OwnedSafeArray(*mut SAFEARRAY);

impl OwnedSafeArray {
    pub(crate) fn create_vector(vt: VARENUM, len: usize) -> Result<Self> {
        let count: u32 = len.try_into().map_err(|_| invalid_arg())?;
        // SAFETY: allocates a 1-D COM SAFEARRAY of element type `vt` with `count` slots.
        let sa = unsafe { SafeArrayCreateVector(vt, 0, count) };
        if sa.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        Ok(Self(sa))
    }

    #[inline]
    pub(crate) fn as_ptr(&self) -> *mut SAFEARRAY {
        self.0
    }

    #[inline]
    pub(crate) fn into_raw(mut self) -> *mut SAFEARRAY {
        let ptr = self.0;
        self.0 = std::ptr::null_mut();
        ptr
    }
}

impl Drop for OwnedSafeArray {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null `SAFEARRAY` not transferred via `into_raw`;
            // `SafeArrayDestroy` releases all inserted COM references and frees the array.
            unsafe {
                SafeArrayDestroy(self.0).ok();
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

fn safe_array_from_primitive_slice<T>(vt: VARENUM, slice: &[T]) -> Result<*mut SAFEARRAY> {
    let sa = OwnedSafeArray::create_vector(VARENUM(vt.0), slice.len())?;
    for (i, item) in slice.iter().enumerate() {
        let i: i32 = i.try_into().map_err(|_| invalid_arg())?;
        // SAFETY: `sa.as_ptr()` is non-null, `i` is in `0..slice.len()`, and `item` points to `T`
        // matching `vt`. Any error drops `sa` and frees the partially populated array.
        unsafe { SafeArrayPutElement(sa.as_ptr(), &i, std::ptr::from_ref(item).cast()) }?;
    }
    Ok(sa.into_raw())
}

pub(crate) fn safe_array_from_i32_slice(slice: &[i32]) -> Result<*mut SAFEARRAY> {
    safe_array_from_primitive_slice(VT_I4, slice)
}

pub(crate) fn safe_array_from_f64_slice(slice: &[f64]) -> Result<*mut SAFEARRAY> {
    safe_array_from_primitive_slice(VT_R8, slice)
}

pub(crate) fn safe_array_from_com_slice(slice: &[IUnknown]) -> Result<*mut SAFEARRAY> {
    let sa = OwnedSafeArray::create_vector(VT_UNKNOWN, slice.len())?;
    for (i, item) in slice.iter().enumerate() {
        let i: i32 = i.try_into().map_err(|_| invalid_arg())?;
        // SAFETY: `sa.as_ptr()` is non-null, `i` is in bounds, and `SafeArrayPutElement` AddRefs
        // the `IUnknown` interface pointer; any error drops `sa` which releases prior elements.
        unsafe { SafeArrayPutElement(sa.as_ptr(), &i, item.as_raw()) }?;
    }
    Ok(sa.into_raw())
}

pub(crate) enum QueuedEvent {
    Simple {
        element: IRawElementProviderSimple,
        event_id: UIA_EVENT_ID,
    },
    PropertyChanged {
        element: IRawElementProviderSimple,
        property_id: UIA_PROPERTY_ID,
        old_value: VARIANT,
        new_value: VARIANT,
    },
    Notification {
        element: IRawElementProviderSimple,
        kind: NotificationKind,
        processing: NotificationProcessing,
        display_string: BSTR,
        activity_id: BSTR,
    },
}

pub(crate) fn not_implemented() -> Error {
    E_NOTIMPL.into()
}

pub(crate) fn invalid_arg() -> Error {
    E_INVALIDARG.into()
}

pub(crate) fn required_param<'a, T: Interface>(param: &'a Ref<'_, T>) -> Result<&'a T> {
    param.ok().map_err(|_| invalid_arg())
}

pub(crate) fn element_not_available() -> Error {
    HRESULT(UIA_E_ELEMENTNOTAVAILABLE as _).into()
}

pub(crate) fn element_not_enabled() -> Error {
    HRESULT(UIA_E_ELEMENTNOTENABLED as _).into()
}

pub(crate) fn invalid_operation() -> Error {
    HRESULT(UIA_E_INVALIDOPERATION as _).into()
}

pub(crate) fn not_supported() -> Error {
    HRESULT(UIA_E_NOTSUPPORTED as _).into()
}

pub(crate) fn client_top_left(hwnd: WindowHandle) -> Point {
    let mut result = POINT::default();
    // SAFETY: converts client origin `(0, 0)` of a live `HWND` to screen coordinates.
    unsafe { ClientToScreen(hwnd.0, &mut result) }.unwrap();
    Point::new(result.x.into(), result.y.into())
}

pub(crate) fn window_title(hwnd: WindowHandle, buffer: &mut Vec<u16>) -> Option<BSTR> {
    // Query the caption through `DefWindowProcW` directly rather than `SendMessageW` so cross-
    // thread UIA queries never deadlock on the window's message queue.
    // SAFETY: `DefWindowProcW(WM_GETTEXTLENGTH)` reads the window's kernel caption length.
    let result = unsafe { DefWindowProcW(hwnd.0, WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0)) };
    if result.0 <= 0 {
        return None;
    }
    let capacity = (result.0 as usize) + 1;
    buffer.clear();
    buffer.reserve(capacity);
    // SAFETY: `buffer` has capacity for `capacity` UTF-16 code units; `DefWindowProcW(WM_GETTEXT)`
    // writes at most `capacity - 1` code units plus a trailing null terminator.
    let result = unsafe {
        DefWindowProcW(
            hwnd.0,
            WM_GETTEXT,
            WPARAM(capacity),
            LPARAM(buffer.as_mut_ptr().expose_provenance() as isize),
        )
    };
    if result.0 <= 0 {
        return None;
    }
    let len = (result.0 as usize).min(capacity - 1);
    // SAFETY: `DefWindowProcW` initialized `len` UTF-16 code units in `buffer`.
    unsafe { buffer.set_len(len) };
    Some(BSTR::from_wide(buffer))
}

pub(crate) fn toolkit_description<'a>(
    tree: &A11yTree,
    buffer: &'a mut Vec<u16>,
) -> WideString<'a> {
    let mut result = WideString::new(buffer);
    let info = tree.tree_info();
    if let Some(name) = info.toolkit_name.as_deref() {
        result.write_str(name).ok();
    }
    if let Some(version) = info.toolkit_version.as_deref() {
        result.write_char(' ').ok();
        result.write_str(version).ok();
    }
    result
}

pub(crate) fn upgrade<T>(weak: &Weak<T>) -> Result<Arc<T>> {
    match weak.upgrade() {
        Some(strong) => Ok(strong),
        None => Err(element_not_available()),
    }
}

pub(crate) struct AriaProperties<W: Write> {
    inner: W,
    need_separator: bool,
}

impl<W: Write> AriaProperties<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self {
            inner,
            need_separator: false,
        }
    }

    pub(crate) fn write_property(&mut self, name: &str, value: &str) -> fmt::Result {
        if self.need_separator {
            self.inner.write_char(';')?;
        }
        self.inner.write_str(name)?;
        self.inner.write_char('=')?;
        self.inner.write_str(value)?;
        self.need_separator = true;
        Ok(())
    }

    pub(crate) fn write_bool_property(&mut self, name: &str, value: bool) -> fmt::Result {
        self.write_property(name, if value { "true" } else { "false" })
    }

    pub(crate) fn write_usize_property(&mut self, name: &str, value: usize) -> fmt::Result {
        if self.need_separator {
            self.inner.write_char(';')?;
        }
        write!(self.inner, "{name}={value}")?;
        self.need_separator = true;
        Ok(())
    }

    pub(crate) fn has_properties(&self) -> bool {
        self.need_separator
    }
}