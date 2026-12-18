//! Emitting and flushing buffered same-timestamp two-finger touch moves onto the gesture queue.

use crate::machine::Effects;
use crate::runtime::RuntimeCore;

use super::super::touch_machine::TouchEffect;

impl RuntimeCore {
    pub(super) fn emit_two_finger_effect(&mut self, effect: TouchEffect) {
        match effect {
            TouchEffect::EmitTouchWheel { dx, dy, mid, hit, phase, cancelled } => {
                self.touch_wheel_event_at(
                    crate::WheelEvent::new(dx, dy)
                        .at(mid.0, mid.1)
                        .phase(phase)
                        .cancelled(cancelled)
                        .precise(true)
                        .touch(true),
                    hit,
                );
            }
            TouchEffect::EmitMagnify { delta, mid, hit, phase, cancelled } => {
                self.magnify_event_at(
                    crate::MagnifyEvent::new(delta).at(mid.0, mid.1).phase(phase).cancelled(cancelled),
                    hit,
                );
            }
            TouchEffect::EmitRotate { degrees, mid, hit, phase, cancelled } => {
                self.rotate_event_at(
                    crate::RotateEvent::new(degrees).at(mid.0, mid.1).phase(phase).cancelled(cancelled),
                    hit,
                );
            }
            other => debug_assert!(false, "unexpected TouchEffect from two-finger flush: {other:?}"),
        }
    }

    fn apply_flushed_two_finger(&mut self, flushed: Option<(f64, Effects<TouchEffect>)>) {
        let Some((time, effects)) = flushed else { return };
        let prev = self.pointer.touch.event_time;
        self.pointer.touch.event_time = Some(time);
        for effect in effects {
            self.emit_two_finger_effect(effect);
        }
        self.pointer.touch.event_time = prev;
    }

    pub(super) fn flush_two_finger_before_move(&mut self, id: u64, time: f64) {
        let flushed = self.pointer.touch.state.flush_two_finger_before_move(id, time);
        self.apply_flushed_two_finger(flushed);
    }

    pub(super) fn flush_two_finger_before_end(&mut self, id: u64, pos: (f32, f32), time: f64, cancelled: bool) {
        let flushed = self.pointer.touch.state.flush_two_finger_before_end(id, pos, time, cancelled);
        self.apply_flushed_two_finger(flushed);
    }

    /// Flushes any buffered single-finger move awaiting a paired same-timestamp contact.
    #[doc(hidden)] pub fn flush_two_finger_touch(&mut self) {
        let flushed = self.pointer.touch.state.flush_two_finger();
        self.apply_flushed_two_finger(flushed);
    }
}
