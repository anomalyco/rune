#![forbid(unsafe_code)]
//! Closed-form 2nd-order ODE spring table (`Vec`-backed, zero `hashbrown` monomorphization).

const EPS_GEOM: f32 = 0.05;
const EPS_RGBA: f32 = 0.002;
// Matches `rune_motion::Spring::MIN_DURATION` (`crates/rune-motion/src/spring.rs:34`).
const MIN_DUR: f32 = 1e-6;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Prop {
    X,
    Y,
    W,
    H,
    FillR,
    FillG,
    FillB,
    FillA,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpringParams {
    pub duration: f32,
    pub bounce: f32,
}

#[derive(Clone, Copy, Debug)]
struct Track {
    pos: f32,
    vel: f32,
    target: f32,
    params: SpringParams,
    seen_gen: u32,
}

#[derive(Default, Debug)]
pub(crate) struct SpringTable {
    tracks: Vec<((u64, Prop), Track)>,
    generation: u32,
}

impl SpringTable {
    pub(crate) fn begin_frame(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        if self.generation == 1 {
            self.tracks.iter_mut().for_each(|(_, t)| t.seen_gen = 0);
        }
    }

    /// Snaps on first mount; preserves `(pos, vel)` when retargeting mid-flight.
    pub(crate) fn set_target(&mut self, id: u64, prop: Prop, target: f32, params: SpringParams) {
        if !target.is_finite() {
            return;
        }
        let snap = !valid_params(params);
        if let Some((_, t)) = self.tracks.iter_mut().find(|(k, _)| *k == (id, prop)) {
            (t.target, t.params, t.seen_gen) = (target, params, self.generation);
            if snap {
                (t.pos, t.vel) = (target, 0.0);
            }
            return;
        }
        let t = Track {
            pos: target,
            vel: 0.0,
            target,
            params,
            seen_gen: self.generation,
        };
        self.tracks.push(((id, prop), t));
    }

    pub(crate) fn gc(&mut self) {
        let g = self.generation;
        self.tracks.retain(|(_, t)| t.seen_gen == g);
    }

    /// Advances all tracks by `dt` seconds; returns `true` while any track is moving.
    pub(crate) fn advance(&mut self, dt: f32) -> bool {
        let eps = |p: Prop| if (p as u8) < 4 { EPS_GEOM } else { EPS_RGBA };
        let ok = dt.is_finite() && dt > 0.0;
        self.tracks.iter_mut().fold(false, |any, ((_, p), t)| {
            any | if ok {
                step(t, eps(*p), dt)
            } else {
                !settled(t.pos - t.target, t.vel, eps(*p))
            }
        })
    }

    pub(crate) fn get(&self, id: u64, prop: Prop) -> Option<f32> {
        self.tracks
            .iter()
            .find_map(|(k, t)| (*k == (id, prop)).then_some(t.pos))
    }
}

fn valid_params(p: SpringParams) -> bool {
    p.duration.is_finite()
        && p.duration >= MIN_DUR
        && p.duration < 1e4
        && p.bounce.is_finite()
        && p.bounce > -1.0
        && p.bounce < 1.0
}

fn settled(off: f32, vel: f32, eps: f32) -> bool {
    off.abs() <= eps && vel.abs() <= eps * 10.0
}

fn exp_term(c: f64, r: f64, dt: f64) -> (f64, f64) {
    let e = (r * dt).exp();
    if e == 0.0 {
        (0.0, 0.0)
    } else {
        (c * e, c * r * e)
    }
}

fn step(t: &mut Track, eps: f32, dt: f32) -> bool {
    let (off, p) = (t.pos - t.target, t.params);
    if !off.is_finite() || !t.vel.is_finite() || !valid_params(p) || settled(off, t.vel, eps) {
        (t.pos, t.vel) = (t.target, 0.0);
        return false;
    }
    // Matches `Spring::omega`, `Spring::zeta`, and `Layer::spring_unbounded` in `rune-motion`.
    let w0 = core::f32::consts::TAU / p.duration;
    let z = if p.bounce >= 0.0 {
        1.0 - p.bounce
    } else {
        1.0 / (1.0 + p.bounce)
    };
    if !w0.is_finite() || w0 <= 0.0 || !z.is_finite() || z <= 0.0 {
        (t.pos, t.vel) = (t.target, 0.0);
        return false;
    }
    let (no, nv) = if (z - 1.0).abs() < 1e-4 {
        let (e, c) = ((-w0 * dt).exp(), t.vel + w0 * off);
        if e == 0.0 {
            (0.0, 0.0)
        } else {
            ((off + c * dt) * e, (t.vel - w0 * c * dt) * e)
        }
    } else if z < 1.0 {
        let (sig, wd) = (z * w0, w0 * (1.0 - z * z).sqrt());
        let (e, (sn, cs)) = ((-sig * dt).exp(), (wd * dt).sin_cos());
        let c = (t.vel + sig * off) / wd;
        let out = (
            e * (off * cs + c * sn),
            e * (t.vel * cs - (off * wd + sig * c) * sn),
        );
        if e == 0.0 { (0.0, 0.0) } else { out }
    } else {
        // Rationalized roots in f64 avoid cancellation at large zeta.
        let [w, z, a, v, dt] = [w0, z, off, t.vel, dt].map(f64::from);
        let sum = z + (z * z - 1.0).sqrt();
        let (r1, r2) = (-w / sum, -w * sum);
        let (c1, c2) = ((v - r2 * a) / (r1 - r2), (r1 * a - v) / (r1 - r2));
        let ((p1, v1), (p2, v2)) = (exp_term(c1, r1, dt), exp_term(c2, r2, dt));
        ((p1 + p2) as f32, (v1 + v2) as f32)
    };
    if !no.is_finite() || !nv.is_finite() || settled(no, nv, eps) {
        (t.pos, t.vel) = (t.target, 0.0);
        return false;
    }
    (t.pos, t.vel) = (t.target + no, nv);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_snap_regimes_retarget_and_gc() {
        let (mut s, p) = (
            SpringTable::default(),
            SpringParams {
                duration: 0.3,
                bounce: 0.15,
            },
        );
        s.begin_frame();
        s.set_target(1, Prop::X, 42.0, p);
        s.gc();
        assert!((s.get(1, Prop::X).unwrap() - 42.0).abs() < 1e-6 && !s.advance(1.0 / 60.0));
        s.begin_frame();
        s.gc();
        assert!(s.get(1, Prop::X).is_none());

        for (bounce, prop, goal, over) in [
            (0.0, Prop::X, 100.0, false),
            (0.35, Prop::X, 100.0, true),
            (-0.5, Prop::X, 100.0, false),
            (0.0, Prop::FillA, 1.0, false),
        ] {
            let (mut st, sp) = (
                SpringTable::default(),
                SpringParams {
                    duration: 0.3,
                    bounce,
                },
            );
            for v in [0.0, goal] {
                st.begin_frame();
                st.set_target(7, prop, v, sp);
            }
            let mut peak = 0.0f32;
            while st.advance(1.0 / 60.0) {
                peak = peak.max(st.get(7, prop).unwrap());
            }
            let eps = if (prop as u8) < 4 { EPS_GEOM } else { EPS_RGBA };
            assert!((st.get(7, prop).unwrap() - goal).abs() < 1e-6 && (peak > goal + eps) == over);
        }

        // Mid-flight retarget keeps exact position and velocity continuous.
        for v in [0.0, 100.0] {
            s.begin_frame();
            s.set_target(9, Prop::X, v, p);
        }
        assert!(s.advance(0.05));
        let (x0, v0) = (s.tracks[0].1.pos, s.tracks[0].1.vel);
        s.begin_frame();
        s.set_target(9, Prop::X, 20.0, p);
        assert!((s.tracks[0].1.pos - x0).abs() < 1e-6 && (s.tracks[0].1.vel - v0).abs() < 1e-6);
        assert!(!s.advance(5.0) && (s.get(9, Prop::X).unwrap() - 20.0).abs() < 1e-6);

        // Extreme valid parameters (`duration = 1e-6`, `bounce = -0.9999`) are not clipped.
        let mut fast = SpringTable::default();
        let fp = SpringParams {
            duration: 1e-6,
            bounce: 0.0,
        };
        for v in [0.0, 100.0] {
            fast.begin_frame();
            fast.set_target(1, Prop::X, v, fp);
        }
        assert!(fast.advance(1e-7));
        let fx = fast.get(1, Prop::X).unwrap();
        assert!(fx > 10.0 && fx < 20.0);
        assert!(!fast.advance(1.0 / 60.0) && (fast.get(1, Prop::X).unwrap() - 100.0).abs() < 1e-6);

        let sample_over = |bounce| {
            let mut st = SpringTable::default();
            let sp = SpringParams {
                duration: 0.3,
                bounce,
            };
            for v in [0.0, 100.0] {
                st.begin_frame();
                st.set_target(1, Prop::X, v, sp);
            }
            assert!(st.advance(1.0));
            st.get(1, Prop::X).unwrap()
        };
        let (x999, x9999) = (sample_over(-0.999), sample_over(-0.9999));
        assert!(x9999.is_finite() && x9999 > 0.05 && x9999 < x999 * 0.2);

        // Out-of-range duration/bounce snaps immediately.
        for bad in [
            SpringParams {
                duration: 1e-7,
                bounce: 0.0,
            },
            SpringParams {
                duration: 1e4,
                bounce: 0.0,
            },
            SpringParams {
                duration: 0.3,
                bounce: -1.0,
            },
            SpringParams {
                duration: 0.3,
                bounce: 1.0,
            },
        ] {
            let mut st = SpringTable::default();
            st.begin_frame();
            st.set_target(1, Prop::X, 0.0, bad);
            st.begin_frame();
            st.set_target(1, Prop::X, 50.0, bad);
            assert!((st.get(1, Prop::X).unwrap() - 50.0).abs() < 1e-6 && !st.advance(0.01));
        }
    }
}
