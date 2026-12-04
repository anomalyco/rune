//! One keyboard handler for every segmented date/time control.
//!
//! [`SegmentOps`] is the small hook surface each field implements: its ordered segments, how to
//! step/limit/clear a slot, how to resolve digit bounds, and how to apply a digit. Everything
//! common — RTL `Left`/`Right`, `Up`/`Down`/`PageUp`/`PageDown`, `Home`/`End`,
//! `Backspace`/`Delete`, `Enter`, separators, and the digit state machine — lives once in
//! [`handle_segment_key`].

use rune::{Direction, Key, KeyEvent, Tx};

use super::machine::{DateSegment, DateTimeSegment, EditEffect, EditEvent, EditPhase, TimeSegment, neighbor, step};
use super::segment_ui::seg_key;

/// Segment identity needed by the shared handler.
pub(crate) trait SegmentKey: Copy + Eq {
    fn key_suffix(self) -> &'static str;
}

impl SegmentKey for DateSegment {
    fn key_suffix(self) -> &'static str {
        DateSegment::key_suffix(self)
    }
}

impl SegmentKey for TimeSegment {
    fn key_suffix(self) -> &'static str {
        TimeSegment::key_suffix(self)
    }
}

impl SegmentKey for DateTimeSegment {
    fn key_suffix(self) -> &'static str {
        DateTimeSegment::key_suffix(self)
    }
}

/// Per-field hooks for [`handle_segment_key`].
pub(crate) trait SegmentOps {
    type Seg: SegmentKey;

    /// Ordered visible segments for focus navigation.
    fn segments(&self) -> Vec<Self::Seg>;

    /// The field's key prefix, used to build segment element keys.
    fn prefix(&self) -> &str;

    /// Whether edits are refused while focus and navigation still work.
    fn read_only(&self) -> bool;

    /// The focus/typing state machine.
    fn phase(&mut self) -> &mut EditPhase<Self::Seg>;

    /// Steps the focused segment (`±1` for Up/Down, `±10` for PageUp/PageDown).
    fn step_segment(&mut self, seg: Self::Seg, delta: i32, tx: &mut Tx);

    /// Jumps the focused segment to its minimum or maximum.
    fn limit_segment(&mut self, seg: Self::Seg, to_max: bool, tx: &mut Tx);

    /// Clears the focused segment.
    fn clear_segment(&mut self, seg: Self::Seg, tx: &mut Tx);

    /// Commits the draft.
    fn commit(&mut self, tx: &mut Tx);

    /// Whether `text` is this field's segment separator for `seg`.
    fn is_separator(&self, seg: Self::Seg, text: &str) -> bool;

    /// Digit bounds: `(max_digits, min, max, zero_to_max)`.
    fn digit_bounds(&mut self, seg: Self::Seg) -> Option<(u8, u32, u32, bool)>;

    /// Applies one resolved digit and optionally advances focus.
    fn apply_digit(&mut self, seg: Self::Seg, value: u32, advance: bool, tx: &mut Tx);

    /// Optional `Alt+Down` hook (the date field opens its calendar popover).
    fn alt_down(&mut self, _tx: &mut Tx) -> bool {
        false
    }

    /// Optional AM/PM entry hook. Returns `true` when `text` was consumed.
    fn period_text(&mut self, _seg: Self::Seg, _text: &str, _tx: &mut Tx) -> bool {
        false
    }

    fn focus_neighbor(&self, seg: Self::Seg, offset: isize, tx: &mut Tx) {
        if let Some(next) = neighbor(&self.segments(), seg, offset) {
            tx.focus(seg_key(self.prefix(), next.key_suffix()), true);
        }
    }
}

/// Handles one segment key event, returning whether it was consumed.
pub(crate) fn handle_segment_key<O: SegmentOps>(
    ops: &mut O,
    ev: &KeyEvent,
    tx: &mut Tx,
    seg: O::Seg,
) -> bool {
    if ev.mods.alt && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.logo && ev.key == Key::Down {
        return ops.alt_down(tx);
    }
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return false;
    }

    let rtl = tx.key_direction() == Direction::Rtl;
    match &ev.key {
        Key::Left => {
            ops.focus_neighbor(seg, if rtl { 1 } else { -1 }, tx);
            true
        }
        Key::Right => {
            ops.focus_neighbor(seg, if rtl { -1 } else { 1 }, tx);
            true
        }
        Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
            if ops.read_only() {
                return true;
            }
            let delta = match ev.key {
                Key::Up => 1,
                Key::Down => -1,
                Key::PageUp => 10,
                Key::PageDown => -10,
                _ => 0,
            };
            ops.step_segment(seg, delta, tx);
            true
        }
        Key::Home | Key::End => {
            if ops.read_only() {
                return true;
            }
            ops.limit_segment(seg, ev.key == Key::End, tx);
            true
        }
        Key::Backspace | Key::Delete => {
            if ops.read_only() {
                return true;
            }
            ops.clear_segment(seg, tx);
            true
        }
        Key::Enter => {
            if ops.read_only() {
                return false;
            }
            ops.commit(tx);
            true
        }
        Key::Text(txt) => {
            if ops.is_separator(seg, txt) {
                ops.focus_neighbor(seg, 1, tx);
                return true;
            }
            if ops.read_only() {
                return false;
            }
            if ops.period_text(seg, txt, tx) {
                return true;
            }
            let Some(digit) = txt
                .chars()
                .next()
                .filter(|c| txt.len() == 1 && c.is_ascii_digit())
                .and_then(|c| c.to_digit(10))
            else {
                return false;
            };
            let Some((max_digits, min, max, zero_to_max)) = ops.digit_bounds(seg) else {
                return false;
            };
            let effects = step(
                ops.phase(),
                EditEvent::Digit { segment: seg, digit, max_digits, min, max, zero_to_max },
            );
            for effect in effects {
                if let EditEffect::ApplyDigit { segment, value, advance } = effect {
                    ops.apply_digit(segment, value, advance, tx);
                }
            }
            true
        }
        _ => false,
    }
}
