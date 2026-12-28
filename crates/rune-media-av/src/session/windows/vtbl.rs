//! `#[repr(C)]` WinRT vtable layouts for `Windows.Media.SystemMediaTransportControls` and
//! `ISystemMediaTransportControlsInterop`.
//!
//! IIDs and slot counts match Windows SDK `10.0.26100.0` (`systemmediatransportcontrolsinterop.h`,
//! `windows.media.h`, `windows.storage.streams.h`, and `windows.foundation.h`).

#![allow(non_snake_case, dead_code)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use rune_core::com::{ComInterface, Guid, HResult, IInspectableVtbl};
use rune_win32::Win32::Foundation::HWND;

type RawFn = *const c_void;

/// WinRT `EventRegistrationToken`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct EventRegistrationToken {
    pub value: i64,
}

/// WinRT `Windows.Foundation.TimeSpan` (100-nanosecond ticks).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct TimeSpan {
    pub duration: i64,
}

/// `Windows.Media.MediaPlaybackStatus`.
pub(super) const PLAYBACK_STATUS_STOPPED: i32 = 2;
pub(super) const PLAYBACK_STATUS_PLAYING: i32 = 3;
pub(super) const PLAYBACK_STATUS_PAUSED: i32 = 4;

/// `Windows.Media.MediaPlaybackType::Music`.
pub(super) const PLAYBACK_TYPE_MUSIC: i32 = 1;

/// `Windows.Media.MediaPlaybackAutoRepeatMode`.
pub(super) const AUTO_REPEAT_NONE: i32 = 0;
pub(super) const AUTO_REPEAT_TRACK: i32 = 1;
pub(super) const AUTO_REPEAT_LIST: i32 = 2;

/// `Windows.Media.SystemMediaTransportControlsButton`.
pub(super) const BUTTON_PLAY: i32 = 0;
pub(super) const BUTTON_PAUSE: i32 = 1;
pub(super) const BUTTON_STOP: i32 = 2;
pub(super) const BUTTON_FAST_FORWARD: i32 = 4;
pub(super) const BUTTON_REWIND: i32 = 5;
pub(super) const BUTTON_NEXT: i32 = 6;
pub(super) const BUTTON_PREVIOUS: i32 = 7;

/// `ITypedEventHandler<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>`.
pub(super) const IID_BUTTON_PRESSED_HANDLER: Guid =
    Guid::from_u128(0x0557e996_7b23_5bae_aa81_ea0d671143a4);

/// `ITypedEventHandler<SystemMediaTransportControls, PlaybackPositionChangeRequestedEventArgs>`.
pub(super) const IID_POSITION_CHANGE_HANDLER: Guid =
    Guid::from_u128(0x44e34f15_bdc0_50a7_ace4_39e91fb753f1);

/// `ITypedEventHandler<SystemMediaTransportControls, PlaybackRateChangeRequestedEventArgs>`.
pub(super) const IID_PLAYBACK_RATE_CHANGE_HANDLER: Guid =
    Guid::from_u128(0x15eb0182_6366_5b9f_bd8c_8ab4fa9d7cd9);

/// `ITypedEventHandler<SystemMediaTransportControls, AutoRepeatModeChangeRequestedEventArgs>`.
pub(super) const IID_AUTO_REPEAT_CHANGE_HANDLER: Guid =
    Guid::from_u128(0xa6214bde_02d5_55b3_ab0d_c6031be70da1);

#[repr(C)]
pub(super) struct ISystemMediaTransportControlsInteropVtbl {
    pub base: IInspectableVtbl,
    pub GetForWindow:
        unsafe extern "system" fn(*mut c_void, HWND, *const Guid, *mut *mut c_void) -> HResult,
}
pub(super) struct ISystemMediaTransportControlsInterop;
// SAFETY: Matches `ISystemMediaTransportControlsInterop` (7 slots) in Windows SDK 10.0.26100.0.
unsafe impl ComInterface for ISystemMediaTransportControlsInterop {
    type Vtbl = ISystemMediaTransportControlsInteropVtbl;
    const IID: Guid = Guid::from_u128(0xddb0472d_c911_4a1f_86d9_dc3d71a95f5a);
}

#[repr(C)]
pub(super) struct ISystemMediaTransportControlsVtbl {
    pub base: IInspectableVtbl,
    pub _get_playback_status: RawFn,
    pub put_PlaybackStatus: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub get_DisplayUpdater: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _get_sound_level: RawFn,
    pub _get_is_enabled: RawFn,
    pub put_IsEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _get_is_play_enabled: RawFn,
    pub put_IsPlayEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _get_is_stop_enabled: RawFn,
    pub put_IsStopEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _get_is_pause_enabled: RawFn,
    pub put_IsPauseEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _get_is_record_enabled: RawFn,
    pub _put_is_record_enabled: RawFn,
    pub _get_is_fast_forward_enabled: RawFn,
    pub put_IsFastForwardEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _get_is_rewind_enabled: RawFn,
    pub put_IsRewindEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _get_is_previous_enabled: RawFn,
    pub put_IsPreviousEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _get_is_next_enabled: RawFn,
    pub put_IsNextEnabled: unsafe extern "system" fn(*mut c_void, u8) -> HResult,
    pub _channel_slots: [RawFn; 4],
    pub add_ButtonPressed: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut EventRegistrationToken,
    ) -> HResult,
    pub remove_ButtonPressed:
        unsafe extern "system" fn(*mut c_void, EventRegistrationToken) -> HResult,
    pub _property_changed: [RawFn; 2],
}
pub(super) struct ISystemMediaTransportControls;
// SAFETY: Matches `ISystemMediaTransportControls` (36 slots) in `windows.media.h`.
unsafe impl ComInterface for ISystemMediaTransportControls {
    type Vtbl = ISystemMediaTransportControlsVtbl;
    const IID: Guid = Guid::from_u128(0x99fa3ff4_1742_42a6_902e_087d41f965ec);
}

#[repr(C)]
pub(super) struct ISystemMediaTransportControls2Vtbl {
    pub base: IInspectableVtbl,
    pub _get_auto_repeat_mode: RawFn,
    pub put_AutoRepeatMode: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub _shuffle: [RawFn; 2],
    pub _get_playback_rate: RawFn,
    pub put_PlaybackRate: unsafe extern "system" fn(*mut c_void, f64) -> HResult,
    pub UpdateTimelineProperties: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub add_PlaybackPositionChangeRequested: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut EventRegistrationToken,
    ) -> HResult,
    pub remove_PlaybackPositionChangeRequested:
        unsafe extern "system" fn(*mut c_void, EventRegistrationToken) -> HResult,
    pub add_PlaybackRateChangeRequested: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut EventRegistrationToken,
    ) -> HResult,
    pub remove_PlaybackRateChangeRequested:
        unsafe extern "system" fn(*mut c_void, EventRegistrationToken) -> HResult,
    pub _shuffle_events: [RawFn; 2],
    pub add_AutoRepeatModeChangeRequested: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *mut EventRegistrationToken,
    ) -> HResult,
    pub remove_AutoRepeatModeChangeRequested:
        unsafe extern "system" fn(*mut c_void, EventRegistrationToken) -> HResult,
}
pub(super) struct ISystemMediaTransportControls2;
// SAFETY: Matches `ISystemMediaTransportControls2` (21 slots) in `windows.media.h`.
unsafe impl ComInterface for ISystemMediaTransportControls2 {
    type Vtbl = ISystemMediaTransportControls2Vtbl;
    const IID: Guid = Guid::from_u128(0xea98d2f6_7f3c_4af2_a586_72889808efb1);
}

#[repr(C)]
pub(super) struct ISystemMediaTransportControlsDisplayUpdaterVtbl {
    pub base: IInspectableVtbl,
    pub _get_type: RawFn,
    pub put_Type: unsafe extern "system" fn(*mut c_void, i32) -> HResult,
    pub _app_media_id_and_get_thumb: [RawFn; 3],
    pub put_Thumbnail: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub get_MusicProperties: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _video_image_copy: [RawFn; 3],
    pub ClearAll: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub Update: unsafe extern "system" fn(*mut c_void) -> HResult,
}
pub(super) struct ISystemMediaTransportControlsDisplayUpdater;
// SAFETY: Matches `ISystemMediaTransportControlsDisplayUpdater` (18 slots) in `windows.media.h`.
unsafe impl ComInterface for ISystemMediaTransportControlsDisplayUpdater {
    type Vtbl = ISystemMediaTransportControlsDisplayUpdaterVtbl;
    const IID: Guid = Guid::from_u128(0x8abbc53e_fa55_4ecf_ad8e_c984e5dd1550);
}

#[repr(C)]
pub(super) struct IMusicDisplayPropertiesVtbl {
    pub base: IInspectableVtbl,
    pub _get_title: RawFn,
    pub put_Title: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _get_album_artist: RawFn,
    pub put_AlbumArtist: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _get_artist: RawFn,
    pub put_Artist: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}
pub(super) struct IMusicDisplayProperties;
// SAFETY: Matches `IMusicDisplayProperties` (12 slots) in `windows.media.h`.
unsafe impl ComInterface for IMusicDisplayProperties {
    type Vtbl = IMusicDisplayPropertiesVtbl;
    const IID: Guid = Guid::from_u128(0x6bbf0c59_d0a0_4d26_92a0_f978e1d18e7b);
}

#[repr(C)]
pub(super) struct IMusicDisplayProperties2Vtbl {
    pub base: IInspectableVtbl,
    pub _get_album_title: RawFn,
    pub put_AlbumTitle: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _get_track_number: RawFn,
    pub put_TrackNumber: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub _get_genres: RawFn,
}
pub(super) struct IMusicDisplayProperties2;
// SAFETY: Matches `IMusicDisplayProperties2` (11 slots) in `windows.media.h`.
unsafe impl ComInterface for IMusicDisplayProperties2 {
    type Vtbl = IMusicDisplayProperties2Vtbl;
    const IID: Guid = Guid::from_u128(0x00368462_97d3_44b9_b00f_008afcefaf18);
}

#[repr(C)]
pub(super) struct ISystemMediaTransportControlsButtonPressedEventArgsVtbl {
    pub base: IInspectableVtbl,
    pub get_Button: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
}

#[repr(C)]
pub(super) struct IPlaybackPositionChangeRequestedEventArgsVtbl {
    pub base: IInspectableVtbl,
    pub get_RequestedPlaybackPosition:
        unsafe extern "system" fn(*mut c_void, *mut TimeSpan) -> HResult,
}

#[repr(C)]
pub(super) struct IPlaybackRateChangeRequestedEventArgsVtbl {
    pub base: IInspectableVtbl,
    pub get_RequestedPlaybackRate: unsafe extern "system" fn(*mut c_void, *mut f64) -> HResult,
}

#[repr(C)]
pub(super) struct IAutoRepeatModeChangeRequestedEventArgsVtbl {
    pub base: IInspectableVtbl,
    pub get_RequestedAutoRepeatMode: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult,
}

#[repr(C)]
pub(super) struct ISystemMediaTransportControlsTimelinePropertiesVtbl {
    pub base: IInspectableVtbl,
    pub _get_start: RawFn,
    pub put_StartTime: unsafe extern "system" fn(*mut c_void, TimeSpan) -> HResult,
    pub _get_end: RawFn,
    pub put_EndTime: unsafe extern "system" fn(*mut c_void, TimeSpan) -> HResult,
    pub _get_min_seek: RawFn,
    pub put_MinSeekTime: unsafe extern "system" fn(*mut c_void, TimeSpan) -> HResult,
    pub _get_max_seek: RawFn,
    pub put_MaxSeekTime: unsafe extern "system" fn(*mut c_void, TimeSpan) -> HResult,
    pub _get_position: RawFn,
    pub put_Position: unsafe extern "system" fn(*mut c_void, TimeSpan) -> HResult,
}
pub(super) struct ISystemMediaTransportControlsTimelineProperties;
// SAFETY: Matches `ISystemMediaTransportControlsTimelineProperties` (16 slots) in `windows.media.h`.
unsafe impl ComInterface for ISystemMediaTransportControlsTimelineProperties {
    type Vtbl = ISystemMediaTransportControlsTimelinePropertiesVtbl;
    const IID: Guid = Guid::from_u128(0x5125316a_c3a2_475b_8507_93534dc88f15);
}

#[repr(C)]
pub(super) struct IRandomAccessStreamVtbl {
    pub base: IInspectableVtbl,
    pub get_Size: unsafe extern "system" fn(*mut c_void, *mut u64) -> HResult,
    pub _rest: [RawFn; 8],
}
pub(super) struct IRandomAccessStream;
// SAFETY: Matches `IRandomAccessStream` (15 slots) in `windows.storage.streams.h`.
unsafe impl ComInterface for IRandomAccessStream {
    type Vtbl = IRandomAccessStreamVtbl;
    const IID: Guid = Guid::from_u128(0x905a0fe1_bc53_11df_8c49_001e4fc686da);
}

#[repr(C)]
pub(super) struct IRandomAccessStreamReferenceVtbl {
    pub base: IInspectableVtbl,
    pub _open_read_async: RawFn,
}
pub(super) struct IRandomAccessStreamReference;
// SAFETY: Matches `IRandomAccessStreamReference` (7 slots) in `windows.storage.streams.h`.
unsafe impl ComInterface for IRandomAccessStreamReference {
    type Vtbl = IRandomAccessStreamReferenceVtbl;
    const IID: Guid = Guid::from_u128(0x33ee3134_1dd6_4e3a_8067_d1c162e8642b);
}

#[repr(C)]
pub(super) struct IRandomAccessStreamReferenceStaticsVtbl {
    pub base: IInspectableVtbl,
    pub _create_from_file: RawFn,
    pub CreateFromUri:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
    pub CreateFromStream:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
}
pub(super) struct IRandomAccessStreamReferenceStatics;
// SAFETY: Matches `IRandomAccessStreamReferenceStatics` (9 slots) in `windows.storage.streams.h`.
unsafe impl ComInterface for IRandomAccessStreamReferenceStatics {
    type Vtbl = IRandomAccessStreamReferenceStaticsVtbl;
    const IID: Guid = Guid::from_u128(0x857309dc_3fbf_4e7d_986f_ef3b1a07a964);
}

#[repr(C)]
pub(super) struct IUriRuntimeClassFactoryVtbl {
    pub base: IInspectableVtbl,
    pub CreateUri:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
    pub _create_with_relative_uri: RawFn,
}
pub(super) struct IUriRuntimeClassFactory;
// SAFETY: Matches `IUriRuntimeClassFactory` (8 slots) in `windows.foundation.h`.
unsafe impl ComInterface for IUriRuntimeClassFactory {
    type Vtbl = IUriRuntimeClassFactoryVtbl;
    const IID: Guid = Guid::from_u128(0x44a9796f_723e_4fdf_a218_033e75b0c084);
}

const P: usize = size_of::<usize>();
const _: () = {
    assert!(size_of::<ISystemMediaTransportControlsInteropVtbl>() == 7 * P);
    assert!(size_of::<ISystemMediaTransportControlsVtbl>() == 36 * P);
    assert!(offset_of!(ISystemMediaTransportControlsVtbl, put_PlaybackStatus) == 7 * P);
    assert!(offset_of!(ISystemMediaTransportControlsVtbl, put_IsEnabled) == 11 * P);
    assert!(offset_of!(ISystemMediaTransportControlsVtbl, put_IsNextEnabled) == 27 * P);
    assert!(offset_of!(ISystemMediaTransportControlsVtbl, add_ButtonPressed) == 32 * P);
    assert!(offset_of!(ISystemMediaTransportControlsVtbl, remove_ButtonPressed) == 33 * P);
    assert!(size_of::<ISystemMediaTransportControls2Vtbl>() == 21 * P);
    assert!(offset_of!(ISystemMediaTransportControls2Vtbl, put_AutoRepeatMode) == 7 * P);
    assert!(offset_of!(ISystemMediaTransportControls2Vtbl, put_PlaybackRate) == 11 * P);
    assert!(offset_of!(ISystemMediaTransportControls2Vtbl, UpdateTimelineProperties) == 12 * P);
    assert!(
        offset_of!(ISystemMediaTransportControls2Vtbl, add_PlaybackPositionChangeRequested)
            == 13 * P
    );
    assert!(
        offset_of!(ISystemMediaTransportControls2Vtbl, add_AutoRepeatModeChangeRequested)
            == 19 * P
    );
    assert!(
        offset_of!(ISystemMediaTransportControls2Vtbl, remove_AutoRepeatModeChangeRequested)
            == 20 * P
    );
    assert!(
        offset_of!(ISystemMediaTransportControls2Vtbl, add_PlaybackRateChangeRequested) == 15 * P
    );
    assert!(
        offset_of!(ISystemMediaTransportControls2Vtbl, remove_PlaybackRateChangeRequested)
            == 16 * P
    );
    assert!(size_of::<IPlaybackRateChangeRequestedEventArgsVtbl>() == 7 * P);
    assert!(size_of::<IAutoRepeatModeChangeRequestedEventArgsVtbl>() == 7 * P);
    assert!(size_of::<ISystemMediaTransportControlsDisplayUpdaterVtbl>() == 18 * P);
    assert!(offset_of!(ISystemMediaTransportControlsDisplayUpdaterVtbl, put_Thumbnail) == 11 * P);
    assert!(
        offset_of!(ISystemMediaTransportControlsDisplayUpdaterVtbl, get_MusicProperties) == 12 * P
    );
    assert!(offset_of!(ISystemMediaTransportControlsDisplayUpdaterVtbl, ClearAll) == 16 * P);
    assert!(offset_of!(ISystemMediaTransportControlsDisplayUpdaterVtbl, Update) == 17 * P);
    assert!(size_of::<IMusicDisplayPropertiesVtbl>() == 12 * P);
    assert!(size_of::<IMusicDisplayProperties2Vtbl>() == 11 * P);
    assert!(size_of::<ISystemMediaTransportControlsButtonPressedEventArgsVtbl>() == 7 * P);
    assert!(size_of::<IPlaybackPositionChangeRequestedEventArgsVtbl>() == 7 * P);
    assert!(size_of::<ISystemMediaTransportControlsTimelinePropertiesVtbl>() == 16 * P);
    assert!(size_of::<IRandomAccessStreamVtbl>() == 15 * P);
    assert!(offset_of!(IRandomAccessStreamVtbl, get_Size) == 6 * P);
    assert!(size_of::<IRandomAccessStreamReferenceVtbl>() == 7 * P);
    assert!(size_of::<IRandomAccessStreamReferenceStaticsVtbl>() == 9 * P);
    assert!(offset_of!(IRandomAccessStreamReferenceStaticsVtbl, CreateFromUri) == 7 * P);
    assert!(offset_of!(IRandomAccessStreamReferenceStaticsVtbl, CreateFromStream) == 8 * P);
    assert!(size_of::<IUriRuntimeClassFactoryVtbl>() == 8 * P);
    assert!(offset_of!(IUriRuntimeClassFactoryVtbl, CreateUri) == 6 * P);
};
