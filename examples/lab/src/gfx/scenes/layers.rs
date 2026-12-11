//! Per-scene rune-fx effect layers for the effects canvases, anchored to the nodes they decorate.

use rune_fx::{
    AuroraParams, DistortParams, ElectricParams, ElectricStyle, FireParams, Fx, FxLayer, GlowParams, GlowStyle,
    GrainParams, LensParams, PulseParams, PulseStyle, Shape, ShimmerParams, SparkleParams, rgb,
};
use rune_motion::{Animated, Spring, Vec2};

use crate::ShotKind;
use crate::knobs::Scene;
use crate::stage::{self, node};

use super::super::{Anchor, Cv, Lay, SRC_MASK};
use super::Live;

impl Live {
    /// Effect layers for an effects canvas, anchored to the nodes they decorate.
    pub(in super::super) fn layers(&mut self, cv: &Cv, out: &mut Vec<Lay>, anim: &mut bool) {
        let t = cv.t;
        let sc = cv.sc;
        let mut push = |layer: FxLayer, anchor: Anchor| out.push(Lay { layer: layer.at(t), scene: sc, anchor });
        match sc {
            Scene::Glow => {
                let (r, i, br, rim, hot) = (cv.k("radius") / 14.0, cv.k("intensity") * cv.a, cv.k("breathe"), cv.k("rim_width"), cv.k("hot"));
                let color = cv.swatch();
                push(
                    Fx::glow(GlowParams { radius: 16.0 * r, intensity: 0.85 * i, breathe: br.max(0.4), breathe_period: 2.6, hot: 0.4 * hot / 0.6, ..Default::default() })
                        .on(cv.capsule(stage::GLOW_BTN)),
                    Anchor::Under(node::GLOW_BUTTON),
                );
                let heat = self.neon.at(cv.s.neon_on, t);
                *anim |= self.neon.moving(t);
                push(
                    Fx::glow(GlowParams {
                        style: GlowStyle::Neon,
                        color: rgb(color),
                        core: rgb(0xeafcff),
                        radius: 10.0 * r,
                        intensity: i,
                        inner: 0.35,
                        heat,
                        hot: (0.9 * hot / 0.6).min(1.0),
                        rim_width: rim * 0.55 / 0.6,
                        breathe: br,
                        ..Default::default()
                    })
                    .on(cv.rounded(stage::NEON, 16.0))
                    .over(),
                    Anchor::Over(node::NEON),
                );
                push(
                    Fx::glow(GlowParams {
                        style: GlowStyle::Aura,
                        color: rgb(0xff5fa2),
                        core: rgb(0x8b5cf6),
                        third: rgb(0x38bdf8),
                        radius: 12.0 * r,
                        intensity: 0.9 * i,
                        inner: 0.55,
                        hot: 0.55,
                        aura_speed: 0.15,
                        rim_width: rim,
                        occlusion: 0.1,
                        ..Default::default()
                    })
                    .on(cv.capsule(stage::AURA))
                    .over(),
                    Anchor::Over(node::AURA),
                );
                push(
                    Fx::glow(GlowParams {
                        style: GlowStyle::Mask,
                        color: rgb(0xff8a2a),
                        core: rgb(0xfff1d6),
                        radius: 10.0 * r,
                        intensity: 1.1 * i,
                        hot: 0.0,
                        breathe: br.max(0.25),
                        breathe_period: 3.2,
                        ..Default::default()
                    })
                    .on(cv.rounded(stage::GLOW_TEXT, 0.0))
                    .source(SRC_MASK, cv.viewport),
                    Anchor::Under(node::GLOW_TEXT),
                );
                push(
                    Fx::glow(GlowParams { color: rgb(0xffa630), core: rgb(0xfff6e0), radius: 9.0 * r, intensity: 1.3 * i, hot: (hot / 0.6).min(1.0), breathe: br, ..Default::default() })
                        .on(cv.circle(stage::HOT_DOT)),
                    Anchor::Under(node::HOT_DOT),
                );
            }
            Scene::Pulses => {
                let (reach, width, period, count, i) = (cv.k("reach"), cv.k("width"), cv.k("period"), cv.k("count").round() as u32, cv.k("intensity") * cv.a);
                let color = rgb(cv.swatch());
                push(
                    Fx::pulse(PulseParams { color, core: rgb(0xffffff), reach: reach * 46.0 / 36.0, width: width * 1.3 / 1.6, period: period * 2.2 / 2.4, count, intensity: i, ..Default::default() })
                        .on(cv.circle(stage::RADAR)),
                    Anchor::Under(node::RADAR),
                );
                push(
                    Fx::pulse(PulseParams { style: PulseStyle::Breathe, color: rgb(0x34d399), core: rgb(0xd1fae5), reach: 12.0, period: 2.8, intensity: 0.8 * i, ..Default::default() })
                        .on(cv.circle(stage::AVATAR)),
                    Anchor::Under(node::AVATAR),
                );
                push(
                    Fx::pulse(PulseParams { style: PulseStyle::Heartbeat, color: rgb(0xff3b6b), core: rgb(0xffe4ec), reach: 26.0, width: 1.1, period: 1.1, intensity: i, ..Default::default() })
                        .on(cv.capsule(stage::LIVE)),
                    Anchor::Under(node::LIVE),
                );
                for (shot, k) in cv.s.shots.live(t, 3.0) {
                    let sh = &shot.data;
                    let mut push = |layer: FxLayer, anchor: Anchor| push(layer.opacity(k), anchor);
                    match sh.kind {
                        ShotKind::Ripple => push(
                            Fx::pulse(PulseParams {
                                style: PulseStyle::Ripple { at: cv.w(sh.at) },
                                color,
                                core: rgb(0xffffff),
                                reach: reach * 6.0,
                                width: 2.2 * width / 1.6,
                                t0: sh.t0,
                                duration: 0.9,
                                intensity: 0.7 * i,
                                ..Default::default()
                            })
                            .on(cv.everywhere())
                            .over(),
                            Anchor::Top,
                        ),
                        ShotKind::RippleCard => push(
                            Fx::pulse(PulseParams { style: PulseStyle::Ripple { at: cv.w(sh.at) }, color, core: rgb(0xffffff), reach: 0.0, width: 2.2, t0: sh.t0, duration: 0.9, intensity: 0.7 * i, ..Default::default() })
                                .on(cv.rounded(stage::INBOX, 16.0))
                                .over(),
                            Anchor::Over(node::INBOX),
                        ),
                        ShotKind::Ping => {
                            let from = [stage::SEND[0] + stage::SEND[2], stage::SEND[1]];
                            let to = [stage::INBOX.x + 6.0, stage::INBOX.y + stage::INBOX.h * 0.5];
                            let d = [to[0] - from[0], to[1] - from[1]];
                            let len = d[0].hypot(d[1]);
                            push(
                                Fx::pulse(PulseParams {
                                    style: PulseStyle::Ping { from: cv.w(from), dir: [d[0] / len, d[1] / len], travel: len },
                                    color,
                                    core: rgb(0xf0f7ff),
                                    t0: sh.t0,
                                    duration: stage::PING_DURATION,
                                    lag: 0.16,
                                    head_radius: 2.6,
                                    intensity: i,
                                    ..Default::default()
                                })
                                .on(cv.circle(stage::SEND)),
                                Anchor::Top,
                            );
                            push(
                                Fx::pulse(PulseParams {
                                    style: PulseStyle::Ripple { at: cv.w(to) },
                                    color,
                                    core: rgb(0xffffff),
                                    reach: 0.0,
                                    width: 2.2,
                                    t0: sh.t0 + stage::PING_DURATION,
                                    duration: 0.9,
                                    intensity: 0.7 * i,
                                    ..Default::default()
                                })
                                .on(cv.rounded(stage::INBOX, 16.0))
                                .over(),
                                Anchor::Over(node::INBOX),
                            );
                        }
                        _ => {}
                    }
                }
            }
            Scene::Electric => {
                let (amp, fq, sp, gl, fk) = (cv.k("amplitude"), cv.k("frequency"), cv.k("speed"), cv.k("glow"), cv.k("forks"));
                let color = rgb(cv.swatch());
                let (a, b) = (cv.w([stage::ARC_A[0] + 6.0, stage::ARC_A[1]]), cv.w([stage::ARC_B[0] - 6.0, stage::ARC_B[1]]));
                push(
                    Fx::electric(ElectricParams {
                        style: ElectricStyle::Arc { a, b },
                        color,
                        amplitude: amp * 9.0 / 5.0,
                        frequency: fq,
                        speed: sp,
                        glow: gl * 6.0 / 5.0,
                        forks: (fk * 0.6 / 0.55).min(1.0),
                        strands: 3,
                        intensity: cv.a,
                        ..Default::default()
                    })
                    .on(Shape::rounded(a[0], a[1] - 1.0, b[0] - a[0], 2.0, 0.0)),
                    Anchor::Under(node::TERMINALS),
                );
                for (shot, k) in cv.s.shots.live(t, ElectricParams::ZAP_LIFE).filter(|(sh, _)| sh.data.kind == ShotKind::Zap) {
                    let to = cv.w(shot.data.at);
                    // The nearer end by squared distance: same order as `hypot`, without the libm calls.
                    let d2 = |e: [f32; 2]| (to[0] - e[0]) * (to[0] - e[0]) + (to[1] - e[1]) * (to[1] - e[1]);
                    let from = if d2(a) < d2(b) { a } else { b };
                    push(
                        Fx::electric(ElectricParams {
                            style: ElectricStyle::Arc { a: from, b: to },
                            color,
                            amplitude: amp * 9.0 / 5.0,
                            frequency: fq,
                            glow: gl * 6.0 / 5.0,
                            forks: (fk * 0.6 / 0.55).min(1.0),
                            intensity: cv.a,
                            zap: Some(shot.t0),
                            ..Default::default()
                        })
                        .on(Shape::rounded(from[0].min(to[0]), from[1].min(to[1]), (to[0] - from[0]).abs().max(1.0), (to[1] - from[1]).abs().max(1.0), 0.0))
                        .seed(shot.seed)
                        .opacity(k),
                        Anchor::Top,
                    );
                }
                push(
                    Fx::electric(ElectricParams { color, amplitude: amp * 0.8, frequency: fq, speed: sp, glow: gl, forks: fk, gap: 3.0, fork_len: 22.0, intensity: cv.a, ..Default::default() })
                        .on(cv.rounded(stage::OVERLOAD, 18.0))
                        .seed(7),
                    Anchor::Over(node::OVERLOAD),
                );
                let hovered = cv.pointer.is_some_and(|p| {
                    let r = stage::CHARGED;
                    p[0] >= r.x && p[0] <= r.x + r.w && p[1] >= r.y && p[1] <= r.y + r.h
                });
                let heat = self.charged.at(hovered, t);
                *anim |= self.charged.moving(t);
                if heat > 0.002 {
                    let base = ElectricParams::charged();
                    push(
                        Fx::electric(ElectricParams { color, intensity: base.intensity * heat * cv.a, glow: base.glow * (0.6 + 0.4 * heat), ..base })
                            .on(cv.capsule(stage::CHARGED))
                            .seed(3),
                        Anchor::Over(node::CHARGED),
                    );
                }
            }
            Scene::Fire => {
                let i = cv.k("intensity") * cv.a;
                push(
                    Fx::fire(FireParams {
                        height: cv.k("height"),
                        scale: cv.k("scale"),
                        speed: cv.k("speed"),
                        embers: cv.k("embers").round() as u32,
                        intensity: i,
                        swirl: cv.k("swirl"),
                        ..Default::default()
                    })
                    .on(cv.rounded(stage::FLAMES, 18.0))
                    .seed(5),
                    Anchor::Under(node::FLAMES),
                );
                let pl = FireParams::plasma();
                push(Fx::fire(FireParams { intensity: pl.intensity * i, speed: pl.speed * cv.k("speed") / 1.5, ..pl }).on(cv.capsule(stage::PLASMA)).seed(11), Anchor::Under(node::PLASMA));
                let ht = FireParams::heat();
                push(Fx::fire(FireParams { intensity: ht.intensity * i, ..ht }).on(cv.capsule(stage::DEPLOY)).seed(2), Anchor::Under(node::DEPLOY));
                push(
                    Fx::distort(DistortParams::HeatHaze { height: 26.0, scale: 9.0, speed: 2.0, amount: 1.1 * cv.a, whole_shape: false }).on(cv.capsule(stage::DEPLOY)),
                    Anchor::Over(node::DEPLOY),
                );
            }
            Scene::Lens => {
                let now = cv.now;
                let target = Vec2 { x: cv.s.lens[0] + 128.0, y: cv.s.lens[1] + 8.0 };
                let d = self.droplet.get_or_insert_with(|| Animated::new(target));
                d.animate_to(target, Spring::new(0.5, 0.0), now);
                *anim |= !d.is_settled(now);
                let dp = d.sample(now);
                for (shot, k) in cv.s.shots.live(t, 3.0).filter(|(sh, _)| sh.data.kind == ShotKind::Shockwave) {
                    let sh = &shot.data;
                    push(
                        Fx::distort(DistortParams::shockwave(cv.w(sh.at), sh.t0)).on(cv.everywhere()).opacity(k),
                        Anchor::Top,
                    );
                }
                if cv.on("crt") {
                    push(Fx::distort(DistortParams::crt()).on(cv.rounded(stage::CRT, 14.0)), Anchor::Over(node::CRT));
                }
                push(
                    Fx::distort(DistortParams::ChromaSplit { offset: [1.6, 0.0], glitch: 0.3, feather: 2.0 }).on(cv.rounded(stage::CHROMA, 6.0)),
                    Anchor::Over(node::CHROMA),
                );
                let q = cv.w([dp.x, dp.y]);
                let veil = cv.k("veil");
                push(
                    Fx::lens(LensParams {
                        depth: cv.k("depth"),
                        bevel: cv.k("bevel"),
                        dispersion: cv.k("dispersion"),
                        magnification: cv.k("magnification"),
                        frost: cv.k("frost"),
                        frost_sigma: cv.k("frost_sigma"),
                        tint: if veil > 0.0 { rgb(0x18181b) } else { rgb(0xffffff) },
                        veil,
                        presence: cv.a,
                        second: Some(Shape::circle(q[0], q[1], 26.0)),
                        union_k: 26.0,
                        ..Default::default()
                    })
                    .on(cv.capsule(stage::lens_rect(cv.s.lens))),
                    Anchor::Top,
                );
            }
            Scene::Extras => {
                if cv.on("shimmer") {
                    push(
                        Fx::shimmer(ShimmerParams { intensity: 0.11 * cv.a, band: 42.0, use_mask: true, ..Default::default() })
                            .on(cv.rounded(stage::SKELETON, 16.0))
                            .source(SRC_MASK, cv.viewport),
                        Anchor::Over(node::SKELETON),
                    );
                    push(
                        Fx::shimmer(ShimmerParams { intensity: 0.85 * cv.a, band: 18.0, period: 1.6, angle: 0.25, use_mask: true, ..Default::default() })
                            .on(cv.rounded(stage::THINKING, 0.0))
                            .source(SRC_MASK, cv.viewport),
                        Anchor::Over(node::THINKING),
                    );
                }
                if cv.on("aurora") {
                    push(
                        Fx::aurora(AuroraParams { intensity: 0.75 * cv.a, scale: 110.0, feather: 18.0, speed: cv.k("speed"), ..Default::default() })
                            .on(cv.rounded(stage::AURORA, 18.0))
                            .over(),
                        Anchor::Over(node::AURORA),
                    );
                }
                if cv.on("grain") {
                    push(Fx::grain(GrainParams { amount: 0.016 * cv.a, ..Default::default() }).on(cv.rounded(stage::AURORA, 18.0)), Anchor::Over(node::AURORA));
                }
                if cv.on("sparkles") {
                    push(
                        Fx::sparkles(SparkleParams { margin: 20.0, size: 8.0, count: 6, intensity: cv.a, ..Default::default() }).on(cv.capsule(stage::PRO)).seed(4),
                        Anchor::Over(node::PRO),
                    );
                }
                let burst = SparkleParams { margin: 34.0, size: 9.0, count: 8, intensity: cv.a, ..Default::default() };
                for (shot, k) in cv.s.shots.live(t, burst.burst_life()).filter(|(sh, _)| sh.data.kind == ShotKind::Sparkles) {
                    push(
                        Fx::sparkles(SparkleParams { burst: Some(shot.t0), ..burst }).on(cv.capsule(stage::PRO)).seed(shot.seed).opacity(k),
                        Anchor::Over(node::PRO),
                    );
                }
            }
            _ => {}
        }
    }
}
