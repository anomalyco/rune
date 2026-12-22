//! Standard W3C UI Events named key values.

macro_rules! define_named_keys {
    ($($variant:ident),* $(,)?) => {
        /// Logical named key independent of printable character output.
        ///
        /// Matches the W3C UI Events KeyboardEvent `key` specification, including `Meta`, `Hyper`,
        /// `Super`, navigation, editing, IME, media, browser, and function keys (`F1`..`F35`).
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[non_exhaustive]
        pub enum NamedKey {
            $($variant,)*
        }

        const RAW_NAMES: &[&str] = &[$(stringify!($variant),)*];
        const COUNT: usize = RAW_NAMES.len();
        const POOL_LEN: usize = total_len(RAW_NAMES);
        const POOL_BYTES: [u8; POOL_LEN] = pack_pool(RAW_NAMES);
        const POOL: &[u8] = &POOL_BYTES;
        const OFFSETS_DATA: [u16; COUNT + 1] = pack_offsets(RAW_NAMES);
        const OFFSETS: &[u16; COUNT + 1] = &OFFSETS_DATA;

        #[cfg(any(test, all(target_arch = "wasm32", feature = "web")))]
        const NAME_LEN_BOUNDS: (usize, usize) = name_len_bounds(RAW_NAMES);

        impl NamedKey {
            /// Returns the canonical static W3C UI Events name for this key without formatting or
            /// heap allocation (guaranteed identical to `format!("{self:?}")`).
            pub const fn name(self) -> &'static str {
                let idx = self as usize;
                let start = OFFSETS[idx] as usize;
                let end = OFFSETS[idx + 1] as usize;
                let slice = POOL.split_at(end).0.split_at(start).1;
                match core::str::from_utf8(slice) {
                    Ok(s) => s,
                    Err(_) => panic!("named key pool is verified ASCII at compile time"),
                }
            }

            /// Looks up a [`NamedKey`] by its exact canonical W3C UI Events name (including
            /// `"Meta"` and `"Space"`) via binary search over `0..COUNT`.
            #[cfg(any(test, all(target_arch = "wasm32", feature = "web")))]
            pub(crate) fn from_name(name: &str) -> Option<Self> {
                let bytes = name.as_bytes();
                if bytes.len() < NAME_LEN_BOUNDS.0 || bytes.len() > NAME_LEN_BOUNDS.1 {
                    return None;
                }
                let (mut lo, mut hi) = (0usize, COUNT);
                while lo < hi {
                    let mid = usize::midpoint(lo, hi);
                    let start = usize::from(OFFSETS[mid]);
                    let end = usize::from(OFFSETS[mid + 1]);
                    match POOL[start..end].cmp(bytes) {
                        core::cmp::Ordering::Less => lo = mid + 1,
                        core::cmp::Ordering::Greater => hi = mid,
                        core::cmp::Ordering::Equal => return Self::from_index(mid),
                    }
                }
                None
            }

            /// Converts an ASCII-sorted discriminant index (`0..COUNT`) to its [`NamedKey`].
            #[cfg(any(test, all(target_arch = "wasm32", feature = "web")))]
            #[allow(non_upper_case_globals)]
            const fn from_index(idx: usize) -> Option<Self> {
                $(const $variant: usize = NamedKey::$variant as usize;)*
                match idx {
                    $($variant => Some(NamedKey::$variant),)*
                    _ => None,
                }
            }
        }

        impl core::fmt::Debug for NamedKey {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(self.name())
            }
        }
    };
}

// Variants are ordered in strict ascending ASCII byte order (verified at compile time by
// `pack_offsets`) so `from_name` binary-searches `0..COUNT` directly with no index table.
define_named_keys!(
    AVRInput,
    AVRPower,
    Accept,
    Again,
    AllCandidates,
    Alphanumeric,
    Alt,
    AltGraph,
    AppSwitch,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Attn,
    AudioBalanceLeft,
    AudioBalanceRight,
    AudioBassBoostDown,
    AudioBassBoostToggle,
    AudioBassBoostUp,
    AudioFaderFront,
    AudioFaderRear,
    AudioSurroundModeNext,
    AudioTrebleDown,
    AudioTrebleUp,
    AudioVolumeDown,
    AudioVolumeMute,
    AudioVolumeUp,
    Backspace,
    BrightnessDown,
    BrightnessUp,
    BrowserBack,
    BrowserFavorites,
    BrowserForward,
    BrowserHome,
    BrowserRefresh,
    BrowserSearch,
    BrowserStop,
    Call,
    Camera,
    CameraFocus,
    Cancel,
    CapsLock,
    ChannelDown,
    ChannelUp,
    Clear,
    Close,
    ClosedCaptionToggle,
    CodeInput,
    ColorF0Red,
    ColorF1Green,
    ColorF2Yellow,
    ColorF3Blue,
    ColorF4Grey,
    ColorF5Brown,
    Compose,
    ContextMenu,
    Control,
    Convert,
    Copy,
    CrSel,
    Cut,
    DVR,
    Delete,
    Dimmer,
    DisplaySwap,
    Eisu,
    Eject,
    End,
    EndCall,
    Enter,
    EraseEof,
    Escape,
    ExSel,
    Execute,
    Exit,
    F1,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F2,
    F20,
    F21,
    F22,
    F23,
    F24,
    F25,
    F26,
    F27,
    F28,
    F29,
    F3,
    F30,
    F31,
    F32,
    F33,
    F34,
    F35,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    FavoriteClear0,
    FavoriteClear1,
    FavoriteClear2,
    FavoriteClear3,
    FavoriteRecall0,
    FavoriteRecall1,
    FavoriteRecall2,
    FavoriteRecall3,
    FavoriteStore0,
    FavoriteStore1,
    FavoriteStore2,
    FavoriteStore3,
    FinalMode,
    Find,
    Fn,
    FnLock,
    GoBack,
    GoHome,
    GroupFirst,
    GroupLast,
    GroupNext,
    GroupPrevious,
    Guide,
    GuideNextDay,
    GuidePreviousDay,
    HangulMode,
    HanjaMode,
    Hankaku,
    HeadsetHook,
    Help,
    Hibernate,
    Hiragana,
    HiraganaKatakana,
    Home,
    Hyper,
    Info,
    Insert,
    InstantReplay,
    JunjaMode,
    KanaMode,
    KanjiMode,
    Katakana,
    Key11,
    Key12,
    LastNumberRedial,
    LaunchApplication1,
    LaunchApplication2,
    LaunchCalendar,
    LaunchContacts,
    LaunchMail,
    LaunchMediaPlayer,
    LaunchMusicPlayer,
    LaunchPhone,
    LaunchScreenSaver,
    LaunchSpreadsheet,
    LaunchWebBrowser,
    LaunchWebCam,
    LaunchWordProcessor,
    Link,
    ListProgram,
    LiveContent,
    Lock,
    LogOff,
    MailForward,
    MailReply,
    MailSend,
    MannerMode,
    MediaApps,
    MediaAudioTrack,
    MediaClose,
    MediaFastForward,
    MediaLast,
    MediaPause,
    MediaPlay,
    MediaPlayPause,
    MediaRecord,
    MediaRewind,
    MediaSkipBackward,
    MediaSkipForward,
    MediaStepBackward,
    MediaStepForward,
    MediaStop,
    MediaTopMenu,
    MediaTrackNext,
    MediaTrackPrevious,
    Meta,
    MicrophoneToggle,
    MicrophoneVolumeDown,
    MicrophoneVolumeMute,
    MicrophoneVolumeUp,
    ModeChange,
    NavigateIn,
    NavigateNext,
    NavigateOut,
    NavigatePrevious,
    New,
    NextCandidate,
    NextFavoriteChannel,
    NextUserProfile,
    NonConvert,
    Notification,
    NumLock,
    OnDemand,
    Open,
    PageDown,
    PageUp,
    Pairing,
    Paste,
    Pause,
    PinPDown,
    PinPMove,
    PinPToggle,
    PinPUp,
    Play,
    PlaySpeedDown,
    PlaySpeedReset,
    PlaySpeedUp,
    Power,
    PowerOff,
    PreviousCandidate,
    Print,
    PrintScreen,
    Process,
    Props,
    RandomToggle,
    RcLowBattery,
    RecordSpeedNext,
    Redo,
    RfBypass,
    Romaji,
    STBInput,
    STBPower,
    Save,
    ScanChannelsToggle,
    ScreenModeNext,
    ScrollLock,
    Select,
    Settings,
    Shift,
    SingleCandidate,
    Soft1,
    Soft2,
    Soft3,
    Soft4,
    Space,
    SpeechCorrectionList,
    SpeechInputToggle,
    SpellCheck,
    SplitScreenToggle,
    Standby,
    Subtitle,
    Super,
    Symbol,
    SymbolLock,
    TV,
    TV3DMode,
    TVAntennaCable,
    TVAudioDescription,
    TVAudioDescriptionMixDown,
    TVAudioDescriptionMixUp,
    TVContentsMenu,
    TVDataService,
    TVInput,
    TVInputComponent1,
    TVInputComponent2,
    TVInputComposite1,
    TVInputComposite2,
    TVInputHDMI1,
    TVInputHDMI2,
    TVInputHDMI3,
    TVInputHDMI4,
    TVInputVGA1,
    TVMediaContext,
    TVNetwork,
    TVNumberEntry,
    TVPower,
    TVRadioService,
    TVSatellite,
    TVSatelliteBS,
    TVSatelliteCS,
    TVSatelliteToggle,
    TVTerrestrialAnalog,
    TVTerrestrialDigital,
    TVTimer,
    Tab,
    Teletext,
    Undo,
    VideoModeNext,
    VoiceDial,
    WakeUp,
    Wink,
    Zenkaku,
    ZenkakuHankaku,
    ZoomIn,
    ZoomOut,
    ZoomToggle,
);

impl NamedKey {
    /// Returns the ASCII control/whitespace text associated with this named key, if any.
    pub const fn to_text(self) -> Option<&'static str> {
        match self {
            Self::Enter => Some("\r"),
            Self::Backspace => Some("\x08"),
            Self::Tab => Some("\t"),
            Self::Space => Some(" "),
            Self::Escape => Some("\x1b"),
            _ => None,
        }
    }
}

const fn total_len(items: &[&str]) -> usize {
    let (mut sum, mut i) = (0, 0);
    while i < items.len() {
        sum += items[i].len();
        i += 1;
    }
    sum
}

const fn pack_pool<const B: usize>(items: &[&str]) -> [u8; B] {
    let (mut out, mut pos, mut i) = ([0u8; B], 0, 0);
    while i < items.len() {
        let (bytes, mut j) = (items[i].as_bytes(), 0);
        while j < bytes.len() {
            out[pos] = bytes[j];
            pos += 1;
            j += 1;
        }
        i += 1;
    }
    assert!(pos == B, "named key pool length mismatch");
    out
}

const fn pack_offsets<const N: usize>(items: &[&str]) -> [u16; N] {
    assert!(items.len() + 1 == N, "named key offset count mismatch");
    let (mut out, mut pos, mut i) = ([0u16; N], 0, 0);
    while i < items.len() {
        let cur = items[i].as_bytes();
        assert!(!cur.is_empty(), "named key name must be non-empty");
        let mut j = 0;
        while j < cur.len() {
            assert!(cur[j].is_ascii(), "named key name must be ASCII");
            j += 1;
        }
        if i > 0 {
            assert!(
                bytes_lt(items[i - 1].as_bytes(), cur),
                "named keys must be strictly sorted in ascending ASCII order",
            );
        }
        assert!(pos <= u16::MAX as usize, "named key pool exceeds u16::MAX");
        out[i] = pos as u16;
        pos += cur.len();
        i += 1;
    }
    assert!(pos <= u16::MAX as usize, "named key pool exceeds u16::MAX");
    out[i] = pos as u16;
    out
}

#[cfg(any(test, all(target_arch = "wasm32", feature = "web")))]
const fn name_len_bounds(items: &[&str]) -> (usize, usize) {
    assert!(!items.is_empty(), "named key table must be non-empty");
    let (mut min, mut max, mut i) = (items[0].len(), items[0].len(), 1);
    while i < items.len() {
        let len = items[i].len();
        if len < min {
            min = len;
        }
        if len > max {
            max = len;
        }
        i += 1;
    }
    (min, max)
}

const fn bytes_lt(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0;
    while i < a.len() && i < b.len() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
        i += 1;
    }
    a.len() < b.len()
}
