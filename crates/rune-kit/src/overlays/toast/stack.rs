//! Backwards-compatible re-exports of [`rune_headless::toast`] stack/timer/dismissal primitives.
//!
//! The canonical implementation lives in `rune-headless` (`rune_kit::headless::toast`).

pub use rune_headless::toast::{
    CONTENT_FADE_SECS, FADE_SECS, GAP, MOVE_SECS, PEEK, SHRINK, ToastEffect, ToastEntry,
    ToastEvent, ToastPage, ToastPlacement, ToastStack, ToastStackState, ToastTimer, VISIBLE,
};
