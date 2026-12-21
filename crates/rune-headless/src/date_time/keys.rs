//! Shared keyboard handlers for segmented date/time controls and calendar grids.

use rune::{Direction, Key, KeyEvent, Tx};

use super::machine::{
    DateSegment, DateTimeSegment, SegmentEditEffect, SegmentEditEvent, SegmentEditPhase,
    TimeSegment, apply_no_effect, neighbor, seg_key, step_segment_phase,
};
use super::picker_state::DatePickerEvent;
use super::value::DateValue;

/// Segment identity needed by [`handle_segment_key`].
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
    fn phase(&mut self) -> &mut SegmentEditPhase<Self::Seg>;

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

    /// Whether `text` may be swallowed once immediately after auto-advancing into `seg`.
    fn is_auto_advanced_separator(&self, seg: Self::Seg, text: &str) -> bool {
        self.is_separator(seg, text)
    }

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
            apply_no_effect(ops.phase(), SegmentEditEvent::Settled(seg));
            ops.focus_neighbor(seg, if rtl { 1 } else { -1 }, tx);
            true
        }
        Key::Right => {
            apply_no_effect(ops.phase(), SegmentEditEvent::Settled(seg));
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
            if tx.by_keys() && !tx.blur && tx.cold().is_none_or(|c| c.focus_to.is_none()) {
                tx.focus(seg_key(ops.prefix(), seg.key_suffix()), true);
            }
            true
        }
        Key::Home | Key::End => {
            if ops.read_only() {
                return true;
            }
            ops.limit_segment(seg, ev.key == Key::End, tx);
            if tx.by_keys() && !tx.blur && tx.cold().is_none_or(|c| c.focus_to.is_none()) {
                tx.focus(seg_key(ops.prefix(), seg.key_suffix()), true);
            }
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
                let effects = step_segment_phase(ops.phase(), SegmentEditEvent::Separator(seg));
                for effect in effects {
                    if matches!(effect, SegmentEditEffect::AdvanceFocus) {
                        ops.focus_neighbor(seg, 1, tx);
                    }
                }
                return true;
            }
            if ops.is_auto_advanced_separator(seg, txt)
                && matches!(*ops.phase(), SegmentEditPhase::AutoAdvanced { segment } if segment == seg)
            {
                let _ = step_segment_phase(ops.phase(), SegmentEditEvent::Separator(seg));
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
            let effects = step_segment_phase(
                ops.phase(),
                SegmentEditEvent::Digit {
                    segment: seg,
                    digit,
                    max_digits,
                    min,
                    max,
                    zero_to_max,
                },
            );
            for effect in effects {
                if let SegmentEditEffect::ApplyDigit { segment, value, advance } = effect {
                    ops.apply_digit(segment, value, advance, tx);
                }
            }
            true
        }
        _ => false,
    }
}

/// Maps a calendar gridcell [`KeyEvent`] to a [`DatePickerEvent`], respecting RTL arrow direction.
pub fn picker_key_event(
    ev: &KeyEvent,
    direction: Direction,
    cell_date: DateValue,
) -> Option<DatePickerEvent> {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return None;
    }
    let rtl = direction == Direction::Rtl;
    Some(match &ev.key {
        Key::Left => DatePickerEvent::MoveDays(if rtl { 1 } else { -1 }),
        Key::Right => DatePickerEvent::MoveDays(if rtl { -1 } else { 1 }),
        Key::Up => DatePickerEvent::MoveDays(-7),
        Key::Down => DatePickerEvent::MoveDays(7),
        Key::PageUp => {
            if ev.mods.shift {
                DatePickerEvent::MoveYears { delta: -1, focus_cell: true }
            } else {
                DatePickerEvent::MoveMonths { delta: -1, focus_cell: true }
            }
        }
        Key::PageDown => {
            if ev.mods.shift {
                DatePickerEvent::MoveYears { delta: 1, focus_cell: true }
            } else {
                DatePickerEvent::MoveMonths { delta: 1, focus_cell: true }
            }
        }
        Key::Home => DatePickerEvent::StartOfWeek,
        Key::End => DatePickerEvent::EndOfWeek,
        Key::Enter => DatePickerEvent::Select(cell_date),
        Key::Text(txt) if txt == " " => DatePickerEvent::Select(cell_date),
        Key::Escape => DatePickerEvent::Escape,
        _ => return None,
    })
}
