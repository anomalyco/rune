//! The left-button presses and releases an overlay's window procedure saw, oldest first, until
//! winit dispatches each one.

use std::collections::VecDeque;

/// One press (`true`) or release and where it happened, in the window's logical points.
pub(crate) type Click = (bool, (f32, f32));

/// Takes the oldest click when it is the kind winit just dispatched. A click of the other kind
/// stays queued for the dispatch it belongs to.
pub(crate) fn take_click(clicks: &mut VecDeque<Click>, down: bool) -> Option<(f32, f32)> {
    if clicks.front()?.0 != down {
        return None;
    }
    clicks.pop_front().map(|(_, point)| point)
}

#[cfg(test)]
#[path = "clicks_tests.rs"]
mod tests;
