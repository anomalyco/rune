//! Event plumbing shared by the [`Timeline`](super::Timeline) surface's handlers: transaction and
//! playhead callbacks, and keyboard shortcuts.

use super::SharedCtx;
use crate::timeline::machine::{TimelineKeyAction, TimelinePhase, decode_timeline_key};
use crate::timeline::types::{Frame, TimelineDragTransaction};
use crate::zoom_pan::{ZOOM_STEP, ZoomPanKeyAction};
use rune::{KeyEvent, LiveRegion, Tx};

impl<S: 'static> SharedCtx<S> {
    pub(super) fn emit_transactions(&self, state: &mut S, txs: Vec<TimelineDragTransaction>, tx: &mut Tx) {
        if let Some(cb) = &self.on_transaction {
            for item in txs {
                cb(state, item, tx);
            }
        }
    }

    pub(super) fn emit_playhead(&self, state: &mut S, frame: Frame, tx: &mut Tx) {
        if let Some(cb) = &self.on_playhead {
            cb(state, frame, tx);
        }
    }

    pub(super) fn handle_key(&self, state: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(action) = decode_timeline_key(ev) else {
            return false;
        };
        let tl = (self.lens)(state);
        match action {
            TimelineKeyAction::Zoom(ZoomPanKeyAction::ZoomIn) => {
                if tl.zoom_by(f64::from(ZOOM_STEP)) {
                    tx.instant();
                }
                true
            }
            TimelineKeyAction::Zoom(ZoomPanKeyAction::ZoomOut) => {
                if tl.zoom_by(1.0 / f64::from(ZOOM_STEP)) {
                    tx.instant();
                }
                true
            }
            TimelineKeyAction::Zoom(ZoomPanKeyAction::Fit) => {
                if tl.fit_content(16.0) {
                    tx.instant();
                }
                true
            }
            TimelineKeyAction::StepFrames(delta) => {
                let next = tl.playhead().saturating_add(delta).max(0);
                tl.set_playhead(next);
                tx.live_only();
                self.emit_playhead(state, next, tx);
                true
            }
            TimelineKeyAction::JumpStart => {
                tl.set_playhead(0);
                tx.live_only();
                self.emit_playhead(state, 0, tx);
                true
            }
            TimelineKeyAction::JumpEnd => {
                let end = tl.content_end_frame();
                tl.set_playhead(end);
                tx.live_only();
                self.emit_playhead(state, end, tx);
                true
            }
            TimelineKeyAction::ToggleSnap => {
                let next = !tl.snap_config().enabled;
                tl.set_snap_enabled(next);
                tx.announce(
                    if next { "Timeline snapping enabled" } else { "Timeline snapping disabled" },
                    LiveRegion::Polite,
                );
                true
            }
            TimelineKeyAction::Escape => {
                if !matches!(tl.phase(), TimelinePhase::Idle) {
                    let before = tl.playhead();
                    let txs = tl.cancel_interaction(tx);
                    let after = tl.playhead();
                    tx.announce("Cancelled timeline edit", LiveRegion::Polite);
                    self.emit_transactions(state, txs, tx);
                    if after != before {
                        self.emit_playhead(state, after, tx);
                    }
                    true
                } else if tl.clear_selection() {
                    tx.announce("Cleared clip selection", LiveRegion::Polite);
                    tx.live_only();
                    true
                } else {
                    false
                }
            }
        }
    }
}
