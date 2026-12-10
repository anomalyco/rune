//! The stage: one canvas of Rune elements per scene, laid out in canvas points, plus the
//! stage's pointer handling. Marks tell the compositor what each element is: which canvas it
//! belongs to, its lighting material, and the effect node it anchors.

use rune::color::{Color, oklch, oklcha};
use rune::{Drag, El, Phase, Tx, TextStyle, el, text};
use rune_fx::Rect;
use rune_motion::{Spring, Vec2};

use crate::knobs::Scene;
use crate::{Grab, Lab, Shot, ShotKind};

mod scenes;
pub use scenes::GODRAY_REST;

pub const CW: f32 = 780.0;
pub const CH: f32 = 600.0;

// ---------------------------------------------------------------- marks

/// The stage's own background (not in any canvas).
pub const STAGE_MARK: u32 = 0xFE << 24;

pub fn mk(scene: Scene, material: u8, node: u8) -> u32 {
    ((scene.idx() as u32 + 1) << 24) | ((node as u32) << 8) | material as u32
}

pub fn mark_scene(m: u32) -> Option<Scene> {
    let i = (m >> 24) as usize;
    (1..=crate::knobs::ALL.len()).contains(&i).then(|| crate::knobs::ALL[i - 1])
}

pub fn mark_material(m: u32) -> u8 {
    (m & 0xFF) as u8
}

pub fn mark_node(m: u32) -> u8 {
    ((m >> 8) & 0xFF) as u8
}

/// Lighting materials (how a marked rect stands on the UI plane).
pub mod mat {
    pub const CARD: u8 = 1;
    pub const CHIP: u8 = 2;
    pub const BUTTON: u8 = 3;
    pub const KNOB: u8 = 4;
    pub const KEY: u8 = 5;
    pub const BODY: u8 = 6;
    pub const SCREEN: u8 = 7;
    pub const EMIT: u8 = 8;
    pub const TILE: u8 = 9;
    pub const SWITCH: u8 = 10;
    pub const ON_CARD: u8 = 11;
    pub const BAR: u8 = 12;
    pub const PILL: u8 = 13;
    pub const DIAL: u8 = 14;
    pub const COMPOSER: u8 = 15;
    pub const FLAT: u8 = 16;
}

/// Effect anchors.
pub mod node {
    pub const LAMP: u8 = 1;
    pub const GLOW_BUTTON: u8 = 2;
    pub const NEON: u8 = 3;
    pub const AURA: u8 = 4;
    pub const GLOW_TEXT: u8 = 5;
    pub const HOT_DOT: u8 = 6;
    pub const RADAR: u8 = 7;
    pub const AVATAR: u8 = 8;
    pub const LIVE: u8 = 9;
    pub const SEND: u8 = 10;
    pub const INBOX: u8 = 11;
    pub const TERMINALS: u8 = 12;
    pub const OVERLOAD: u8 = 14;
    pub const CHARGED: u8 = 15;
    pub const FLAMES: u8 = 16;
    pub const PLASMA: u8 = 17;
    pub const DEPLOY: u8 = 18;
    pub const CARD: u8 = 19;
    pub const CRT: u8 = 20;
    pub const CHROMA: u8 = 21;
    pub const SKELETON: u8 = 22;
    pub const THINKING: u8 = 23;
    pub const AURORA: u8 = 24;
    pub const PRO: u8 = 25;
    pub const REC: u8 = 26;
    pub const PROGRESS: u8 = 27;
    pub const STATUS: u8 = 28;
    pub const PAGE: u8 = 29;
    /// Keys are `KEY0 + index`.
    pub const KEY0: u8 = 100;
}

// ---------------------------------------------------------------- layout (canvas points)

pub const LAMP_REST: [f32; 2] = [690.0, 196.0];

pub const GLOW_BTN: Rect = Rect::new(70.0, 110.0, 180.0, 52.0);
pub const NEON: Rect = Rect::new(320.0, 84.0, 190.0, 116.0);
pub const HOT_DOT: [f32; 3] = [592.0, 132.0, 8.0];
pub const AURA: Rect = Rect::new(70.0, 300.0, 360.0, 56.0);
pub const GLOW_TEXT: Rect = Rect::new(496.0, 270.0, 220.0, 100.0);

pub const RADAR: [f32; 3] = [110.0, 140.0, 20.0];
pub const AVATAR: [f32; 3] = [290.0, 140.0, 26.0];
pub const LIVE: Rect = Rect::new(430.0, 124.0, 88.0, 32.0);
pub const SEND: [f32; 3] = [100.0, 390.0, 20.0];
pub const INBOX: Rect = Rect::new(530.0, 332.0, 190.0, 116.0);
pub const PING_DURATION: f32 = 0.62;

pub const ARC_A: [f32; 2] = [70.0, 120.0];
pub const ARC_B: [f32; 2] = [710.0, 120.0];
pub const OVERLOAD: Rect = Rect::new(70.0, 230.0, 290.0, 160.0);
pub const CHARGED: Rect = Rect::new(450.0, 280.0, 240.0, 60.0);

pub const FLAMES: Rect = Rect::new(80.0, 320.0, 270.0, 150.0);
pub const PLASMA: Rect = Rect::new(430.0, 150.0, 270.0, 66.0);
pub const DEPLOY: Rect = Rect::new(475.0, 360.0, 180.0, 52.0);

pub const CARD_SIZE: [f32; 2] = [156.0, 92.0];
pub const CARD_REST: [f32; 2] = [312.0, 254.0];

pub const LENS_SIZE: [f32; 2] = [220.0, 72.0];
pub const LENS_REST: [f32; 2] = [230.0, 204.0];
pub const CRT: Rect = Rect::new(40.0, 330.0, 300.0, 140.0);
pub const CHROMA: Rect = Rect::new(372.0, 356.0, 360.0, 76.0);

pub const SKELETON: Rect = Rect::new(40.0, 70.0, 330.0, 216.0);
pub const THINKING: Rect = Rect::new(34.0, 330.0, 150.0, 44.0);
pub const AURORA: Rect = Rect::new(420.0, 70.0, 310.0, 186.0);
pub const PRO: Rect = Rect::new(524.0, 336.0, 104.0, 40.0);

pub const REC: [f32; 3] = [390.0, 318.0, 30.0];
pub const PROGRESS: Rect = Rect::new(20.0, 430.0, 740.0, 10.0);

pub const KEY_COLS: usize = 10;
pub const KEY_COUNT: usize = 20;

pub fn key_rect(i: usize) -> Rect {
    let (r, c) = (i / KEY_COLS, i % KEY_COLS);
    Rect::new(40.0 + c as f32 * 71.0, 300.0 + r as f32 * 106.0, 62.0, 88.0)
}

fn accent_key(i: usize) -> bool {
    matches!(i, 2 | 7 | 18)
}

pub fn lens_rect(c: [f32; 2]) -> Rect {
    Rect::new(c[0] - LENS_SIZE[0] * 0.5, c[1] - LENS_SIZE[1] * 0.5, LENS_SIZE[0], LENS_SIZE[1])
}

fn inside(r: Rect, p: [f32; 2], pad: f32) -> bool {
    p[0] >= r.x - pad && p[0] <= r.x + r.w + pad && p[1] >= r.y - pad && p[1] <= r.y + r.h + pad
}

fn near(c: [f32; 2], p: [f32; 2], r: f32) -> bool {
    // Squared distances: no `hypot` (a libm call) for a radius test.
    let (dx, dy) = (c[0] - p[0], c[1] - p[1]);
    r >= 0.0 && dx * dx + dy * dy <= r * r
}

/// Background colour behind each scene's canvas.
pub fn backdrop(scene: Scene) -> Color {
    match scene {
        Scene::Lamp => oklch(0.17, 0.006, 265.0),
        Scene::Flashlight => oklch(0.16, 0.005, 265.0),
        Scene::Gi => oklch(0.15, 0.006, 265.0),
        Scene::Keys => oklch(0.18, 0.004, 265.0),
        Scene::GodRays => oklch(0.11, 0.014, 265.0),
        _ => oklch(0.145, 0.006, 265.0),
    }
}

// ---------------------------------------------------------------- input

/// Every stage gesture: lamp, keys, emitters, ripples, the card, the lens.
pub fn on_stage(s: &mut Lab, d: &mut Drag, tx: &mut Tx) {
    let p = [d.x - (d.w - CW) * 0.5, d.y - (d.h - CH) * 0.5];
    let now = s.now;
    let t = now as f32;
    match d.phase {
        Phase::Down => {
            s.grab = None;
            match s.scene {
                Scene::Lamp if near(s.lamp, p, 30.0) => s.grab = Some(Grab::Lamp([p[0] - s.lamp[0], p[1] - s.lamp[1]])),
                Scene::Keys => {
                    if let Some(i) = (0..KEY_COUNT).find(|&i| inside(key_rect(i), p, 0.0)) {
                        s.keys[i].animate_to(1.0, Spring::new(0.1, 0.0), now);
                        s.grab = Some(Grab::Key(i));
                    }
                }
                Scene::Gi => {
                    if near([REC[0], REC[1]], p, REC[2] + 20.0) {
                        s.recording = !s.recording;
                    } else if inside(PROGRESS, p, 10.0) {
                        s.uploading = !s.uploading;
                    }
                }
                Scene::Glow if inside(NEON, p, 0.0) => s.neon_on = !s.neon_on,
                Scene::Pulses => {
                    let shot = if near([SEND[0], SEND[1]], p, SEND[2] + 4.0) {
                        Shot { kind: ShotKind::Ping, at: [SEND[0], SEND[1]], t0: t }
                    } else if inside(INBOX, p, 0.0) {
                        Shot { kind: ShotKind::RippleCard, at: p, t0: t }
                    } else {
                        Shot { kind: ShotKind::Ripple, at: p, t0: t }
                    };
                    s.shots.prune(t, 3.0);
                    s.shots.trigger(t, shot);
                }
                Scene::Motion => {
                    let c = s.card.sample(now);
                    if inside(Rect::new(c.x, c.y, CARD_SIZE[0], CARD_SIZE[1]), p, 6.0) {
                        s.grab = Some(Grab::Card([p[0] - c.x, p[1] - c.y]));
                        // Catching it mid-glide holds it where it is.
                        s.card.set(c);
                        s.card_vt.reset();
                        s.card_vt.add(now, c);
                        tx.instant();
                    }
                }
                Scene::Electric if !inside(CHARGED, p, 0.0) => {
                    s.shots.prune(t, 3.0);
                    s.shots.trigger(t, Shot { kind: ShotKind::Zap, at: p, t0: t });
                }
                Scene::Extras if inside(PRO, p, 8.0) => {
                    s.shots.prune(t, 3.0);
                    s.shots.trigger(t, Shot { kind: ShotKind::Sparkles, at: p, t0: t });
                }
                Scene::Lens => {
                    if inside(lens_rect(s.lens), p, 4.0) {
                        s.grab = Some(Grab::Lens([p[0] - s.lens[0], p[1] - s.lens[1]]));
                    } else {
                        s.shots.prune(t, 3.0);
                        s.shots.trigger(t, Shot { kind: ShotKind::Shockwave, at: p, t0: t });
                    }
                }
                _ => {}
            }
        }
        Phase::Move => match s.grab {
            Some(Grab::Lamp(o)) => {
                s.lamp = [(p[0] - o[0]).clamp(0.0, CW), (p[1] - o[1]).clamp(0.0, CH)];
                tx.instant();
            }
            Some(Grab::Card(o)) => {
                let c = Vec2 { x: p[0] - o[0], y: p[1] - o[1] };
                s.card.set(c);
                s.card_vt.add(now, c);
                tx.instant();
            }
            Some(Grab::Lens(o)) => {
                s.lens = [(p[0] - o[0]).clamp(0.0, CW), (p[1] - o[1]).clamp(0.0, CH)];
                tx.instant();
            }
            _ => {}
        },
        Phase::Up => {
            if d.cancelled() {
                let start = [d.start_x - (d.w - CW) * 0.5, d.start_y - (d.h - CH) * 0.5];
                match s.grab {
                    Some(Grab::Lamp(o)) => s.lamp = [start[0] - o[0], start[1] - o[1]],
                    Some(Grab::Lens(o)) => s.lens = [start[0] - o[0], start[1] - o[1]],
                    Some(Grab::Card(o)) => { s.card.set(Vec2::new(start[0] - o[0], start[1] - o[1])); s.card_vt.reset(); }
                    Some(Grab::Key(i)) => s.keys[i].animate_to(0.0, Spring::new(0.25, 0.0), now),
                    _ => {}
                }
                s.grab = None;
                return;
            }
            match s.grab {
                Some(Grab::Key(i)) => s.keys[i].animate_to(0.0, Spring::new(0.25, 0.0), now),
                Some(Grab::Card(_)) => {
                    // Fling: project where the throw would coast to, keep it on the canvas, and
                    // glide there on a zero-bounce spring that starts at the release velocity.
                    let v = s.card_vt.velocity();
                    let c = s.card.sample(now);
                    let rate = rune_motion::deceleration::NORMAL;
                    let tx_ = rune_motion::project(c.x, v.x, rate).clamp(0.0, CW - CARD_SIZE[0]);
                    let ty_ = rune_motion::project(c.y, v.y, rate).clamp(0.0, CH - CARD_SIZE[1]);
                    let glide = s.k(Scene::Motion, "glide");
                    s.card.release(v, Vec2 { x: tx_, y: ty_ }, Spring::new(glide, 0.0), now);
                    tx.instant();
                }
                _ => {}
            }
            s.grab = None;
        }
    }
}

// ---------------------------------------------------------------- view helpers

struct P {
    sc: Scene,
    txt: Color,
    txt2: Color,
    txt3: Color,
    hair: Color,
    card: Color,
}

fn bx(x: f32, y: f32, w: f32, h: f32) -> El {
    el().absolute(x, y).size(w, h)
}

fn label(x: f32, y: f32, s: &str, size: f32, weight: f32, c: Color) -> El {
    text(s).absolute(x, y).font(TextStyle::new(size, weight)).color(c)
}

fn mono(x: f32, y: f32, s: &str, size: f32, c: Color) -> El {
    text(s).absolute(x, y).font(TextStyle::new(size, 500.0).mono()).color(c)
}

fn r(rc: Rect) -> El {
    bx(rc.x, rc.y, rc.w, rc.h)
}

fn circle(c: [f32; 3]) -> El {
    bx(c[0] - c[2], c[1] - c[2], c[2] * 2.0, c[2] * 2.0).radius(c[2])
}

fn hx(h: u32) -> Color {
    rgb(h).unwrap_or(Color::BLACK)
}

/// `0xrrggbb` (sRGB) to linear [`Color`], as `rune::color::hex("#rrggbb")` reads it, without
/// formatting a string to parse back; None past 24 bits, where that string would not parse.
pub(crate) fn rgb(h: u32) -> Option<Color> {
    if h > 0xff_ffff {
        return None;
    }
    let c = |shift: u32| rune::color::srgb_decode(((h >> shift) & 0xff) as f32 / 255.0);
    Some(Color { r: c(16), g: c(8), b: c(0), a: 1.0 })
}

/// Placeholder text lines (skeleton bars).
fn lines(p: &P, x: f32, y: f32, w: f32, n: usize) -> Vec<El> {
    (0..n)
        .map(|i| {
            let ww = w * [1.0, 0.82, 0.6, 0.9][i % 4];
            bx(x, y + i as f32 * 14.0, ww, 6.0).radius(3.0).fill(oklch(0.3, 0.008, 265.0)).mark(mk(p.sc, 0, 0))
        })
        .collect()
}

fn fx_card(p: &P, rc: Rect, radius: f32, node: u8) -> El {
    r(rc).radius(radius)
        .fill(p.card)
        .border(0.5, p.hair)
        .shadow(8.0, 28.0, oklcha(0.0, 0.0, 0.0, 0.5))
        .mark(mk(p.sc, 0, node))
}

fn caption(p: &P, x: f32, y: f32, s: &str) -> El {
    label(x, y, s, 11.0, 500.0, p.txt3)
}

// ---------------------------------------------------------------- canvases

pub fn canvas(s: &Lab, scene: Scene) -> El {
    let p = P {
        sc: scene,
        txt: oklch(0.94, 0.003, 265.0),
        txt2: oklch(0.68, 0.01, 265.0),
        txt3: oklch(0.52, 0.01, 265.0),
        hair: oklcha(1.0, 0.0, 0.0, 0.07),
        card: oklch(0.225, 0.007, 265.0),
    };
    let kids = match scene {
        Scene::Lamp => scenes::lamp(s, &p),
        Scene::Flashlight => scenes::flashlight(&p),
        Scene::Gi => scenes::gi(s, &p),
        Scene::Keys => scenes::keys(&p),
        Scene::GodRays => scenes::godrays(&p),
        Scene::Glow => scenes::glow(s, &p),
        Scene::Pulses => scenes::pulses(&p),
        Scene::Electric => scenes::electric(&p),
        Scene::Fire => scenes::fire(&p),
        Scene::Motion => scenes::motion(s, &p),
        Scene::Lens => scenes::lens(&p),
        Scene::Extras => scenes::extras(&p),
    };
    el().key(format!("canvas-{}", scene.id())).size(CW, CH).mark(mk(scene, 0, 0)).children(kids)
}
