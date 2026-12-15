//! A notes app with a ⌘Space launcher panel: three windows that `--desktop` records together.
//! `cargo run -p launcher` opens the notes window; ⌘Space shows the launcher.
//!
//! Each row resolves a Linux freedesktop themed icon off-thread via `ImageCache::themed_icon`
//! and draws a monogram fallback when `Image::is_not_found()` reports no matching icon.
//!
//! ```sh
//! target/release/launcher --desktop examples/launcher/backdrop.png \
//!   --script examples/launcher/scripts/demo.json --video demo.mp4 --keys --pointer
//! ```
//!
//! With `--desktop` the app adds a fake menu bar, so the recording reads as a desktop.

#![forbid(unsafe_code)]

mod views;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune::{
    Align, App, AppHandle, AppSpec, CloseResponse, DisplayTarget, Image, ImageCache,
    MacWindowOptions, OverlayPlacement, QuitResponse, ScreenEdge, TextEdit, Tx, Waker,
    WindowOptions, WindowSpec,
};
use views::{launcher_view, menu_bar_view, notes_view};

/// Recording with `--desktop`: there is no native chrome, so the app draws its own.
static DESKTOP: AtomicBool = AtomicBool::new(false);

struct NoteEntry {
    title: &'static str,
    file: &'static str,
    body: &'static str,
    icon_names: &'static [&'static str],
}

const NOTES: [NoteEntry; 4] = [
    NoteEntry {
        title: "Groceries",
        file: "groceries.md",
        body: "Oat milk, lemons, basil, sourdough, two avocados.",
        icon_names: &["accessories-text-editor", "text-x-generic", "text-plain"],
    },
    NoteEntry {
        title: "Trip to Lisbon",
        file: "trip-to-lisbon.md",
        body: "Book the tram tour. Pastéis de nata first.",
        icon_names: &["applications-internet", "web-browser", "text-html"],
    },
    NoteEntry {
        title: "Reading list",
        file: "reading-list.md",
        body: "The Design of Everyday Things. Thinking in Systems.",
        icon_names: &["accessories-dictionary", "x-office-document", "text-x-generic"],
    },
    NoteEntry {
        title: "Ideas",
        file: "ideas.md",
        body: "A launcher that opens notes by typing their first letters.",
        icon_names: &["dialog-information", "emblem-favorite", "text-x-generic"],
    },
];

fn note_path(index: usize) -> PathBuf {
    PathBuf::from(format!("/tmp/rune-notes/{}", NOTES[index].file))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnsavedPrompt {
    None,
    Close,
    Quit,
}

struct Notes {
    selected: usize,
    focused: bool,
    represented_attached: bool,
    edited: [bool; NOTES.len()],
    prompt: UnsavedPrompt,
    cache: Option<ImageCache>,
    icons: Vec<Image>,
}

impl Notes {
    fn select_note(&mut self, index: usize, tx: &mut Tx) {
        self.selected = index;
        tx.set_represented_file(self.represented_attached.then(|| note_path(index)));
        tx.set_document_edited(self.edited[index]);
    }

    fn has_unsaved(&self) -> bool {
        self.edited.iter().any(|&dirty| dirty)
    }

    fn clear_unsaved(&mut self, tx: &mut Tx) {
        self.edited = [false; NOTES.len()];
        self.prompt = UnsavedPrompt::None;
        tx.set_document_edited(false);
    }
}

fn notes_close_request(s: &mut Notes, _tx: &mut Tx) -> CloseResponse {
    if s.has_unsaved() {
        s.prompt = UnsavedPrompt::Close;
        CloseResponse::Defer
    } else {
        CloseResponse::Close
    }
}

fn notes_quit_request(s: &mut Notes, _tx: &mut Tx) -> QuitResponse {
    if s.has_unsaved() {
        s.prompt = UnsavedPrompt::Quit;
        QuitResponse::Defer
    } else {
        QuitResponse::Quit
    }
}

impl Notes {
    fn load_icons(&mut self, waker: Waker, wait: bool) {
        if self.cache.is_none() {
            let cache = ImageCache::new(waker);
            self.icons = NOTES.iter().map(|n| cache.themed_icon(n.icon_names, None, 18.0, 2.0)).collect();
            self.cache = Some(cache);
        }
        if wait {
            for icon in &self.icons { icon.wait().ok(); }
        }
    }
}

struct Launcher {
    query: TextEdit,
    picked: usize,
    me: AppHandle<Launcher>,
    notes: AppHandle<Notes>,
    cache: Option<ImageCache>,
    icons: Vec<Image>,
}

impl Launcher {
    fn load_icons(&mut self, waker: Waker, wait: bool) {
        if self.cache.is_none() {
            let cache = ImageCache::new(waker);
            self.icons = NOTES.iter().map(|n| cache.themed_icon(n.icon_names, None, 18.0, 2.0)).collect();
            self.cache = Some(cache);
        }
        if wait {
            for icon in &self.icons { icon.wait().ok(); }
        }
    }
}

fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        return haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn matches(query: &str) -> impl Iterator<Item = usize> + '_ {
    (0..NOTES.len()).filter(move |&i| contains_ignore_case(NOTES[i].title, query))
}

fn open_picked(s: &mut Launcher, tx: &mut Tx) {
    let Some(i) = matches(&s.query.text).nth(s.picked) else { return };
    s.notes.update(move |n, ntx| n.select_note(i, ntx));
    s.notes.focus();
    s.query.clear();
    tx.close_window();
}

fn main() {
    DESKTOP.store(std::env::args().any(|a| a == "--desktop"), Ordering::Relaxed);
    rune::run_windows(|displays| {
        let notes_spec = AppSpec::<Notes> {
            setup: Some(|s, w| s.load_icons(w, false)),
            scenes: &[
                ("themed-icons", |s| s.load_icons(Arc::new(|| {}), true)),
                ("document-edited", |s| {
                    s.load_icons(Arc::new(|| {}), true);
                    s.edited[0] = true;
                }),
                ("unsaved-close", |s| {
                    s.load_icons(Arc::new(|| {}), true);
                    s.edited[0] = true;
                    s.prompt = UnsavedPrompt::Close;
                }),
                ("unsaved-quit", |s| {
                    s.load_icons(Arc::new(|| {}), true);
                    s.edited[0] = true;
                    s.prompt = UnsavedPrompt::Quit;
                }),
            ],
            ..AppSpec::new(
                "Notes",
                (560.0, 340.0),
                || Notes {
                    selected: 0,
                    focused: true,
                    represented_attached: true,
                    edited: [false; NOTES.len()],
                    prompt: UnsavedPrompt::None,
                    cache: None,
                    icons: Vec::new(),
                },
                notes_view,
            )
        };
        let notes = App::new(notes_spec)
            .keep_running()
            .macos_window(
                MacWindowOptions::default()
                    .represented_file(note_path(0))
                    .title_from_file(true)
                    .show_title(true)
                    .accepts_first_mouse(false),
            )
            .on_close_request(notes_close_request)
            .on_quit_request(notes_quit_request)
            .on_focus(|s, focused, _| s.focused = focused);
        let launcher_spec = AppSpec::<Launcher> {
            setup: Some(|s, w| s.load_icons(w, false)),
            scenes: &[("themed-icons", |s| s.load_icons(Arc::new(|| {}), true))],
            ..AppSpec::new("Launcher", (560.0, 220.0), || unreachable!(), launcher_view)
        };
        let launcher = App::new(launcher_spec).windowless();
        let (notes_handle, me) = (notes.handle(), launcher.handle());
        let launcher = launcher
            .init(move || {
                let mut query = TextEdit::new("");
                query.focused = true;
                Launcher { query, picked: 0, me, notes: notes_handle, cache: None, icons: Vec::new() }
            })
            .global_shortcut("cmd+space", |s, tx| {
                s.me.place(DisplayTarget::Primary, OverlayPlacement::Edge {
                    edge: ScreenEdge::Top, margin: 150.0, align: Align::Center, inset: 0.0,
                });
                if let Some(token) = tx.activation_token() {
                    s.me.activate(token);
                } else {
                    s.me.open();
                }
            })
            .on_focus(|_, focused, tx| if !focused { tx.close_window() });
        let launcher_options = if cfg!(target_os = "macos") {
            WindowOptions::launcher_panel()
        } else {
            WindowOptions::default()
                .visible(false)
                .borderless(true)
                .transparent(true)
                .resizable(true)
                .min_size((360.0, 140.0))
        };
        let mut windows: Vec<rune::AnyWindowSpec> = vec![
            WindowSpec::from_app("notes", notes).into(),
            WindowSpec::from_app("launcher", launcher).options(launcher_options).into(),
        ];
        if DESKTOP.load(Ordering::Relaxed) && let Some(d) = displays.iter().find(|d| d.primary).or(displays.first()) {
            let bar = WindowOptions::default()
                .transparent(true)
                .borderless(true)
                .click_through(true)
                .always_on_top(true)
                .position(d.position)
                .physical_size((d.size.0, (24.0 * d.scale).round() as u32))
                .min_size((0.0, 0.0));
            windows.push(WindowSpec::new("menu-bar", AppSpec::new("Menu bar", (0.0, 24.0), || (), menu_bar_view))
                .options(bar.macos(|m| m.shadow(false))).into());
        }
        windows
    });
}

#[cfg(test)]
#[path = "launcher_tests.rs"]
mod tests;
