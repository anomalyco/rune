//! The idle-release state machine for pooled backdrop copies and the backdrop-blur pyramid.

/// Consecutive prepared frames an unused pooled backdrop copy or blur pyramid stays warm before
/// automatic reclamation (~0.5 s at 120 Hz, 1 s at 60 Hz) during continuous drawing.
pub const BACKDROP_IDLE_FRAMES: u32 = 60;

/// Explicit idle-release state machine for pooled backdrop copies and the backdrop-blur pyramid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackdropRetention {
    /// Used by the most recently prepared frame.
    #[default]
    Active,
    /// Not read by the last `idle_frames` consecutive prepared frames.
    IdleCounting { idle_frames: u32 },
}

/// Events driving [`BackdropRetention`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackdropRetentionEvent {
    Used,
    Unused,
}

/// Effect returned by [`BackdropRetention::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackdropRetentionEffect {
    Keep,
    Release,
}

impl BackdropRetention {
    /// Advances retention by one prepared frame and tells the caller whether to keep or drop the
    /// GPU texture(s).
    pub fn step(&mut self, event: BackdropRetentionEvent) -> BackdropRetentionEffect {
        match (*self, event) {
            (_, BackdropRetentionEvent::Used) => {
                *self = Self::Active;
                BackdropRetentionEffect::Keep
            }
            (Self::Active, BackdropRetentionEvent::Unused) => {
                *self = Self::IdleCounting { idle_frames: 1 };
                BackdropRetentionEffect::Keep
            }
            (Self::IdleCounting { idle_frames }, BackdropRetentionEvent::Unused) => {
                let next = idle_frames.saturating_add(1);
                if next >= BACKDROP_IDLE_FRAMES {
                    *self = Self::Active;
                    BackdropRetentionEffect::Release
                } else {
                    *self = Self::IdleCounting { idle_frames: next };
                    BackdropRetentionEffect::Keep
                }
            }
        }
    }
}
