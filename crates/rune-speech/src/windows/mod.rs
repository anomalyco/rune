//! Windows SAPI 5 text-to-speech backend on a dedicated lazy STA worker thread.

#![allow(unsafe_code)]

mod com;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use rune_win32::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, S_FALSE, S_OK, WAIT_FAILED,
};
use rune_win32::Win32::Globalization::LCIDToLocaleName;
use rune_win32::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use rune_win32::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage,
};

use crate::machine::{SpeechBackend, SpeechSink};
use crate::model::{
    SpeechError, SpeechOptions, SpeechVoice, SpeechVoiceQuality, UtteranceId,
};
use crate::utf16::{SapiXml, Utf16Map};

use self::com::{
    CLSID_SP_OBJECT_TOKEN_CATEGORY, CLSID_SP_VOICE, ComPtr, IEnumSpObjectTokens, ISpDataKey,
    ISpDataKeyVtbl, ISpObjectToken, ISpObjectTokenCategory, ISpVoice, SPCAT_ONECORE_VOICES,
    SPCAT_VOICES, SPEI_END_INPUT_STREAM, SPEI_SENTENCE_BOUNDARY, SPEI_START_INPUT_STREAM,
    SPEI_WORD_BOUNDARY, SPF_ASYNC, SPF_IS_NOT_XML, SPF_IS_XML, SPF_PURGEBEFORESPEAK, SpEvent,
    co_create_com, spfei, take_co_pwstr, to_wide,
};

struct WinEvent(HANDLE);

// SAFETY: Win32 event `HANDLE`s can be signaled (`SetEvent`) from any thread.
unsafe impl Send for WinEvent {}
// SAFETY: `SetEvent` is thread-safe in Win32.
unsafe impl Sync for WinEvent {}

impl WinEvent {
    fn new() -> Option<Self> {
        // SAFETY: Auto-reset unnamed Win32 event with default security attributes.
        let h = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        (!h.is_null()).then(|| Self(h))
    }

    fn signal(&self) {
        // SAFETY: `self.0` is a live Win32 event handle owned by this wrapper.
        unsafe {
            let _ok = SetEvent(self.0) != 0;
        }
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateEventW` and is closed once on drop.
        unsafe {
            let _ok = CloseHandle(self.0) != 0;
        }
    }
}

enum WinCmd {
    Speak { id: UtteranceId, text: String, options: SpeechOptions },
    Pause,
    Resume,
    Stop,
    RefreshVoices,
    Shutdown,
}

struct StaHandle {
    available: bool,
    wake: Arc<WinEvent>,
    cmds: Arc<Mutex<VecDeque<WinCmd>>>,
    thread: Option<JoinHandle<()>>,
}

pub(crate) struct WindowsBackend {
    sink: SpeechSink,
    voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
    voices_loaded: AtomicBool,
    worker: Mutex<Option<StaHandle>>,
}

impl WindowsBackend {
    #[allow(clippy::new_ret_no_self)]
    pub(crate) fn new(sink: SpeechSink) -> Arc<dyn SpeechBackend> {
        Arc::new(Self {
            sink,
            voices: Arc::new(Mutex::new(Arc::from([]))),
            voices_loaded: AtomicBool::new(false),
            worker: Mutex::new(None),
        })
    }

    fn ensure_started(&self) -> bool {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = guard.as_ref() {
            return h.available;
        }
        let Some(wake) = WinEvent::new() else {
            return false;
        };
        let wake = Arc::new(wake);
        let cmds = Arc::new(Mutex::new(VecDeque::new()));
        let (init_tx, init_rx) = mpsc::sync_channel::<bool>(1);

        let w_wake = wake.clone();
        let w_cmds = cmds.clone();
        let w_sink = self.sink.clone();
        let w_voices = self.voices.clone();
        let spawn = thread::Builder::new().name("rune-speech-sapi".into()).spawn(move || {
            sta_thread_main(w_wake, w_cmds, w_sink, w_voices, init_tx);
        });
        let Ok(thread) = spawn else {
            return false;
        };
        let available = init_rx.recv().unwrap_or(false);
        *guard = Some(StaHandle { available, wake, cmds, thread: Some(thread) });
        self.voices_loaded.store(true, Ordering::Release);
        available
    }

    fn send_cmd(&self, cmd: WinCmd) -> bool {
        let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = guard.as_ref() else {
            return false;
        };
        if !h.available {
            return false;
        }
        h.cmds.lock().unwrap_or_else(|e| e.into_inner()).push_back(cmd);
        h.wake.signal();
        true
    }
}

impl SpeechBackend for WindowsBackend {
    fn is_available(&self) -> bool {
        self.ensure_started()
    }

    fn voices(&self) -> Arc<[SpeechVoice]> {
        let _started = self.ensure_started();
        self.voices_loaded.store(true, Ordering::Release);
        self.voices.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn voices_loaded(&self) -> bool {
        self.voices_loaded.load(Ordering::Acquire)
    }

    fn refresh_voices(&self) {
        if self.ensure_started() {
            let _sent = self.send_cmd(WinCmd::RefreshVoices);
        }
    }

    fn speak_utterance(
        &self,
        id: UtteranceId,
        text: &str,
        options: &SpeechOptions,
    ) -> Result<(), SpeechError> {
        if !self.ensure_started() {
            return Err(SpeechError::Unavailable("Windows SAPI 5 is unavailable".into()));
        }
        if self.send_cmd(WinCmd::Speak {
            id,
            text: text.to_owned(),
            options: options.clone(),
        }) {
            Ok(())
        } else {
            Err(SpeechError::Unavailable("Windows SAPI 5 worker is unavailable".into()))
        }
    }

    fn pause(&self) -> Result<(), SpeechError> {
        if self.send_cmd(WinCmd::Pause) {
            Ok(())
        } else {
            Err(SpeechError::Unavailable("Windows SAPI 5 worker is not running".into()))
        }
    }

    fn resume(&self) -> Result<(), SpeechError> {
        if self.send_cmd(WinCmd::Resume) {
            Ok(())
        } else {
            Err(SpeechError::Unavailable("Windows SAPI 5 worker is not running".into()))
        }
    }

    fn stop(&self) {
        let _sent = self.send_cmd(WinCmd::Stop);
    }

    fn shutdown(&self) {
        let taken = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(mut handle) = taken else {
            return;
        };
        handle
            .cmds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(WinCmd::Shutdown);
        handle.wake.signal();
        if let Some(thread) = handle.thread.take() {
            if thread.thread().id() != thread::current().id() {
                let _ok = thread.join().is_ok();
            }
        }
    }
}

enum OffsetMapper {
    Plain(Utf16Map),
    Xml(SapiXml),
}

impl OffsetMapper {
    fn map(&self, pos: usize, len: usize) -> std::ops::Range<usize> {
        match self {
            Self::Plain(m) => m.range(pos, len),
            Self::Xml(x) => x.map_xml_utf16_range(pos, len),
        }
    }
}

struct ActiveWinUtterance {
    id: UtteranceId,
    stream_num: u32,
    mapper: OffsetMapper,
}

struct ComInitGuard(bool);

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances `CoInitializeEx` on this STA thread after all COM objects drop.
            unsafe { CoUninitialize() };
        }
    }
}

fn sta_thread_main(
    wake: Arc<WinEvent>,
    cmds: Arc<Mutex<VecDeque<WinCmd>>>,
    sink: SpeechSink,
    voices_out: Arc<Mutex<Arc<[SpeechVoice]>>>,
    init_tx: mpsc::SyncSender<bool>,
) {
    // SAFETY: Initializing an STA COM apartment on this dedicated worker thread.
    let hr_init = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let com_ok = hr_init == S_OK || hr_init == S_FALSE;
    let _com_guard = ComInitGuard(com_ok);
    if !com_ok {
        let _ok = init_tx.send(false).is_ok();
        return;
    }

    // SAFETY: COM is initialized on this STA thread.
    let Ok(voice) = (unsafe { co_create_com::<ISpVoice>(&CLSID_SP_VOICE) }) else {
        let _ok = init_tx.send(false).is_ok();
        return;
    };

    let interest = spfei(SPEI_START_INPUT_STREAM)
        | spfei(SPEI_END_INPUT_STREAM)
        | spfei(SPEI_WORD_BOUNDARY)
        | spfei(SPEI_SENTENCE_BOUNDARY);
    // SAFETY: `voice` is a live `ISpVoice` on this STA thread; interest includes `SPFEI_FLAGCHECK`.
    let setup_ok = unsafe {
        let hr1 = (voice.vtbl().base.set_interest)(voice.as_raw(), interest, interest);
        let hr2 = (voice.vtbl().base.base.set_notify_win32_event)(voice.as_raw());
        hr1.is_ok() && hr2.is_ok()
    };
    if !setup_ok {
        let _ok = init_tx.send(false).is_ok();
        return;
    }
    // SAFETY: `SetNotifyWin32Event` succeeded; SAPI owns the returned handle for `voice`'s lifetime.
    let sapi_event = unsafe { (voice.vtbl().base.base.get_notify_event_handle)(voice.as_raw()) };

    let default_token = read_default_voice_token(&voice);
    let mut token_map = HashMap::<String, ComPtr<ISpObjectToken>>::new();
    let mut initial_voices = enumerate_all_voices(&voice, &mut token_map);
    *voices_out.lock().unwrap_or_else(|e| e.into_inner()) = initial_voices.clone();
    let _ok = init_tx.send(true).is_ok();

    let mut active: Option<ActiveWinUtterance> = None;
    let mut paused = false;

    loop {
        let handles = if sapi_event.is_null() || sapi_event == INVALID_HANDLE_VALUE {
            vec![wake.0]
        } else {
            vec![wake.0, sapi_event]
        };
        // SAFETY: Both handles remain live for the duration of the wait; pumps STA messages.
        let wait = unsafe {
            MsgWaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE, QS_ALLINPUT)
        };
        if wait == WAIT_FAILED {
            break;
        }

        pump_messages();
        drain_sapi_events(&voice, &mut active, &mut paused, &sink);

        loop {
            let cmd = cmds.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            let Some(cmd) = cmd else { break };
            match cmd {
                WinCmd::Speak { id, text, options } => {
                    if paused {
                        // SAFETY: `voice` is live on this STA thread.
                        unsafe {
                            let _ok = (voice.vtbl().resume)(voice.as_raw()).is_ok();
                        }
                        paused = false;
                    }
                    match start_speak(&voice, default_token.as_ref(), &initial_voices, &token_map, id, &text, &options) {
                        Ok(act) => active = Some(act),
                        Err(err) => {
                            active = None;
                            sink.on_failed(id, err);
                        }
                    }
                }
                WinCmd::Pause => {
                    if let Some(act) = active.as_ref() {
                        // SAFETY: `voice` is live on this STA thread.
                        let hr = unsafe { (voice.vtbl().pause)(voice.as_raw()) };
                        if hr.is_ok() {
                            paused = true;
                            sink.on_paused(act.id);
                        }
                    }
                }
                WinCmd::Resume => {
                    if let Some(act) = active.as_ref() {
                        // SAFETY: `voice` is live on this STA thread.
                        let hr = unsafe { (voice.vtbl().resume)(voice.as_raw()) };
                        if hr.is_ok() {
                            paused = false;
                            sink.on_resumed(act.id);
                        }
                    }
                }
                WinCmd::Stop => {
                    active = None;
                    if paused {
                        // SAFETY: `voice` is live on this STA thread.
                        unsafe {
                            let _ok = (voice.vtbl().resume)(voice.as_raw()).is_ok();
                        }
                        paused = false;
                    }
                    let empty = [0u16];
                    // SAFETY: Purges pending speech asynchronously without blocking.
                    unsafe {
                        let _hr = (voice.vtbl().speak)(
                            voice.as_raw(),
                            empty.as_ptr(),
                            SPF_ASYNC | SPF_PURGEBEFORESPEAK,
                            ptr::null_mut(),
                        );
                    }
                }
                WinCmd::RefreshVoices => {
                    initial_voices = enumerate_all_voices(&voice, &mut token_map);
                    *voices_out.lock().unwrap_or_else(|e| e.into_inner()) = initial_voices.clone();
                    sink.on_voices_changed();
                }
                WinCmd::Shutdown => {
                    drop(active.take());
                    let empty = [0u16];
                    // SAFETY: Purge active speech before releasing `voice`.
                    unsafe {
                        if paused {
                            let _ok = (voice.vtbl().resume)(voice.as_raw()).is_ok();
                        }
                        let _hr = (voice.vtbl().speak)(
                            voice.as_raw(),
                            empty.as_ptr(),
                            SPF_ASYNC | SPF_PURGEBEFORESPEAK,
                            ptr::null_mut(),
                        );
                    }
                    return;
                }
            }
        }
    }
}

fn pump_messages() {
    let mut msg = MSG::default();
    // SAFETY: Standard Win32 STA message pump for COM marshaling.
    unsafe {
        while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            let _t = TranslateMessage(&msg);
            let _d = DispatchMessageW(&msg);
        }
    }
}

fn drain_sapi_events(
    voice: &ComPtr<ISpVoice>,
    active: &mut Option<ActiveWinUtterance>,
    paused: &mut bool,
    sink: &SpeechSink,
) {
    let mut buf = [SpEvent::default(); 32];
    loop {
        let mut fetched = 0u32;
        // SAFETY: `voice` is live on this STA thread; `buf` holds up to 32 `SpEvent` items.
        let hr = unsafe {
            (voice.vtbl().base.get_events)(
                voice.as_raw(),
                buf.len() as u32,
                buf.as_mut_ptr(),
                &mut fetched,
            )
        };
        if hr.is_err() || fetched == 0 {
            break;
        }
        for ev in &mut buf[..(fetched as usize)] {
            if let Some(act) = active.as_ref() {
                if ev.stream_num == act.stream_num {
                    match ev.event_id() {
                        SPEI_START_INPUT_STREAM => sink.on_started(act.id),
                        SPEI_WORD_BOUNDARY => {
                            let pos = usize::try_from(ev.l_param).unwrap_or(0);
                            let len = ev.w_param;
                            let range = act.mapper.map(pos, len);
                            sink.on_word(act.id, range);
                        }
                        SPEI_SENTENCE_BOUNDARY => {
                            let pos = usize::try_from(ev.l_param).unwrap_or(0);
                            let len = ev.w_param;
                            let range = act.mapper.map(pos, len);
                            sink.on_sentence(act.id, range);
                        }
                        SPEI_END_INPUT_STREAM => {
                            let id = act.id;
                            *active = None;
                            *paused = false;
                            sink.on_finished(id);
                        }
                        _ => {}
                    }
                }
            }
            // SAFETY: Releases any COM/CoTaskMem resource held by this event.
            unsafe {
                ev.clear();
            }
        }
    }
}

fn start_speak(
    voice: &ComPtr<ISpVoice>,
    default_token: Option<&ComPtr<ISpObjectToken>>,
    voices: &[SpeechVoice],
    tokens: &HashMap<String, ComPtr<ISpObjectToken>>,
    id: UtteranceId,
    text: &str,
    options: &SpeechOptions,
) -> Result<ActiveWinUtterance, SpeechError> {
    let chosen_tok = options
        .voice_id()
        .and_then(|vid| tokens.get(vid))
        .or_else(|| {
            let lang = options.language_tag()?;
            find_voice_by_language(voices, lang).and_then(|vid| tokens.get(vid))
        })
        .or(default_token);
    let tok_ptr = chosen_tok.map_or(ptr::null_mut(), ComPtr::as_raw);
    // SAFETY: `voice` and any non-null `tok_ptr` belong to this STA apartment; passing null
    // resets SAPI 5 to the system default voice.
    unsafe {
        let _ok = (voice.vtbl().set_voice)(voice.as_raw(), tok_ptr).is_ok();
    }

    let rate = map_rate_sapi(options.rate_value());
    let volume = (options.volume_value() * 100.0).round().clamp(0.0, 100.0) as u16;
    // SAFETY: `voice` is live on this STA thread.
    unsafe {
        let _ok_rate = (voice.vtbl().set_rate)(voice.as_raw(), rate).is_ok();
        let _ok_vol = (voice.vtbl().set_volume)(voice.as_raw(), volume).is_ok();
    }

    let pitch = options.pitch_value();
    let (wide, flags, mapper) = if (pitch - 1.0).abs() > 1e-3 {
        let absmiddle = (10.0 * pitch.log2()).round().clamp(-10.0, 10.0) as i32;
        let sapi_xml = SapiXml::build(text, absmiddle);
        let wide = to_wide(&sapi_xml.xml);
        (wide, SPF_ASYNC | SPF_PURGEBEFORESPEAK | SPF_IS_XML, OffsetMapper::Xml(sapi_xml))
    } else {
        let wide = to_wide(text);
        (
            wide,
            SPF_ASYNC | SPF_PURGEBEFORESPEAK | SPF_IS_NOT_XML,
            OffsetMapper::Plain(Utf16Map::new(text)),
        )
    };

    let mut stream_num = 0u32;
    // SAFETY: `wide` is NUL-terminated UTF-16; SAPI copies the string before returning from `Speak`.
    let hr = unsafe {
        (voice.vtbl().speak)(voice.as_raw(), wide.as_ptr(), flags, &mut stream_num)
    };
    if hr.is_err() {
        return Err(SpeechError::Backend(format!("ISpVoice::Speak failed: {hr:?}")));
    }
    Ok(ActiveWinUtterance { id, stream_num, mapper })
}

/// Base-3 SAPI 5 rate formula: `10 * log3(rate)` clamped to `-10..=10`.
fn map_rate_sapi(rate: f32) -> i32 {
    (10.0 * rate.log(3.0)).round().clamp(-10.0, 10.0) as i32
}

fn enumerate_all_voices(
    voice: &ComPtr<ISpVoice>,
    token_map: &mut HashMap<String, ComPtr<ISpObjectToken>>,
) -> Arc<[SpeechVoice]> {
    token_map.clear();
    let default_id = read_default_voice_id(voice);
    let mut seen = HashSet::<String>::new();
    let mut out = Vec::new();
    for category in [SPCAT_VOICES, SPCAT_ONECORE_VOICES] {
        enumerate_category(category, default_id.as_deref(), &mut seen, token_map, &mut out);
    }
    Arc::from(out)
}

fn read_default_voice_token(voice: &ComPtr<ISpVoice>) -> Option<ComPtr<ISpObjectToken>> {
    let mut raw_tok: *mut c_void = ptr::null_mut();
    // SAFETY: `voice` is live on this STA thread.
    let hr = unsafe { (voice.vtbl().get_voice)(voice.as_raw(), &mut raw_tok) };
    if hr.is_err() {
        return None;
    }
    // SAFETY: `GetVoice` returns an AddRef'd `ISpObjectToken`.
    unsafe { ComPtr::<ISpObjectToken>::from_raw(raw_tok) }
}

fn find_voice_by_language<'a>(voices: &'a [SpeechVoice], tag: &str) -> Option<&'a str> {
    if let Some(exact) = voices.iter().find(|v| v.language.eq_ignore_ascii_case(tag)) {
        return Some(exact.id.as_str());
    }
    let primary = tag.split(['-', '_']).next().unwrap_or(tag);
    voices
        .iter()
        .find(|v| {
            v.language
                .split(['-', '_'])
                .next()
                .is_some_and(|p| p.eq_ignore_ascii_case(primary))
        })
        .map(|v| v.id.as_str())
}

fn read_default_voice_id(voice: &ComPtr<ISpVoice>) -> Option<String> {
    let tok = read_default_voice_token(voice)?;
    let mut raw_id = ptr::null_mut();
    // SAFETY: `tok` is a live `ISpObjectToken`.
    let hr_id = unsafe { (tok.vtbl().get_id)(tok.as_raw(), &mut raw_id) };
    if hr_id.is_err() {
        return None;
    }
    // SAFETY: `raw_id` was allocated by SAPI via `CoTaskMemAlloc`.
    unsafe { take_co_pwstr(raw_id) }
}

fn enumerate_category(
    category_path: &str,
    default_id: Option<&str>,
    seen: &mut HashSet<String>,
    token_map: &mut HashMap<String, ComPtr<ISpObjectToken>>,
    out: &mut Vec<SpeechVoice>,
) {
    // SAFETY: COM STA initialized on this thread.
    let Ok(cat) = (unsafe { co_create_com::<ISpObjectTokenCategory>(&CLSID_SP_OBJECT_TOKEN_CATEGORY) })
    else {
        return;
    };
    let wide_cat = to_wide(category_path);
    // SAFETY: `cat` is a live `ISpObjectTokenCategory`; `wide_cat` is NUL-terminated UTF-16.
    let hr = unsafe { (cat.vtbl().set_id)(cat.as_raw(), wide_cat.as_ptr(), 0) };
    if hr.is_err() {
        return;
    }
    let mut raw_enum: *mut c_void = ptr::null_mut();
    // SAFETY: Null optional filters enumerate all voices in the category.
    let hr_enum = unsafe {
        (cat.vtbl().enum_tokens)(cat.as_raw(), ptr::null(), ptr::null(), &mut raw_enum)
    };
    if hr_enum.is_err() {
        return;
    }
    // SAFETY: `EnumTokens` returns an AddRef'd `IEnumSpObjectTokens`.
    let Some(enumerator) = (unsafe { ComPtr::<IEnumSpObjectTokens>::from_raw(raw_enum) })
    else {
        return;
    };

    loop {
        let mut raw_tok: *mut c_void = ptr::null_mut();
        let mut fetched = 0u32;
        // SAFETY: `enumerator` is a live `IEnumSpObjectTokens`.
        let hr_next =
            unsafe { (enumerator.vtbl().next)(enumerator.as_raw(), 1, &mut raw_tok, &mut fetched) };
        if hr_next.is_err() || fetched == 0 {
            break;
        }
        // SAFETY: `Next` returns an AddRef'd `ISpObjectToken`.
        let Some(tok) = (unsafe { ComPtr::<ISpObjectToken>::from_raw(raw_tok) }) else {
            continue;
        };
        let mut raw_id = ptr::null_mut();
        // SAFETY: `tok` is a live `ISpObjectToken`.
        if unsafe { (tok.vtbl().get_id)(tok.as_raw(), &mut raw_id) }.is_err() {
            continue;
        }
        // SAFETY: `raw_id` was allocated by SAPI via `CoTaskMemAlloc`.
        let Some(id) = (unsafe { take_co_pwstr(raw_id) }) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }

        let mut name = read_data_key_string(&tok.vtbl().base, tok.as_raw(), None).unwrap_or_default();
        let mut language = String::new();

        let attr_key_w = to_wide("Attributes");
        let mut raw_attr: *mut c_void = ptr::null_mut();
        // SAFETY: `tok` inherits `ISpDataKey::OpenKey`.
        if unsafe {
            (tok.vtbl().base.open_key)(tok.as_raw(), attr_key_w.as_ptr(), &mut raw_attr)
        }
        .is_ok()
        {
            // SAFETY: `OpenKey` returns an AddRef'd `ISpDataKey`.
            if let Some(attr) = unsafe { ComPtr::<ISpDataKey>::from_raw(raw_attr) } {
                if name.is_empty() {
                    if let Some(n) =
                        read_data_key_string(attr.vtbl(), attr.as_raw(), Some("Name"))
                    {
                        name = n;
                    }
                }
                if let Some(lang_hex) =
                    read_data_key_string(attr.vtbl(), attr.as_raw(), Some("Language"))
                {
                    language = lcid_hex_to_bcp47(&lang_hex);
                }
            }
        }

        if name.is_empty() {
            name = id.clone();
        }
        let is_default = default_id == Some(id.as_str());
        token_map.insert(id.clone(), tok);
        out.push(
            SpeechVoice::new(id, name, language)
                .quality(SpeechVoiceQuality::Standard)
                .is_default(is_default)
                .local_service(true),
        );
    }
}

fn read_data_key_string(
    vtbl: &ISpDataKeyVtbl,
    this: *mut c_void,
    name: Option<&str>,
) -> Option<String> {
    let wide = name.map(to_wide);
    let key_ptr = wide.as_ref().map_or(ptr::null(), |w| w.as_ptr());
    let mut raw = ptr::null_mut();
    // SAFETY: `this` is a live `ISpDataKey` and `key_ptr` is null or NUL-terminated UTF-16.
    let hr = unsafe { (vtbl.get_string_value)(this, key_ptr, &mut raw) };
    if hr.is_err() {
        return None;
    }
    // SAFETY: `raw` was allocated by SAPI via `CoTaskMemAlloc`.
    unsafe { take_co_pwstr(raw) }
}

/// Converts a SAPI hex LCID string (for example `"409"` or `"409;9"`) to a BCP 47 tag via
/// `LCIDToLocaleName`.
fn lcid_hex_to_bcp47(hex_list: &str) -> String {
    let first = hex_list.split(';').next().unwrap_or("").trim();
    let Ok(lcid) = u32::from_str_radix(first, 16) else {
        return String::new();
    };
    let mut buf = [0u16; 85];
    // SAFETY: `buf` is a writable UTF-16 buffer of `LOCALE_NAME_MAX_LENGTH` (85) code units.
    let len = unsafe { LCIDToLocaleName(lcid, buf.as_mut_ptr(), buf.len() as i32, 0) };
    if len <= 1 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize - 1)])
}