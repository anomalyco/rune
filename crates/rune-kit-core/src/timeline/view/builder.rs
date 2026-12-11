//! Builder methods that configure a [`Timeline`](super::Timeline) before it is built.

use std::rc::Rc;

use rune::{El, Tx};

use super::Timeline;
use crate::Kit;
use crate::timeline::state::TimelineState;
use crate::timeline::types::{
    DEFAULT_HEADER_WIDTH, DEFAULT_RULER_HEIGHT, Frame, TimelineDragPreview,
    TimelineDragTransaction, TimelineTrack,
};

impl<S: 'static> Timeline<S> {
    /// Creates a timeline surface bound to the app's [`TimelineState`] via `lens`.
    pub fn new(lens: impl for<'a> Fn(&'a mut S) -> &'a mut TimelineState + 'static) -> Self {
        Self {
            lens: Rc::new(lens),
            key: "timeline".into(),
            label: None,
            header_width: DEFAULT_HEADER_WIDTH,
            ruler_height: DEFAULT_RULER_HEIGHT,
            read_only: false,
            show_timecode: true,
            track_header: None,
            validator: None,
            on_transaction: None,
            on_playhead: None,
        }
    }

    /// Unique element key prefix for this timeline instance (default `"timeline"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// Accessible name for the timeline region.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }

    /// Width of the fixed left track-header column in logical points (default `180.0`).
    pub fn header_width(mut self, width: f32) -> Self {
        if width.is_finite() && width >= 40.0 {
            self.header_width = width;
        }
        self
    }

    /// Height of the top time-ruler strip in logical points (default `28.0`).
    pub fn ruler_height(mut self, height: f32) -> Self {
        if height.is_finite() && height >= 16.0 {
            self.ruler_height = height;
        }
        self
    }

    /// Disables clip moves and trims while keeping zoom, pan, and playhead scrubbing active.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Controls whether the header corner renders live playhead timecode and `Δ frames` readout.
    pub fn show_timecode(mut self, show: bool) -> Self {
        self.show_timecode = show;
        self
    }

    /// Supplies a custom Rune element renderer for each vertically visible fixed track header.
    pub fn track_header(
        mut self,
        render: impl Fn(&TimelineTrack, usize, &Kit) -> El + 'static,
    ) -> Self {
        self.track_header = Some(Box::new(render));
        self
    }

    /// Supplies an application-level validator evaluated on each drag preview before commit.
    ///
    /// Returning `Err(reason)` marks the preview invalid and emits
    /// `TimelineDragTransaction::Reject { reason: TimelineRejectReason::Custom(reason), .. }` on
    /// pointer release, keeping committed state intact.
    pub fn validator(
        mut self,
        f: impl Fn(&TimelineDragPreview) -> Result<(), String> + 'static,
    ) -> Self {
        self.validator = Some(Rc::new(f));
        self
    }

    /// Registers a callback for transactional drag lifecycle events (`Begin`, `Preview`, `Commit`,
    /// `Reject`).
    pub fn on_transaction(
        mut self,
        f: impl Fn(&mut S, TimelineDragTransaction, &mut Tx) + 'static,
    ) -> Self {
        self.on_transaction = Some(Rc::new(f));
        self
    }

    /// Registers a callback invoked when the playhead frame changes via scrubbing or keyboard.
    pub fn on_playhead(mut self, f: impl Fn(&mut S, Frame, &mut Tx) + 'static) -> Self {
        self.on_playhead = Some(Rc::new(f));
        self
    }
}
