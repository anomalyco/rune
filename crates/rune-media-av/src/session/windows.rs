//! Windows `SystemMediaTransportControls` (SMTC) backend via WinRT on a dedicated MTA worker
//! thread, reusing `rune_core::com::winrt`.

#![allow(unsafe_code)]

mod artwork;
mod vtbl;

use self::artwork::{DisplaySnapshot, create_thumbnail};
use self::vtbl::{
    AUTO_REPEAT_LIST, AUTO_REPEAT_NONE, AUTO_REPEAT_TRACK, BUTTON_FAST_FORWARD, BUTTON_NEXT,
    BUTTON_PAUSE, BUTTON_PLAY, BUTTON_PREVIOUS, BUTTON_REWIND, BUTTON_STOP, EventRegistrationToken,
    IAutoRepeatModeChangeRequestedEventArgsVtbl, IID_AUTO_REPEAT_CHANGE_HANDLER,
    IID_BUTTON_PRESSED_HANDLER, IID_PLAYBACK_RATE_CHANGE_HANDLER, IID_POSITION_CHANGE_HANDLER,
    IMusicDisplayProperties, IMusicDisplayProperties2,
    IPlaybackPositionChangeRequestedEventArgsVtbl, IPlaybackRateChangeRequestedEventArgsVtbl,
    IRandomAccessStreamReference, ISystemMediaTransportControls, ISystemMediaTransportControls2,
    ISystemMediaTransportControlsButtonPressedEventArgsVtbl,
    ISystemMediaTransportControlsDisplayUpdater, ISystemMediaTransportControlsInterop,
    ISystemMediaTransportControlsTimelineProperties, PLAYBACK_STATUS_PAUSED,
    PLAYBACK_STATUS_PLAYING, PLAYBACK_STATUS_STOPPED, PLAYBACK_TYPE_MUSIC, TimeSpan,
};
use super::{
    ActionSet, CommandSink, MediaAction, MediaCommand, MediaPlayback, MediaPlaybackState,
    MediaRepeatMode, MediaSessionConfig, MediaSessionError, NowPlaying, SessionBackend,
    SkipIntervals,
};
use crate::lock::lock;
use core::ffi::c_void;
use core::ptr;
use rune_core::com::winrt::{
    RO_INIT_MULTITHREADED, TypedEventHandlerCom, ro_activate_instance, ro_get_activation_factory,
    ro_initialize, with_hstring_ref,
};
use rune_core::com::{ComInterface, ComPtr, ComResult, HResult};
use rune_win32::Win32::Foundation::{HWND, LPARAM};
use rune_win32::Win32::System::Threading::GetCurrentProcessId;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
};
use rune_win32::core::BOOL;
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;

const SMTC_CLASS: &str = "Windows.Media.SystemMediaTransportControls";
const TIMELINE_CLASS: &str = "Windows.Media.SystemMediaTransportControlsTimelineProperties";
const TICKS_PER_SEC: f64 = 10_000_000.0;

enum WorkerMsg {
    Actions(ActionSet),
    Metadata(Option<NowPlaying>),
    Playback(MediaPlayback),
    RepeatMode(MediaRepeatMode),
}

struct WindowsBackend {
    tx: Mutex<Option<mpsc::Sender<WorkerMsg>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

pub(super) fn is_supported() -> bool {
    true
}

pub(super) fn open(
    config: &MediaSessionConfig,
    sink: CommandSink,
) -> Result<Box<dyn SessionBackend>, MediaSessionError> {
    let hwnd_addr = resolve_hwnd(config.windows_hwnd).ok_or_else(|| {
        MediaSessionError::Unavailable(
            "no top-level window handle available for Windows SMTC".to_owned(),
        )
    })?;

    let (tx, rx) = mpsc::channel::<WorkerMsg>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), MediaSessionError>>(1);

    let handle = std::thread::Builder::new()
        .name("rune-smtc".into())
        .spawn(move || {
            let _ro = match ro_initialize(RO_INIT_MULTITHREADED) {
                Ok(guard) => guard,
                Err(hr) => {
                    let _res = ready_tx.send(Err(MediaSessionError::Backend(format!(
                        "RoInitialize failed: {hr:?}"
                    ))));
                    return;
                }
            };
            let hwnd: HWND = ptr::with_exposed_provenance_mut(hwnd_addr);
            let mut smtc = match SmtcState::new(hwnd, sink) {
                Ok(s) => s,
                Err(hr) => {
                    let _res = ready_tx.send(Err(MediaSessionError::Unavailable(format!(
                        "SystemMediaTransportControls unavailable: {hr:?}"
                    ))));
                    return;
                }
            };
            if ready_tx.send(Ok(())).is_err() {
                return;
            }
            while let Ok(msg) = rx.recv() {
                match msg {
                    WorkerMsg::Actions(actions) => smtc.apply_actions(actions),
                    WorkerMsg::Metadata(meta) => smtc.apply_metadata(meta.as_ref()),
                    WorkerMsg::Playback(playback) => smtc.apply_playback(playback),
                    WorkerMsg::RepeatMode(mode) => smtc.apply_repeat_mode(mode),
                }
            }
            // `smtc` drops before `_ro` so all COM references release prior to `RoUninitialize`.
            drop(smtc);
        })
        .map_err(|e| MediaSessionError::Backend(format!("failed to spawn SMTC worker: {e}")))?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Box::new(WindowsBackend {
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(handle)),
        })),
        Ok(Err(err)) => {
            let _res = handle.join();
            Err(err)
        }
        Err(_) => {
            let _res = handle.join();
            Err(MediaSessionError::Backend("SMTC worker exited during startup".to_owned()))
        }
    }
}

impl WindowsBackend {
    fn send(&self, msg: WorkerMsg) {
        if let Some(tx) = lock(&self.tx).as_ref() {
            let _res = tx.send(msg);
        }
    }
}

impl SessionBackend for WindowsBackend {
    fn set_actions(&self, actions: ActionSet, _intervals: SkipIntervals) {
        self.send(WorkerMsg::Actions(actions));
    }

    fn set_now_playing(&self, metadata: Option<&NowPlaying>) {
        self.send(WorkerMsg::Metadata(metadata.cloned()));
    }

    fn set_playback(&self, playback: MediaPlayback) {
        self.send(WorkerMsg::Playback(playback));
    }

    fn set_repeat_mode(&self, mode: MediaRepeatMode) {
        self.send(WorkerMsg::RepeatMode(mode));
    }
}

impl Drop for WindowsBackend {
    fn drop(&mut self) {
        lock(&self.tx).take();
        if let Some(handle) = lock(&self.worker).take() {
            let _res = handle.join();
        }
    }
}

struct SmtcState {
    controls: ComPtr<ISystemMediaTransportControls>,
    controls2: Option<ComPtr<ISystemMediaTransportControls2>>,
    sink: CommandSink,
    button_token: Option<EventRegistrationToken>,
    position_token: Option<EventRegistrationToken>,
    rate_token: Option<EventRegistrationToken>,
    repeat_token: Option<EventRegistrationToken>,
    duration: Option<f64>,
    display: Option<DisplaySnapshot>,
    thumbnail: Option<ComPtr<IRandomAccessStreamReference>>,
    playback: MediaPlayback,
    repeat_mode: MediaRepeatMode,
    actions: ActionSet,
}

impl SmtcState {
    fn new(hwnd: HWND, sink: CommandSink) -> ComResult<Self> {
        let interop = ro_get_activation_factory::<ISystemMediaTransportControlsInterop>(SMTC_CLASS)?;
        let mut raw = ptr::null_mut();
        // SAFETY: `interop` is a live `ISystemMediaTransportControlsInterop` and `hwnd` is a
        // process-owned top-level window handle.
        unsafe {
            (interop.vtbl().GetForWindow)(
                interop.as_raw(),
                hwnd,
                &ISystemMediaTransportControls::IID,
                &mut raw,
            )
        }
        .ok()?;
        // SAFETY: `GetForWindow` succeeded and transferred one owned reference.
        let controls = unsafe { ComPtr::<ISystemMediaTransportControls>::from_raw(raw) }
            .ok_or(HResult::E_NOINTERFACE)?;
        let controls2 = controls.query_interface::<ISystemMediaTransportControls2>().ok();

        let btn_sink = sink.clone();
        let on_button = move |_sender: *mut c_void, args: *mut c_void| -> ComResult<()> {
            if args.is_null() {
                return Ok(());
            }
            let mut button = -1i32;
            // SAFETY: `args` is a live `ISystemMediaTransportControlsButtonPressedEventArgs*`
            // supplied by WinRT for the duration of `Invoke`.
            let hr = unsafe {
                let vtbl =
                    *args.cast::<*const ISystemMediaTransportControlsButtonPressedEventArgsVtbl>();
                ((*vtbl).get_Button)(args, &mut button)
            };
            hr.ok()?;
            let actions = btn_sink.actions();
            let cmd = match button {
                BUTTON_PLAY => {
                    if actions.contains(MediaAction::Play) {
                        Some(MediaCommand::Play)
                    } else {
                        Some(MediaCommand::TogglePlayPause)
                    }
                }
                BUTTON_PAUSE => {
                    if actions.contains(MediaAction::Pause) {
                        Some(MediaCommand::Pause)
                    } else {
                        Some(MediaCommand::TogglePlayPause)
                    }
                }
                BUTTON_STOP => Some(MediaCommand::Stop),
                BUTTON_NEXT => Some(MediaCommand::NextTrack),
                BUTTON_PREVIOUS => Some(MediaCommand::PreviousTrack),
                BUTTON_FAST_FORWARD => Some(MediaCommand::SkipForward(None)),
                BUTTON_REWIND => Some(MediaCommand::SkipBackward(None)),
                _ => None,
            };
            if let Some(cmd) = cmd {
                btn_sink.push(cmd);
            }
            Ok(())
        };
        // SAFETY: `IID_BUTTON_PRESSED_HANDLER` is the exact parameterized IID for
        // `TypedEventHandler<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>`.
        let btn_handler = unsafe { TypedEventHandlerCom::create(IID_BUTTON_PRESSED_HANDLER, on_button) };
        let mut btn_tok = EventRegistrationToken::default();
        // SAFETY: `controls` and `btn_handler` are live COM interfaces matching `add_ButtonPressed`.
        let button_token = unsafe {
            (controls.vtbl().add_ButtonPressed)(controls.as_raw(), btn_handler.as_raw(), &mut btn_tok)
        }
        .ok()
        .ok()
        .map(|()| btn_tok);

        let position_token = controls2.as_ref().and_then(|c2| {
            let pos_sink = sink.clone();
            let on_pos = move |_sender: *mut c_void, args: *mut c_void| -> ComResult<()> {
                if args.is_null() {
                    return Ok(());
                }
                let mut span = TimeSpan::default();
                // SAFETY: `args` is a live `IPlaybackPositionChangeRequestedEventArgs*`
                // supplied by WinRT for the duration of `Invoke`.
                let hr = unsafe {
                    let vtbl = *args.cast::<*const IPlaybackPositionChangeRequestedEventArgsVtbl>();
                    ((*vtbl).get_RequestedPlaybackPosition)(args, &mut span)
                };
                hr.ok()?;
                if span.duration >= 0 {
                    pos_sink.push(MediaCommand::SeekTo((span.duration as f64) / TICKS_PER_SEC));
                }
                Ok(())
            };
            // SAFETY: `IID_POSITION_CHANGE_HANDLER` is the exact parameterized IID for
            // `TypedEventHandler<SystemMediaTransportControls, PlaybackPositionChangeRequestedEventArgs>`.
            let pos_handler =
                unsafe { TypedEventHandlerCom::create(IID_POSITION_CHANGE_HANDLER, on_pos) };
            let mut tok = EventRegistrationToken::default();
            // SAFETY: `c2` and `pos_handler` are live COM interfaces.
            unsafe {
                (c2.vtbl().add_PlaybackPositionChangeRequested)(
                    c2.as_raw(),
                    pos_handler.as_raw(),
                    &mut tok,
                )
            }
            .ok()
            .ok()
            .map(|()| tok)
        });

        let mut state = Self {
            controls,
            controls2,
            sink,
            button_token,
            position_token,
            rate_token: None,
            repeat_token: None,
            duration: None,
            display: None,
            thumbnail: None,
            playback: MediaPlayback::stopped(),
            repeat_mode: MediaRepeatMode::Off,
            actions: ActionSet::default(),
        };
        state.apply_actions(ActionSet::default());
        Ok(state)
    }

    fn apply_actions(&mut self, actions: ActionSet) {
        self.actions = actions;
        let v = self.controls.vtbl();
        let p = self.controls.as_raw();
        let can_play =
            actions.contains(MediaAction::Play) || actions.contains(MediaAction::TogglePlayPause);
        let can_pause =
            actions.contains(MediaAction::Pause) || actions.contains(MediaAction::TogglePlayPause);
        // SAFETY: `p` is a live `ISystemMediaTransportControls*` and WinRT `boolean` is `u8` (0/1).
        unsafe {
            let _res = (v.put_IsPlayEnabled)(p, u8::from(can_play));
            let _res = (v.put_IsPauseEnabled)(p, u8::from(can_pause));
            let _res = (v.put_IsStopEnabled)(p, u8::from(actions.contains(MediaAction::Stop)));
            let _res = (v.put_IsNextEnabled)(p, u8::from(actions.contains(MediaAction::NextTrack)));
            let _res = (v.put_IsPreviousEnabled)(
                p,
                u8::from(actions.contains(MediaAction::PreviousTrack)),
            );
            let _res = (v.put_IsFastForwardEnabled)(
                p,
                u8::from(actions.contains(MediaAction::SkipForward)),
            );
            let _res = (v.put_IsRewindEnabled)(
                p,
                u8::from(actions.contains(MediaAction::SkipBackward)),
            );
        }
        self.sync_rate_handler(actions.contains(MediaAction::PlaybackRate));
        self.sync_repeat_handler(actions.contains(MediaAction::Repeat));
        self.update_timeline();
    }

    fn sync_rate_handler(&mut self, enabled: bool) {
        let Some(c2) = &self.controls2 else {
            return;
        };
        if !enabled {
            if let Some(tok) = self.rate_token.take() {
                // SAFETY: `tok` was returned by `add_PlaybackRateChangeRequested` on `c2`.
                unsafe {
                    let _res =
                        (c2.vtbl().remove_PlaybackRateChangeRequested)(c2.as_raw(), tok);
                }
            }
            return;
        }
        if self.rate_token.is_some() {
            return;
        }
        let rate_sink = self.sink.clone();
        let on_rate = move |_sender: *mut c_void, args: *mut c_void| -> ComResult<()> {
            if args.is_null() {
                return Ok(());
            }
            let mut raw = 0.0_f64;
            // SAFETY: `args` is a live `IPlaybackRateChangeRequestedEventArgs*` supplied by WinRT
            // for the duration of `Invoke`.
            let hr = unsafe {
                let vtbl = *args.cast::<*const IPlaybackRateChangeRequestedEventArgsVtbl>();
                ((*vtbl).get_RequestedPlaybackRate)(args, &mut raw)
            };
            hr.ok()?;
            if raw == 0.0 {
                rate_sink.push_or_toggle(MediaCommand::Pause);
            } else if raw.is_finite() && raw > 0.0 {
                rate_sink.push(MediaCommand::SetPlaybackRate(raw as f32));
            }
            Ok(())
        };
        // SAFETY: `IID_PLAYBACK_RATE_CHANGE_HANDLER` is the exact parameterized IID for
        // `TypedEventHandler<SystemMediaTransportControls, PlaybackRateChangeRequestedEventArgs>`.
        let handler =
            unsafe { TypedEventHandlerCom::create(IID_PLAYBACK_RATE_CHANGE_HANDLER, on_rate) };
        let mut tok = EventRegistrationToken::default();
        // SAFETY: `c2` and `handler` are live COM interfaces matching
        // `add_PlaybackRateChangeRequested`.
        self.rate_token = unsafe {
            (c2.vtbl().add_PlaybackRateChangeRequested)(c2.as_raw(), handler.as_raw(), &mut tok)
        }
        .ok()
        .ok()
        .map(|()| tok);
    }

    fn sync_repeat_handler(&mut self, enabled: bool) {
        let Some(c2) = &self.controls2 else {
            return;
        };
        if !enabled {
            if let Some(tok) = self.repeat_token.take() {
                // SAFETY: `tok` was returned by `add_AutoRepeatModeChangeRequested` on `c2`.
                unsafe {
                    let _res =
                        (c2.vtbl().remove_AutoRepeatModeChangeRequested)(c2.as_raw(), tok);
                }
            }
            return;
        }
        if self.repeat_token.is_some() {
            return;
        }
        let repeat_sink = self.sink.clone();
        let on_repeat = move |_sender: *mut c_void, args: *mut c_void| -> ComResult<()> {
            if args.is_null() {
                return Ok(());
            }
            let mut raw = -1i32;
            // SAFETY: `args` is a live `IAutoRepeatModeChangeRequestedEventArgs*` supplied by
            // WinRT for the duration of `Invoke`.
            let hr = unsafe {
                let vtbl = *args.cast::<*const IAutoRepeatModeChangeRequestedEventArgsVtbl>();
                ((*vtbl).get_RequestedAutoRepeatMode)(args, &mut raw)
            };
            hr.ok()?;
            if let Some(mode) = repeat_mode_from_smtc(raw) {
                repeat_sink.push(MediaCommand::SetRepeatMode(mode));
            }
            Ok(())
        };
        // SAFETY: `IID_AUTO_REPEAT_CHANGE_HANDLER` is the exact parameterized IID for
        // `TypedEventHandler<SystemMediaTransportControls, AutoRepeatModeChangeRequestedEventArgs>`.
        let handler =
            unsafe { TypedEventHandlerCom::create(IID_AUTO_REPEAT_CHANGE_HANDLER, on_repeat) };
        let mut tok = EventRegistrationToken::default();
        // SAFETY: `c2` and `handler` are live COM interfaces matching
        // `add_AutoRepeatModeChangeRequested` and `put_AutoRepeatMode`.
        self.repeat_token = unsafe {
            let _res =
                (c2.vtbl().put_AutoRepeatMode)(c2.as_raw(), auto_repeat_mode(self.repeat_mode));
            (c2.vtbl().add_AutoRepeatModeChangeRequested)(c2.as_raw(), handler.as_raw(), &mut tok)
        }
        .ok()
        .ok()
        .map(|()| tok);
    }

    fn apply_repeat_mode(&mut self, mode: MediaRepeatMode) {
        self.repeat_mode = mode;
        if let Some(c2) = &self.controls2 {
            // SAFETY: `c2` is a live `ISystemMediaTransportControls2*`.
            unsafe {
                let _res = (c2.vtbl().put_AutoRepeatMode)(c2.as_raw(), auto_repeat_mode(mode));
            }
        }
    }

    fn apply_metadata(&mut self, metadata: Option<&NowPlaying>) {
        self.duration = metadata.and_then(|m| m.duration);
        let unchanged = match (self.display.as_ref(), metadata) {
            (None, None) => true,
            (Some(prev), Some(meta)) => prev.matches(meta),
            _ => false,
        };
        if unchanged {
            self.update_timeline();
            return;
        }
        let mut raw_updater = ptr::null_mut();
        // SAFETY: `self.controls` is a live `ISystemMediaTransportControls*`.
        if unsafe { (self.controls.vtbl().get_DisplayUpdater)(self.controls.as_raw(), &mut raw_updater) }
            .ok()
            .is_err()
        {
            return;
        }
        // SAFETY: `get_DisplayUpdater` succeeded and returned an owned reference.
        let Some(updater) = (unsafe {
            ComPtr::<ISystemMediaTransportControlsDisplayUpdater>::from_raw(raw_updater)
        }) else {
            return;
        };
        let Some(meta) = metadata else {
            self.display = None;
            self.thumbnail = None;
            // SAFETY: `updater` is a live `ISystemMediaTransportControlsDisplayUpdater*`.
            unsafe {
                let _res = (updater.vtbl().ClearAll)(updater.as_raw());
                let _res = (updater.vtbl().put_Thumbnail)(updater.as_raw(), ptr::null_mut());
                let _res = (updater.vtbl().Update)(updater.as_raw());
            }
            self.update_timeline();
            return;
        };
        let reuse_thumb =
            self.display.as_ref().is_some_and(|prev| prev.same_artwork(meta.artwork.as_ref()));
        if !reuse_thumb {
            self.thumbnail = meta.artwork.as_ref().and_then(create_thumbnail);
        }
        self.display = Some(DisplaySnapshot::from_now_playing(meta));
        let raw_thumb = self.thumbnail.as_ref().map_or(ptr::null_mut(), ComPtr::as_raw);
        // SAFETY: `updater` is live; setting `Type = Music` enables `get_MusicProperties`, and
        // `raw_thumb` is either null (clearing the cover) or a live `IRandomAccessStreamReference*`.
        unsafe {
            let _res = (updater.vtbl().ClearAll)(updater.as_raw());
            let _res = (updater.vtbl().put_Type)(updater.as_raw(), PLAYBACK_TYPE_MUSIC);
            let mut raw_music = ptr::null_mut();
            if (updater.vtbl().get_MusicProperties)(updater.as_raw(), &mut raw_music).ok().is_ok()
                && let Some(music) = ComPtr::<IMusicDisplayProperties>::from_raw(raw_music)
            {
                if let Some(title) = &meta.title {
                    put_hstring(music.as_raw(), title, music.vtbl().put_Title);
                }
                if let Some(artist) = &meta.artist {
                    put_hstring(music.as_raw(), artist, music.vtbl().put_Artist);
                }
                if let Some(album_artist) = &meta.album_artist {
                    put_hstring(music.as_raw(), album_artist, music.vtbl().put_AlbumArtist);
                }
                if let Ok(music2) = music.query_interface::<IMusicDisplayProperties2>() {
                    if let Some(album) = &meta.album {
                        put_hstring(music2.as_raw(), album, music2.vtbl().put_AlbumTitle);
                    }
                    if let Some(track) = meta.track_number {
                        let _res = (music2.vtbl().put_TrackNumber)(music2.as_raw(), track);
                    }
                }
            }
            let _res = (updater.vtbl().put_Thumbnail)(updater.as_raw(), raw_thumb);
            let _res = (updater.vtbl().Update)(updater.as_raw());
            let _res = (self.controls.vtbl().put_IsEnabled)(self.controls.as_raw(), 1);
        }
        self.update_timeline();
    }

    fn apply_playback(&mut self, playback: MediaPlayback) {
        self.playback = playback;
        let status = playback_status(playback.state);
        let enabled = playback.state != MediaPlaybackState::Stopped;
        // SAFETY: `self.controls` is a live `ISystemMediaTransportControls*`.
        unsafe {
            let _res = (self.controls.vtbl().put_IsEnabled)(self.controls.as_raw(), u8::from(enabled));
            let _res = (self.controls.vtbl().put_PlaybackStatus)(self.controls.as_raw(), status);
            if let Some(c2) = &self.controls2 {
                let _res = (c2.vtbl().put_PlaybackRate)(c2.as_raw(), playback.effective_rate());
            }
        }
        self.update_timeline();
    }

    fn update_timeline(&self) {
        let Some(c2) = &self.controls2 else {
            return;
        };
        let Ok(props) =
            ro_activate_instance::<ISystemMediaTransportControlsTimelineProperties>(TIMELINE_CLASS)
        else {
            return;
        };
        let end = secs_to_timespan(self.duration.unwrap_or(0.0));
        let pos_secs = match self.duration {
            Some(dur) => self.playback.position.clamp(0.0, dur),
            None => self.playback.position.max(0.0),
        };
        let pos = secs_to_timespan(pos_secs);
        let max_seek = if self.actions.contains(MediaAction::SeekTo) {
            end
        } else {
            TimeSpan::default()
        };
        // SAFETY: `props` and `c2` are live WinRT COM interfaces.
        unsafe {
            let v = props.vtbl();
            let p = props.as_raw();
            let _res = (v.put_StartTime)(p, TimeSpan::default());
            let _res = (v.put_EndTime)(p, end);
            let _res = (v.put_MinSeekTime)(p, TimeSpan::default());
            let _res = (v.put_MaxSeekTime)(p, max_seek);
            let _res = (v.put_Position)(p, pos);
            let _res = (c2.vtbl().UpdateTimelineProperties)(c2.as_raw(), p);
        }
    }
}

impl Drop for SmtcState {
    fn drop(&mut self) {
        // SAFETY: Unregisters tokens obtained from the same live COM interfaces before release.
        unsafe {
            if let Some(tok) = self.button_token.take() {
                let _res = (self.controls.vtbl().remove_ButtonPressed)(self.controls.as_raw(), tok);
            }
            if let (Some(c2), Some(tok)) = (&self.controls2, self.position_token.take()) {
                let _res = (c2.vtbl().remove_PlaybackPositionChangeRequested)(c2.as_raw(), tok);
            }
            if let (Some(c2), Some(tok)) = (&self.controls2, self.rate_token.take()) {
                let _res = (c2.vtbl().remove_PlaybackRateChangeRequested)(c2.as_raw(), tok);
            }
            if let (Some(c2), Some(tok)) = (&self.controls2, self.repeat_token.take()) {
                let _res = (c2.vtbl().remove_AutoRepeatModeChangeRequested)(c2.as_raw(), tok);
            }
            let _res = (self.controls.vtbl().put_PlaybackStatus)(
                self.controls.as_raw(),
                PLAYBACK_STATUS_STOPPED,
            );
            let _res = (self.controls.vtbl().put_IsEnabled)(self.controls.as_raw(), 0);
        }
    }
}

/// # Safety
/// `this` must be a live COM object matching `setter`.
unsafe fn put_hstring(
    this: *mut c_void,
    value: &str,
    setter: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
) {
    let _res = with_hstring_ref(value, |hstr| {
        // SAFETY: caller guarantees `this` matches `setter` and `hstr` is valid for the call.
        unsafe { setter(this, hstr) }.ok()
    });
}

pub(super) const fn playback_status(state: MediaPlaybackState) -> i32 {
    match state {
        // Report buffering as `Playing` (with `PlaybackRate` = 0.0) so SMTC keeps the pause button,
        // routes play/pause to `Pause`, and freezes the position clock during a stall.
        MediaPlaybackState::Playing | MediaPlaybackState::Buffering => PLAYBACK_STATUS_PLAYING,
        MediaPlaybackState::Paused => PLAYBACK_STATUS_PAUSED,
        MediaPlaybackState::Stopped => PLAYBACK_STATUS_STOPPED,
    }
}

pub(super) const fn auto_repeat_mode(mode: MediaRepeatMode) -> i32 {
    match mode {
        MediaRepeatMode::Off => AUTO_REPEAT_NONE,
        MediaRepeatMode::One => AUTO_REPEAT_TRACK,
        MediaRepeatMode::All => AUTO_REPEAT_LIST,
    }
}

pub(super) const fn repeat_mode_from_smtc(raw: i32) -> Option<MediaRepeatMode> {
    match raw {
        AUTO_REPEAT_NONE => Some(MediaRepeatMode::Off),
        AUTO_REPEAT_TRACK => Some(MediaRepeatMode::One),
        AUTO_REPEAT_LIST => Some(MediaRepeatMode::All),
        _ => None,
    }
}

fn secs_to_timespan(secs: f64) -> TimeSpan {
    if !secs.is_finite() || secs <= 0.0 {
        return TimeSpan::default();
    }
    let ticks = secs * TICKS_PER_SEC;
    let duration = if ticks >= i64::MAX as f64 { i64::MAX } else { ticks.round() as i64 };
    TimeSpan { duration }
}

fn resolve_hwnd(explicit: Option<isize>) -> Option<usize> {
    if let Some(raw) = explicit
        && raw != 0
    {
        return Some(raw as usize);
    }
    // SAFETY: `GetCurrentProcessId` has no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: `GetActiveWindow` has no preconditions; ownership is verified below.
    let active = unsafe { GetActiveWindow() };
    if !active.is_null() && hwnd_belongs_to(active, pid) {
        return Some(active.expose_provenance());
    }
    // SAFETY: `GetForegroundWindow` has no preconditions; ownership is verified below.
    let fg = unsafe { GetForegroundWindow() };
    if !fg.is_null() && hwnd_belongs_to(fg, pid) {
        return Some(fg.expose_provenance());
    }
    struct Search {
        pid: u32,
        found: usize,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ptr = ptr::with_exposed_provenance_mut::<Search>(lparam as usize);
        // SAFETY: `lparam` was exposed from the stack-allocated `Search` in `resolve_hwnd` and
        // `EnumWindows` invokes `visit` synchronously before returning.
        let search = unsafe { &mut *ptr };
        // SAFETY: `IsWindowVisible` safely queries any non-null `HWND`.
        if !hwnd.is_null()
            && hwnd_belongs_to(hwnd, search.pid)
            && unsafe { IsWindowVisible(hwnd) } != 0
        {
            search.found = hwnd.expose_provenance();
            return 0;
        }
        1
    }
    let mut search = Search { pid, found: 0 };
    // SAFETY: `visit` runs synchronously and borrows `search` only for the duration of the call.
    unsafe {
        let _res = EnumWindows(Some(visit), (&raw mut search).expose_provenance() as LPARAM);
    }
    (search.found != 0).then_some(search.found)
}

fn hwnd_belongs_to(hwnd: HWND, pid: u32) -> bool {
    let mut owner = 0u32;
    // SAFETY: `hwnd` is non-null and `owner` is a valid writable `u32`.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut owner);
    }
    owner == pid
}
