//! Per-window dispatch-to-encode input latency state machine behind `FrameEncoded::input_to_frame`.

use std::time::Duration;

use rune_core::time::Instant;

/// Explicit per-window dispatch-to-encode input latency state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InputState {
    #[default]
    Idle,
    /// Eligible input arrived for this host and has not yet been latched by a runtime step.
    Pending(Instant),
    /// The runtime step latched with no pending input; `next` preserves any post-latch arrival
    /// for a subsequent frame instead of attributing it to the already-stepped frame.
    LatchedNone { next: Option<Instant> },
    /// The runtime step latched `latched`; `next` preserves any later arrival for a future frame.
    Latched {
        latched: Instant,
        next: Option<Instant>,
    },
}

#[derive(Default)]
pub(super) struct InputLatency {
    state: InputState,
}

impl InputLatency {
    pub(super) fn on_input(&mut self, at: Instant) {
        self.state = match self.state {
            InputState::Idle | InputState::Pending(_) => InputState::Pending(at),
            InputState::LatchedNone { .. } => InputState::LatchedNone { next: Some(at) },
            InputState::Latched { latched, .. } => InputState::Latched {
                latched,
                next: Some(at),
            },
        };
    }

    pub(super) fn on_runtime_latch(&mut self) {
        let latched = |latched| InputState::Latched {
            latched,
            next: None,
        };
        self.state = match self.state {
            InputState::Idle => InputState::LatchedNone { next: None },
            InputState::Pending(at) | InputState::LatchedNone { next: Some(at) } => latched(at),
            InputState::LatchedNone { next: None } => InputState::LatchedNone { next: None },
            InputState::Latched { latched: at, next } => latched(next.unwrap_or(at)),
        };
    }

    pub(super) fn on_drawn(&mut self, encode_at: Instant) -> Option<Duration> {
        let (latched, next) = match self.state {
            InputState::Idle => return None,
            InputState::Pending(at) => (Some(at), None),
            InputState::LatchedNone { next } => (None, next),
            InputState::Latched { latched, next } => (Some(latched), next),
        };
        self.state = next.map_or(InputState::Idle, InputState::Pending);
        latched.map(|at| encode_at.saturating_duration_since(at))
    }

    /// Retires the input already stepped by an `Unchanged` frame while keeping any post-latch arrival.
    pub(super) fn on_unchanged(&mut self) {
        self.state = match self.state {
            InputState::Idle | InputState::Pending(_) => InputState::Idle,
            InputState::LatchedNone { next } | InputState::Latched { next, .. } => {
                next.map_or(InputState::Idle, InputState::Pending)
            }
        };
    }

    /// Drops stale pending/latched input when a frame is skipped, returning `true` iff any
    /// pending, latched, or post-latch input timestamp was cleared.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn on_skipped(&mut self) -> bool {
        let retired = matches!(
            self.state,
            InputState::Pending(_)
                | InputState::Latched { .. }
                | InputState::LatchedNone { next: Some(_) }
        );
        self.state = InputState::Idle;
        retired
    }

    pub(super) fn clear(&mut self) {
        self.state = InputState::Idle;
    }
}
