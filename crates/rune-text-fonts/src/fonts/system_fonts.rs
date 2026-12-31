//! The system's fonts: monospace and symbol families, CJK and script fallbacks, and the font
//! directories they're found in.
//!
//! None is touched at launch: a system font loads the first time a text has a character the
//! app's own fonts lack (`TextSystem::load_fallbacks`). The platform's own fallback names the
//! font and its files, as browsers ask it: DirectWrite on Windows (`direct_write`), CoreText on
//! Apple platforms (`core_text`), `font_fallback.xml` / `fonts.xml` on Android (`android`), and
//! fontconfig in process on Linux/BSDs (`fontconfig`). No font folder is walked and no process is
//! started. `RUNE_SYSTEM_FONTS=off` or `set_system_fonts(false)` loads none at all (`switch`).

use crate::fonts::collection::{FamilyId, FontCollection as Collection};
#[cfg(any(test, feature = "test-hooks"))]
use crate::fonts::fallback;
use rune_core::{HashMap as FxHashMap, HashSet as FxHashSet};

#[cfg(any(target_os = "android", all(test, not(target_arch = "wasm32"))))]
mod android;
#[cfg(any(target_vendor = "apple", test))]
mod apple_names;
#[cfg(test)]
mod apple_names_tests;
pub mod async_load;
pub use async_load::AsyncWaker;
#[cfg(any(test, feature = "test-hooks"))]
pub use async_load::PreloadedFont;
pub mod blobs;
#[cfg(any(target_vendor = "apple", test))]
mod chinese;
#[cfg(test)]
mod chinese_tests;
mod color_table;
#[cfg(target_vendor = "apple")]
mod core_text;
pub mod coverage;
#[cfg(windows)]
pub mod direct_write;
mod dirs;
pub mod dispatch;
mod family_names;
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
pub mod fontconfig;
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
pub mod fontconfig_ffi;
pub mod installed;
mod keyboard;
mod loaded_files;
pub mod mmap;
pub mod script_fallbacks;
pub mod switch;
pub mod warm;
#[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
pub mod windows_fast_path;
#[cfg(not(target_arch = "wasm32"))]
pub mod worker;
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
    pub fn family_files(_: &[&str]) -> Vec<std::path::PathBuf> { Vec::new() }
    pub fn fallback_family_files(_: &[char], _: Option<&str>) -> Vec<std::path::PathBuf> { Vec::new() }
    pub fn installed_families() -> Vec<super::installed::RawFamily> { Vec::new() }
    pub fn prewarm() {}
}
pub use dirs::system_font_files;
pub use installed::{InstalledFamily, family_coverage, family_maps, installed_families};
pub use switch::{set_system_fonts, system_fonts_enabled};

use family_names::{css_or_named, slot_resolves};
pub use family_names::{
    emoji_family_list, family_list, named_list, named_list_uses_system_mono, names_system_mono,
    present_families,
};
#[cfg(test)]
pub use family_names::family_list_for;
pub use script_fallbacks::is_cjk;
use script_fallbacks::shared_primary_family_ids;
#[cfg(any(test, feature = "test-hooks"))]
pub use script_fallbacks::register_system_cjk;
#[cfg(any(test, feature = "test-hooks"))]
pub use script_fallbacks::register_system_cjk_ids;

#[cfg(any(test, feature = "test-hooks"))]
pub use color_table::first_color_emoji_family;
pub use color_table::reader_has_color_table;
use color_table::family_has_color_table;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub use dirs::font_file_name;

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
/// process-wide build (Apple platforms, Android, and `wasm32`; Windows warms only the user
/// locale's single primary CJK font file when running under a `zh`/`ja`/`ko` locale).
pub fn prewarm_system_fonts() {
    if !system_fonts_enabled() {
        return;
    }
    platform::prewarm();
}

/// Releases idle process-wide and thread-local platform font caches: unreferenced system font
/// blobs, memoized optical-scale face lookups, Linux fontconfig `SYSTEM`, Windows DirectWrite
/// system font collections and fallback table, and Apple CoreText Chinese fallback cascades and
/// hidden-family public-name lookups. Cleared caches repopulate lazily on next demand; held
/// `FontBlob` handles and recorded per-family optical scales stay intact.
pub fn rest_platform() {
    blobs::rest();
    super::optical_scale::rest();
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    fontconfig::rest();
    #[cfg(windows)]
    direct_write::rest();
    #[cfg(target_vendor = "apple")]
    core_text::rest();
}

#[cfg(test)]
/// Serializes unit tests that invoke `rest_platform()` or assert against shared platform caches.
pub(crate) fn lock_rest_tests() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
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
pub const SYMBOL_FAMILIES: &[&str] = &["System Font", ".SF NS", ".SF UI", "Apple Symbols", ".SF NS Symbols", "Menlo"];
#[cfg(target_vendor = "apple")]
const EMOJI_FAMILIES: &[&str] = &["Apple Color Emoji"];
// Windows loads its symbol fonts as its own fallback names them (`direct_write::fallback_files`),
// and this colour emoji family for a `U+FE0F` sequence.
#[cfg(windows)]
pub const SYMBOL_FAMILIES: &[&str] = &["Segoe UI Emoji"];
// DejaVu Sans lacks ⎋ (U+238B), which DejaVu Sans Mono has; `dejavusans` loads both files.
// Noto Sans stands in where DejaVu isn't installed (Arch and its derivatives ship Noto alone):
// without one of them, a Latin combining mark Inter lacks (U+0335, U+0322) draws as tofu.
// Current Noto releases name Symbols 2 with a space ("Noto Sans Symbols 2"), while older packages
// used "Noto Sans Symbols2"; list both so either matches fontique's family lookup.
// Colour emoji loads separately on demand via `FallbackSlot::Emoji` and sits last, matching Apple,
// so plain text-presentation symbols (such as `→` or `✓`) do not map or copy the emoji font.
#[cfg_attr(any(target_vendor = "apple", windows, target_os = "android", target_arch = "wasm32"), allow(dead_code))]
pub const LINUX_SYMBOL_FAMILIES: &[&str] = &[
    "DejaVu Sans",
    "Noto Sans",
    "Noto Sans Symbols 2",
    "Noto Sans Symbols2",
    "Noto Sans Symbols",
    "DejaVu Sans Mono",
];
#[cfg_attr(any(target_vendor = "apple", windows, target_arch = "wasm32"), allow(dead_code))]
pub const LINUX_EMOJI_FAMILIES: &[&str] = &["Noto Color Emoji"];
#[cfg(all(unix, not(target_vendor = "apple")))]
const EMOJI_FAMILIES: &[&str] = LINUX_EMOJI_FAMILIES;
#[cfg(target_os = "android")]
pub const SYMBOL_FAMILIES: &[&str] = &[
    "Roboto",
    "Noto Sans",
    "Noto Sans Symbols 2",
    "Noto Sans Symbols2",
    "Noto Sans Symbols",
];
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
pub const SYMBOL_FAMILIES: &[&str] = LINUX_SYMBOL_FAMILIES;
#[cfg(not(any(unix, windows)))]
pub const SYMBOL_FAMILIES: &[&str] = &[
    "DejaVu Sans",
    "Noto Sans",
    "Noto Sans Symbols 2",
    "Noto Sans Symbols2",
    "Noto Sans Symbols",
    "DejaVu Sans Mono",
    "Noto Color Emoji",
];
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub const LINUX_SYMBOL_FONT_FILES: &[&str] = &[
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

/// File-name fragments (lowercase) of the CJK fonts desktops ship, most preferred first: what the
/// tests check for what's installed (the platform's fallback finds the files the app loads).
/// macOS names Hiragino Sans's files in Japanese (`ヒラギノ角ゴシック W3.ttc`), in either Unicode
/// form.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub const CJK_FONT_FILES: [&str; 30] = [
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

/// Cap on distinct `.notdef` code points tracked for cross-chunk synchronous fallback resolution.
const MAX_UNRESOLVED_CHARS: usize = 64;

/// What `TextSystem::load_fallbacks` has looked up, so each system font is looked for once.
#[derive(Default)]
pub struct Fallbacks {
    /// The families registered from the app's initial font slices, deduplicated in registration order.
    pub own_families: Vec<FamilyId>,
    /// Characters already looked up (Windows: each asked of DirectWrite once).
    pub asked: FxHashSet<char>,
    /// The locales the system's CJK fonts were looked up for (Windows), or whether they were
    /// loaded at all (elsewhere: `Some(None)`).
    pub cjk: Vec<Option<String>>,
    /// The system UI text family was loaded for an unresolved font slot (Apple/Windows).
    #[cfg_attr(not(any(windows, target_vendor = "apple")), allow(dead_code))]
    slot_fallback: bool,
    /// The symbol families were loaded (elsewhere than Windows, where each comes on its own).
    #[cfg_attr(windows, allow(dead_code))]
    pub symbols: bool,
    /// System CJK fallback families loaded on demand, in load order.
    pub system_cjk: Vec<FamilyId>,
    /// Every CJK fallback family currently registered, the app's non-primary then the system's.
    pub cjk_families: Vec<FamilyId>,
    /// Segoe UI Symbol is loaded, for symbols with a text form (Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub text_symbols: bool,
    /// Direct-path Windows CJK (`msyh.ttc`) and UI symbol (`segoeui.ttf`) fast-path state.
    #[cfg(any(windows, all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
    pub windows_fast: windows_fast_path::WindowsFastPathState,
    /// Cached colour-table check (`COLR`, `CBDT` or `sbix`) per registered `FamilyId`.
    color_families: FxHashMap<FamilyId, bool>,
    /// Cached fixed-pitch check (`post.isFixedPitch` / `OS/2` PANOSE) per registered `FamilyId`.
    monospace_families: FxHashMap<FamilyId, bool>,
    /// Off-thread fallback loading state (live windows only; disabled in headless/test runs).
    pub async_load: async_load::AsyncFallbacks,
    /// Defers `language::register` until `load_cold_fallbacks` finishes batching all locale loads.
    pub cjk_register_deferred: bool,
    pub cjk_register_dirty: bool,
    /// Distinct non-control `.notdef` code points seen since the last full invalidation or arrival
    /// (capped at `MAX_UNRESOLVED_CHARS`; `unresolved_overflow` marks conservative saturation).
    pub unresolved_chars: Vec<char>,
    pub unresolved_overflow: bool,
    /// Bumped when a synchronous fallback load covers a tracked `.notdef` character or when
    /// unresolved/pending fallback state has no exact recorded code points.
    pub unresolved_resolved_epoch: u64,
    /// Enables the browser `"Rune Platform"` emoji fallback path in non-browser tests.
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")), any(test, feature = "test-hooks")))]
    #[doc(hidden)]
    pub platform_emoji_fallback: bool,
}

impl Fallbacks {
    pub fn new(registered: &[FamilyId]) -> Self {
        let mut own_families = Vec::new();
        for &id in registered {
            if !own_families.contains(&id) {
                own_families.push(id);
            }
        }
        Fallbacks { own_families, ..Default::default() }
    }

    pub fn clear_color_family_cache(&mut self) {
        self.color_families.clear();
        self.monospace_families.clear();
    }

    pub fn record_unresolved_char(&mut self, ch: char) {
        if self.unresolved_overflow || self.unresolved_chars.contains(&ch) {
            return;
        }
        if self.unresolved_chars.len() >= MAX_UNRESOLVED_CHARS {
            self.unresolved_chars.clear();
            self.unresolved_overflow = true;
            return;
        }
        self.unresolved_chars.push(ch);
    }

    pub fn mark_unresolved_overflow(&mut self) {
        self.unresolved_chars.clear();
        self.unresolved_overflow = true;
    }

    pub fn clear_unresolved_chars(&mut self) {
        self.unresolved_chars.clear();
        self.unresolved_overflow = false;
    }

    pub fn bump_unresolved_resolved(&mut self) {
        self.unresolved_resolved_epoch = self.unresolved_resolved_epoch.wrapping_add(1);
        self.clear_unresolved_chars();
    }
}

/// Characters no font is looked up for: controls, joiners, bidi marks, variation selectors,
/// tags and private-use icons (an app's icon font has them or nothing does).
pub fn needs_no_font(ch: char) -> bool {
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

/// Font paths (sync) or pre-mapped blobs (cached/async) to register into `TextSystem`.
pub enum FontSource { Paths(Vec<std::path::PathBuf>), Preloaded(Vec<async_load::PreloadedFont>) }

impl super::FontState {
    pub fn load_font_files(&mut self, paths: impl IntoIterator<Item = std::path::PathBuf>) -> Vec<FamilyId> {
        load_files(&mut self.fonts, &mut self.family_aliases, &mut self.font_files, paths)
    }
    pub fn load_preloaded_fonts(&mut self, entries: impl IntoIterator<Item = async_load::PreloadedFont>) -> Vec<FamilyId> {
        load_preloaded(&mut self.fonts, &mut self.family_aliases, &mut self.font_files, entries)
    }
    pub fn load_font_source(&mut self, source: FontSource) -> Vec<FamilyId> {
        match source { FontSource::Paths(p) => self.load_font_files(p), FontSource::Preloaded(e) => self.load_preloaded_fonts(e) }
    }
    pub fn present_font_families(&mut self, names: &[&'static str]) -> Vec<&'static str> {
        present_families(&self.fonts, &self.family_aliases, names)
    }

    /// Marks `has_unresolved_fallback` with conservative overflow when specific `.notdef` code
    /// points are not tracked (such as an async-deferred lookup or plain-ASCII fast path).
    #[inline]
    pub fn mark_unresolved_fallback(&mut self) {
        self.has_unresolved_fallback = true;
        self.fallbacks.mark_unresolved_overflow();
    }

    /// Bumps `fallbacks.unresolved_resolved_epoch` when a synchronous fallback registration may
    /// have resolved an earlier `.notdef` glyph or pending fallback, checking every registered
    /// face (all weights/styles) in each loaded system-font family so styled-only coverage is not
    /// missed. Returns immediately when no unresolved or tracked `.notdef` state is active.
    pub fn note_sync_fallback_resolved(&mut self) {
        if !self.has_unresolved_or_pending_fallback()
            && self.fallbacks.unresolved_chars.is_empty()
            && !self.fallbacks.unresolved_overflow
        {
            return;
        }
        let unknown = self.fallbacks.unresolved_overflow
            || !self.pending_installed.is_empty()
            || (self.has_unresolved_fallback && self.fallbacks.unresolved_chars.is_empty());
        if unknown {
            self.fallbacks.bump_unresolved_resolved();
            return;
        }
        let ids = self.font_files.family_ids_arc();
        let covered = ids.iter().any(|&id| {
            self.fonts.family(id).is_some_and(|fam| {
                fam.fonts().iter().any(|face| {
                    face.charmap_index().charmap(face.blob().as_ref()).is_some_and(|map| {
                        self.fallbacks.unresolved_chars.iter().any(|&ch| face.allows_char(ch) && map.map(ch).is_some_and(|gid| gid != 0))
                    })
                })
            })
        });
        if covered {
            self.fallbacks.bump_unresolved_resolved();
        }
    }

    /// Runs `f`, dropping unresolved shaped layouts when `f` reports a change or registers new
    /// font files, symbol families, or an emoji family.
    pub fn with_shape_invalidation(&mut self, f: impl FnOnce(&mut Self) -> bool) -> bool {
        let before = (self.font_files.len(), self.symbol_families.len(), self.emoji);
        let changed = f(self) || self.font_files.len() > before.0 || self.symbol_families.len() > before.1 || self.emoji != before.2;
        if changed { self.drop_shaped_if_unresolved(); }
        changed
    }

    /// Loads `source` and registers `family` (from fontconfig's generic `emoji`, or Android's
    /// `und-Zsye` fallback) at the end of `symbol_families` as the colour emoji family when none
    /// is set yet.
    #[cfg_attr(not(all(unix, not(target_vendor = "apple"))), allow(dead_code))]
    pub fn add_fallback_emoji_source(&mut self, family: &str, source: FontSource) {
        if self.emoji.is_some() { return; }
        let added = self.load_font_source(source);
        self.finish_fallback_emoji(family, added);
    }

    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn add_fallback_emoji(&mut self, family: &str, files: Vec<std::path::PathBuf>) {
        self.add_fallback_emoji_source(family, FontSource::Paths(files));
    }

    #[cfg_attr(not(all(unix, not(target_vendor = "apple"))), allow(dead_code))]
    pub fn finish_fallback_emoji(&mut self, family: &str, added: Vec<FamilyId>) {
        let emoji_id = self
            .family_aliases
            .resolve_id(&self.fonts, family)
            .or_else(|| added.iter().copied().find(|&id| family_has_color_table(&self.fonts, id)))
            .or_else(|| added.into_iter().next());
        if let Some(name) = emoji_id.and_then(|id| self.fonts.family_name(id)).map(|s| intern(&s)) {
            self.push_symbol_family(name, true);
        }
    }

    /// When the sans or mono slot names no family the collection has, loads the system font
    /// its text falls back to, once, so a missing family draws in the system's font, not
    /// nothing (`load_fallbacks` loads nothing for Latin text). Run where the slots are set.
    pub fn load_slot_fallbacks(&mut self, slot: (&str, &str)) {
        if !self.allows_system_fonts() {
            return;
        }
        let collection = &mut self.fonts;
        let aliases = &self.family_aliases;
        if slot_resolves(collection, aliases, slot.0) && slot_resolves(collection, aliases, slot.1) {
            return;
        }
        let _fallback = rune_text_types::profile::TextStageScope::enter(rune_text_types::profile::TextStage::SystemFallback);
        #[cfg(windows)]
        if !self.fallbacks.slot_fallback && !self.fallbacks.symbols {
            self.fallbacks.slot_fallback = true;
            let locale = self.language.as_ref().map(|l| l.to_string());
            self.add_symbol_files(direct_write::fallback_files(&['A'], locale.as_deref()));
        }
        #[cfg(target_vendor = "apple")]
        if !self.fallbacks.slot_fallback && !self.fallbacks.symbols {
            let _ = self.load_slot_fallback_maybe_async();
        }
        #[cfg(not(any(windows, target_vendor = "apple")))]
        if !self.fallbacks.symbols {
            let _ = self.load_symbol_families_maybe_async(false);
        }
    }

    #[cfg(target_vendor = "apple")]
    pub fn finish_slot_fallback(&mut self, source: FontSource) -> bool {
        let was_pending = self.fallbacks.async_load.mark_loaded(async_load::FallbackSlot::SlotFallback);
        self.fallbacks.slot_fallback = true;
        self.load_font_source(source);
        for name in self.present_font_families(SLOT_FALLBACK_FAMILIES) {
            self.push_symbol_family(name, false);
        }
        was_pending
    }

    #[cfg(target_vendor = "apple")]
    fn load_slot_fallback_maybe_async(&mut self) -> bool {
        if self.fallbacks.slot_fallback || self.fallbacks.symbols {
            return true;
        }
        if self.is_slot_pending(async_load::FallbackSlot::SlotFallback) {
            return false;
        }
        let cached =
            dispatch::try_cached_family_entries(SLOT_FALLBACK_FAMILIES).map(FontSource::Preloaded);
        self.resolve_three_tier(
            Some(async_load::FallbackSlot::SlotFallback),
            (),
            cached,
            |_, ()| async_load::FallbackJob::SlotFallback,
            |()| FontSource::Paths(core_text::family_files(SLOT_FALLBACK_FAMILIES)),
            |ts, src| {
                ts.finish_slot_fallback(src);
                false
            },
        )
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub fn push_symbol_family_for_test(&mut self, name: &'static str, is_emoji: bool) {
        self.push_symbol_family(name, is_emoji);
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
    #[cfg_attr(not(any(windows, test, feature = "test-hooks")), allow(dead_code))]
    pub fn add_symbol_files(&mut self, files: Vec<std::path::PathBuf>) {
        let added = self.load_font_files(files);
        self.register_symbol_family_ids(added);
    }

    pub fn register_symbol_family_ids(&mut self, ids: Vec<FamilyId>) {
        for id in ids {
            let Some(name) = self.fonts.family_name(id).map(|s| intern(&s)) else { continue };
            // A family's tables are read only until the colour emoji family is known.
            let is_emoji = self.emoji == Some(name)
                || name.contains("Emoji")
                || (self.emoji.is_none() && family_has_color_table(&self.fonts, id));
            self.push_symbol_family(name, is_emoji);
        }
    }

    /// Loads the symbol families now, as a text needing them would (tests check what's installed).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn load_symbol_fonts(&mut self, slot: (&str, &str)) {
        let text = "\u{2318}\u{2713}\u{FE0F}\u{1F600}";
        let routes = fallback::routes(text);
        self.load_fallbacks(slot, text, rune_core::tok::TextStyle::new(14.0, 400.0), &[], &rune_text_types::span::map::SpanMap::empty(), &[], &routes, None);
    }
}

/// The files of the installed family `name` (any of its names, case aside), found through the
/// platform's own list of fonts: DirectWrite's system collection on Windows, CoreText on macOS
/// and fontconfig on Linux. The lookup runs in a collection of its own, so the app's collection
/// gains only the files of the families text asks for, and its own families still come first.
pub fn installed_family_files(name: &str) -> Vec<std::path::PathBuf> {
    platform::family_files(&[name])
}

/// The files of the fonts the platform falls back to for `chars` in `locale` (a BCP 47 tag),
/// using CoreText on Apple platforms, DirectWrite on Windows, fontconfig on Linux/BSD, and
/// `font_fallback.xml` / `fonts.xml` on Android. Returns an empty `Vec` when system fonts are
/// disabled (`RUNE_SYSTEM_FONTS=off` or [`set_system_fonts`]`(false)`) or on `wasm32`.
pub fn fallback_family_files(chars: &[char], locale: Option<&str>) -> Vec<std::path::PathBuf> {
    if !system_fonts_enabled() || chars.is_empty() {
        return Vec::new();
    }
    missing_char_family_files(chars, locale)
}

/// Resolves fallback font files for characters still uncovered after the active and symbol stacks.
/// On Linux/BSD this runs fontconfig's script fallback followed by a bounded, cached per-character
/// `FC_CHARSET` lookup; other platforms already resolve per character in `fallback_family_files`.
fn missing_char_family_files(chars: &[char], locale: Option<&str>) -> Vec<std::path::PathBuf> {
    #[cfg(all(not(target_arch = "wasm32"), unix, not(target_vendor = "apple"), not(target_os = "android")))]
    { fontconfig::missing_char_family_files(chars, locale) }
    #[cfg(not(all(not(target_arch = "wasm32"), unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    { platform::fallback_family_files(chars, locale) }
}

/// Non-blocking cache-only lookup of pre-mapped blobs for [`missing_char_family_files`].
fn try_cached_missing_char_entries(
    chars: &[char],
    locale: Option<&str>,
) -> Option<Vec<async_load::PreloadedFont>> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (chars, locale);
        Some(Vec::new())
    }
    #[cfg(all(not(target_arch = "wasm32"), unix, not(target_vendor = "apple"), not(target_os = "android")))]
    {
        blobs::try_cached_paths(&fontconfig::try_cached_missing_char_family_files(chars, locale)?)
    }
    #[cfg(all(not(target_arch = "wasm32"), not(all(unix, not(target_vendor = "apple"), not(target_os = "android")))))]
    {
        blobs::try_cached_paths(&platform::try_cached_fallback_family_files(chars, locale)?)
    }
}

pub use loaded_files::LoadedFiles;

pub fn register_blob(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    blob: crate::fonts::blob::FontBlob,
) -> Vec<FamilyId> {
    let registered = collection.register_fonts(blob.clone(), None);
    aliases.record_faces(collection, blob.as_ref(), &registered);
    let mut added: Vec<FamilyId> = registered.into_iter().map(|(id, _)| id).collect();
    rune_core::sort::small_sort_unstable_by(&mut added, |a, b| a < b);
    added.dedup();
    added
}

/// The families of `paths`, in order, loading each file the first time via the shared memory-mapped
/// blob cache. Nothing while system fonts are off (`set_system_fonts`).
pub fn load_files(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    loaded: &mut LoadedFiles,
    paths: impl IntoIterator<Item = std::path::PathBuf>,
) -> Vec<FamilyId> {
    loaded.load_files(collection, aliases, paths)
}

/// Like [`load_files`], registering already-mapped `(PathBuf, Blob<u8>)` entries with zero file I/O.
pub fn load_preloaded(
    collection: &mut Collection,
    aliases: &mut super::aliases::FamilyAliases,
    loaded: &mut LoadedFiles,
    entries: impl IntoIterator<Item = (std::path::PathBuf, crate::fonts::blob::FontBlob)>,
) -> Vec<FamilyId> {
    loaded.load_preloaded(collection, aliases, entries)
}
