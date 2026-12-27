//! macOS IME bridge: forwards surrounding text, marked clauses, reconversion selection, direct
//! non-marked commits, and marked-text cancellation straight to per-`RuneView` state in
//! `rune-window` (`WindowExtMacOS`), with zero Objective-C swizzles or process-global tables.

#![forbid(unsafe_code)]
#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::ops::Range;

use winit::platform::macos::{MacosImeDocument, WindowExtMacOS};

use crate::edit::{Clause, ImeText};

#[doc(hidden)] pub fn sync(window: &winit::window::Window, text: Option<ImeText>) {
    window.set_ime_document(text.map(|t| MacosImeDocument {
        text: t.text,
        selection: t.selection,
        start_offset: t.start,
    }));
}

#[doc(hidden)] pub fn take_clauses(window: &winit::window::Window, preedit: &str) -> Vec<Clause> {
    window
        .take_ime_clauses(preedit)
        .into_iter()
        .map(|(range, target)| {
            let clause = Clause::new(range);
            if target { clause.target() } else { clause }
        })
        .collect()
}

#[doc(hidden)] pub fn take_select(window: &winit::window::Window) -> Option<Range<usize>> {
    window.take_ime_replacement()
}

#[doc(hidden)] pub fn take_direct_commit(window: &winit::window::Window) -> Option<String> {
    window.take_direct_commit()
}

#[doc(hidden)] pub fn take_dead_key_preedit(window: &winit::window::Window) -> Option<crate::edit::Ime> {
    let (text, cursor) = window.take_dead_key_preedit()?;
    let clauses = take_clauses(window, &text);
    Some(crate::edit::Ime::Preedit(text, cursor, clauses))
}

#[doc(hidden)] pub fn cancel(window: &winit::window::Window) {
    window.set_ime_document(None);
    let _ = window.discard_marked_text();
}