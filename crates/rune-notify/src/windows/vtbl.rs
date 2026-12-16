//! `#[repr(C)]` WinRT vtable layouts for `Windows.UI.Notifications`, `Windows.Data.Xml.Dom`,
//! `Windows.Foundation.PropertyValue`, and their parameterized collection/reference interfaces.
//!
//! Every vtable size and invoked slot offset is verified at compile time against `windows v0.62.2`.

#![allow(non_snake_case, dead_code)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};

use rune_core::com::{ComInterface, FreeThreaded, Guid, HResult, IInspectableVtbl};

use super::com::{DateTime, NotificationSetting};

type RawFn = *const c_void;

#[repr(C)]
pub(super) struct IToastNotificationManagerStaticsVtbl {
    pub base: IInspectableVtbl,
    pub _create_toast_notifier: RawFn,
    pub CreateToastNotifierWithId:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
    pub _get_template_content: RawFn,
}
pub(super) struct IToastNotificationManagerStatics;
// SAFETY: Matches `IToastNotificationManagerStatics` (9 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotificationManagerStatics {
    type Vtbl = IToastNotificationManagerStaticsVtbl;
    const IID: Guid = Guid::from_u128(0x50ac103f_d235_4598_bbef_98fe4d1a3ad4);
}

#[repr(C)]
pub(super) struct IToastNotificationManagerStatics2Vtbl {
    pub base: IInspectableVtbl,
    pub History: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IToastNotificationManagerStatics2;
// SAFETY: Matches `IToastNotificationManagerStatics2` (7 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotificationManagerStatics2 {
    type Vtbl = IToastNotificationManagerStatics2Vtbl;
    const IID: Guid = Guid::from_u128(0x7ab93c52_0e48_4750_ba9d_1a4113981847);
}

#[repr(C)]
pub(super) struct IToastNotificationHistoryVtbl {
    pub base: IInspectableVtbl,
    pub _remove_group: RawFn,
    pub RemoveGroupWithId:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HResult,
    pub RemoveGroupedTagWithId:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> HResult,
    pub _rest: [RawFn; 4],
}
pub(super) struct IToastNotificationHistory;
// SAFETY: Matches `IToastNotificationHistory` (13 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotificationHistory {
    type Vtbl = IToastNotificationHistoryVtbl;
    const IID: Guid = Guid::from_u128(0x5caddc63_01d3_4c97_986f_0533483fee14);
}

#[repr(C)]
pub(super) struct IToastNotificationHistory2Vtbl {
    pub base: IInspectableVtbl,
    pub _get_history: RawFn,
    pub GetHistoryWithId:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IToastNotificationHistory2;
// SAFETY: Matches `IToastNotificationHistory2` (8 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotificationHistory2 {
    type Vtbl = IToastNotificationHistory2Vtbl;
    const IID: Guid = Guid::from_u128(0x3bc3d253_2f31_4092_9129_8ad5abf067da);
}

#[repr(C)]
pub(super) struct IToastNotifierVtbl {
    pub base: IInspectableVtbl,
    pub Show: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _hide: RawFn,
    pub Setting: unsafe extern "system" fn(*mut c_void, *mut NotificationSetting) -> HResult,
    pub _rest: [RawFn; 3],
}
pub(super) struct IToastNotifier;
// SAFETY: Matches `IToastNotifier` (12 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotifier {
    type Vtbl = IToastNotifierVtbl;
    const IID: Guid = Guid::from_u128(0x75927b93_03f3_41ec_91d3_6e5bac1b38e7);
}

#[repr(C)]
pub(super) struct IToastNotificationFactoryVtbl {
    pub base: IInspectableVtbl,
    pub CreateToastNotification:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IToastNotificationFactory;
// SAFETY: Matches `IToastNotificationFactory` (7 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotificationFactory {
    type Vtbl = IToastNotificationFactoryVtbl;
    const IID: Guid = Guid::from_u128(0x04124b20_82c6_4229_b109_fd9ed4662b53);
}

#[repr(C)]
pub(crate) struct IToastNotificationVtbl {
    pub base: IInspectableVtbl,
    pub Content: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub SetExpirationTime: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _expiration_time: RawFn,
    pub _dismissed: RawFn,
    pub _remove_dismissed: RawFn,
    pub Activated: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HResult,
    pub RemoveActivated: unsafe extern "system" fn(*mut c_void, i64) -> HResult,
    pub _rest: [RawFn; 2],
}
pub(crate) struct IToastNotification;
// SAFETY: Matches `IToastNotification` (15 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotification {
    type Vtbl = IToastNotificationVtbl;
    const IID: Guid = Guid::from_u128(0x997e2675_059e_4e60_8b06_1760917c8b80);
}
// SAFETY: `Windows.UI.Notifications.ToastNotification` is WinRT `[marshaling_behavior(agile)]`;
// `rune-notify` also runs all WinRT calls and drops on its single persistent MTA worker thread.
unsafe impl FreeThreaded for IToastNotification {}

#[repr(C)]
pub(super) struct IToastNotification2Vtbl {
    pub base: IInspectableVtbl,
    pub SetTag: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub Tag: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub SetGroup: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub Group: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _rest: [RawFn; 2],
}
pub(super) struct IToastNotification2;
// SAFETY: Matches `IToastNotification2` (12 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastNotification2 {
    type Vtbl = IToastNotification2Vtbl;
    const IID: Guid = Guid::from_u128(0x9dfb9fd1_143a_490e_90bf_b9fba7132de7);
}

#[repr(C)]
pub(super) struct IToastActivatedEventArgsVtbl {
    pub base: IInspectableVtbl,
    pub Arguments: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IToastActivatedEventArgs;
// SAFETY: Matches `IToastActivatedEventArgs` (7 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastActivatedEventArgs {
    type Vtbl = IToastActivatedEventArgsVtbl;
    const IID: Guid = Guid::from_u128(0xe3bf92f3_c197_436f_8265_0625824f8dac);
}

#[repr(C)]
pub(super) struct IToastActivatedEventArgs2Vtbl {
    pub base: IInspectableVtbl,
    pub UserInput: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IToastActivatedEventArgs2;
// SAFETY: Matches `IToastActivatedEventArgs2` (7 slots) in `Windows.UI.Notifications`.
unsafe impl ComInterface for IToastActivatedEventArgs2 {
    type Vtbl = IToastActivatedEventArgs2Vtbl;
    const IID: Guid = Guid::from_u128(0xab7da512_cc61_568e_81be_304ac31038fa);
}

#[repr(C)]
pub(super) struct IPropertyValueStaticsVtbl {
    pub base: IInspectableVtbl,
    pub _before: [RawFn; 15],
    pub CreateDateTime: unsafe extern "system" fn(*mut c_void, DateTime, *mut *mut c_void) -> HResult,
    pub _after: [RawFn; 23],
}
pub(super) struct IPropertyValueStatics;
// SAFETY: Matches `IPropertyValueStatics` (45 slots) in `Windows.Foundation`.
unsafe impl ComInterface for IPropertyValueStatics {
    type Vtbl = IPropertyValueStaticsVtbl;
    const IID: Guid = Guid::from_u128(0x629bdbc8_d932_4ff4_96b9_8d96c5c1e858);
}

#[repr(C)]
pub(super) struct IPropertyValueVtbl {
    pub base: IInspectableVtbl,
    pub _before: [RawFn; 13],
    pub GetString: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _after: [RawFn; 25],
}
pub(super) struct IPropertyValue;
// SAFETY: Matches `IPropertyValue` (45 slots) in `Windows.Foundation`.
unsafe impl ComInterface for IPropertyValue {
    type Vtbl = IPropertyValueVtbl;
    const IID: Guid = Guid::from_u128(0x4bd682dd_7554_40e9_9a9b_82654ede7e62);
}

#[repr(C)]
pub(super) struct IReferenceDateTimeVtbl {
    pub base: IInspectableVtbl,
    pub _value: RawFn,
}
pub(super) struct IReferenceDateTime;
// SAFETY: Matches `IReference<Windows.Foundation.DateTime>` (7 slots, UUIDv5).
unsafe impl ComInterface for IReferenceDateTime {
    type Vtbl = IReferenceDateTimeVtbl;
    const IID: Guid = Guid::from_u128(0x5541d8a7_497c_5aa4_86fc_7713adbf2a2c);
}

#[repr(C)]
pub(super) struct IIterableKvpVtbl {
    pub base: IInspectableVtbl,
    pub First: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IIterableKvp;
// SAFETY: Matches `IIterable<IKeyValuePair<HSTRING, IInspectable>>` (7 slots, UUIDv5).
unsafe impl ComInterface for IIterableKvp {
    type Vtbl = IIterableKvpVtbl;
    const IID: Guid = Guid::from_u128(0xfe2f3d47_5d47_5499_8374_430c7cda0204);
}

#[repr(C)]
pub(super) struct IIteratorKvpVtbl {
    pub base: IInspectableVtbl,
    pub Current: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub HasCurrent: unsafe extern "system" fn(*mut c_void, *mut u8) -> HResult,
    pub MoveNext: unsafe extern "system" fn(*mut c_void, *mut u8) -> HResult,
    pub _get_many: RawFn,
}
pub(super) struct IIteratorKvp;
// SAFETY: Matches `IIterator<IKeyValuePair<HSTRING, IInspectable>>` (10 slots, UUIDv5).
unsafe impl ComInterface for IIteratorKvp {
    type Vtbl = IIteratorKvpVtbl;
    const IID: Guid = Guid::from_u128(0x5db5fa32_707c_5849_a06b_91c8eb9d10e8);
}

#[repr(C)]
pub(super) struct IKeyValuePairVtbl {
    pub base: IInspectableVtbl,
    pub Key: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub Value: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IKeyValuePair;
// SAFETY: Matches `IKeyValuePair<HSTRING, IInspectable>` (8 slots, UUIDv5).
unsafe impl ComInterface for IKeyValuePair {
    type Vtbl = IKeyValuePairVtbl;
    const IID: Guid = Guid::from_u128(0x09335560_6c6b_5a26_9348_97b781132b20);
}

#[repr(C)]
pub(super) struct IVectorViewToastVtbl {
    pub base: IInspectableVtbl,
    pub GetAt: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub Size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub _index_of: RawFn,
    pub _get_many: RawFn,
}
pub(super) struct IVectorViewToast;
// SAFETY: Matches `IVectorView<ToastNotification>` (10 slots, UUIDv5).
unsafe impl ComInterface for IVectorViewToast {
    type Vtbl = IVectorViewToastVtbl;
    const IID: Guid = Guid::from_u128(0xa819f3de_60aa_5159_8407_f0a7fb1f6832);
}

#[repr(C)]
pub(crate) struct IXmlDocumentVtbl {
    pub base: IInspectableVtbl,
    pub _before: [RawFn; 10],
    pub GetElementsByTagName:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
    pub _after: [RawFn; 6],
}
pub(crate) struct IXmlDocument;
// SAFETY: Matches `IXmlDocument` (23 slots) in `Windows.Data.Xml.Dom`.
unsafe impl ComInterface for IXmlDocument {
    type Vtbl = IXmlDocumentVtbl;
    const IID: Guid = Guid::from_u128(0xf7f3a506_1e87_42d6_bcfb_b8c809fa5494);
}

#[repr(C)]
pub(super) struct IXmlDocumentIOVtbl {
    pub base: IInspectableVtbl,
    pub LoadXml: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _after: [RawFn; 2],
}
pub(super) struct IXmlDocumentIO;
// SAFETY: Matches `IXmlDocumentIO` (9 slots) in `Windows.Data.Xml.Dom`.
unsafe impl ComInterface for IXmlDocumentIO {
    type Vtbl = IXmlDocumentIOVtbl;
    const IID: Guid = Guid::from_u128(0x6cd0e74e_ee65_4489_9ebf_ca43e87ba637);
}

#[repr(C)]
pub(super) struct IXmlNodeListVtbl {
    pub base: IInspectableVtbl,
    pub _length: RawFn,
    pub Item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
}
pub(super) struct IXmlNodeList;
// SAFETY: Matches `IXmlNodeList` (8 slots) in `Windows.Data.Xml.Dom`.
unsafe impl ComInterface for IXmlNodeList {
    type Vtbl = IXmlNodeListVtbl;
    const IID: Guid = Guid::from_u128(0x8c60ad77_83a4_4ec1_9c54_7ba429e13da6);
}

#[repr(C)]
pub(super) struct IXmlNodeSerializerVtbl {
    pub base: IInspectableVtbl,
    pub _get_xml: RawFn,
    pub InnerText: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _set_inner_text: RawFn,
}
pub(super) struct IXmlNodeSerializer;
// SAFETY: Matches `IXmlNodeSerializer` (9 slots) in `Windows.Data.Xml.Dom`.
unsafe impl ComInterface for IXmlNodeSerializer {
    type Vtbl = IXmlNodeSerializerVtbl;
    const IID: Guid = Guid::from_u128(0x5cc5b382_e6dd_4991_abef_06d8d2e7bd0c);
}

const _: () = {
    const P: usize = size_of::<usize>();
    assert!(size_of::<IToastNotificationManagerStaticsVtbl>() == 9 * P);
    assert!(offset_of!(IToastNotificationManagerStaticsVtbl, CreateToastNotifierWithId) == 7 * P);
    assert!(size_of::<IToastNotificationManagerStatics2Vtbl>() == 7 * P);
    assert!(size_of::<IToastNotificationHistoryVtbl>() == 13 * P);
    assert!(offset_of!(IToastNotificationHistoryVtbl, RemoveGroupWithId) == 7 * P);
    assert!(offset_of!(IToastNotificationHistoryVtbl, RemoveGroupedTagWithId) == 8 * P);
    assert!(size_of::<IToastNotificationHistory2Vtbl>() == 8 * P);
    assert!(offset_of!(IToastNotificationHistory2Vtbl, GetHistoryWithId) == 7 * P);
    assert!(size_of::<IToastNotifierVtbl>() == 12 * P);
    assert!(offset_of!(IToastNotifierVtbl, Show) == 6 * P);
    assert!(offset_of!(IToastNotifierVtbl, Setting) == 8 * P);
    assert!(size_of::<IToastNotificationFactoryVtbl>() == 7 * P);
    assert!(size_of::<IToastNotificationVtbl>() == 15 * P);
    assert!(offset_of!(IToastNotificationVtbl, Content) == 6 * P);
    assert!(offset_of!(IToastNotificationVtbl, SetExpirationTime) == 7 * P);
    assert!(offset_of!(IToastNotificationVtbl, Activated) == 11 * P);
    assert!(offset_of!(IToastNotificationVtbl, RemoveActivated) == 12 * P);
    assert!(size_of::<IToastNotification2Vtbl>() == 12 * P);
    assert!(offset_of!(IToastNotification2Vtbl, SetTag) == 6 * P);
    assert!(offset_of!(IToastNotification2Vtbl, Tag) == 7 * P);
    assert!(offset_of!(IToastNotification2Vtbl, SetGroup) == 8 * P);
    assert!(offset_of!(IToastNotification2Vtbl, Group) == 9 * P);
    assert!(size_of::<IToastActivatedEventArgsVtbl>() == 7 * P);
    assert!(size_of::<IToastActivatedEventArgs2Vtbl>() == 7 * P);
    assert!(size_of::<IPropertyValueStaticsVtbl>() == 45 * P);
    assert!(offset_of!(IPropertyValueStaticsVtbl, CreateDateTime) == 21 * P);
    assert!(size_of::<IPropertyValueVtbl>() == 45 * P);
    assert!(offset_of!(IPropertyValueVtbl, GetString) == 19 * P);
    assert!(size_of::<IReferenceDateTimeVtbl>() == 7 * P);
    assert!(size_of::<IIterableKvpVtbl>() == 7 * P);
    assert!(size_of::<IIteratorKvpVtbl>() == 10 * P);
    assert!(size_of::<IKeyValuePairVtbl>() == 8 * P);
    assert!(size_of::<IVectorViewToastVtbl>() == 10 * P);
    assert!(size_of::<IXmlDocumentVtbl>() == 23 * P);
    assert!(offset_of!(IXmlDocumentVtbl, GetElementsByTagName) == 16 * P);
    assert!(size_of::<IXmlDocumentIOVtbl>() == 9 * P);
    assert!(offset_of!(IXmlDocumentIOVtbl, LoadXml) == 6 * P);
    assert!(size_of::<IXmlNodeListVtbl>() == 8 * P);
    assert!(offset_of!(IXmlNodeListVtbl, Item) == 7 * P);
    assert!(size_of::<IXmlNodeSerializerVtbl>() == 9 * P);
    assert!(offset_of!(IXmlNodeSerializerVtbl, InnerText) == 7 * P);
};
