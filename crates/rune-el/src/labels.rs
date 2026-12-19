//! The words Rune itself puts on screen: a text field's menu (Cut, Copy, Paste, Select All and
//! the spelling items), selectable text's Copy, the Windows custom-titlebar caption buttons
//! (Minimize, Maximize, Restore, Close), and on macOS the menu bar's standard items and menus.
//! They are English until the app names them in its own language with [`set_labels`], and
//! [`set_locale`] says which language that is.
//!
//! Rune asks each time it shows one, so after the app's language changes the next menu opened
//! speaks it and the Windows caption buttons take the new names on the next view commit. The
//! macOS menu bar takes the new names at the next [`AppHandle::set_menu`].
//!
//! [`AppHandle::set_menu`]: crate::AppHandle::set_menu
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Something Rune names on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Label<'a> {
    Cut,
    Copy,
    Paste,
    SelectAll,
    Undo,
    Redo,
    /// A misspelled word's item that adds the word to the user's dictionary.
    LearnSpelling,
    /// Shown, disabled, in place of the suggestions when the checker has none.
    NoGuesses,
    /// The field menu's checkbox for the app's spellcheck setting (`El::on_spellcheck`).
    Spellcheck,
    /// The field menu's submenu of dictionaries (`El::on_spellcheck_languages`).
    SpellcheckLanguages,
    /// A dictionary in that submenu, by its language tag (`en-US`). Without a name from the app
    /// it's named in the app's language ([`set_locale`]) where the platform can, else in
    /// English. The submenu lists them in the order of their names.
    Language(&'a str),
    /// A top-level menu of the native menu bar (macOS and Windows), by the name its items give
    /// (`MenuItem::menu`): Rune's own "Edit" and "Window", or one of the app's.
    Menu(&'a str),
    /// The Window menu's Minimize item (macOS) and the Windows custom-titlebar minimize button.
    Minimize,
    /// The Windows custom-titlebar caption button that maximizes a restored window
    /// (English: `"Maximize"`).
    ///
    /// ```
    /// rune::set_labels(|label| match label {
    ///     rune::Label::Maximize => Some("Maximieren".into()),
    ///     _ => None,
    /// });
    /// assert_eq!(rune::labels::label(rune::Label::Maximize), "Maximieren");
    /// ```
    Maximize,
    /// The Windows custom-titlebar caption button that restores a maximized window
    /// (English: `"Restore"`).
    ///
    /// ```
    /// rune::set_labels(|label| match label {
    ///     rune::Label::Restore => Some("Wiederherstellen".into()),
    ///     _ => None,
    /// });
    /// assert_eq!(rune::labels::label(rune::Label::Restore), "Wiederherstellen");
    /// ```
    Restore,
    /// The Window menu's Zoom item (macOS).
    Zoom,
    /// The Window menu's Close item (macOS) and the Windows custom-titlebar close button.
    Close,
    /// The Window menu's Bring All to Front item (macOS).
    BringAllToFront,
    /// The Edit menu's system and text-substitution items (macOS).
    StartDictation,
    EmojiAndSymbols,
    /// The Edit menu's Spelling and Grammar submenu title (English: `"Spelling and Grammar"`).
    SpellingAndGrammar,
    /// The Spelling and Grammar toggle item (English: `"Check Spelling While Typing"`).
    CheckSpellingWhileTyping,
    /// The Edit menu's Substitutions submenu title (English: `"Substitutions"`).
    Substitutions,
    /// The Substitutions Smart Quotes toggle item (English: `"Smart Quotes"`).
    SmartQuotes,
    /// The Substitutions Smart Dashes toggle item (English: `"Smart Dashes"`).
    SmartDashes,
    /// The Substitutions Text Replacement toggle item (English: `"Text Replacement"`).
    TextReplacement,
    /// The app menu's items; some carry the app's name.
    About(&'a str),
    Services,
    Hide(&'a str),
    HideOthers,
    ShowAll,
    Quit(&'a str),
    /// A Markdown block's marker before `n` lines nested past the container bound.
    MoreNestedLines(usize),
    /// A link's default context-menu item that activates the link (English: `"Open Link"`).
    ///
    /// ```
    /// rune::set_labels(|label| match label {
    ///     rune::Label::OpenLink => Some("Link öffnen".into()),
    ///     _ => None,
    /// });
    /// assert_eq!(rune::labels::label(rune::Label::OpenLink), "Link öffnen");
    /// ```
    OpenLink,
    /// A link's default context-menu item that copies its address (English: `"Copy Link"`).
    ///
    /// ```
    /// rune::set_labels(|label| match label {
    ///     rune::Label::CopyLink => Some("Link kopieren".into()),
    ///     _ => None,
    /// });
    /// assert_eq!(rune::labels::label(rune::Label::CopyLink), "Link kopieren");
    /// ```
    CopyLink,
    /// An opted-in image's context-menu item that saves its original source bytes or file
    /// (English: `"Save Image As…"`).
    ///
    /// ```
    /// rune::set_labels(|label| match label {
    ///     rune::Label::SaveImageAs => Some("Bild speichern unter…".into()),
    ///     _ => None,
    /// });
    /// assert_eq!(rune::labels::label(rune::Label::SaveImageAs), "Bild speichern unter…");
    /// ```
    SaveImageAs,
    /// An opted-in image's context-menu item that copies the image to the clipboard
    /// (English: `"Copy Image"`).
    ///
    /// ```
    /// rune::set_labels(|label| match label {
    ///     rune::Label::CopyImage => Some("Bild kopieren".into()),
    ///     _ => None,
    /// });
    /// assert_eq!(rune::labels::label(rune::Label::CopyImage), "Bild kopieren");
    /// ```
    CopyImage,
    /// An opted-in image's context-menu item that copies its URL (English: `"Copy Image Address"`).
    ///
    /// ```
    /// rune::set_labels(|label| match label {
    ///     rune::Label::CopyImageAddress => Some("Bildadresse kopieren".into()),
    ///     _ => None,
    /// });
    /// assert_eq!(rune::labels::label(rune::Label::CopyImageAddress), "Bildadresse kopieren");
    /// ```
    CopyImageAddress,
    /// A keycap word longer than one character (`"Ctrl"`, `"Shift"`, `"Page Up"`, `"Space"`,
    /// `"F5"`) returned by [`Shortcut::keycaps`](crate::Shortcut::keycaps),
    /// [`Shortcut::menu_keycaps`](crate::Shortcut::menu_keycaps), and
    /// [`modifier_keycaps`](crate::modifier_keycaps). Single characters and macOS glyphs stay
    /// untouched so native key equivalents never pick up a translated word.
    Key(&'a str),
    /// A text field's clear button (English: `"Clear"`).
    Clear,
    /// A tab strip's close button (English: `"Close tab"`).
    CloseTab,
    /// A busy / in-progress status in a tab strip or sidebar row (English: `"Working"`).
    Working,
    /// A needs-attention status in a tab strip or sidebar row (English: `"Needs attention"`).
    NeedsAttention,
    /// An unread status in a tab strip or sidebar row (English: `"Unread"`).
    Unread,
    /// A failed status in a tab strip (English: `"Failed"`).
    Failed,
    /// A saved status in a tab strip (English: `"Saved"`).
    Saved,
    /// An indeterminate spinner or loader (English: `"Loading"`).
    Loading,
    /// A search field's placeholder or accessible name, optionally naming what it searches
    /// (English: `"Search"` for `None`, `"Search {name}"` for `Some(name)`).
    Search(Option<&'a str>),
    /// A zoom-in control (English: `"Zoom in"`).
    ZoomIn,
    /// A zoom-out control (English: `"Zoom out"`).
    ZoomOut,
    /// A zoom-to-fit control (English: `"Zoom to fit"`).
    ZoomToFit,
    /// A drawn pop-up or context menu's accessible name (English: `"Context menu"`).
    ContextMenu,
    /// A sortable item's assistive action that moves it up one slot (English: `"Move up"`).
    MoveUp,
    /// A sortable item's assistive action that moves it down one slot (English: `"Move down"`).
    MoveDown,
    /// A find bar's previous-match button (English: `"Previous match"`).
    PreviousMatch,
    /// A find bar's next-match button (English: `"Next match"`).
    NextMatch,
    /// A find bar's status readout when a non-empty query matches nothing (English: `"No matches"`).
    NoMatches,
    /// A find bar's status readout for `current` (1-based, or `0` when no match is active) of
    /// `total` matches (English: `"{current} of {total}"`).
    MatchCount(usize, usize),
    /// A code gutter fold button when collapsed, for 1-based `line`
    /// (English: `"Expand fold at line {line}"`).
    ExpandFold(usize),
    /// A code gutter fold button when expanded, for 1-based `line`
    /// (English: `"Collapse fold at line {line}"`).
    CollapseFold(usize),
    /// The web hidden text input's fallback accessible name when a focused text field has no
    /// label or placeholder of its own (English: `"Text input"`).
    TextInput,
    /// The web hidden password input's fallback accessible name when a focused secure field has no
    /// label or placeholder of its own (English: `"Password input"`).
    PasswordInput,
    /// A table column resize divider's accessible name for `column`
    /// (English: `"Resize {column}"`).
    ResizeColumn(&'a str),
    /// A table column resize divider's accessible description when keyboard resizing is enabled
    /// (English: `"Drag, or use Left and Right arrow keys; Enter fits or resets"`).
    ResizeColumnHint,
    /// A button or action that cancels a dialog, prompt, or in-progress operation
    /// (English: `"Cancel"`).
    Cancel,
}

type Namer = Arc<dyn Fn(Label<'_>) -> Option<String> + Send + Sync>;

static NAMER: RwLock<Option<Namer>> = RwLock::new(None);
static EPOCH: AtomicU64 = AtomicU64::new(0);
static LOCALE: RwLock<Option<String>> = RwLock::new(None);
static RTL: AtomicBool = AtomicBool::new(false);

/// Names Rune's own labels with `names`, for every window. `None` keeps a label's English.
pub fn set_labels(names: impl Fn(Label<'_>) -> Option<String> + Send + Sync + 'static) {
    let next: Namer = Arc::new(names);
    let old = {
        let Ok(mut namer) = NAMER.write() else {
            return;
        };
        let old = namer.replace(next);
        EPOCH.fetch_add(1, Ordering::Release);
        old
    };
    drop(old);
}

/// Monotonic counter bumped whenever [`set_labels`] replaces the label namer.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[doc(hidden)] pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Acquire)
}

/// The language the app's labels are in, as a BCP 47 tag (`de`, `zh-Hant`). Rune names the
/// spellcheck dictionaries in it when the app doesn't (`Label::Language`), as a browser's
/// `Intl.DisplayNames(locale)` would, and sorts them as it sorts text (`localeCompare`).
pub fn set_locale(tag: &str) {
    let next = tag.to_owned();
    let old = {
        let Ok(mut locale) = LOCALE.write() else {
            return;
        };
        locale.replace(next)
    };
    drop(old);
}

/// The way the app's language reads, which Rune's native menus take, as a browser's menus take
/// its interface language's: right to left, a Windows pop-up, window or tray menu lays out right
/// to left (its checkmarks and submenu arrows on the left, shortcuts at the left edge) and opens
/// leftward from its point or under its anchor's right edge, and a macOS pop-up menu's items
/// align right. Left to right (`Ltr` or `Auto`) until the app says.
pub fn set_direction(direction: crate::Direction) {
    RTL.store(direction == crate::Direction::Rtl, Ordering::Relaxed);
}

/// Whether the app's language reads right to left ([`set_direction`]).
#[doc(hidden)] pub fn rtl() -> bool {
    RTL.load(Ordering::Relaxed)
}

/// What `label` reads now: the app's name for it, else Rune's English.
pub fn label(label: Label<'_>) -> String {
    named(label).unwrap_or_else(|| english(label))
}

/// The app's name for `label`, if it gave one.
#[doc(hidden)] pub fn named(label: Label<'_>) -> Option<String> {
    let namer = NAMER.read().ok().and_then(|namer| namer.clone());
    namer.and_then(|names| names(label))
}

/// The app's language ([`set_locale`]), if it said.
#[doc(hidden)] pub fn locale() -> Option<String> {
    LOCALE.read().ok().and_then(|locale| locale.clone())
}

#[doc(hidden)] pub fn english(label: Label<'_>) -> String {
    match label {
        Label::Cut => "Cut".into(),
        Label::Copy => "Copy".into(),
        Label::Paste => "Paste".into(),
        Label::SelectAll => "Select All".into(),
        Label::Undo => "Undo".into(),
        Label::Redo => "Redo".into(),
        Label::LearnSpelling => "Learn Spelling".into(),
        Label::NoGuesses => "No Guesses Found".into(),
        Label::Spellcheck => "Spellcheck".into(),
        Label::SpellcheckLanguages => "Spellcheck Languages".into(),
        // The field menu names a dictionary itself when the app doesn't (`spell::language_name`).
        Label::Language(tag) => tag.into(),
        Label::Menu(name) => name.into(),
        Label::Minimize => "Minimize".into(),
        Label::Maximize => "Maximize".into(),
        Label::Restore => "Restore".into(),
        Label::Zoom => "Zoom".into(),
        Label::Close => "Close".into(),
        Label::BringAllToFront => "Bring All to Front".into(),
        Label::StartDictation => "Start Dictation…".into(),
        Label::EmojiAndSymbols => "Emoji & Symbols".into(),
        Label::SpellingAndGrammar => "Spelling and Grammar".into(),
        Label::CheckSpellingWhileTyping => "Check Spelling While Typing".into(),
        Label::Substitutions => "Substitutions".into(),
        Label::SmartQuotes => "Smart Quotes".into(),
        Label::SmartDashes => "Smart Dashes".into(),
        Label::TextReplacement => "Text Replacement".into(),
        Label::About(app) => ["About ", app].concat(),
        Label::Services => "Services".into(),
        Label::Hide(app) => ["Hide ", app].concat(),
        Label::HideOthers => "Hide Others".into(),
        Label::ShowAll => "Show All".into(),
        Label::Quit(app) => ["Quit ", app].concat(),
        Label::MoreNestedLines(1) => "1 more nested line".into(),
        Label::MoreNestedLines(n) => format!("{n} more nested lines"),
        Label::OpenLink => "Open Link".into(),
        Label::CopyLink => "Copy Link".into(),
        Label::SaveImageAs => "Save Image As…".into(),
        Label::CopyImage => "Copy Image".into(),
        Label::CopyImageAddress => "Copy Image Address".into(),
        Label::Key(word) => word.into(),
        Label::Clear => "Clear".into(),
        Label::CloseTab => "Close tab".into(),
        Label::Working => "Working".into(),
        Label::NeedsAttention => "Needs attention".into(),
        Label::Unread => "Unread".into(),
        Label::Failed => "Failed".into(),
        Label::Saved => "Saved".into(),
        Label::Loading => "Loading".into(),
        Label::Search(Some(name)) if !name.is_empty() => ["Search ", name].concat(),
        Label::Search(_) => "Search".into(),
        Label::ZoomIn => "Zoom in".into(),
        Label::ZoomOut => "Zoom out".into(),
        Label::ZoomToFit => "Zoom to fit".into(),
        Label::ContextMenu => "Context menu".into(),
        Label::MoveUp => "Move up".into(),
        Label::MoveDown => "Move down".into(),
        Label::PreviousMatch => "Previous match".into(),
        Label::NextMatch => "Next match".into(),
        Label::NoMatches => "No matches".into(),
        Label::MatchCount(current, total) => format!("{current} of {total}"),
        Label::ExpandFold(line) => format!("Expand fold at line {line}"),
        Label::CollapseFold(line) => format!("Collapse fold at line {line}"),
        Label::TextInput => "Text input".into(),
        Label::PasswordInput => "Password input".into(),
        Label::ResizeColumn(column) => ["Resize ", column].concat(),
        Label::ResizeColumnHint => {
            "Drag, or use Left and Right arrow keys; Enter fits or resets".into()
        }
        Label::Cancel => "Cancel".into(),
    }
}

#[doc(hidden)] pub struct LabelsGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: Option<Namer>,
}

impl Drop for LabelsGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        let old = {
            let Ok(mut namer) = NAMER.write() else {
                return;
            };
            let old = std::mem::replace(&mut *namer, prev);
            EPOCH.fetch_add(1, Ordering::Release);
            old
        };
        drop(old);
    }
}

/// Serializes tests that call [`set_labels`] and restores the previous namer on drop.
#[doc(hidden)] pub fn test_lock() -> LabelsGuard {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = NAMER.read().ok().and_then(|n| n.clone());
    LabelsGuard { _lock: lock, prev }
}
