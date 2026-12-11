//! The settings window, in OpenCode's settings design language: a sidebar of pages, then
//! titled sections of rows with a control on the right. Nothing here knows about effects
//! except the marks that tell the compositor which element is which.

mod pages;

use rune::tok::motion;
use rune::{Align, Color, Cx, Drag, El, Phase, Shape, TextStyle, Tx, canvas, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant, Kit, Switch, TextInput, Toast, ToastRegion};
use rune_theme_opencode::icons as oc;

use crate::{Cursed, PAGES, Page, icons};

pub const SIDEBAR_W: f32 = 232.0;
const NAV_PITCH: f32 = 30.0;
const NAV_H: f32 = 28.0;

// ---------------------------------------------------------------- marks

/// A mark: lighting material and effect node. Bit 31 keeps every explicit mark non-zero (0 inherits).
pub fn mk(material: u8, node: u16) -> u32 {
    (1 << 31) | ((material as u32) << 16) | node as u32
}

pub fn mark_node(m: u32) -> u16 {
    (m & 0xFFFF) as u16
}

pub fn mark_material(m: u32) -> u8 {
    ((m >> 16) & 0xFF) as u8
}

/// How a rect stands on the UI plane when the lights are on.
pub mod mat {
    /// Flat: no occluder.
    pub const NONE: u8 = 0;
    pub const CARD: u8 = 1;
    pub const CONTROL: u8 = 2;
    pub const SEL: u8 = 3;
}

/// Effect anchors.
pub mod node {
    pub const NAV: u16 = 1;
    pub const SEARCH: u16 = 2;
    pub const ALLOWED: u16 = 10;
    pub const IP: u16 = 11;
    pub const PERIMETER: u16 = 20;
    pub const RELOAD: u16 = 30;
    pub const CACHE: u16 = 31;
    pub const TOAST: u16 = 0xFFFE;
    pub const CURSOR: u16 = 0xFFFF;
}

// ---------------------------------------------------------------- type

const TITLE: TextStyle = TextStyle::new(15.0, 640.0).lh(22.0);
const SECTION: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);

/// A press that counts as a tap (haptic feedback follows taps).
fn tap(f: impl Fn(&mut Cursed) + 'static) -> impl Fn(&mut Cursed) + 'static {
    move |s: &mut Cursed| {
        f(s);
        s.taps += 1;
    }
}

pub fn dark_theme(s: &Cursed, system_dark: bool) -> bool {
    match s.p.appearance {
        0 => false,
        _ => system_dark,
    }
}

pub fn view(s: &Cursed, cx: &mut Cx<Cursed>) -> El {
    cx.reduced_motion(s.p.reduce_motion);
    let k = rune_theme_opencode::kit(dark_theme(s, cx.system_dark()));
    let hair = 1.0 / cx.env().scale;
    let c = &k.c;
    let mut overlays = Vec::new();
    if s.toast_until.is_some() {
        let toast = Toast::new("restored", "Defaults restored")
            .description("The fire department has been notified.")
            .icon(k, &oc::CIRCLE_CHECK)
            .build(k);
        overlays.push(ToastRegion::new().toast(toast).build(k).mark(mk(mat::NONE, node::TOAST)));
    }
    if s.show_cursor
        && let Some(p) = s.cursor
    {
        overlays.push(pointer(p));
    }
    let base = row()
        .key("window")
        .fill(c.bg_base)
        .child(sidebar(s, k))
        .child(el().key("sidebar-edge").w(hair).h_full().fill(c.border_base))
        .child(pages::content(s, k, hair));
    rune_kit::root(base, overlays)
}

// ---------------------------------------------------------------- sidebar

fn sidebar(s: &Cursed, k: &Kit) -> El {
    let c = &k.c;
    let w = SIDEBAR_W - 24.0;
    let idx = PAGES.iter().position(|p| *p == s.page).unwrap_or(0);
    let mut nav = el()
        .key("nav")
        .w(w)
        .h(PAGES.len() as f32 * NAV_PITCH)
        .mark(mk(mat::NONE, node::NAV))
        .child(
            el().key("nav-sel")
                .absolute(0.0, idx as f32 * NAV_PITCH)
                .size(w, NAV_H)
                .radius(6.0)
                .fill(c.layer_03)
                .lead(motion::LEAD, motion::DEFAULT)
                .mark(mk(mat::SEL, node::NAV)),
        );
    for (i, p) in PAGES.into_iter().enumerate() {
        let selected = i == idx;
        let glyph = match p {
            Page::General => &oc::SETTINGS_GEAR,
            Page::Appearance => &icons::SUN,
            Page::Network => &oc::GLOBE,
            Page::Security => &icons::SHIELD,
            Page::Accessibility => &icons::PERSON,
            Page::Developer => &oc::CONSOLE,
        };
        nav = nav.child(
            row()
                .key(format!("nav-{}", p.id()))
                .role("tab")
                .label(p.title())
                .absolute(0.0, i as f32 * NAV_PITCH)
                .size(w, NAV_H)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(if selected { Color::TRANSPARENT } else { c.hover })
                .on_press(tap(move |s: &mut Cursed| s.page = p))
                .child(icon(glyph, 16.0).key("icon").color(if selected { c.icon_base } else { c.icon_muted }))
                .child(text(p.title()).key("label").font(k.ty.ui).color(if selected { c.text_base } else { c.text_muted })),
        );
    }
    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .h_full()
        .fill(c.page)
        .px(12.0)
        .pt(20.0)
        .pb(16.0)
        .gap(16.0)
        .child(
            TextInput::new(&s.search)
                .placeholder("Search")
                .leading_icon(&oc::MAGNIFYING_GLASS)
                .width(Some(w))
                .on_edit(|s: &mut Cursed| &mut s.search)
                .build(k)
                .key("search")
                .mark(mk(mat::CONTROL, node::SEARCH)),
        )
        .child(nav)
        .child(spacer())
        .child(
            Button::new("Restore Defaults")
                .variant(ButtonVariant::Neutral)
                .on_press(tap(|s: &mut Cursed| s.restore()))
                .build(k)
                .key("restore")
                .mark(mk(mat::CONTROL, 0)),
        )
}

fn header(k: &Kit, title: &str, desc: &str) -> El {
    col()
        .key("header")
        .gap(2.0)
        .child(text(title).key("title").font(TITLE).color(k.c.text_base))
        .child(text(desc).key("desc").font(k.ty.ui).color(k.c.text_muted))
}

/// A titled list of rows with hairlines between them. `node` anchors effects to the card.
fn section(k: &Kit, hair: f32, key: &str, title: &str, trailing: Option<El>, node: u16, rows: Vec<El>) -> El {
    let c = &k.c;
    let mut inner = col().key("rows").w_full().mark(mk(mat::NONE, node));
    let n = rows.len();
    for (i, r) in rows.into_iter().enumerate() {
        inner = inner.child(r);
        if i + 1 < n {
            inner = inner.child(el().key(format!("sep{i}")).h(hair).w_full().fill(c.border_base));
        }
    }
    let mut head = row().key("head").w_full().h(24.0).center_y().justify_between().child(text(title).key("title").font(SECTION).color(c.text_base));
    if let Some(t) = trailing {
        head = head.child(t);
    }
    col().key(key).w_full().gap(10.0).child(head).child(
        col()
            .key(format!("{key}-card"))
            .w_full()
            .radius(8.0)
            .fill(c.layer_01)
            .border(0.5, c.border_muted)
            .px(16.0)
            .mark(mk(mat::CARD, node))
            .child(inner),
    )
}

fn setting(k: &Kit, key: &str, title: &str, desc: &str, control: El) -> El {
    row()
        .key(key)
        .w_full()
        .py(12.0)
        .gap(16.0)
        .center_y()
        .child(
            col()
                .key("copy")
                .grow(1.0)
                .shrink()
                .gap(1.0)
                .child(text(title).key("title").font(k.ty.ui_medium).color(k.c.text_base))
                .child(text(desc).key("desc").font(k.ty.ui).color(k.c.text_muted)),
        )
        .child(control)
}

fn switch(k: &Kit, key: &str, on: bool, label: &str, flip: impl Fn(&mut Cursed) + 'static) -> El {
    Switch::new(on).label(label).hide_label().on_toggle(tap(flip)).build(k).key(key).mark(mk(mat::CONTROL, 0))
}

fn toggle_row(k: &Kit, key: &str, title: &str, desc: &str, on: bool, flip: impl Fn(&mut Cursed) + 'static) -> El {
    setting(k, key, title, desc, switch(k, &format!("{key}-switch"), on, title, flip))
}

/// A plain row: a name with a trailing value.
fn item(k: &Kit, key: &str, lead: El, name: &str, trailing: El) -> El {
    row()
        .key(key)
        .w_full()
        .h(44.0)
        .gap(10.0)
        .center_y()
        .child(lead)
        .child(text(name).key("name").font(k.ty.ui_medium).color(k.c.text_base).grow(1.0))
        .child(trailing)
}

fn app_tile(key: &str, letter: &str, color: Color) -> El {
    row()
        .key(key)
        .size(22.0, 22.0)
        .radius(5.5)
        .fill(color)
        .center()
        .child(text(letter).key("letter").font(TextStyle::new(11.0, 640.0)).color(Color::WHITE))
}

fn muted(k: &Kit, key: &str, s: &str) -> El {
    text(s).key(key).font(k.ty.ui).color(k.c.text_muted)
}

/// `0xrrggbb` (sRGB) to linear, as `rune::color::hex("#rrggbb")` reads it, without formatting a
/// string to parse back; black past 24 bits, where that string would not parse.
fn hx(h: u32) -> Color {
    if h > 0xff_ffff {
        return Color::BLACK;
    }
    let c = |shift: u32| rune::color::srgb_decode(((h >> shift) & 0xff) as f32 / 255.0);
    Color { r: c(16), g: c(8), b: c(0), a: 1.0 }
}

// ---------------------------------------------------------------- controls

fn slider(k: &Kit, v: f32) -> El {
    let c = &k.c;
    let (w, h, kd, bar) = (168.0, 20.0, 16.0, 4.0);
    let travel = w - kd;
    let to_value = move |x: f32| ((x - kd / 2.0) / travel).clamp(0.0, 1.0);
    row()
        .key("brightness-control")
        .gap(10.0)
        .center_y()
        .child(icon(&icons::SUN, 14.0).key("dim").color(c.icon_faint))
        .child(
            el().key("brightness-slider")
                .role("slider")
                .label("Brightness")
                .size(w, h)
                .motion(motion::SNAPPY)
                .on_drag(move |s: &mut Cursed, d: &mut Drag, tx: &mut Tx| {
                    let knob = kd / 2.0 + s.p.brightness * travel;
                    match d.phase {
                        Phase::Down => {
                            d.data = s.p.brightness;
                            if (d.x - knob).abs() > kd / 2.0 + 3.0 {
                                s.p.brightness = to_value(d.x);
                            }
                        }
                        Phase::Move => {
                            let knob = kd / 2.0 + d.data * travel;
                            let grab = if (d.start_x - knob).abs() <= kd / 2.0 + 3.0 { d.start_x - knob } else { 0.0 };
                            s.p.brightness = to_value(d.x - grab);
                            tx.instant();
                        }
                        Phase::Up => { if d.cancelled() { s.p.brightness = d.data; } }
                    }
                })
                .child(el().key("track").size(w, bar).absolute(0.0, (h - bar) / 2.0).radius(bar / 2.0).fill(c.layer_04))
                .child(el().key("fill").size(kd / 2.0 + v * travel, bar).absolute(0.0, (h - bar) / 2.0).radius(bar / 2.0).fill(c.icon_base))
                .child(
                    el().key("knob")
                        .size(kd, kd)
                        .absolute(v * travel, (h - kd) / 2.0)
                        .radius(kd / 2.0)
                        .fill(c.knob_on)
                        .border(0.5, c.border_strong)
                        .shadow(1.0, 3.0, k.dark_a(0.18))
                        .mark(mk(mat::CONTROL, 0)),
                ),
        )
        .child(icon(&icons::SUN, 18.0).key("bright").color(c.icon_muted))
        .child(text(format!("{:.0}%", v * 100.0)).key("value").w(36.0).font(k.ty.ui).color(c.text_muted).align(Align::End))
}

/// The demo pointer: a black arrow with a white keyline, tip at `p`.
fn pointer(p: [f32; 2]) -> El {
    let arrow = [[0.0, 0.0], [0.0, 16.5], [4.1, 12.7], [6.9, 19.2], [9.4, 18.1], [6.7, 11.8], [12.2, 11.8]];
    let mut ring = arrow.to_vec();
    ring.push(arrow[0]);
    canvas(Shape::new().fill(arrow.to_vec(), Color::BLACK).stroke(ring, 1.3, Color::WHITE))
        .key("demo-pointer")
        .size(14.0, 21.0)
        .absolute(p[0], p[1])
        .mark(mk(mat::NONE, node::CURSOR))
}
