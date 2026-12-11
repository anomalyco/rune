//! Interactive browser and desktop explorer shell for `kit-gallery`.
//!
//! Active by default on `wasm32` and on native when launched with `--explorer`. Plain native
//! runs and `--scene` / `--snap` renders bypass this shell so headless golden diffs stay
//! untouched.

mod shell;

pub use shell::view;

use crate::{G, stories};

/// Appearance override for the interactive explorer toolbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn resolve(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }
}

/// Active theme kit selection shown in the explorer toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    OpenCode,
    Neutral,
    Palette,
}

impl ThemeChoice {
    pub fn from_state(s: &G) -> Self {
        if s.palette {
            Self::Palette
        } else if s.neutral {
            Self::Neutral
        } else {
            Self::OpenCode
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::OpenCode => 0,
            Self::Neutral => 1,
            Self::Palette => 2,
        }
    }

    pub fn apply(self, s: &mut G) {
        s.neutral = self == Self::Neutral;
        s.palette = self == Self::Palette;
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Neutral,
            2 => Self::Palette,
            _ => Self::OpenCode,
        }
    }
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    needle.is_empty()
        || haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Filters all gallery story IDs by whitespace-separated case-insensitive tokens.
pub fn filtered_stories(query: &str) -> Vec<&'static str> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return stories::STORIES.iter().map(|(id, _)| *id).collect();
    }
    stories::STORIES
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| {
            if tokens.iter().all(|tok| contains_ignore_ascii_case(id, tok)) {
                return true;
            }
            let pretty = format_story_label(id);
            tokens
                .iter()
                .all(|tok| contains_ignore_ascii_case(id, tok) || contains_ignore_ascii_case(&pretty, tok))
        })
        .collect()
}

/// Switches the active story, running its scene initializer when isolating one story.
pub fn select_story(s: &mut G, id: &'static str) {
    if id == "index" {
        s.story = "index";
        s.open = None;
        s.menu_at = None;
        s.link_popover = None;
        s.link_hover = None;
        s.field_menu = None;
        s.popup_menu = None;
        s.tree_menu = None;
        s.table_menu = None;
        sync_hash("index");
        return;
    }
    if let Some((_, setup)) = stories::SCENES.iter().find(|(scene_id, _)| *scene_id == id) {
        setup(s);
        sync_hash(id);
    }
}

/// Steps to the previous or next story in `stories::STORIES`.
pub fn step_story(s: &mut G, delta: isize) {
    let total = stories::STORIES.len();
    if total == 0 {
        return;
    }
    let current = stories::STORIES.iter().position(|(id, _)| *id == s.story);
    let next_idx = match current {
        Some(idx) => (idx as isize + delta).rem_euclid(total as isize) as usize,
        None => {
            if delta >= 0 { 0 } else { total - 1 }
        }
    };
    select_story(s, stories::STORIES[next_idx].0);
}

/// Applies URL hash (`#<story-id>`) and query parameters (`?theme=light|dark&kit=neutral|palette`)
/// when running in a browser.
pub fn init_from_browser(s: &mut G) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(theme) = browser_query("theme") {
            match theme.as_str() {
                "light" => s.appearance = Appearance::Light,
                "dark" => s.appearance = Appearance::Dark,
                "system" => s.appearance = Appearance::System,
                _ => {}
            }
        }
        if let Some(kit_name) = browser_query("kit") {
            match kit_name.as_str() {
                "neutral" => ThemeChoice::Neutral.apply(s),
                "palette" => ThemeChoice::Palette.apply(s),
                "opencode" => ThemeChoice::OpenCode.apply(s),
                _ => {}
            }
        }
        if let Some(hash) = browser_hash() {
            let trimmed = hash.trim();
            if trimmed == "all" || trimmed == "index" {
                s.story = "index";
            } else if let Some((id, setup)) = stories::SCENES.iter().find(|(id, _)| *id == trimmed) {
                setup(s);
                s.story = *id;
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = s;
    }
}

/// Formats a story id such as `ui-button--variants` into `button · variants`.
fn format_story_label(id: &str) -> String {
    let stripped = id
        .strip_prefix("ui-")
        .or_else(|| id.strip_prefix("rune-"))
        .or_else(|| id.strip_prefix("components-"))
        .unwrap_or(id);
    let push_dashes = |out: &mut String, part: &str| {
        for ch in part.chars() {
            out.push(if ch == '-' { ' ' } else { ch });
        }
    };
    if let Some((group, variant)) = stripped.split_once("--") {
        let mut out = String::with_capacity(stripped.len() + 2);
        push_dashes(&mut out, group);
        out.push_str(" · ");
        push_dashes(&mut out, variant);
        out
    } else {
        let mut out = String::with_capacity(stripped.len());
        push_dashes(&mut out, stripped);
        out
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
export function galleryHash() {
    if (typeof window === 'undefined' || !window.location) return '';
    return decodeURIComponent((window.location.hash || '').replace(/^#/, ''));
}
export function galleryQuery(name) {
    if (typeof window === 'undefined' || !window.location) return '';
    const v = new URLSearchParams(window.location.search).get(name);
    return v ? v.toLowerCase() : '';
}
export function gallerySetHash(story) {
    if (typeof window === 'undefined' || !window.history || !window.location) return;
    const next = story === 'index'
        ? window.location.pathname + window.location.search
        : window.location.pathname + window.location.search + '#' + encodeURIComponent(story);
    try { window.history.replaceState(null, '', next); } catch {}
}
export function gallerySetColorScheme(dark) {
    if (typeof document === 'undefined' || !document.documentElement) return;
    document.documentElement.style.colorScheme = dark ? 'dark' : 'light';
}
")]
extern "C" {
    #[wasm_bindgen(js_name = galleryHash)]
    fn js_gallery_hash() -> String;
    #[wasm_bindgen(js_name = galleryQuery)]
    fn js_gallery_query(name: &str) -> String;
    #[wasm_bindgen(js_name = gallerySetHash)]
    fn js_gallery_set_hash(story: &str);
    #[wasm_bindgen(js_name = gallerySetColorScheme)]
    fn js_gallery_set_color_scheme(dark: bool);
}

#[cfg(target_arch = "wasm32")]
fn browser_hash() -> Option<String> {
    let h = js_gallery_hash();
    if h.is_empty() { None } else { Some(h) }
}

#[cfg(target_arch = "wasm32")]
fn browser_query(name: &str) -> Option<String> {
    let q = js_gallery_query(name);
    if q.is_empty() { None } else { Some(q) }
}

fn sync_hash(story: &str) {
    #[cfg(target_arch = "wasm32")]
    js_gallery_set_hash(story);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = story;
}

fn sync_color_scheme(dark: bool) {
    #[cfg(target_arch = "wasm32")]
    js_gallery_set_color_scheme(dark);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = dark;
}
