//! A stream of wrapped text arrives in line-sized steps. Once lines arrive faster
//! than the row can land, follow their average speed instead of braking on every wrap.

use super::{GrowTrack, Pace, StreamEdge, pace};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Cadence {
    #[default]
    Off,
    /// Two recent heights let us recognize sustained arrivals after a slow start.
    Sampling { previous: f64, last: f64, base: f32 },
    Following { previous: f64, last: f64, distance: f32, elapsed: f32, braking: f32, lead: f32, space: f32 },
    Draining { bottom: f32 },
}

impl GrowTrack {
    /// Observe the laid-out height before retargeting. `None` ends text pacing.
    /// When the tail changes kind, hold the visible edge until layout catches it:
    /// withdrawing the extra feather at once would cut back into the last line.
    #[doc(hidden)]
    pub fn observe_text(&mut self, now: f64, height: f32, clearance: Option<f32>) {
        let Pace::Climbing { cadence, active, .. } = &mut self.pace else { return };
        let added = height - self.target;
        if let Cadence::Following { lead, space, .. } = *cadence
            && (clearance.is_none_or(|pt| pt < space) || added < -0.01)
        {
            *cadence = Cadence::Draining { bottom: (self.h + lead).min(self.target) };
            self.raw_rate = self.rate * super::pace_mod::rate_bias(*active);
        }
        if let Cadence::Draining { bottom } = *cadence {
            if bottom > self.h && height > self.h { return; }
            *cadence = Cadence::Off;
        }
        let Some(space) = clearance.filter(|_| height >= 1.0 && added >= -0.01) else {
            *cadence = Cadence::Off;
            return;
        };
        if !self.streaming || added < 8.0 { return; }
        let sample = Cadence::Sampling { previous: now, last: now, base: height };
        match *cadence {
            Cadence::Off | Cadence::Draining { .. } => *cadence = sample,
            Cadence::Sampling { previous, last, base } => {
                // At startup one wrap in a third of a second is enough. Later,
                // look for two close wraps so a lone short line won't switch pace.
                let age = (now - previous).max(0.0);
                let window = if previous == last { 0.335 } else { 0.410 };
                if age < window {
                    self.rate = self.v.max(90.0);
                    *cadence = Cadence::Following {
                        previous: last, last: now, distance: height - base, elapsed: age as f32, braking: 0.0, lead: 0.0, space,
                    };
                } else {
                    *cadence = Cadence::Sampling { previous: last, last: now, base: self.target };
                }
            }
            Cadence::Following { ref mut previous, ref mut last, ref mut distance, ref mut elapsed, lead, .. } => {
                if (now - *last > 0.335 || now - *previous > 0.410) && lead < 0.01 {
                    // A quiet line after a burst gets the ordinary slow climb.
                    self.raw_rate = self.v * super::pace_mod::rate_bias(*active);
                    self.rate = self.v;
                    *cadence = sample;
                } else {
                    if now - *last > 0.46 {
                        *distance = 0.0;
                        *elapsed = 0.17;
                        self.rate = self.v;
                    }
                    *previous = *last;
                    *last = now;
                    *distance += added;
                }
            }
        }
    }

    /// Extra paint within the caller's reserved space, never part of scroll extent.
    #[doc(hidden)]
    pub fn text_lead(&self) -> f32 {
        let extra = match self.pace {
            Pace::Climbing { cadence: Cadence::Following { lead, .. }, .. } => lead,
            Pace::Climbing { cadence: Cadence::Draining { bottom }, .. } => bottom - self.h,
            _ => 0.0,
        };
        extra.min(self.target - self.h).max(0.0)
    }
    /// Slow lines don't need the full feather. Cap the paint alone, leaving
    /// the ordinary height track and its settling time intact.
    #[doc(hidden)]
    pub fn text_feather(&self, depth: f32) -> f32 {
        let speed = self.rate.max(self.v * 0.65);
        let t = ((speed - 35.0) / 160.0).clamp(0.0, 1.0);
        4.0_f32.min(depth) + (depth - 4.0).max(0.0) * t * t * (3.0 - 2.0 * t)
    }

    pub(super) fn follow_text(&mut self, dt: f32, edge: &StreamEdge) {
        let remaining = (f64::from(self.target) - self.exact_h()) as f32;
        let Pace::Climbing {
            cadence: Cadence::Following { distance, elapsed, braking, lead, space, .. }, active, quiet, ..
        } = &mut self.pace else { return };

        // Keep about 800 ms of evidence, measured in laid-out points rather than
        // tokens. The position correction absorbs unusually long or short lines.
        *active = (*active + dt).min(10.0);
        *quiet += dt;
        *elapsed += dt;
        if *elapsed > 0.80 {
            *distance *= 0.80 / *elapsed;
            *elapsed = 0.80;
        }
        let arrival = (*distance / elapsed.max(0.16)).min(760.0);
        self.rate += (arrival - self.rate) * (1.0 - (-dt / 0.065).exp());
        self.raw_rate *= (-dt / pace::TAU_RATE).exp();
        let cruising = (self.rate + 1.6 * (remaining + 17.0 - self.rate * 0.108)).max(3.5 * remaining);

        // Keep enough room to stop even if no more text comes. Ease into the
        // tighter stopping envelope at EOF rather than snapping the last line.
        let landing = !self.streaming || *quiet > 0.235;
        *braking += ((if landing { 1.0 } else { 0.0 }) - *braking) * (1.0 - (-dt / 0.030).exp());
        let decel = 2200.0;
        let knee = decel * (0.064 - 0.009 * *braking);
        let safe = (knee * knee + 2.0 * decel * remaining).sqrt() - knee;
        let finish = self.v.max(1.06 * self.rate).max((3.5 * remaining).min(80.0));
        let desired = (cruising + (finish - cruising) * *braking).min(safe).min(870.0);
        let pickup = if edge.accel > 0.0 { edge.accel.min(1270.0) } else { 1270.0 };
        let mut goal = (9.0 * (desired - self.v)).min(pickup);
        if self.v > safe { goal = goal.min(45.0 * (safe - self.v)); }
        if landing { goal = goal.min(7.0 * remaining); }
        self.a += (goal.max(-decel) - self.a) * (1.0 - (-dt / 0.016).exp());
        self.v = (self.v + self.a * dt).max(0.0);
        let dy = (self.v * dt).min(remaining);

        // Only widen the feather as the row advances. Neither end of the
        // reveal should travel back over already legible letters.
        let extra = ((self.v - 110.0) * 0.052).clamp(0.0, space.min(10.0)).min(0.9 * remaining);
        let growth = (extra - *lead) * (1.0 - (-dt / 0.036).exp());
        *lead = (*lead + growth.clamp(-0.85 * dy, 0.65 * dy)).min(remaining - dy);
        self.age += dt;
        self.set_exact_h((self.exact_h() + f64::from(dy)).min(f64::from(self.target)));
    }
}