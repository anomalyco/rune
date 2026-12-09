//! A card tuned live with `rune-knobs`: ⌃⌥⌘K slides the panel in beside the page, and its sliders
//! and choices change the card as you drag. `cargo run -p knobs`; `-- --snap knobs.png --scene
//! open` renders it headless with the panel open, and `-- --playground "Card/Knobs"` or
//! `-- --playground "Floating/Panel"` opens the playground stories.

#![forbid(unsafe_code)]

use rune::tok::{self, type_};
use rune::{App, AppSpec, Cx, El, KeyEvent, Playground, Stage, Story, Tx, col, el, row, spacer, text};
use rune_knobs::{Group, Knob, Knobs, Preset, Style};

const RADIUS: Knob = Knob::new("Card radius", 0.0, 32.0, 14.0).about("How round the card's corners are");
const PAD: Knob = Knob::new("Card padding", 8.0, 48.0, 24.0).step(1.0);
const TINT: Knob = Knob::choice("Card tint", &["Plain", "Accent", "Raised"], 0);
const SHADOW: Knob = Knob::choice("Card shadow", &["Off", "On"], 0);
const GROUPS: &[Group] = &[Group::new("Card", "card", &[RADIUS, PAD, TINT, SHADOW]).presets(&[Preset { name: "Round", values: &[("Card radius", 28.0)] }])];

const SPEED: Knob = Knob::new("Motion speed", 0.25, 4.0, 1.0).step(0.05);
const SLOW: Knob = Knob::choice("Slow motion", &["Off", "On"], 0);
const CAPSULE_R: Knob = Knob::new("Capsule radius", 0.0, 24.0, 14.0).step(1.0);
const CHROME_EDGE: Knob = Knob::choice("Chrome border", &["Hairline", "Ring", "None"], 0);
const DOCK_MAX: Knob = Knob::new("Max height", 160.0, 520.0, 320.0).step(8.0);
const STREAM_PACE: Knob = Knob::new("Stream pace", 0.5, 2.0, 1.0);
const TURN_GAP: Knob = Knob::new("Turn gap", 4.0, 32.0, 14.0).step(1.0);
const HEAD_WEIGHT: Knob = Knob::new("Heading weight", 400.0, 700.0, 560.0).step(10.0);
const TABLE_SURFACE: Knob = Knob::choice(
    "Table surface",
    &["Flat", "Console v2", "Tonal tray", "Hairline", "Minimal", "Card"],
    1,
);
const TABLE_DENSITY: Knob = Knob::choice("Density", &["Compact", "Balanced", "Roomy"], 1);
const CELL_PAD: Knob = Knob::new("Cell padding", 4.0, 20.0, 10.0).step(1.0);
const ROW_RADIUS: Knob = Knob::new("Corner radius", 0.0, 16.0, 8.0).step(1.0);
const STRIPE_ALPHA: Knob = Knob::new("Stripe tint", 0.0, 0.16, 0.04).step(0.01);

const FLOATING_GROUPS: &[Group] = &[
    Group::new("Global", "canvas", &[SPEED, SLOW]),
    Group::new("Composer", "composer", &[CAPSULE_R]),
    Group::new("Composer chrome", "composer", &[CHROME_EDGE]).under("Composer"),
    Group::new("Question dock", "composer", &[DOCK_MAX]).under("Composer"),
    Group::new("Timeline", "timeline", &[STREAM_PACE]),
    Group::new("Timeline spacing", "timeline", &[TURN_GAP]).under("Timeline"),
    Group::new("Timeline headers", "timeline", &[HEAD_WEIGHT]).under("Timeline"),
    Group::new("Tables", "table", &[TABLE_SURFACE, TABLE_DENSITY, CELL_PAD, ROW_RADIUS, STRIPE_ALPHA])
        .presets(&[
            Preset { name: "Console", values: &[("Table surface", 1.0), ("Cell padding", 10.0)] },
            Preset { name: "Tight", values: &[("Density", 0.0), ("Cell padding", 6.0)] },
        ]),
    Group::new("Scroll bar", "timeline", &[ROW_RADIUS]),
    Group::new("Tool groups", "timeline", &[TURN_GAP]),
    Group::new("Working", "timeline", &[SPEED]),
    Group::new("Terminal", "canvas", &[CELL_PAD]),
    Group::new("Header", "header", &[HEAD_WEIGHT]),
    Group::new("Dividers", "canvas", &[STRIPE_ALPHA]),
    Group::new("Copy", "timeline", &[ROW_RADIUS]),
    Group::new("Popover", "canvas", &[ROW_RADIUS]),
];

#[derive(Default)]
struct State {
    knobs: Knobs,
}

#[derive(Default)]
struct FloatingDemo {
    knobs: Knobs,
}

impl FloatingDemo {
    fn open_tables() -> Self {
        let mut s = Self::default();
        s.knobs.show();
        s.knobs.pick("Tables");
        s
    }
}

fn page(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok::theme(cx.system_dark());
    let ink = if cx.system_dark() { t.bg } else { t.text };
    let k = &s.knobs;
    let fill = match k.get(&TINT) as usize {
        1 => tok::accent(0, true),
        2 => t.control_off,
        _ => t.knob,
    };
    let card = col()
        .key("card")
        .shadow(if k.get(&SHADOW) > 0.5 { 10.0 } else { 0.0 }, 24.0, t.bg.alpha(0.35))
        .w(240.0)
        .padding(k.get(&PAD))
        .gap(6.0)
        .radius(k.get(&RADIUS))
        .fill(fill)
        .child(text(format!("{} opens the knobs", rune_knobs::keybind().label())).color(ink))
        .child(text("Tune me").font(type_::TITLE).color(ink));
    col().key("page").grow(1.0).h_full().center().fill(t.bg).child(card)
}

fn floating_stage(s: &FloatingDemo, cx: &mut Cx<FloatingDemo>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);
    let st = if dark { Style::dark() } else { Style::light() };
    let pad = s.knobs.get(&CELL_PAD);
    let radius = s.knobs.get(&ROW_RADIUS);
    let surface_idx = s.knobs.get(&TABLE_SURFACE).round() as usize;
    let surface_name = TABLE_SURFACE.labels.get(surface_idx).copied().unwrap_or("Console v2");
    let h = |s: &str| rune::color::hex(s).unwrap_or(rune::Color::BLACK);
    let card_fill = if dark { h("#18181a") } else { h("#ffffff") };
    let border = if dark { h("#2a2a2d") } else { h("#e1e1e6") };
    let muted = if dark { h("#8e8e93") } else { h("#6e6e73") };
    let stripe = if dark {
        rune::Color::WHITE.alpha(s.knobs.get(&STRIPE_ALPHA))
    } else {
        rune::Color::BLACK.alpha(s.knobs.get(&STRIPE_ALPHA))
    };

    let sample_rows = [
        ("Shortcut", "⌃⌥⌘K", "Global toggle"),
        ("Groups", "16 regions", "Type to filter"),
        ("Surface", surface_name, "Anchored menu"),
    ];
    let mut table = col()
        .key("table")
        .w(372.0)
        .radius(radius)
        .fill(card_fill)
        .border(0.5, border)
        .clip_rounded(radius);
    for (idx, (col_a, col_b, col_c)) in sample_rows.into_iter().enumerate() {
        table = table.child(
            row()
                .w_full()
                .px(pad + 2.0)
                .py((pad * 0.75).round())
                .gap(12.0)
                .center_y()
                .fill(if idx % 2 == 1 { stripe } else { rune::Color::TRANSPARENT })
                .child(text(col_a).color(muted))
                .child(spacer())
                .child(text(col_b).color(t.text))
                .child(text(col_c).color(muted)),
        );
    }

    let preview = col()
        .key("timeline")
        .w_full()
        .h_full()
        .padding(28.0)
        .gap(16.0)
        .child(
            row()
                .key("header")
                .w(372.0)
                .center_y()
                .child(text("Session preview").font(type_::TITLE).color(t.text))
                .child(spacer())
                .child(text(rune_knobs::keybind().label()).color(muted)),
        )
        .child(table)
        .child(
            row()
                .key("composer")
                .w(372.0)
                .h(40.0)
                .px(14.0)
                .center_y()
                .radius(s.knobs.get(&CAPSULE_R))
                .fill(card_fill)
                .border(0.5, border)
                .child(text("Ask anything…").color(muted)),
        );

    el().key("canvas")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(preview)
        .child(rune_knobs::layer(&s.knobs, FLOATING_GROUPS, st, |s: &mut FloatingDemo| &mut s.knobs))
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let page = page(s, cx);
    rune_knobs::side(page, &s.knobs, GROUPS, style(cx), |s: &mut State| &mut s.knobs)
}

fn style(cx: &Cx<State>) -> Style {
    if cx.system_dark() { Style::dark() } else { Style::light() }
}

/// The playground's side column: the same knobs as rows, filling its width. With the keyboard
/// on them (→ from the list), ↑↓ pick a knob and ←→ step it.
fn story_side(s: &State, active: bool, cx: &mut Cx<State>) -> El {
    rune_knobs::inline(&s.knobs, GROUPS, style(cx), |s: &mut State| &mut s.knobs, active)
}

fn playground() -> Playground<State> {
    let floating = Story::new("Floating/Panel", FloatingDemo::open_tables, floating_stage)
        .stage(Stage::Fill)
        .variant("Tables", |s| {
            s.knobs = Knobs::default();
            s.knobs.show();
            s.knobs.pick("Tables");
        })
        .variant("Group picker", |s| {
            s.knobs = Knobs::default();
            s.knobs.show();
            s.knobs.pick("Tables");
            s.knobs.open_groups(FLOATING_GROUPS);
        })
        .variant("Search knobs", |s| {
            s.knobs = Knobs::default();
            s.knobs.show();
            s.knobs.pick("Tables");
            s.knobs.filter_groups(FLOATING_GROUPS, "cell");
        })
        .variant("Choice dropdown", |s| {
            s.knobs = Knobs::default();
            s.knobs.show();
            s.knobs.open_choice(FLOATING_GROUPS, "Table surface");
        })
        .trigger_tx('g', "Toggle group picker", |s, tx| {
            tx.instant();
            s.knobs.open_groups(FLOATING_GROUPS);
        })
        .trigger_tx('d', "Open choice dropdown", |s, tx| {
            tx.instant();
            s.knobs.open_choice(FLOATING_GROUPS, "Table surface");
        });

    Playground::new()
        .story(Story::new("Card/Knobs", State::default, page).side_keys(story_side, rune_knobs::side_key(GROUPS, |s: &mut State| &mut s.knobs)))
        .story(floating)
}

fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let taken = rune_knobs::key(&mut s.knobs, ev);
    if taken {
        tx.motion(s.knobs.slide());
    }
    taken
}

fn main() {
    let spec = AppSpec::<State> {
        scenes: &[("open", |s| s.knobs.show()), ("filter", |s| { s.knobs.show(); s.knobs.filter("pad"); })],
        on_key: Some(on_key),
        ..AppSpec::new("Knobs", (820.0, 520.0), State::default, view)
    };
    App::new(spec).playground(playground()).run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, KeyPlatform, Mods, Runtime};
    use rune_knobs::Knob;

    fn press(rt: &mut Runtime<State>, key: Key, shift: bool) {
        rt.key(KeyEvent { key, mods: Mods { shift, ..Mods::default() } });
        rt.frame(1.0 / 60.0);
    }

    fn knob(rt: &Runtime<State>, d: &Knob) -> f32 {
        rt.playground_state::<State>().map(|s| s.knobs.get(d)).unwrap()
    }

    fn toggle_event() -> KeyEvent {
        match KeyPlatform::current() {
            KeyPlatform::Mac => KeyEvent {
                key: Key::Command('k'),
                mods: Mods { ctrl: true, alt: true, logo: true, ..Mods::default() },
            },
            _ => KeyEvent {
                key: Key::Command('k'),
                mods: Mods { ctrl: true, alt: true, shift: true, ..Mods::default() },
            },
        }
    }

    #[test]
    fn in_the_playground_arrows_pick_and_step_the_side_columns_knobs() {
        let spec = AppSpec::new("Knobs", (820.0, 520.0), State::default, view);
        let mut rt = App::new(spec).playground(playground()).headless_runtime((820.0, 520.0), Env::new(true, 1.0));
        rt.open_playground("card-knobs", None);
        press(&mut rt, Key::Right, false);
        press(&mut rt, Key::Right, false);
        assert!((knob(&rt, &RADIUS) - 14.32).abs() < 1e-4, "→ steps the first knob, the radius");
        press(&mut rt, Key::Down, false);
        press(&mut rt, Key::Right, true);
        assert_eq!(knob(&rt, &PAD), 34.0, "↓ picks the padding, and ⇧→ steps it ten");
        press(&mut rt, Key::Left, false);
        assert_eq!(knob(&rt, &PAD), 33.0, "← steps back rather than leaving");
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("playground-slot-0") && e.focused), "the keyboard is on the knobs");
        press(&mut rt, Key::Escape, false);
        press(&mut rt, Key::Down, false);
        assert_eq!(knob(&rt, &PAD), 33.0, "after Esc, ↓ moves in the list again");
        assert_eq!(rt.state.knobs.get(&RADIUS), RADIUS.default, "the real state is untouched");
    }

    #[test]
    fn toggle_chord_opens_the_panel_and_a_knob_changes_the_card() {
        let mut rt = Runtime::new(State::default(), view, (820.0, 520.0), Env::new(true, 1.0));
        rt.on_key = Some(on_key);
        rt.frame(0.0);
        rt.key(toggle_event());
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.knobs.open && rt.find("knobs-top").is_some());
        rt.state.knobs.set(&RADIUS, 30.0);
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.knobs.get(&RADIUS), 30.0);
    }
}
