//! Minimal compile-time stub for `rune::edit` when the `text-edit` feature is disabled.
//!
//! Pure key event types (`Key`, `KeyEvent`, `Mods`, `KeyPlatform`, etc.), `Affinity`, and `Wiped`
//! are re-exported verbatim from `rune-core` (and `Block` constants from `rune-text`). Pure
//! keyboard caret-navigation and grapheme/word stepping helpers remain active so ordinary
//! selectable text retains caret browsing and Shift-selection without linking `rune-edit`.
//! Editing models match `rune-edit`'s public surface with inert stubs (preserving secure masking,
//! redaction, constant-time equality, and volatile wiping) while `EDIT_HOOK` stays unregistered.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports, unused_variables, unused_mut, clippy::all)]

mod secret;
mod text_edit;
mod types;

pub use rune_core::Affinity;
#[doc(hidden)]
pub use rune_core::Wiped;
pub use rune_core::keys::{
    Key, KeyEvent, KeyModifierState, KeyPlatform, KeySide, MediaKey, Modifier, Mods,
};
#[doc(hidden)]
pub use rune_core::keys::{ALT, CTRL, HYPER, PRIMARY, SHIFT, SUPER, fold, held};
pub use rune_text::{Block, MAX_HEADING_LEVEL, MAX_LIST_LEVEL};
pub use secret::{SecretInput, SecretString, SecretVisibility};
pub use text_edit::TextEdit;
pub use types::{
    Arrow as CaretArrow, BudgetScope, Caret, CaretMove, CaretStamp, Clause, CodeBlockStyle,
    DirChord, DisplayMap, DisplaySpan, DraggedSlice, EditCmd, EditOutcome, History, HtmlImage,
    HtmlOptions, HtmlPill, IMAGE_FALLBACK_LABEL, IME_WINDOW_BYTES, Ime, ImeText, InputBudget,
    KeyCommands, Landing as CaretLanding, LastEdit, LengthUnit, MULTILINE_SECURE_MASK, Mark,
    MarkRange, Masking, ParagraphInfo, PreeditDisplay, QuoteStyle, RichStyle, SavedCaret,
    TextReplacement, TextSubstitutions,
};

fn is_ws_only(s: &str) -> bool {
    s.chars().all(char::is_whitespace)
}

#[doc(hidden)]
pub fn prev_word_in(s: &str, i: usize, pills: &[(usize, usize)]) -> usize {
    let at = s.floor_char_boundary(i.min(s.len()));
    if let Some(&(a, _)) = pills.iter().find(|&&(a, b)| a < at && at <= b) {
        return a;
    }
    let mut best = 0;
    for (start, seg) in rune_text::segmenter::split_word_bound_indices(&s[..at]) {
        if seg.contains('\n') || !is_ws_only(seg) {
            best = start;
        }
    }
    pills.iter().filter(|&&(_, b)| best < b && b < at).map(|&(_, b)| b).max().unwrap_or(best)
}

#[doc(hidden)]
pub fn next_word_in(s: &str, i: usize, pills: &[(usize, usize)]) -> usize {
    next_word_in_on(s, i, pills, KeyPlatform::current())
}

#[doc(hidden)]
pub fn next_word_in_on(
    s: &str,
    i: usize,
    pills: &[(usize, usize)],
    platform: KeyPlatform,
) -> usize {
    let at = s.floor_char_boundary(i.min(s.len()));
    let mut j = at;
    if let Some(&(_, b)) = pills.iter().find(|&&(a, b)| a <= j && j < b) {
        j = b;
    } else if !platform.mac() {
        let mut iter = rune_text::segmenter::split_word_bound_indices(&s[j..]);
        match iter.next() {
            None => return s.len(),
            Some((_, seg)) if seg.contains('\n') || is_ws_only(seg) => return j + seg.len(),
            Some((_, seg)) => {
                j += seg.len();
                if let Some((_, ws)) = iter.next()
                    && !ws.contains('\n')
                    && is_ws_only(ws)
                    && iter.next().is_some_and(|(_, next)| !next.contains('\n'))
                {
                    j += ws.len();
                }
            }
        }
    } else {
        let mut found = s.len();
        for (off, seg) in rune_text::segmenter::split_word_bound_indices(&s[j..]) {
            if !is_ws_only(seg) {
                found = j + off + seg.len();
                break;
            }
        }
        j = found;
    }
    pills.iter().filter(|&&(a, _)| at < a && a < j).map(|&(a, _)| a).min().unwrap_or(j)
}

#[doc(hidden)]
pub fn home_end_is_doc(m: Mods, macos: bool, line_home_end: bool) -> bool {
    m.ctrl || (macos && (m.cmd || m.logo || !line_home_end))
}

#[doc(hidden)]
pub fn classify_caret_key(
    ev: &KeyEvent,
    macos: bool,
    line_home_end: bool,
) -> Option<(CaretMove, bool)> {
    let platform = if macos { KeyPlatform::Mac } else { KeyPlatform::Linux };
    classify_caret_key_on(ev, platform, line_home_end)
}

#[doc(hidden)]
pub fn classify_caret_key_on(
    ev: &KeyEvent,
    platform: KeyPlatform,
    line_home_end: bool,
) -> Option<(CaretMove, bool)> {
    if matches!(ev.key, Key::Modifier { .. } | Key::Media(_)) {
        return None;
    }
    let m = ev.mods;
    if let Some(c) = ev.control_binding_on(platform) {
        let mov = match c {
            'a' => CaretMove::LineStart,
            'e' => CaretMove::LineEnd,
            'b' => CaretMove::Left,
            'f' => CaretMove::Right,
            'p' => CaretMove::Up,
            'n' => CaretMove::Down,
            _ => return None,
        };
        return Some((mov, m.shift));
    }
    if ev.is_command_chord_on(platform) || ev.is_window_menu_chord_on(platform) {
        return None;
    }
    let macos = platform.mac();
    let word = m.alt || (m.ctrl && !macos);
    let line = if macos {
        held(m, platform) & PRIMARY != 0
    } else {
        m.cmd && !m.ctrl && !m.logo
    };
    let paragraph = if macos {
        m.alt && !m.ctrl && !m.cmd && !m.logo
    } else {
        m.ctrl && !m.alt && !m.logo
    };
    let mov = match &ev.key {
        Key::Left if line => CaretMove::LineStart,
        Key::Left if word => CaretMove::WordLeft,
        Key::Left => CaretMove::Left,
        Key::Right if line => CaretMove::LineEnd,
        Key::Right if word => CaretMove::WordRight,
        Key::Right => CaretMove::Right,
        Key::Up if line => CaretMove::DocStart,
        Key::Up if paragraph => CaretMove::ParagraphUp,
        Key::Up => CaretMove::Up,
        Key::Down if line => CaretMove::DocEnd,
        Key::Down if paragraph => CaretMove::ParagraphDown,
        Key::Down => CaretMove::Down,
        Key::Home => {
            if home_end_is_doc(m, macos, line_home_end) { CaretMove::DocStart } else { CaretMove::LineStart }
        }
        Key::End => {
            if home_end_is_doc(m, macos, line_home_end) { CaretMove::DocEnd } else { CaretMove::LineEnd }
        }
        Key::PageUp if !m.cmd && !m.ctrl && !m.alt && !m.logo => CaretMove::PageUp,
        Key::PageDown if !m.cmd && !m.ctrl && !m.alt && !m.logo => CaretMove::PageDown,
        _ => return None,
    };
    Some((mov, m.shift))
}

#[doc(hidden)]
pub fn collapse_edge(
    layout: Option<rune_text::TextFlow<'_>>,
    a: usize,
    b: usize,
    focus: usize,
    right: bool,
) -> usize {
    let Some(l) = layout else { return if right { b } else { a } };
    let (ca, cb) = (l.caret(a, Affinity::Downstream, 0.0), l.caret(b, Affinity::Upstream, 0.0));
    if (ca.y0 - cb.y0).abs() < 1.0 {
        return if (ca.x0 <= cb.x0) != right { a } else { b };
    }
    let is_ltr = match l {
        rune_text::TextFlow::Custom(_) => true,
        _ => l.piece_at(focus).flow == rune_text::Flow::Ltr,
    };
    if right == is_ltr { b } else { a }
}

#[doc(hidden)]
pub fn visual_in(
    text: rune_text::TextFlow<'_>,
    at: usize,
    side: Affinity,
    arrow: CaretArrow,
    hidden: bool,
) -> Option<(CaretLanding, rune_text::Flow)> {
    if hidden || matches!(text, rune_text::TextFlow::Custom(_)) {
        return None;
    }
    let p = text.piece_at(at);
    let bidi = p.layout.is_rtl() || p.layout.shaped().runs.iter().any(|r| r.bidi_level.is_rtl());
    if !bidi {
        return None;
    }
    let (right, word) = match arrow {
        CaretArrow::Left => (false, false),
        CaretArrow::Right => (true, false),
        CaretArrow::WordLeft => (false, true),
        CaretArrow::WordRight => (true, true),
    };
    let (mut from, mut side) = (p.shaped(at), side);
    for _ in 0..4 {
        match rune_text::visual_step(p.layout, from, side, right, word) {
            Some((j, s)) if p.content(j) == at && j != from => (from, side) = (j, s),
            Some((j, s)) => return Some((CaretLanding::At(p.content(j), s), p.flow)),
            None => return Some((CaretLanding::Edge, p.flow)),
        }
    }
    Some((CaretLanding::Edge, p.flow))
}

#[doc(hidden)]
pub fn space_ahead(
    text: rune_text::TextFlow<'_>,
    at: usize,
    side: Affinity,
    right: bool,
) -> bool {
    if matches!(text, rune_text::TextFlow::Custom(_)) {
        return false;
    }
    let p = text.piece_at(at);
    rune_text::space_ahead(p.layout, p.shaped(at), side, right)
}

#[doc(hidden)]
pub fn step_dir_chord(
    state: DirChord,
    modifier: Modifier,
    pressed: bool,
    ctrl: bool,
    shift: bool,
) -> (DirChord, Option<rune_text::Flow>) {
    if !cfg!(target_os = "windows") {
        return (DirChord::Idle, None);
    }
    use Modifier::*;
    use rune_text::Flow;
    match (state, modifier, pressed) {
        (DirChord::Idle, ControlLeft | ControlRight, true) if !shift => (DirChord::Ctrl, None),
        (DirChord::Ctrl, ShiftLeft, true) if ctrl => (DirChord::Armed(KeySide::Left), None),
        (DirChord::Ctrl, ShiftRight, true) if ctrl => (DirChord::Armed(KeySide::Right), None),
        (DirChord::Idle, ControlLeft | ControlRight, true) => (DirChord::Idle, None),
        (DirChord::Armed(side), ShiftLeft | ShiftRight | ControlLeft | ControlRight, false) => {
            (DirChord::Idle, Some(if side == KeySide::Left { Flow::Ltr } else { Flow::Rtl }))
        }
        (DirChord::Armed(_), _, true) => (DirChord::Idle, None),
        (DirChord::Ctrl, ControlLeft | ControlRight, false) => {
            (if ctrl { DirChord::Ctrl } else { DirChord::Idle }, None)
        }
        (DirChord::Ctrl, ControlLeft | ControlRight, true) => (DirChord::Ctrl, None),
        (DirChord::Ctrl, _, true) => (DirChord::Idle, None),
        (s @ DirChord::Ctrl, _, false) => (s, None),
        _ => (DirChord::Idle, None),
    }
}

#[doc(hidden)]
pub fn prev_char(s: &str, i: usize) -> usize {
    rune_text::segmenter::prev_grapheme_boundary(s, i)
}

#[doc(hidden)]
pub fn prev_backspace(s: &str, i: usize) -> usize {
    let b = s.as_bytes();
    if i == 0 {
        return 0;
    }
    if b[i - 1] < 0x80 && !(b[i - 1] == b'\n' && i >= 2 && b[i - 2] == b'\r') {
        return i - 1;
    }
    let start = prev_char(s, i);
    let cluster = &s[start..i];
    let emoji = cluster.chars().any(|c| {
        matches!(c as u32, 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0x1F1E6..=0x1F1FF | 0xE0020..=0xE007F)
    }) || (cluster.contains('\u{200D}') && cluster.chars().any(rune_text::is_pictographic));
    if cluster == "\r\n" || emoji {
        return start;
    }
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

#[doc(hidden)]
pub fn next_char(s: &str, i: usize) -> usize {
    rune_text::segmenter::next_grapheme_boundary(s, i)
}
