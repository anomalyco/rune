//! Design-system-agnostic numeric keypad primitives: key model ([`PadKey`]), string numeric
//! editing helpers ([`apply_pad_key_to_string`]), keyboard event translation
//! ([`pad_key_to_key_event`], [`key_event_to_pad_key`]), deterministic app-clock Backspace
//! hold/repeat state machine ([`NumberPadState`]), fixed-slot civil date/time entry buffers
//! ([`DatePadBuffer`], [`TimePadBuffer`], [`DateTimePadBuffer`]), and disabled-digit helpers for
//! [`crate::date_time`] field states.

mod date;
mod entry;
mod segments;
mod state;
mod time;

pub use date::DatePadBuffer;
pub use entry::{
    NumericEntryConfig, PadEntryOutcome, PadKey, StringEditOutcome, apply_pad_key_to_string,
    key_event_to_pad_key, pad_key_to_key_event,
};
pub use segments::{date_disabled_digits, date_time_disabled_digits, time_disabled_digits};
pub use state::{
    BackspaceHold, DEFAULT_CLEAR_DELAY, DEFAULT_REPEAT_DELAY, DEFAULT_REPEAT_INTERVAL,
    NumberPadEffect, NumberPadEvent, NumberPadHoldConfig, NumberPadPhase, NumberPadState,
};
pub use time::{DateTimePadBuffer, TimePadBuffer};

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
