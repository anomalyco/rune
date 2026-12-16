//! Rewind: an opt-in recorder of the last 30 seconds of what a window presented, and a scrubber to
//! step back through it and hand a stretch to someone.
//!
//! Attach a [`Rewind`] with [`Tx::record_rewind`](crate::Tx::record_rewind) and every presented
//! frame records the rect and opacity of each keyed or trace-named element that changed, delta
//! encoded, in a ring that keeps the last 30 seconds (or less, within a physical byte budget). Nothing is
//! attached by default, and then a frame does nothing more than check for it.
//!
//! [`Rewind::freeze`] pauses recording and hands back a [`Clip`]: any frame's elements, what
//! changed in each frame and by how much, and an element's path over time. [`Scrub`] is a
//! ready-made scrubber over a clip: the view lays [`Scrub::view`] over its own, with its own
//! subtree's clock paused (`El::time_scale(0.0)`), and Send gives the app the selected
//! stretch, which [`Clip::write_bundle`] turns into a folder (a motion-lint trace, a contact
//! sheet and a summary).
//!
//! ```
//! # use rune::{Tx, el, rewind::{Rewind, Scrub, Sent}};
//! # struct App { rewind: Rewind, scrub: Scrub }
//! # impl App { fn handle_clip(&mut self, _: Sent) {} }
//! # fn _record(s: &mut App, tx: &mut Tx) {
//! // Start recording (a setting turned on):
//! tx.record_rewind(Some(&s.rewind));
//! // A shortcut freezes it:
//! s.scrub.open(&s.rewind);
//! # }
//! # let s = App { rewind: Rewind::new(), scrub: Scrub::default() };
//! # let app_view = el();
//! // The view, always wrapped the same way so the app's elements keep their paths:
//! # let _ =
//! el().child(app_view.time_scale(if s.scrub.is_open() { 0.0 } else { 1.0 }))
//!     .child(s.scrub.view(|s: &mut App| &mut s.scrub, |s, sent, _tx| s.handle_clip(sent)))
//! # ;
//! ```

#![forbid(unsafe_code)]

use rune_el::rewind::bundle;
pub mod capture;
use rune_el::rewind::clip;
pub mod replay;
mod scrub;
use rune_el::rewind::tape;
mod track;

#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod fast_tests;
#[cfg(test)]
mod ring_tests;
#[cfg(test)]
mod tests;

pub use bundle::Bundle;
pub use clip::{Change, Clip, Shot};
pub use scrub::{Keyed, Scrub, Sent};

pub(crate) use tape::{Q, StableKey, quantize};


pub use rune_el::rewind::Rewind;
