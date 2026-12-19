//! First-party WASAPI, MMDevice, and `IPropertyStore` COM wrappers and the shared
//! single-vtable `IMMNotificationClient` COM server helper.

mod vtbl;
pub(crate) use vtbl::*;

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32};
use rune_win32::Win32::Foundation::{HANDLE, PROPERTYKEY};
use rune_win32::Win32::Media::Audio::{AUDCLNT_SHAREMODE, DEVICE_STATE, EDataFlow, ERole, WAVEFORMATEX};
use rune_win32::Win32::System::Com::StructuredStorage::PROPVARIANT;
use rune_win32::Win32::System::Com::{CLSCTX, CLSCTX_ALL, STGM};
use rune_win32::core::{PCWSTR, PWSTR};

use crate::win_com::{
    AgileComServer, ComInterface, ComPtr, ComResult, ComServer, DxWrapper, Guid, HResult,
    IID_IAGILE_OBJECT, PropVariant, agile_iunknown_vtbl_for_slot, base_from_slot, co_create,
    drop_ftm, ffi_guard,
};

/// `CLSID_MMDeviceEnumerator` (`{bcde0395-e52f-467c-8e3d-c4579291692e}`).
pub(crate) const CLSID_MM_DEVICE_ENUMERATOR: Guid =
    Guid::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);

media_interface!(pub(crate) struct IMMDeviceEnumerator, vtbl = IMMDeviceEnumeratorVtbl, iid = 0xa95664d2_9614_4f35_a746_de8db63617e6);
media_interface!(pub(crate) struct IMMDevice, vtbl = IMMDeviceVtbl, iid = 0xd666063f_1587_4e43_81f1_b948e807363f);
media_interface!(pub(crate) struct IMMDeviceCollection, vtbl = IMMDeviceCollectionVtbl, iid = 0x0bd7a1be_7a1a_44db_8397_cc5392387b5e);
media_interface!(pub(crate) struct IMMEndpoint, vtbl = IMMEndpointVtbl, iid = 0x1be09788_6894_4089_8586_9a2a6c265ac5);
media_interface!(pub(crate) struct IMMNotificationClient, vtbl = IMMNotificationClientVtbl, iid = 0x7991eec9_7e89_4d85_8390_6c703cec60c0);
media_interface!(pub(crate) struct IAudioClient, vtbl = IAudioClientVtbl, iid = 0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
media_interface!(pub(crate) struct IAudioRenderClient, vtbl = IAudioRenderClientVtbl, iid = 0xf294acfc_3146_4483_a7bf_addca7c260e2);
media_interface!(pub(crate) struct IAudioCaptureClient, vtbl = IAudioCaptureClientVtbl, iid = 0xc8adbd64_e71e_48a0_a4de_185c395cd317);
media_interface!(pub(crate) struct IAudioClock, vtbl = IAudioClockVtbl, iid = 0xcd63314f_3fba_4a1b_812c_ef96358728e7);
media_interface!(pub(crate) struct IAudioStreamVolume, vtbl = IAudioStreamVolumeVtbl, iid = 0x93014887_242d_4068_8a15_cf5e93b90fe3);
media_interface!(pub(crate) struct IPropertyStore, vtbl = IPropertyStoreVtbl, iid = 0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);

impl IMMDeviceEnumerator {
    pub(crate) unsafe fn create() -> ComResult<Self> {
        unsafe { co_create(&CLSID_MM_DEVICE_ENUMERATOR, CLSCTX_ALL) }.map(Self::from_com)
    }

    pub(crate) unsafe fn EnumAudioEndpoints(
        &self,
        data_flow: EDataFlow,
        state_mask: DEVICE_STATE,
    ) -> ComResult<IMMDeviceCollection> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().EnumAudioEndpoints)(self.as_raw(), data_flow, state_mask, &mut out) }
            .ok()?;
        unsafe { IMMDeviceCollection::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn GetDefaultAudioEndpoint(
        &self,
        data_flow: EDataFlow,
        role: ERole,
    ) -> ComResult<IMMDevice> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetDefaultAudioEndpoint)(self.as_raw(), data_flow, role, &mut out) }
            .ok()?;
        unsafe { IMMDevice::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn GetDevice(&self, id: PCWSTR) -> ComResult<IMMDevice> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetDevice)(self.as_raw(), id, &mut out) }.ok()?;
        unsafe { IMMDevice::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn RegisterEndpointNotificationCallback(
        &self,
        client: &IMMNotificationClient,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().RegisterEndpointNotificationCallback)(self.as_raw(), client.as_raw())
        }
        .ok()
    }

    pub(crate) unsafe fn UnregisterEndpointNotificationCallback(
        &self,
        client: &IMMNotificationClient,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().UnregisterEndpointNotificationCallback)(self.as_raw(), client.as_raw())
        }
        .ok()
    }
}

impl IMMDevice {
    pub(crate) unsafe fn Activate<T: DxWrapper>(
        &self,
        clsctx: CLSCTX,
        params: Option<*const PROPVARIANT>,
    ) -> ComResult<T> {
        let mut out = ptr::null_mut();
        unsafe {
            (self.vtbl().Activate)(
                self.as_raw(),
                &T::IID,
                clsctx,
                params.unwrap_or(ptr::null()),
                &mut out,
            )
        }
        .ok()?;
        unsafe { T::from_raw_opt(out) }.ok_or(HResult::E_NOINTERFACE)
    }

    pub(crate) unsafe fn OpenPropertyStore(&self, access: STGM) -> ComResult<IPropertyStore> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().OpenPropertyStore)(self.as_raw(), access, &mut out) }.ok()?;
        unsafe { IPropertyStore::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }

    pub(crate) unsafe fn GetId(&self) -> ComResult<PWSTR> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetId)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetState(&self) -> ComResult<DEVICE_STATE> {
        let mut out = 0;
        // SAFETY: Caller guarantees `self` is a valid live `IMMDevice` COM pointer.
        unsafe { (self.vtbl().GetState)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }
}

impl IMMDeviceCollection {
    pub(crate) unsafe fn GetCount(&self) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().GetCount)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn Item(&self, index: u32) -> ComResult<IMMDevice> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().Item)(self.as_raw(), index, &mut out) }.ok()?;
        unsafe { IMMDevice::from_raw_opt(out) }.ok_or(HResult::E_POINTER)
    }
}

impl IMMEndpoint {
    pub(crate) unsafe fn GetDataFlow(&self) -> ComResult<EDataFlow> {
        let mut out = 0;
        unsafe { (self.vtbl().GetDataFlow)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }
}

impl IAudioClient {
    pub(crate) unsafe fn Initialize(
        &self,
        share_mode: AUDCLNT_SHAREMODE,
        stream_flags: u32,
        buffer_duration: i64,
        periodicity: i64,
        format: *const WAVEFORMATEX,
        session_guid: Option<&Guid>,
    ) -> ComResult<()> {
        let guid_ptr = session_guid.map_or(ptr::null(), ptr::from_ref);
        unsafe {
            (self.vtbl().Initialize)(
                self.as_raw(),
                share_mode,
                stream_flags,
                buffer_duration,
                periodicity,
                format,
                guid_ptr,
            )
        }
        .ok()
    }

    pub(crate) unsafe fn GetBufferSize(&self) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().GetBufferSize)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetStreamLatency(&self) -> ComResult<i64> {
        let mut out = 0;
        unsafe { (self.vtbl().GetStreamLatency)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetCurrentPadding(&self) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().GetCurrentPadding)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetMixFormat(&self) -> ComResult<*mut WAVEFORMATEX> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetMixFormat)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn Start(&self) -> ComResult<()> {
        unsafe { (self.vtbl().Start)(self.as_raw()) }.ok()
    }

    pub(crate) unsafe fn Stop(&self) -> ComResult<()> {
        unsafe { (self.vtbl().Stop)(self.as_raw()) }.ok()
    }

    pub(crate) unsafe fn Reset(&self) -> ComResult<()> {
        unsafe { (self.vtbl().Reset)(self.as_raw()) }.ok()
    }

    pub(crate) unsafe fn SetEventHandle(&self, event: HANDLE) -> ComResult<()> {
        unsafe { (self.vtbl().SetEventHandle)(self.as_raw(), event) }.ok()
    }

    pub(crate) unsafe fn GetService<T: DxWrapper>(&self) -> ComResult<T> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetService)(self.as_raw(), &T::IID, &mut out) }.ok()?;
        unsafe { T::from_raw_opt(out) }.ok_or(HResult::E_NOINTERFACE)
    }
}

impl IAudioRenderClient {
    pub(crate) unsafe fn GetBuffer(&self, frames: u32) -> ComResult<*mut u8> {
        let mut out = ptr::null_mut();
        unsafe { (self.vtbl().GetBuffer)(self.as_raw(), frames, &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn ReleaseBuffer(&self, frames: u32, flags: u32) -> ComResult<()> {
        unsafe { (self.vtbl().ReleaseBuffer)(self.as_raw(), frames, flags) }.ok()
    }
}

impl IAudioCaptureClient {
    pub(crate) unsafe fn GetBuffer(
        &self,
        data: *mut *mut u8,
        frames: *mut u32,
        flags: *mut u32,
        device_pos: Option<*mut u64>,
        qpc_pos: Option<*mut u64>,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().GetBuffer)(
                self.as_raw(),
                data,
                frames,
                flags,
                device_pos.unwrap_or(ptr::null_mut()),
                qpc_pos.unwrap_or(ptr::null_mut()),
            )
        }
        .ok()
    }

    pub(crate) unsafe fn ReleaseBuffer(&self, frames: u32) -> ComResult<()> {
        unsafe { (self.vtbl().ReleaseBuffer)(self.as_raw(), frames) }.ok()
    }

    pub(crate) unsafe fn GetNextPacketSize(&self) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().GetNextPacketSize)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }
}

impl IAudioClock {
    pub(crate) unsafe fn GetFrequency(&self) -> ComResult<u64> {
        let mut out = 0;
        unsafe { (self.vtbl().GetFrequency)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn GetPosition(
        &self,
        position: *mut u64,
        qpc_position: Option<*mut u64>,
    ) -> ComResult<()> {
        unsafe {
            (self.vtbl().GetPosition)(
                self.as_raw(),
                position,
                qpc_position.unwrap_or(ptr::null_mut()),
            )
        }
        .ok()
    }
}

impl IAudioStreamVolume {
    pub(crate) unsafe fn GetChannelCount(&self) -> ComResult<u32> {
        let mut out = 0;
        unsafe { (self.vtbl().GetChannelCount)(self.as_raw(), &mut out) }.ok()?;
        Ok(out)
    }

    pub(crate) unsafe fn SetAllVolumes(&self, volumes: &[f32]) -> ComResult<()> {
        let count = u32::try_from(volumes.len()).map_err(|_| HResult::E_INVALIDARG)?;
        unsafe { (self.vtbl().SetAllVolumes)(self.as_raw(), count, volumes.as_ptr()) }.ok()
    }
}

impl IPropertyStore {
    pub(crate) unsafe fn GetValue(&self, key: &PROPERTYKEY) -> ComResult<PropVariant> {
        let mut pv = PropVariant::empty();
        unsafe { (self.vtbl().GetValue)(self.as_raw(), key, pv.out_ptr()) }.ok()?;
        Ok(pv)
    }
}

/// Borrows a NUL-terminated UTF-16 `PCWSTR` without its trailing NUL, or `None` if null.
///
/// # Safety
/// If non-null, `ptr` must point to a valid NUL-terminated UTF-16 string for `'a`.
unsafe fn pcwstr_slice<'a>(ptr: PCWSTR) -> Option<&'a [u16]> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees `ptr` points to a valid NUL-terminated UTF-16 string.
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` stops before the terminating NUL within the same allocation.
    Some(unsafe { core::slice::from_raw_parts(ptr, len) })
}

/// Lock-free callbacks invoked by Windows on `IMMNotificationClient` events.
pub(crate) trait NotificationHandler: Send + Sync + 'static {
    fn on_device_state_changed(&self, _device_id: Option<&[u16]>, _state: DEVICE_STATE) {}
    fn on_device_added(&self) {}
    fn on_device_removed(&self, _device_id: Option<&[u16]>) {}
    fn on_default_device_changed(&self, _flow: EDataFlow, _role: ERole) {}
}

#[repr(C)]
struct NotificationClientCom<H: NotificationHandler> {
    vtbl: *const IMMNotificationClientVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    handler: H,
}

unsafe impl<H: NotificationHandler> ComServer for NotificationClientCom<H> {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IMMNotificationClient::IID || *iid == IID_IAGILE_OBJECT {
            Some(this.cast::<c_void>())
        } else {
            None
        }
    }
}

unsafe impl<H: NotificationHandler> AgileComServer for NotificationClientCom<H> {
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl<H: NotificationHandler> Drop for NotificationClientCom<H> {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

impl<H: NotificationHandler> NotificationClientCom<H> {
    const VTBL: IMMNotificationClientVtbl = IMMNotificationClientVtbl {
        base: agile_iunknown_vtbl_for_slot::<Self, 0>(),
        OnDeviceStateChanged: Self::on_state,
        OnDeviceAdded: Self::on_added,
        OnDeviceRemoved: Self::on_removed,
        OnDefaultDeviceChanged: Self::on_default,
        OnPropertyValueChanged: Self::on_prop,
    };

    unsafe extern "system" fn on_state(
        this: *mut c_void,
        device_id: PCWSTR,
        state: DEVICE_STATE,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is a live slot-0 COM server pointer and Windows guarantees
            // `device_id` is null or NUL-terminated UTF-16 for the duration of this callback.
            let (base, id) = unsafe { (&*base_from_slot::<Self, 0>(this), pcwstr_slice(device_id)) };
            base.handler.on_device_state_changed(id, state);
            Ok(())
        })
    }

    unsafe extern "system" fn on_added(this: *mut c_void, _: PCWSTR) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            base.handler.on_device_added();
            Ok(())
        })
    }

    unsafe extern "system" fn on_removed(this: *mut c_void, device_id: PCWSTR) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is a live slot-0 COM server pointer and Windows guarantees
            // `device_id` is null or NUL-terminated UTF-16 for the duration of this callback.
            let (base, id) = unsafe { (&*base_from_slot::<Self, 0>(this), pcwstr_slice(device_id)) };
            base.handler.on_device_removed(id);
            Ok(())
        })
    }

    unsafe extern "system" fn on_default(
        this: *mut c_void,
        flow: EDataFlow,
        role: ERole,
        _: PCWSTR,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            base.handler.on_default_device_changed(flow, role);
            Ok(())
        })
    }

    unsafe extern "system" fn on_prop(_: *mut c_void, _: PCWSTR, _: PROPERTYKEY) -> HResult {
        HResult::S_OK
    }
}

/// Allocates a single-vtable agile COM `IMMNotificationClient` wrapping `handler`.
pub(crate) fn notification_client<H: NotificationHandler>(handler: H) -> IMMNotificationClient {
    let raw = Box::into_raw(Box::new(NotificationClientCom {
        vtbl: &NotificationClientCom::<H>::VTBL,
        refs: AtomicU32::new(1),
        ftm: AtomicPtr::new(ptr::null_mut()),
        handler,
    }))
    .cast::<c_void>();
    // SAFETY: `raw` is a non-null `NotificationClientCom<H>` with `IMMNotificationClientVtbl` at
    // offset 0 and initial refcount 1.
    IMMNotificationClient(unsafe { ComPtr::from_raw(raw).unwrap_unchecked() })
}
