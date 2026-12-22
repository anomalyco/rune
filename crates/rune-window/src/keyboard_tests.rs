use std::collections::HashSet;

use crate::event::ElementState;
use crate::keyboard::scancode::{
    PhysicalKeyExtScancode, from_evdev_scancode, from_macos_scancode, from_win32_scancode,
    from_xkb_keycode, to_evdev_scancode, to_macos_scancode, to_win32_scancode,
    to_win32_scancode_with_layout,
};
use crate::keyboard::{
    Key, KeyCode, KeyEvent, KeyEventExtModifierSupplement, KeyLocation, Modifiers,
    ModifiersKeyState, ModifiersKeys, ModifiersState, NamedKey, NativeKey, NativeKeyCode,
    PhysicalKey, SmolStr,
};

#[test]
fn modifiers_state_all_ten_bits_are_distinct_and_queried_accurately() {
    let flags = [
        (ModifiersState::SHIFT, ModifiersState::shift_key as fn(ModifiersState) -> bool),
        (ModifiersState::CONTROL, ModifiersState::control_key),
        (ModifiersState::ALT, ModifiersState::alt_key),
        (ModifiersState::SUPER, ModifiersState::super_key),
        (ModifiersState::CAPS_LOCK, ModifiersState::caps_lock),
        (ModifiersState::NUM_LOCK, ModifiersState::num_lock),
        (ModifiersState::SCROLL_LOCK, ModifiersState::scroll_lock),
        (ModifiersState::ALT_GRAPH, ModifiersState::alt_graph),
        (ModifiersState::HYPER, ModifiersState::hyper_key),
        (ModifiersState::XKB_META, ModifiersState::xkb_meta_key),
    ];

    let mut combined = ModifiersState::empty();
    for (i, &(flag, pred)) in flags.iter().enumerate() {
        assert_ne!(flag.bits(), 0);
        assert!(combined.intersection(flag).is_empty(), "duplicate modifier bit at index {i}");
        combined |= flag;
        assert!(pred(flag));
        for (j, &(_, other_pred)) in flags.iter().enumerate() {
            assert_eq!(other_pred(flag), i == j);
        }
    }
    assert_eq!(combined, ModifiersState::all());
}

#[test]
fn modifiers_sided_keys_and_from_state() {
    let mods = Modifiers::new(
        ModifiersState::SHIFT | ModifiersState::SUPER,
        ModifiersKeys::LSHIFT | ModifiersKeys::RSUPER,
    );
    assert_eq!(mods.state(), ModifiersState::SHIFT | ModifiersState::SUPER);
    assert_eq!(mods.lshift_state(), ModifiersKeyState::Pressed);
    assert_eq!(mods.rshift_state(), ModifiersKeyState::Unknown);
    assert_eq!(mods.lsuper_state(), ModifiersKeyState::Unknown);
    assert_eq!(mods.rsuper_state(), ModifiersKeyState::Pressed);

    let plain = Modifiers::from(ModifiersState::ALT_GRAPH);
    assert!(plain.state().alt_graph());
    assert_eq!(plain.lalt_state(), ModifiersKeyState::Unknown);
}

#[test]
fn smol_str_inline_and_heap_behavior() {
    const SPACE: SmolStr = SmolStr::new_inline(" ");
    assert_eq!(SPACE.as_str(), " ");
    assert_eq!(SPACE, " ");
    assert_eq!(SPACE.len(), 1);
    assert!(!SPACE.is_empty());
    assert!(SmolStr::default().is_empty());

    let long_src = "this string is definitely longer than twenty-three bytes";
    let long = SmolStr::new(long_src);
    let long_from_string = SmolStr::from(long_src.to_owned());
    assert_eq!(long, long_from_string);
    assert_eq!(long, long_src);
    assert_eq!(String::from(long.clone()), long_src);

    let mut set = HashSet::new();
    set.insert(SPACE);
    set.insert(long);
    assert!(set.contains(" "));
    assert!(set.contains(long_src));
}

#[test]
fn key_event_modifier_supplement_without_shadowing_and_key_helpers() {
    assert_eq!(NamedKey::Enter.to_text(), Some("\r"));
    assert_eq!(NamedKey::Tab.to_text(), Some("\t"));
    assert_eq!(NamedKey::Space.to_text(), Some(" "));
    assert_eq!(NamedKey::Escape.to_text(), Some("\x1b"));
    for named in [
        NamedKey::Enter,
        NamedKey::Tab,
        NamedKey::Space,
        NamedKey::Escape,
        NamedKey::ArrowLeft,
        NamedKey::AltGraph,
        NamedKey::Control,
        NamedKey::Super,
        NamedKey::Hyper,
        NamedKey::Meta,
        NamedKey::CapsLock,
        NamedKey::F1,
        NamedKey::F12,
        NamedKey::F35,
        NamedKey::MediaPlayPause,
        NamedKey::TVInputHDMI1,
        NamedKey::BrowserBack,
    ] {
        assert_eq!(named.name(), format!("{named:?}"));
    }
    assert_eq!(NamedKey::Backspace.to_text(), Some("\x08"));
    assert_eq!(NamedKey::Meta.to_text(), None);
    assert_eq!(NamedKey::Hyper.to_text(), None);

    let key = Key::character("a");
    assert_eq!(key.to_text(), Some("a"));
    assert_eq!(key.as_ref(), Key::Character("a"));

    let event = KeyEvent {
        physical_key: PhysicalKey::Code(KeyCode::KeyC),
        logical_key: Key::character("c"),
        text: None,
        location: KeyLocation::Standard,
        state: ElementState::Pressed,
        repeat: false,
        text_with_all_modifiers: Some(SmolStr::new_inline("\x03")),
        key_without_modifiers: Key::character("c"),
    };
    // Direct method calls resolve cleanly through `KeyEventExtModifierSupplement` with zero shadowing.
    assert_eq!(event.text_with_all_modifiers(), Some("\x03"));
    assert_eq!(event.key_without_modifiers(), Key::character("c"));
}

#[test]
fn win32_scancode_round_trips_aliases_and_korean_layout() {
    let samples = [
        KeyCode::Escape,
        KeyCode::KeyA,
        KeyCode::KeyZ,
        KeyCode::Enter,
        KeyCode::Space,
        KeyCode::ArrowUp,
        KeyCode::SuperLeft,
        KeyCode::SuperRight,
        KeyCode::NumpadEnter,
        KeyCode::F12,
        KeyCode::PrintScreen,
        KeyCode::Pause,
    ];
    for key in samples {
        let sc = to_win32_scancode(PhysicalKey::Code(key)).expect("win32 scancode");
        assert_eq!(from_win32_scancode(sc), PhysicalKey::Code(key));
    }
    assert_eq!(from_win32_scancode(0x0054), PhysicalKey::Code(KeyCode::PrintScreen));
    assert_eq!(from_win32_scancode(0xe046), PhysicalKey::Code(KeyCode::Pause));

    // Layout-agnostic Lang1/Lang2 return None, while layout-aware helper resolves Japanese vs Korean.
    assert_eq!(to_win32_scancode(PhysicalKey::Code(KeyCode::Lang1)), None);
    assert_eq!(to_win32_scancode(PhysicalKey::Code(KeyCode::Lang2)), None);
    assert_eq!(to_win32_scancode_with_layout(PhysicalKey::Code(KeyCode::Lang1), false), Some(0x0072));
    assert_eq!(to_win32_scancode_with_layout(PhysicalKey::Code(KeyCode::Lang1), true), Some(0xe0f2));
    assert_eq!(to_win32_scancode_with_layout(PhysicalKey::Code(KeyCode::Lang2), false), Some(0x0071));
    assert_eq!(to_win32_scancode_with_layout(PhysicalKey::Code(KeyCode::Lang2), true), Some(0xe0f1));
    assert_eq!(from_win32_scancode(0x0072), PhysicalKey::Code(KeyCode::Lang1));
    assert_eq!(from_win32_scancode(0xe0f2), PhysicalKey::Code(KeyCode::Lang1));
    assert_eq!(from_win32_scancode(0x0071), PhysicalKey::Code(KeyCode::Lang2));
    assert_eq!(from_win32_scancode(0xe0f1), PhysicalKey::Code(KeyCode::Lang2));

    assert_eq!(from_win32_scancode(0x1234), PhysicalKey::Unidentified(NativeKeyCode::Windows(0x1234)));
    assert_eq!(to_win32_scancode(PhysicalKey::Unidentified(NativeKeyCode::Windows(0x1234))), Some(0x1234));
}

#[test]
fn macos_scancode_round_trips_and_iso_alias() {
    for key in [
        KeyCode::KeyA,
        KeyCode::KeyS,
        KeyCode::Enter,
        KeyCode::Escape,
        KeyCode::Space,
        KeyCode::Tab,
        KeyCode::SuperLeft,
        KeyCode::SuperRight,
        KeyCode::CapsLock,
        KeyCode::Fn,
        KeyCode::Backquote,
        KeyCode::ArrowLeft,
        KeyCode::F20,
    ] {
        let sc = to_macos_scancode(PhysicalKey::Code(key)).expect("macos scancode");
        assert_eq!(from_macos_scancode(sc), PhysicalKey::Code(key));
    }
    assert_eq!(from_macos_scancode(0x0a), PhysicalKey::Code(KeyCode::Backquote));
    assert_eq!(from_macos_scancode(0xff), PhysicalKey::Unidentified(NativeKeyCode::MacOS(0xff)));
    assert_eq!(to_macos_scancode(PhysicalKey::Unidentified(NativeKeyCode::MacOS(0xff))), Some(0xff));
}

#[test]
fn evdev_and_xkb_scancode_round_trips() {
    for key in [
        KeyCode::Escape,
        KeyCode::Digit1,
        KeyCode::KeyW,
        KeyCode::Enter,
        KeyCode::ControlLeft,
        KeyCode::ControlRight,
        KeyCode::SuperLeft,
        KeyCode::ArrowDown,
        KeyCode::MediaPlayPause,
        KeyCode::F24,
    ] {
        let sc = to_evdev_scancode(PhysicalKey::Code(key)).expect("evdev scancode");
        assert_eq!(from_evdev_scancode(sc), PhysicalKey::Code(key));
        assert_eq!(from_xkb_keycode(sc + 8), PhysicalKey::Code(key));
    }
    assert_eq!(from_evdev_scancode(0), PhysicalKey::Unidentified(NativeKeyCode::Xkb(0)));
    assert_eq!(from_evdev_scancode(240), PhysicalKey::Unidentified(NativeKeyCode::Unidentified));
    assert_eq!(to_evdev_scancode(PhysicalKey::Unidentified(NativeKeyCode::Unidentified)), Some(240));
    assert_eq!(to_evdev_scancode(PhysicalKey::Unidentified(NativeKeyCode::Xkb(512))), Some(512));
}

#[test]
fn active_target_scancode_trait_round_trips_common_keys() {
    for key in [KeyCode::KeyA, KeyCode::Space, KeyCode::Escape, KeyCode::Enter] {
        let sc = key.to_scancode().expect("active platform scancode");
        assert_eq!(PhysicalKey::from_scancode(sc), PhysicalKey::Code(key));
        assert_eq!(KeyCode::from_scancode(sc), PhysicalKey::Code(key));
    }
    let web_key = NativeKey::Web(SmolStr::new_inline("CustomKey"));
    assert_eq!(Key::from(web_key.clone()), Key::Unidentified(web_key));
    assert_eq!(NativeKeyCode::Xkb(42), NativeKey::Xkb(42));
}

#[test]
fn named_key_packed_names_round_trip_and_reject_unknown() {
    macro_rules! all_named_keys {
        ($($v:ident),* $(,)?) => {{
            const fn exhaustive(key: NamedKey) {
                match key {
                    $(NamedKey::$v => {},)*
                }
            }
            (exhaustive, [$((stringify!($v), NamedKey::$v),)*])
        }};
    }

    const CONST_FIRST: &str = NamedKey::AVRInput.name();
    const CONST_LAST: &str = NamedKey::ZoomToggle.name();
    const CONST_LONGEST: &str = NamedKey::TVAudioDescriptionMixDown.name();
    assert_eq!(CONST_FIRST, "AVRInput");
    assert_eq!(CONST_LAST, "ZoomToggle");
    assert_eq!(CONST_LONGEST, "TVAudioDescriptionMixDown");

    #[rustfmt::skip]
    let (exhaustive, all) = all_named_keys!(
        AVRInput, AVRPower, Accept, Again, AllCandidates, Alphanumeric, Alt, AltGraph, AppSwitch,
        ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Attn, AudioBalanceLeft, AudioBalanceRight,
        AudioBassBoostDown, AudioBassBoostToggle, AudioBassBoostUp, AudioFaderFront,
        AudioFaderRear, AudioSurroundModeNext, AudioTrebleDown, AudioTrebleUp, AudioVolumeDown,
        AudioVolumeMute, AudioVolumeUp, Backspace, BrightnessDown, BrightnessUp, BrowserBack,
        BrowserFavorites, BrowserForward, BrowserHome, BrowserRefresh, BrowserSearch, BrowserStop,
        Call, Camera, CameraFocus, Cancel, CapsLock, ChannelDown, ChannelUp, Clear, Close,
        ClosedCaptionToggle, CodeInput, ColorF0Red, ColorF1Green, ColorF2Yellow, ColorF3Blue,
        ColorF4Grey, ColorF5Brown, Compose, ContextMenu, Control, Convert, Copy, CrSel, Cut, DVR,
        Delete, Dimmer, DisplaySwap, Eisu, Eject, End, EndCall, Enter, EraseEof, Escape, ExSel,
        Execute, Exit, F1, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F2, F20, F21, F22,
        F23, F24, F25, F26, F27, F28, F29, F3, F30, F31, F32, F33, F34, F35, F4, F5, F6, F7, F8,
        F9, FavoriteClear0, FavoriteClear1, FavoriteClear2, FavoriteClear3, FavoriteRecall0,
        FavoriteRecall1, FavoriteRecall2, FavoriteRecall3, FavoriteStore0, FavoriteStore1,
        FavoriteStore2, FavoriteStore3, FinalMode, Find, Fn, FnLock, GoBack, GoHome, GroupFirst,
        GroupLast, GroupNext, GroupPrevious, Guide, GuideNextDay, GuidePreviousDay, HangulMode,
        HanjaMode, Hankaku, HeadsetHook, Help, Hibernate, Hiragana, HiraganaKatakana, Home, Hyper,
        Info, Insert, InstantReplay, JunjaMode, KanaMode, KanjiMode, Katakana, Key11, Key12,
        LastNumberRedial, LaunchApplication1, LaunchApplication2, LaunchCalendar, LaunchContacts,
        LaunchMail, LaunchMediaPlayer, LaunchMusicPlayer, LaunchPhone, LaunchScreenSaver,
        LaunchSpreadsheet, LaunchWebBrowser, LaunchWebCam, LaunchWordProcessor, Link, ListProgram,
        LiveContent, Lock, LogOff, MailForward, MailReply, MailSend, MannerMode, MediaApps,
        MediaAudioTrack, MediaClose, MediaFastForward, MediaLast, MediaPause, MediaPlay,
        MediaPlayPause, MediaRecord, MediaRewind, MediaSkipBackward, MediaSkipForward,
        MediaStepBackward, MediaStepForward, MediaStop, MediaTopMenu, MediaTrackNext,
        MediaTrackPrevious, Meta, MicrophoneToggle, MicrophoneVolumeDown, MicrophoneVolumeMute,
        MicrophoneVolumeUp, ModeChange, NavigateIn, NavigateNext, NavigateOut, NavigatePrevious,
        New, NextCandidate, NextFavoriteChannel, NextUserProfile, NonConvert, Notification,
        NumLock, OnDemand, Open, PageDown, PageUp, Pairing, Paste, Pause, PinPDown, PinPMove,
        PinPToggle, PinPUp, Play, PlaySpeedDown, PlaySpeedReset, PlaySpeedUp, Power, PowerOff,
        PreviousCandidate, Print, PrintScreen, Process, Props, RandomToggle, RcLowBattery,
        RecordSpeedNext, Redo, RfBypass, Romaji, STBInput, STBPower, Save, ScanChannelsToggle,
        ScreenModeNext, ScrollLock, Select, Settings, Shift, SingleCandidate, Soft1, Soft2, Soft3,
        Soft4, Space, SpeechCorrectionList, SpeechInputToggle, SpellCheck, SplitScreenToggle,
        Standby, Subtitle, Super, Symbol, SymbolLock, TV, TV3DMode, TVAntennaCable,
        TVAudioDescription, TVAudioDescriptionMixDown, TVAudioDescriptionMixUp, TVContentsMenu,
        TVDataService, TVInput, TVInputComponent1, TVInputComponent2, TVInputComposite1,
        TVInputComposite2, TVInputHDMI1, TVInputHDMI2, TVInputHDMI3, TVInputHDMI4, TVInputVGA1,
        TVMediaContext, TVNetwork, TVNumberEntry, TVPower, TVRadioService, TVSatellite,
        TVSatelliteBS, TVSatelliteCS, TVSatelliteToggle, TVTerrestrialAnalog, TVTerrestrialDigital,
        TVTimer, Tab, Teletext, Undo, VideoModeNext, VoiceDial, WakeUp, Wink, Zenkaku,
        ZenkakuHankaku, ZoomIn, ZoomOut, ZoomToggle,
    );

    assert_eq!(all.len(), 306);
    let mut prev: Option<&str> = None;
    let mut seen = HashSet::with_capacity(all.len());
    for (idx, (expected, key)) in all.into_iter().enumerate() {
        exhaustive(key);
        assert_eq!(key as usize, idx, "discriminant mismatch for {expected}");
        assert!(key.name().is_ascii(), "non-ASCII name for {expected}");
        if let Some(prev) = prev {
            assert!(prev.as_bytes() < expected.as_bytes(), "expected {prev:?} < {expected:?}");
        }
        prev = Some(expected);
        assert_eq!(key.name(), expected);
        assert_eq!(format!("{key:?}"), expected);
        assert_eq!(NamedKey::from_name(expected), Some(key), "from_name miss for {expected}");
        assert!(seen.insert(key.name()), "duplicate name {expected}");
    }

    assert_eq!(NamedKey::from_name("Meta"), Some(NamedKey::Meta));
    assert_eq!(NamedKey::from_name("Space"), Some(NamedKey::Space));
    for unknown in [
        "",
        " ",
        "a",
        "F",
        "Unidentified",
        "Dead",
        "alt",
        "ENTER",
        "meta",
        "space",
        "f1",
        "Al",
        "Alt2",
        "F0",
        "F36",
        "AVRInpu",
        "AVRInput0",
        "TVInputHDMI5",
        "TVAudioDescriptionMixDownX",
        "ZoomToggl",
        "ZoomToggle0",
        "\u{00e9}",
    ] {
        assert_eq!(NamedKey::from_name(unknown), None, "unexpected hit for {unknown:?}");
    }
}

#[test]
fn scancode_lut_primary_aliases_ime_and_bounds() {
    // Primary codes win over trailing aliases on reverse lookup, while aliases still decode forward.
    assert_eq!(to_win32_scancode(PhysicalKey::Code(KeyCode::PrintScreen)), Some(0xe037));
    assert_eq!(from_win32_scancode(0xe037), PhysicalKey::Code(KeyCode::PrintScreen));
    assert_eq!(from_win32_scancode(0x0054), PhysicalKey::Code(KeyCode::PrintScreen));
    assert_eq!(to_win32_scancode(PhysicalKey::Code(KeyCode::Pause)), Some(0x0045));
    assert_eq!(from_win32_scancode(0x0045), PhysicalKey::Code(KeyCode::Pause));
    assert_eq!(from_win32_scancode(0xe046), PhysicalKey::Code(KeyCode::Pause));
    assert_eq!(to_macos_scancode(PhysicalKey::Code(KeyCode::Backquote)), Some(0x32));
    assert_eq!(from_macos_scancode(0x32), PhysicalKey::Code(KeyCode::Backquote));
    assert_eq!(from_macos_scancode(0x0a), PhysicalKey::Code(KeyCode::Backquote));

    // Ambiguous Win32 IME keys stay None in the reverse LUT; unmapped trailing variants stay None.
    for key in [KeyCode::Lang1, KeyCode::Lang2, KeyCode::F25, KeyCode::F35] {
        assert_eq!(to_win32_scancode(PhysicalKey::Code(key)), None);
    }
    assert_eq!(to_macos_scancode(PhysicalKey::Code(KeyCode::F21)), None);
    assert_eq!(to_macos_scancode(PhysicalKey::Code(KeyCode::F35)), None);
    assert_eq!(to_evdev_scancode(PhysicalKey::Code(KeyCode::F25)), None);
    assert_eq!(to_evdev_scancode(PhysicalKey::Code(KeyCode::F35)), None);
    assert_eq!(to_win32_scancode(PhysicalKey::Unidentified(NativeKeyCode::MacOS(0x00))), None);
    assert_eq!(to_macos_scancode(PhysicalKey::Unidentified(NativeKeyCode::Windows(0x1e))), None);
    assert_eq!(to_evdev_scancode(PhysicalKey::Unidentified(NativeKeyCode::Windows(0x1e))), None);

    // Table edge hits and out-of-bounds or high-bit-set scancodes stay unidentified.
    assert_eq!(from_win32_scancode(0x007e), PhysicalKey::Code(KeyCode::NumpadComma));
    assert_eq!(from_win32_scancode(0xe0f2), PhysicalKey::Code(KeyCode::Lang1));
    assert_eq!(from_macos_scancode(0x00), PhysicalKey::Code(KeyCode::KeyA));
    assert_eq!(from_macos_scancode(0x7e), PhysicalKey::Code(KeyCode::ArrowUp));
    assert_eq!(from_evdev_scancode(194), PhysicalKey::Code(KeyCode::F24));
    for sc in [0x0000, 0x007f, 0x0080, 0xdfff, 0xe000, 0xe0ff, 0xe100, 0x1_001e, u32::MAX] {
        assert_eq!(from_win32_scancode(sc), PhysicalKey::Unidentified(NativeKeyCode::Windows(sc as u16)));
    }
    for sc in [0x7f, 0x80, 0x0100, 0x1_0000, u32::MAX] {
        assert_eq!(from_macos_scancode(sc), PhysicalKey::Unidentified(NativeKeyCode::MacOS(sc as u16)));
    }
    for sc in [195, 196, 239, 241, 0x1_0001, u32::MAX] {
        assert_eq!(from_evdev_scancode(sc), PhysicalKey::Unidentified(NativeKeyCode::Xkb(sc)));
    }
}
