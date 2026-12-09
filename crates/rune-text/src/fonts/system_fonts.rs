//! The system's fonts: monospace and symbol families, CJK and script fallbacks, and the font
//! directories they're found in.
//!
//! None is touched at launch: a system font loads the first time a text has a character the
//! app's own fonts lack (`TextSystem::load_fallbacks`). The platform's own fallback names the
//! font and its files, as browsers ask it: DirectWrite on Windows (`direct_write`), CoreText on
//! Apple platforms (`core_text`), `font_fallback.xml` / `fonts.xml` on Android (`android`), and
//! fontconfig in process on Linux/BSDs (`fontconfig`). No font folder is walked and no process is
//! started. `RUNE_SYSTEM_FONTS=off` or `set_system_fonts(false)` loads none at all (`switch`).

use crate::*;

#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
mod android;
#[cfg(any(target_vendor = "apple", test))]
mod apple_names;
#[cfg(test)]
mod apple_names_tests;
mod async_load;
pub(crate) mod blobs;
#[cfg(any(target_vendor = "apple", test))]
mod chinese;
#[cfg(test)]
mod chinese_tests;
mod color_table;
#[cfg(target_vendor = "apple")]
mod core_text;
mod coverage;
#[cfg(windows)]
mod direct_write;
mod dirs;
mod dispatch;
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
mod fontconfig;
mod installed;
mod keyboard;
#[cfg(test)]
mod keyboard_tests;
mod loaded_files;
mod switch;
mod warm;
#[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
mod windows_fast_path;
#[cfg(not(target_arch = "wasm32"))]
mod worker;
#[cfg(target_os = "android")]
use android as platform;
#[cfg(target_vendor = "apple")]
use core_text as platform;
#[cfg(windows)]
use direct_write as platform;
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
use fontconfig as platform;
/// Web: no system fonts to ask.
#[cfg(target_arch = "wasm32")]
mod platform {
    pub(crate) fn family_files(_: &[&str]) -> Vec<std::path::PathBuf> { Vec::new() }
    pub(crate) fn fallback_family_files(_: &[char], _: Option<&str>) -> Vec<std::path::PathBuf> { Vec::new() }
    pub(super) fn installed_families() -> Vec<super::installed::RawFamily> { Vec::new() }
    pub(super) fn prewarm() {}
}
pub use dirs::system_font_files;
pub use installed::{InstalledFamily, family_coverage, family_maps, installed_families};
pub use switch::{set_system_fonts, system_fonts_enabled};

#[cfg_attr(
    not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))),
    allow(unused_imports)
)]
pub(crate) use color_table::{first_color_emoji_family, reader_has_color_table};
use color_table::family_has_color_table;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use dirs::font_file_name;


/// Starts initializing the process-wide system font registry and preloading common fallback
/// families (symbols, colour emoji, CJK, and system monospace) on a background thread so the
/// first fallback lookup does not stall the UI or layout thread.
///
/// Safe and cheap to call from `main`, `on_ready`, or any thread; subsequent calls do nothing
/// once warm-up has started. If a synchronous/headless layout needs system fonts while warm-up is
/// still in progress, it waits for that single in-flight build rather than starting a second one;
/// live windows draw immediately with loaded fonts and relayout once uncached fallbacks arrive.
///
/// Does nothing when system fonts are disabled (`RUNE_SYSTEM_FONTS=off` or
/// [`set_system_fonts`]`(false)`), or on platforms whose system font registry needs no eager
/// process-wide build (Apple platforms, Windows, Android, and `wasm32`).
pub fn prewarm_system_fonts() {
    if !system_fonts_enabled() {
        return;
    }
    platform::prewarm();
}

/// Releases process-wide idle platform font discovery state (e.g. Linux fontconfig `SYSTEM`).
pub(crate) fn rest_platform() {
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    fontconfig::rest();
}

// Common-script symbols can inherit the script of adjacent letters. Put these families at
// the end of the requested family list, rather than registering only a Zyyy fallback.
// On Apple platforms the system font comes first (`.SF NS` on macOS, `.SF UI` on iOS): its
// keyboard symbols (⌘⇧⏎⌫⎋⌥⌃) sit on the baseline at cap height and follow the requested weight
// through its `wght` axis. Apple Symbols draws them light, small and (⇧) below the baseline next
// to app fonts' capitals.
// Apple Color Emoji loads separately on demand and sits last, so symbols with a text form keep it.
#[cfg(target_vendor = "apple")]
const SLOT_FALLBACK_FAMILIES: &[&str] = &["System Font", ".SF NS", ".SF UI"];
#[cfg(target_vendor = "apple")]
pub(crate) const SYMBOL_FAMILIES: &[&str] = &["System Font", ".SF NS", ".SF UI", "Apple Symbols", ".SF NS Symbols", "Menlo"];
#[cfg(target_vendor = "apple")]
const EMOJI_FAMILIES: &[&str] = &["Apple Color Emoji"];
// Windows loads its symbol fonts as its own fallback names them (`direct_write::fallback_files`),
// and this colour emoji family for a `U+FE0F` sequence.
#[cfg(windows)]
pub(crate) const SYMBOL_FAMILIES: &[&str] = &["Segoe UI Emoji"];
// DejaVu Sans lacks ⎋ (U+238B), which DejaVu Sans Mono has; `dejavusans` loads both files.
// Noto Sans stands in where DejaVu isn't installed (Arch and its derivatives ship Noto alone):
// without one of them, a Latin combining mark Inter lacks (U+0335, U+0322) draws as tofu.
// Current Noto releases name Symbols 2 with a space ("Noto Sans Symbols 2"), while older packages
// used "Noto Sans Symbols2"; list both so either matches fontique's family lookup.
#[cfg_attr(any(target_vendor = "apple", windows, target_os = "android"), allow(dead_code))]
pub(crate) const LINUX_SYMBOL_FAMILIES: &[&str] = &[
    "DejaVu Sans",
    "Noto Sans",
    "Noto Sans Symbols 2",
    "Noto Sans Symbols2",
    "Noto Sans Symbols",
    "DejaVu Sans Mono",
    "Noto Color Emoji",
];
#[cfg(target_os = "android")]
pub(crate) const SYMBOL_FAMILIES: &[&str] = &[
    "Roboto",
    "Noto Sans",
    "Noto Sans Symbols 2",
    "Noto Sans Symbols2",
    "Noto Sans Symbols",
    "Noto Color Emoji",
];
#[cfg(not(any(target_vendor = "apple", windows, target_os = "android")))]
pub(crate) const SYMBOL_FAMILIES: &[&str] = LINUX_SYMBOL_FAMILIES;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) const LINUX_SYMBOL_FONT_FILES: &[&str] = &[
    "dejavusans",
    "notosans-regular",
    "notosans[",
    "notosanssymbols",
    "notocoloremoji",
];

// `Family::SystemMono`: the platform's monospaced UI families, most preferred first.
// SF Mono's family name is `.SF NS Mono` on macOS and `.SF UI Mono` on iOS, as SF's is
// `.SF NS` and `.SF UI`.
#[cfg(target_vendor = "apple")]
const SYSTEM_MONO_FAMILIES: &[&str] = &[".SF NS Mono", ".SF UI Mono", "Menlo"];
#[cfg(windows)]
const SYSTEM_MONO_FAMILIES: &[&str] = &["Cascadia Mono", "Consolas", "Courier New"];
// After Android's own `monospace` family (`android::monospace_files`).
#[cfg(target_os = "android")]
const SYSTEM_MONO_FAMILIES: &[&str] = &["Droid Sans Mono", "Roboto Mono", "Noto Sans Mono", "Cutive Mono"];
// After fontconfig's own answer (`fontconfig_monospace`).
#[cfg(not(any(target_vendor = "apple", windows, target_os = "android")))]
const SYSTEM_MONO_FAMILIES: &[&str] = &["DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono", "Ubuntu Mono"];

/// The installed `Family::SystemMono` families, most preferred first, loading their files.
pub(crate) fn load_system_mono(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    loaded: &mut LoadedFiles,
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if !system_fonts_enabled() {
        return names;
    }
    // fontconfig's own `monospace`, asked in process.
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    if let Some((family, files)) = fontconfig::monospace() {
        let added = load_files(collection, aliases, loaded, files);
        aliases.record_requested(collection, &family, &added);
        names.push(family);
    }
    // Android's own `monospace` family from `font_fallback.xml` / `fonts.xml`.
    #[cfg(target_os = "android")]
    for id in load_files(collection, aliases, loaded, android::monospace_files()) {
        if let Some(name) = collection.family_name(id)
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_owned());
        }
    }
    load_files(collection, aliases, loaded, platform::family_files(SYSTEM_MONO_FAMILIES).into_iter().take(12));
    for name in SYSTEM_MONO_FAMILIES {
        if !names.iter().any(|n| n == name) { names.push((*name).to_owned()); }
    }
    names.retain(|name| aliases.resolve_id(collection, name).is_some());
    names
}

/// Whether the CSS family list `list` names `ui-monospace`, which stands for `Family::SystemMono`'s
/// families, so the mono slot can be SF Mono, whose family name is hidden.
pub(crate) fn names_system_mono(list: &str) -> bool {
    FontFamilyName::parse_css_list(list).flatten().any(|f| f == FontFamilyName::Generic(parley::GenericFamily::UiMonospace))
}

/// Whether a `Family::Named` CSS list (containing a comma) names unquoted `ui-monospace`.
pub(crate) fn named_list_uses_system_mono(list: &str) -> bool {
    list.contains(',') && names_system_mono(list)
}

/// Parses `list`, replacing unquoted `ui-monospace` with `system_mono`, returning `(out, saw)`.
fn expand_ui_monospace<'a>(list: &'a str, system_mono: &'a [String]) -> (Vec<FontFamilyName<'a>>, bool) {
    let mut saw = false;
    let mut out = Vec::new();
    for f in FontFamilyName::parse_css_list(list).flatten() {
        if f == FontFamilyName::Generic(parley::GenericFamily::UiMonospace) {
            saw = true;
            out.extend(system_mono.iter().map(|name| FontFamilyName::named(name)));
        } else {
            out.push(f);
        }
    }
    (out, saw)
}

/// `list` parsed, with `ui-monospace` replaced by the installed `Family::SystemMono` families.
/// When that leaves no named family (no monospace font installed, or the web), `sans` follows,
/// so text still finds a font.
pub(crate) fn family_list<'a>(list: &'a str, system_mono: &'a [String], sans: &'a str) -> Vec<FontFamilyName<'a>> {
    let (mut out, system) = expand_ui_monospace(list, system_mono);
    if system && !out.iter().any(|f| matches!(f, FontFamilyName::Named(_))) {
        out.extend(FontFamilyName::parse_css_list(sans).flatten());
    }
    out
}

/// The installed families among `names`, loading their system font files.
pub(crate) fn load_families(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    loaded: &mut LoadedFiles,
    names: &[&'static str],
) -> Vec<&'static str> {
    if !system_fonts_enabled() {
        return Vec::new();
    }
    load_files(collection, aliases, loaded, platform::family_files(names));
    present_families(collection, aliases, names)
}

/// The families from `names` present in `collection`, in order.
pub(crate) fn present_families(
    collection: &mut Collection,
    aliases: &super::aliases::FamilyAliases,
    names: &[&'static str],
) -> Vec<&'static str> {
    names.iter().copied().filter(|name| aliases.resolve_id(collection, name).is_some()).collect()
}

/// File-name fragments (lowercase) of the CJK fonts desktops ship, most preferred first: what the
/// tests check for what's installed (the platform's fallback finds the files the app loads).
/// macOS names Hiragino Sans's files in Japanese (`ヒラギノ角ゴシック W3.ttc`), in either Unicode
/// form.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const CJK_FONT_FILES: [&str; 30] = [
    "notosanscjk", "notosanssc", "notosansjp", "notosanstc", "notosanshk", "notosanskr", "sourcehansans",
    "notoserifcjk", "sourcehanserif", "pingfang", "hiragino",
    "\u{30d2}\u{30e9}\u{30ae}\u{30ce}\u{89d2}\u{30b4}\u{30b7}\u{30c3}\u{30af}w3",
    "\u{30d2}\u{30e9}\u{30ad}\u{3099}\u{30ce}\u{89d2}\u{30b3}\u{3099}\u{30b7}\u{30c3}\u{30af}w3",
    "\u{30d2}\u{30e9}\u{30ae}\u{30ce}\u{89d2}\u{30b4}\u{30b7}\u{30c3}\u{30af}w6",
    "\u{30d2}\u{30e9}\u{30ad}\u{3099}\u{30ce}\u{89d2}\u{30b3}\u{3099}\u{30b7}\u{30c3}\u{30af}w6",
    "applesdgothicneo", "msyh", "yugoth", "meiryo",
    "malgun", "msjh", "wqy", "wenquanyi", "droidsansfallback", "sarasa", "lxgw", "ukai", "uming", "simsun",
    "applegothic",
];

/// Deduplicated family IDs resolved from a single slot CSS list (`sans` or `mono`).
fn slot_family_ids(
    collection: &mut Collection,
    aliases: &super::aliases::FamilyAliases,
    slot: &str,
) -> Vec<FamilyId> {
    let mut ids = Vec::new();
    for f in css_or_named(slot) {
        if let FontFamilyName::Named(name) = f
            && let Some(id) = aliases.resolve_id(collection, &name)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// Family IDs present in *both* the sans and mono slots. Only families in both slots are already
/// tried before CJK script fallbacks on every text stack; a CJK family in `sans` alone must stay
/// eligible for `cjk_families` so `Family::Mono` and inline `Span::mono()` runs can fall back to it.
fn shared_primary_family_ids(
    collection: &mut Collection,
    aliases: &super::aliases::FamilyAliases,
    sans: &str,
    mono: &str,
) -> Vec<FamilyId> {
    let sans_ids = slot_family_ids(collection, aliases, sans);
    let mono_ids = slot_family_ids(collection, aliases, mono);
    sans_ids.into_iter().filter(|id| mono_ids.contains(id)).collect()
}

/// Whether family `id`'s default (or first) face maps any CJK codepoint (`is_cjk`) to a non-zero
/// glyph ID. Used to share CJK-capable `sans` families with `mono` via `cjk_families` without
/// adding Latin-only primary fonts to CJK fallback stacks.
fn family_covers_cjk(
    collection: &mut Collection,
    source_cache: &mut SourceCache,
    id: FamilyId,
) -> bool {
    let Some(font) = collection
        .family(id)
        .and_then(|f| f.default_font().or_else(|| f.fonts().first()).cloned())
    else {
        return false;
    };
    let Some(blob) = font.load(Some(source_cache)) else {
        return false;
    };
    let Ok(face) = skrifa::FontRef::from_index(blob.as_ref(), font.index()) else {
        return false;
    };
    use skrifa::MetadataProvider;
    let cmap = face.charmap();
    if ['一', '的', 'あ', '가', 'ㄅ']
        .into_iter()
        .any(|ch| cmap.map(ch).is_some_and(|gid| gid.to_u32() != 0))
    {
        return true;
    }
    cmap.mappings()
        .any(|(cp, gid)| gid.to_u32() != 0 && char::from_u32(cp).is_some_and(is_cjk))
}

/// The CJK fonts in `files` as fallbacks after the app's, memory-mapped, so a 20 MB CJK
/// collection costs a mapping, not a read. Every CJK fallback so far (`all`) is ordered again
/// for each language, so a Japanese font loaded after a Chinese one still comes first for
/// Japanese text.
#[cfg(test)]
fn register_system_cjk(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    loaded: &mut LoadedFiles,
    files: Vec<std::path::PathBuf>,
    families: (&str, &str),
    all: &mut Vec<FamilyId>,
) {
    let added = load_files(collection, aliases, loaded, files.into_iter().take(16));
    register_system_cjk_ids(collection, aliases, added, families, all);
}

#[cfg(test)]
pub(super) fn register_system_cjk_ids(
    collection: &mut Collection,
    aliases: &super::aliases::FamilyAliases,
    added: Vec<FamilyId>,
    families: (&str, &str),
    all: &mut Vec<FamilyId>,
) {
    let shared_primary = shared_primary_family_ids(collection, aliases, families.0, families.1);
    let before = all.len();
    for id in added {
        if !shared_primary.contains(&id) && !all.contains(&id) {
            all.push(id);
        }
    }
    if all.len() > before {
        super::language::register(collection, all);
    }
}

/// What `TextSystem::load_fallbacks` has looked up, so each system font is looked for once.
#[derive(Default)]
pub(crate) struct Fallbacks {
    /// The families registered from the app's initial font slices, deduplicated in registration order.
    pub(crate) own_families: Vec<FamilyId>,
    /// Characters already looked up (Windows: each asked of DirectWrite once).
    asked: std::collections::HashSet<char>,
    /// The locales the system's CJK fonts were looked up for (Windows), or whether they were
    /// loaded at all (elsewhere: `Some(None)`).
    cjk: Vec<Option<String>>,
    /// The system UI text family was loaded for an unresolved font slot (Apple).
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    slot_fallback: bool,
    /// The symbol families were loaded (elsewhere than Windows, where each comes on its own).
    #[cfg_attr(windows, allow(dead_code))]
    symbols: bool,
    /// System CJK fallback families loaded on demand, in load order.
    system_cjk: Vec<FamilyId>,
    /// Every CJK fallback family currently registered, the app's non-primary then the system's.
    cjk_families: Vec<FamilyId>,
    /// Segoe UI Symbol is loaded, for symbols with a text form (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    text_symbols: bool,
    /// Direct-path Windows CJK (`msyh.ttc`) and UI symbol (`segoeui.ttf`) fast-path state.
    #[cfg(any(windows, all(test, not(target_arch = "wasm32"))))]
    windows_fast: windows_fast_path::WindowsFastPathState,
    /// Cached colour-table check (`COLR`, `CBDT` or `sbix`) per registered `FamilyId`.
    color_families: HashMap<FamilyId, bool>,
    /// Cached fixed-pitch check (`post.isFixedPitch` / `OS/2` PANOSE) per registered `FamilyId`.
    monospace_families: HashMap<FamilyId, bool>,
    /// Off-thread fallback loading state (live windows only; disabled in headless/test runs).
    async_load: async_load::AsyncFallbacks,
}

impl Fallbacks {
    pub(crate) fn new(registered: &[FamilyId]) -> Self {
        let mut own_families = Vec::new();
        for &id in registered {
            if !own_families.contains(&id) {
                own_families.push(id);
            }
        }
        Fallbacks { own_families, ..Default::default() }
    }

    pub(crate) fn clear_color_family_cache(&mut self) {
        self.color_families.clear();
        self.monospace_families.clear();
    }
}

/// Han, kana, hangul, bopomofo and their punctuation and full-width forms.
fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x11FF | 0x2E80..=0x2FDF | 0x2FF0..=0x303F | 0x3040..=0x31FF | 0x3200..=0x4DBF | 0x4E00..=0x9FFF
        | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Characters no font is looked up for: controls, joiners, bidi marks, variation selectors,
/// tags and private-use icons (an app's icon font has them or nothing does).
fn needs_no_font(ch: char) -> bool {
    ch.is_control()
        || matches!(ch as u32,
            0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xFE00..=0xFE0F | 0xFEFF | 0xE0000..=0xE0FFF
            | 0xE000..=0xF8FF | 0xF0000..=0x10FFFF)
}

/// Interned family names: the symbol stack holds `&'static str`s, and the families a process
/// can add are the system's few fallback fonts, each named once.
fn intern(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = names.iter().find(|n| **n == name) {
        return n;
    }
    let n: &'static str = Box::leak(name.into());
    names.push(n);
    n
}

impl TextSystem {
    #[cfg(target_vendor = "apple")]
    fn load_named_symbol_families(&mut self, query_names: &[&str], register_names: &[&'static str], is_emoji: bool) {
        load_files(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, core_text::family_files(query_names));
        for name in present_families(&mut self.font_cx.collection, &self.family_aliases, register_names) {
            self.push_symbol_family(name, is_emoji);
        }
    }

    #[cfg(target_vendor = "apple")]
    fn load_symbol_families(&mut self) {
        self.fallbacks.symbols = true;
        let to_load = if self.fallbacks.slot_fallback {
            &SYMBOL_FAMILIES[SLOT_FALLBACK_FAMILIES.len()..]
        } else {
            SYMBOL_FAMILIES
        };
        self.load_named_symbol_families(to_load, SYMBOL_FAMILIES, false);
    }

    #[cfg(target_vendor = "apple")]
    fn load_emoji_family(&mut self) {
        self.load_named_symbol_families(EMOJI_FAMILIES, EMOJI_FAMILIES, true);
    }

    #[cfg(not(any(windows, target_vendor = "apple")))]
    fn load_symbol_families(&mut self) {
        self.fallbacks.symbols = true;
        self.symbol_families = load_families(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, SYMBOL_FAMILIES);
        self.emoji = self.symbol_families.iter().copied().find(|f| f.contains("Emoji"));
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        if self.emoji.is_none()
            && let Some((family, files)) = fontconfig::emoji()
        {
            self.add_fallback_emoji(&family, files);
        }
        #[cfg(target_os = "android")]
        if self.emoji.is_none() {
            let files = android::emoji_files();
            if !files.is_empty() {
                self.add_fallback_emoji("", files);
            }
        }
    }

    /// Loads `files` and registers `family` (from fontconfig's generic `emoji`, or Android's
    /// `und-Zsye` fallback) at the end of `symbol_families` as the colour emoji family when none
    /// is set yet.
    #[cfg_attr(not(all(unix, not(target_vendor = "apple"))), allow(dead_code))]
    pub(crate) fn add_fallback_emoji(&mut self, family: &str, files: Vec<std::path::PathBuf>) {
        if self.emoji.is_some() {
            return;
        }
        let added = load_files(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, files);
        self.finish_fallback_emoji(family, added);
    }

    #[cfg_attr(not(all(unix, not(target_vendor = "apple"))), allow(dead_code))]
    pub(super) fn finish_fallback_emoji(&mut self, family: &str, added: Vec<FamilyId>) {
        let emoji_id = self
            .family_aliases
            .resolve_id(&mut self.font_cx.collection, family)
            .or_else(|| added.iter().copied().find(|&id| family_has_color_table(&mut self.font_cx.collection, id)))
            .or_else(|| added.into_iter().next());
        if let Some(name) = emoji_id.and_then(|id| self.font_cx.collection.family_name(id)).map(intern) {
            self.push_symbol_family(name, true);
        }
    }

    /// Registers CJK fallback families for all slots: the app's non-primary families, any
    /// CJK-capable `sans` family absent from `mono` (so `Family::Mono` and inline `Span::mono()`
    /// runs inherit it instead of drawing `.notdef`), and any loaded system CJK families not
    /// already present in both `sans` and `mono`. When a slot still resolves to no family and no
    /// bundled family is registered, includes the app's registered families so a host with no
    /// system fonts falls back to a bundled font instead of measuring as zero. Run where the slots
    /// are set.
    pub(crate) fn sync_cjk_fallbacks(&mut self) {
        let collection = &mut self.font_cx.collection;
        let source_cache = &mut self.font_cx.source_cache;
        let aliases = &self.family_aliases;
        let sans_ids = slot_family_ids(collection, aliases, &self.families.0);
        let mono_ids = slot_family_ids(collection, aliases, &self.families.1);
        let mut next: Vec<FamilyId> = Vec::new();
        for &id in &self.fallbacks.own_families {
            if !sans_ids.contains(&id) && !mono_ids.contains(&id) && !next.contains(&id) {
                next.push(id);
            }
        }
        for &id in &sans_ids {
            if !mono_ids.contains(&id)
                && !next.contains(&id)
                && family_covers_cjk(collection, source_cache, id)
            {
                next.push(id);
            }
        }
        for &id in &self.fallbacks.system_cjk {
            let in_both = sans_ids.contains(&id) && mono_ids.contains(&id);
            if !in_both && !next.contains(&id) {
                next.push(id);
            }
        }
        if (!slot_resolves(collection, aliases, &self.sans) || !slot_resolves(collection, aliases, &self.mono))
            && !self.fallbacks.own_families.iter().any(|id| next.contains(id))
        {
            for &id in &self.fallbacks.own_families {
                if !next.contains(&id) {
                    next.push(id);
                }
            }
        }
        if next != self.fallbacks.cjk_families {
            self.register_cjk_fallbacks(&next);
            self.fallbacks.cjk_families = next;
        }
    }

    /// When the sans or mono slot names no family the collection has, loads the system font
    /// its text falls back to, once, so a missing family draws in the system's font, not
    /// nothing (`load_fallbacks` loads nothing for Latin text). Run where the slots are set.
    pub(crate) fn load_slot_fallbacks(&mut self) {
        if !self.allows_system_fonts() {
            return;
        }
        let collection = &mut self.font_cx.collection;
        let aliases = &self.family_aliases;
        if slot_resolves(collection, aliases, &self.sans) && slot_resolves(collection, aliases, &self.mono) {
            return;
        }
        let _fallback = crate::profile::TextStageScope::enter(crate::profile::TextStage::SystemFallback);
        #[cfg(windows)]
        // Windows' fallback for Latin; `asked` is otherwise never given ASCII.
        if self.fallbacks.asked.insert('A') {
            let locale = self.language.as_ref().map(|l| l.to_string());
            self.add_symbol_files(direct_write::fallback_files(&['A'], locale.as_deref()));
        }
        #[cfg(target_vendor = "apple")]
        if !self.fallbacks.slot_fallback && !self.fallbacks.symbols {
            self.fallbacks.slot_fallback = true;
            self.load_named_symbol_families(SLOT_FALLBACK_FAMILIES, SLOT_FALLBACK_FAMILIES, false);
        }
        #[cfg(not(any(windows, target_vendor = "apple")))]
        if !self.fallbacks.symbols {
            let _ = self.load_symbol_families_maybe_async(false);
        }
    }

    /// Adds `name` to `symbol_families`, keeping colour emoji families at the end so a symbol
    /// with a text form keeps it.
    fn push_symbol_family(&mut self, name: &'static str, is_emoji: bool) {
        if is_emoji {
            self.emoji.get_or_insert(name);
        }
        if self.symbol_families.contains(&name) {
            return;
        }
        if is_emoji {
            self.symbol_families.push(name);
        } else {
            let at = self
                .symbol_families
                .iter()
                .position(|f| self.emoji == Some(*f) || f.contains("Emoji"))
                .unwrap_or(self.symbol_families.len());
            self.symbol_families.insert(at, name);
        }
    }

    /// The families in `files` at the end of every family stack, colour emoji last, so a symbol
    /// with a text form keeps it.
    pub(crate) fn add_symbol_files(&mut self, files: Vec<std::path::PathBuf>) {
        let added = load_files(&mut self.font_cx.collection, &mut self.family_aliases, &mut self.font_files, files);
        self.register_symbol_family_ids(added);
    }

    pub(super) fn register_symbol_family_ids(&mut self, ids: Vec<FamilyId>) {
        for id in ids {
            let Some(name) = self.font_cx.collection.family_name(id).map(intern) else { continue };
            // A family's tables are read only until the colour emoji family is known.
            let is_emoji = self.emoji == Some(name)
                || name.contains("Emoji")
                || (self.emoji.is_none() && family_has_color_table(&mut self.font_cx.collection, id));
            self.push_symbol_family(name, is_emoji);
        }
    }

    /// Loads the symbol families now, as a text needing them would (tests check what's installed).
    #[cfg(test)]
    pub(crate) fn load_symbol_fonts(&mut self) {
        let text = "\u{2318}\u{2713}\u{FE0F}\u{1F600}";
        let routes = fallback::routes(text);
        self.load_fallbacks(text, rune_core::tok::TextStyle::new(14.0, 400.0), &[], &crate::layout::span_map::SpanMap::empty(), &[], &routes, None);
    }
}

/// The files of the installed family `name` (any of its names, case aside), found through the
/// platform's own list of fonts: DirectWrite's system collection on Windows, CoreText on macOS
/// and fontconfig on Linux. The lookup runs in a collection of its own, so the app's collection
/// gains only the files of the families text asks for, and its own families still come first.
pub(crate) fn installed_family_files(name: &str) -> Vec<std::path::PathBuf> {
    platform::family_files(&[name])
}

/// Parses a CSS family list, falling back to one literal family name when CSS parsing yields
/// nothing (for hidden family names such as `.SF NS` that are not CSS identifiers).
fn css_or_named(list: &str) -> Vec<FontFamilyName<'_>> {
    let parsed: Vec<FontFamilyName<'_>> = FontFamilyName::parse_css_list(list).flatten().collect();
    if parsed.is_empty() && !list.trim().is_empty() && !list.contains(',') {
        vec![FontFamilyName::named(list)]
    } else {
        parsed
    }
}

/// Parses an explicit emoji family setting: a CSS family list when it contains a comma or outer
/// quotes, or a single literal family name otherwise (so names with spaces, digits, or leading
/// dots such as `"Twemoji 17"` or `".Apple Color Emoji UI"` work without CSS quoting).
pub(crate) fn emoji_family_list(list: &str) -> Vec<FontFamilyName<'_>> {
    let trimmed = list.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains(',')
        || (trimmed.len() >= 2
            && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
                || (trimmed.starts_with('\'') && trimmed.ends_with('\''))))
    {
        css_or_named(trimmed)
            .into_iter()
            .filter(|f| matches!(f, FontFamilyName::Named(_)))
            .collect()
    } else {
        vec![FontFamilyName::named(trimmed)]
    }
}



/// Whether the slot `list` names a family the collection has, or `ui-monospace`, whose
/// families load with the text that asks for them (`family_list` then falls back to sans).
fn slot_resolves(collection: &mut Collection, aliases: &super::aliases::FamilyAliases, list: &str) -> bool {
    names_system_mono(list)
        || css_or_named(list).iter().any(|f| matches!(f, FontFamilyName::Named(name) if aliases.resolve_id(collection, name).is_some()))
}

/// `Family::Named`'s families: one literal name, or a CSS list when it has a comma (with unquoted
/// `ui-monospace` replaced by `system_mono`, matching `family_list`).
pub(crate) fn named_list<'a>(list: &'a str, system_mono: &'a [String]) -> Vec<FontFamilyName<'a>> {
    if list.contains(',') {
        expand_ui_monospace(list, system_mono).0
    } else {
        vec![FontFamilyName::named(list)]
    }
}

pub(crate) use loaded_files::LoadedFiles;

pub(crate) fn register_blob(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: parley::fontique::Blob<u8>,
) -> Vec<FamilyId> {
    let registered = collection.register_fonts(blob.clone(), None);
    aliases.record_faces(collection, blob.as_ref(), &registered);
    let mut added: Vec<FamilyId> = registered.into_iter().map(|(id, _)| id).collect();
    added.sort_unstable();
    added.dedup();
    added
}

/// The families of `paths`, in order, loading each file the first time via the shared memory-mapped
/// blob cache. Nothing while system fonts are off (`set_system_fonts`).
fn load_files(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    loaded: &mut LoadedFiles,
    paths: impl IntoIterator<Item = std::path::PathBuf>,
) -> Vec<FamilyId> {
    loaded.load_files(collection, aliases, paths)
}

/// Like [`load_files`], registering already-mapped `(PathBuf, Blob<u8>)` entries with zero file I/O.
pub(super) fn load_preloaded(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    loaded: &mut LoadedFiles,
    entries: impl IntoIterator<Item = (std::path::PathBuf, parley::fontique::Blob<u8>)>,
) -> Vec<FamilyId> {
    loaded.load_preloaded(collection, aliases, entries)
}

fn append_unique_fallbacks(collection: &mut Collection, key: FallbackKey, ids: &[FamilyId]) {
    let existing: Vec<FamilyId> = collection.fallback_families(key).collect();
    let fresh: Vec<FamilyId> = ids.iter().copied().filter(|id| !existing.contains(id)).collect();
    if !fresh.is_empty() {
        collection.append_fallbacks(key, fresh.into_iter());
    }
}

impl TextSystem {
    /// Registers CJK fallback families on `font_cx.collection`, merging monotonically when the
    /// collection is shared across windows so one window never clears another's CJK fallbacks.
    pub(super) fn register_cjk_fallbacks(&mut self, ids: &[FamilyId]) {
        if let Some(shared) = self.shared_fonts.as_ref() {
            let mut global = shared.cjk_fallbacks.lock().unwrap_or_else(|e| e.into_inner());
            let before = global.len();
            for &id in ids {
                if !global.contains(&id) {
                    global.push(id);
                }
            }
            if global.len() > before {
                super::language::register(&mut self.font_cx.collection, &global);
            }
        } else {
            super::language::register(&mut self.font_cx.collection, ids);
        }
    }

    /// Appends deduplicated fallback families for `script` (plus `Latn` for Arabic/Hebrew common
    /// punctuation), serialized across windows sharing a collection.
    pub(super) fn append_script_fallbacks(&mut self, script: &[u8; 4], added: &[FamilyId]) {
        if added.is_empty() {
            return;
        }
        let _guard = self
            .shared_fonts
            .as_ref()
            .map(|shared| shared.script_fallbacks.lock().unwrap_or_else(|e| e.into_inner()));
        // The Arabic comma, semicolon and question mark (and Urdu's full stop) are Common
        // characters: after Latin text they join its run, which looks only at Latin fallbacks.
        if matches!(script, b"Arab" | b"Hebr") {
            append_unique_fallbacks(
                &mut self.font_cx.collection,
                FallbackKey::new(Script::from_bytes(*b"Latn"), None),
                added,
            );
        }
        append_unique_fallbacks(
            &mut self.font_cx.collection,
            FallbackKey::new(Script::from_bytes(*script), None),
            added,
        );
    }
}

#[cfg(test)]
mod cjk_mono_tests;
#[cfg(test)]
mod emoji_family_tests;
#[cfg(test)]
mod named_list_tests;
#[cfg(test)]
pub(crate) mod tests;
