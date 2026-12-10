//! Per-scene lights, rune-light material primitives and rune-fx layers.

mod layers;

use rune::render::Instance;
use rune_fx::Heat;
use rune_light::{Gi, Light, Prim, Settings, TextPolicy};
use rune_motion::{Animated, Spring, Vec2};

use crate::knobs::{LAMP_COLORS, Scene, lin};
use crate::stage::{self, mat, node};

use super::Cv;

/// A light that follows the pointer 1:1 while it's over the stage and cools when it leaves.
struct Follow {
    pos: [f32; 2],
    k: Animated<f32>,
    inside: Option<bool>,
}

impl Follow {
    fn new(rest: [f32; 2]) -> Follow {
        Follow { pos: rest, k: Animated::new(1.0), inside: None }
    }

    fn update(&mut self, p: Option<[f32; 2]>, now: f64) -> ([f32; 2], f32) {
        match p {
            Some(p) => {
                self.pos = p;
                if self.inside != Some(true) {
                    self.k.animate_to(1.0, Spring::new(0.3, 0.0), now);
                    self.inside = Some(true);
                }
            }
            None if self.inside == Some(true) => {
                self.k.animate_to(0.0, Spring::new(0.45, 0.0), now);
                self.inside = Some(false);
            }
            None => {}
        }
        (self.pos, self.k.sample(now).clamp(0.0, 1.0))
    }

    fn moving(&self, now: f64) -> bool {
        !self.k.is_settled(now)
    }
}

/// A light switched by state: it warms up fast and cools slowly.
struct Switch {
    on: Option<bool>,
    heat: Heat,
}

impl Switch {
    fn new(attack: f32, cool: f32) -> Switch {
        Switch { on: None, heat: Heat::new(attack, cool) }
    }

    fn at(&mut self, on: bool, t: f32) -> f32 {
        if self.on != Some(on) {
            // The first sight is the resting state, not a warm-up.
            self.heat.set(if self.on.is_none() { -10.0 } else { t }, on);
            self.on = Some(on);
        }
        self.heat.at(t)
    }

    fn moving(&self, t: f32) -> bool {
        self.heat.is_active(t)
    }
}

pub(super) struct Live {
    torch: Follow,
    keylight: Follow,
    sun: Follow,
    neon: Switch,
    charged: Switch,
    rec: Switch,
    upload: Switch,
    droplet: Option<Animated<Vec2>>,
}

impl Default for Live {
    fn default() -> Self {
        Live {
            torch: Follow::new([470.0, 250.0]),
            keylight: Follow::new([150.0, 230.0]),
            sun: Follow::new(stage::GODRAY_REST),
            neon: Switch::new(0.12, 0.32),
            charged: Switch::new(0.15, 0.5),
            rec: Switch::new(0.12, 0.6),
            upload: Switch::new(0.12, 0.6),
            droplet: None,
        }
    }
}

/// Per-scene material inputs for prims.
#[derive(Default)]
pub(super) struct PrimCx {
    keys: Vec<f32>,
    bevel: f32,
    gloss: f32,
    rec: f32,
    status: f32,
    progress: f32,
}

fn srgbf(r: f32, g: f32, b: f32) -> [f32; 3] {
    let f = rune::color::srgb_decode;
    [f(r), f(g), f(b)]
}

pub(super) fn prim(ins: &Instance, material: u8, nd: u8, pc: &PrimCx, s: f32) -> Option<Prim> {
    let a = ins.fill[3].max(1e-4);
    let alb = [ins.fill[0] / a, ins.fill[1] / a, ins.fill[2] / a];
    let p = Prim::from_rune(ins.rect, ins.radii).albedo(alb);
    let (bv, g) = (pc.bevel, pc.gloss);
    Some(match material {
        mat::CARD => p.raised(6.0 * s).bevel(6.0 * s, 2.0 * s).gloss(0.55, 0.42),
        mat::CHIP => p.on(6.0 * s).raised(2.5 * s).bevel(4.0 * s, 1.0 * s).gloss(0.4, 0.4),
        mat::BUTTON => p.on(10.0 * s).raised(4.0 * s).bevel(10.0 * s, 3.0 * s).gloss(0.8, 0.3),
        mat::COMPOSER => p.raised(10.0 * s).bevel(7.0 * s, 2.5 * s).gloss(0.6, 0.38),
        mat::ON_CARD => p.on(6.0 * s).gloss(0.4, 0.4),
        mat::SWITCH => p.on(6.0 * s).raised(5.0 * s).bevel(9.0 * s, 4.0 * s).gloss(0.7, 0.3),
        mat::PILL => p.on(6.0 * s).raised(3.0 * s).bevel(4.0 * s, 1.2 * s).gloss(0.5, 0.4),
        mat::BAR => p.on(6.0 * s).raised(2.0 * s),
        mat::DIAL => p.on(6.0 * s).bevel(16.0 * s, 4.0 * s).gloss(0.6, 0.35),
        mat::EMIT => {
            let k = match nd {
                node::REC => pc.rec,
                node::STATUS => pc.status,
                node::PROGRESS => pc.progress,
                _ => 0.0,
            };
            p.on(6.0 * s).emissive([alb[0] * k, alb[1] * k, alb[2] * k])
        }
        mat::FLAT => p,
        mat::KNOB => p.floating(10.0 * s, 22.0 * s).bevel(30.0 * bv * s, 10.0 * bv * s).gloss(0.9, 0.26),
        mat::KEY => {
            let d = nd.checked_sub(node::KEY0).and_then(|i| pc.keys.get(i as usize)).copied().unwrap_or(0.0).clamp(0.0, 1.2);
            p.floating((10.0 - 6.0 * d) * s, (18.0 - 11.0 * d) * s).bevel(12.0 * bv * s, 4.5 * bv * s).gloss(g, 0.28)
        }
        mat::BODY => p.raised(10.0 * s).bevel(22.0 * bv * s, 7.0 * bv * s).gloss(0.7, 0.32),
        mat::SCREEN => p.on(10.0 * s).gloss(1.0, 0.18),
        mat::TILE => p.raised(14.0 * s).bevel(8.0 * s, 2.5 * s).gloss(0.5, 0.4),
        _ => return None,
    })
}

impl Live {
    /// Lights for a lit canvas (appended, scaled by its presence) and its settings.
    pub(super) fn lights(&mut self, cv: &Cv, out: &mut Vec<Light>, pc: &mut PrimCx, anim: &mut bool) -> Settings {
        let s = cv.scale;
        let (t, now) = (cv.t, cv.now);
        match cv.sc {
            Scene::Lamp => {
                let p = cv.px(cv.s.lamp);
                let col = lin(LAMP_COLORS[(cv.k("color") as usize).min(LAMP_COLORS.len() - 1)]);
                out.push(
                    Light::point(p[0], p[1], cv.k("height") * s)
                        .color(col)
                        .intensity(cv.k("intensity"))
                        .radius(cv.k("radius") * s)
                        .range(1100.0 * s)
                        .bulb(0.75)
                        .specular(1.2)
                        .scaled(cv.a),
                );
                if cv.on("fill") {
                    let q = cv.px([-300.0, -200.0]);
                    out.push(Light::point(q[0], q[1], 900.0 * s).color(srgbf(0.55, 0.65, 1.0)).intensity(0.35).radius(220.0 * s).range(6000.0 * s).specular(0.4).scaled(cv.a));
                }
                Settings {
                    ambient: [0.62, 0.63, 0.7],
                    albedo_floor: 0.07,
                    gi: cv.on("bounce").then_some(Gi { strength: 1.0, air: 0.0, bounce: 0.6, absorption: 0.24, ..Default::default() }),
                    rim: 0.9,
                    contact_ao: 0.45,
                    ..Default::default()
                }
            }
            Scene::Flashlight => {
                let (p, k) = self.torch.update(cv.pointer, now);
                *anim |= self.torch.moving(now);
                let h = cv.k("height");
                let lp = [p[0] + 80.0, p[1] + 130.0];
                let (a, b) = (cv.px(p), cv.px(lp));
                let axis = [a[0] - b[0], a[1] - b[1], -h * s];
                out.push(
                    Light::point(b[0], b[1], h * s)
                        .color(srgbf(1.0, 0.95, 0.88))
                        .intensity(cv.k("intensity"))
                        .radius(cv.k("radius") * s)
                        .range(1800.0 * s)
                        .spot(axis, cv.k("beam"))
                        .specular(1.4)
                        .scaled(cv.a * k),
                );
                let am = cv.k("ambient");
                Settings {
                    ambient: [am, am * 1.07, am * 1.28],
                    albedo_floor: 0.04,
                    text: TextPolicy { floor: 0.32, ceiling: 1.3, lit: 1.0, specular: 0.1 },
                    rim: 1.0,
                    contact_ao: 0.3,
                    background_gloss: 0.5,
                    ..Default::default()
                }
            }
            Scene::Gi => {
                let b = if cv.reduced { 1.0 } else { 0.775 + 0.225 * (std::f32::consts::TAU * t / 2.2).sin() };
                *anim |= !cv.reduced;
                let e = cv.k("emission");
                let rec = self.rec.at(cv.s.recording, t);
                let up = self.upload.at(cv.s.uploading, t);
                *anim |= self.rec.moving(t) || self.upload.moving(t);
                pc.rec = 7.0 * b * rec * e;
                pc.status = 2.2 * (0.6 + 0.4 * b) * e;
                pc.progress = 1.9 * (0.85 + 0.15 * b) * up * e;
                let am = cv.k("ambient");
                Settings {
                    ambient: [am, am * 1.03, am * 1.17],
                    gi: cv.on("gi").then_some(Gi { strength: cv.k("strength"), air: cv.k("air"), bounce: cv.k("bounce"), absorption: 0.24, ..Default::default() }),
                    contact_ao: 0.4,
                    rim: 0.6,
                    ..Default::default()
                }
            }
            Scene::Keys => {
                let (p, k) = self.keylight.update(cv.pointer, now);
                *anim |= self.keylight.moving(now);
                pc.keys = cv.s.keys.iter().map(|a| a.sample(now)).collect();
                *anim |= cv.s.keys.iter().any(|a| !a.is_settled(now));
                pc.bevel = cv.k("bevel");
                pc.gloss = cv.k("gloss");
                let q = cv.px(p);
                out.push(
                    Light::point(q[0], q[1], cv.k("height") * s)
                        .color(srgbf(1.0, 0.93, 0.85))
                        .intensity(3.4)
                        .radius(cv.k("radius") * s)
                        .range(2200.0 * s)
                        .specular(2.4)
                        .scaled(cv.a * k),
                );
                if cv.on("fill") {
                    let q = cv.px([1100.0, 760.0]);
                    out.push(Light::point(q[0], q[1], 700.0 * s).color(srgbf(0.5, 0.62, 1.0)).intensity(0.4).radius(200.0 * s).range(5000.0 * s).specular(0.6).scaled(cv.a));
                }
                Settings { ambient: [0.3, 0.31, 0.34], rim: 1.1, contact_ao: 0.5, ..Default::default() }
            }
            Scene::GodRays => {
                let (p, k) = self.sun.update(cv.pointer, now);
                *anim |= self.sun.moving(now);
                let q = cv.px(p);
                out.push(
                    Light::point(q[0], q[1], cv.k("height") * s)
                        .color(srgbf(1.0, 0.8, 0.55))
                        .intensity(cv.k("intensity"))
                        .radius(12.0 * s)
                        .range(3000.0 * s)
                        .shafts(cv.k("shafts"))
                        .softness(cv.k("softness"))
                        .scaled(cv.a * k),
                );
                Settings { ambient: [0.5, 0.5, 0.58], shafts_over: 0.12, rim: 0.8, contact_ao: 0.35, ..Default::default() }
            }
            _ => Settings::default(),
        }
    }
}
