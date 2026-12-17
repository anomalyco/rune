//! The rows every panel shares (the side panel, the floating one, a storybook's column): a
//! group's preset tray and its card of knobs. Rows lay out for the card width they're given.

use rune::{Color, Drag, El, Phase, TextStyle, Tx, col, el, icon, row, spacer, text};

use crate::menu::{Event as MenuEvent, choice_anchor_key};
use crate::{DEFAULT, Group, Knob, Knobs, Style, icons};

pub(crate) const PAD: f32 = crate::drag::PANEL_PAD;
pub(crate) const ROW: f32 = 32.0;

pub(crate) const LABEL: TextStyle = TextStyle::new(12.0, 450.0).lh(16.0);
pub(crate) const VALUE: TextStyle = TextStyle::new(11.5, 450.0).lh(16.0).features("'tnum' 1");
pub(crate) const TITLE: TextStyle = TextStyle::new(13.0, 600.0).lh(18.0).tracking(-0.13);
pub(crate) const CHIP: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);
/// The number key over each option of the keyboard's choice.
const DIGIT: TextStyle = TextStyle::new(8.5, 600.0).lh(10.0).features("'tnum' 1");
/// Labels for the number keys `1`..=`9`, borrowed per frame instead of a fresh `(j + 1).to_string()`.
pub(crate) const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// Choices with more options than this (or options that don't fit on one row beside the label)
/// render as a compact single-row dropdown instead of a wide or wrapped strip.
const MAX_SEGMENTED: usize = 4;
/// Option cells: their padding, the gap between them and the well's inset.
const OPT_PAD: f32 = 7.0;
const OPT_GAP: f32 = 2.0;
const WELL: f32 = 2.0;

/// How wide `s` sets in `style`.
fn text_w(s: &str, style: TextStyle) -> f32 {
    rune::text::measure(s, &[], style, None).0
}

/// What the rows need: the knobs, the look, the way back to the app's `Knobs`, and the card's
/// width.
pub(crate) struct Ctx<'a, S> {
    pub k: &'a Knobs,
    pub st: Style,
    pub lens: fn(&mut S) -> &mut Knobs,
    pub w: f32,
}

impl<S> Clone for Ctx<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<S> Copy for Ctx<'_, S> {}

/// Which knob a row is: its group's name and index among the groups, and its own index.
#[derive(Clone, Copy)]
struct Id {
    group: &'static str,
    g: usize,
    i: usize,
}

/// Using a knob makes it the panel's group and the keyboard's knob.
fn touch(k: &mut Knobs, id: Id) {
    if k.group.as_deref() != Some(id.group) {
        k.group = Some(id.group.to_owned());
    }
    k.cursor = id.i;
    k.at = Some(crate::tree::Node::Knob(id.g, id.i));
    k.kbd = true;
}

/// Hovering a knob shows what it does under the side panel; right-clicking it puts it back to
/// its default.
fn hovers<S: 'static>(e: El, lens: fn(&mut S) -> &mut Knobs, id: Id, d: Knob) -> El {
    let name = d.name;
    e.on_secondary_press(move |s: &mut S, _, tx: &mut Tx| {
        tx.instant();
        let k = lens(s);
        touch(k, id);
        k.reset_knob(&d);
    })
    .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
        tx.instant();
        let k = lens(s);
        if inside {
            k.hot = Some(name.to_owned());
        } else if k.hot.as_deref() == Some(name) {
            k.hot = None;
        }
    })
}

/// Knobs `show` of `g` (group `gi` of the panel's) on one card; `mark` is the keyboard's knob.
pub(crate) fn card<S: 'static>(mut cx: Ctx<'_, S>, g: &Group, gi: usize, show: &[usize], mark: Option<usize>) -> El {
    // Rows that choose between an inline segmented control and a dropdown read the card's
    // laid-out width; `cx.w` is where the first frame starts. Rounded so only a real resize rebuilds.
    if let Some(w) = rune::memo::layout_with("knobs-card", |r| r[2].round()) {
        cx.w = w;
    }
    let mut card = col().key("knobs-card").w_full().radius(8.0).fill(cx.st.fill).clip_rounded(8.0);
    for (n, &i) in show.iter().enumerate() {
        let d = &g.knobs[i];
        let id = Id { group: g.name, g: gi, i };
        let keyed = mark == Some(i);
        let mut r = if d.labels.is_empty() { slider(cx, id, *d) } else { choice(cx, id, *d, keyed) };
        if keyed {
            r = r.fill(cx.st.fill_hover);
        }
        if n > 0 {
            r = r.child(el().key("rule").absolute(0.0, 0.0).w_full().h(0.5).fill(cx.st.rule));
        }
        card = card.child(r);
    }
    card
}

pub(crate) fn presets<S: 'static>(cx: Ctx<'_, S>, g: &Group) -> El {
    let (k, st, lens) = (cx.k, cx.st, cx.lens);
    let active = k.active(g);
    let names: Vec<(String, bool)> = std::iter::once((DEFAULT.to_owned(), false))
        .chain(g.presets.iter().map(|p| (p.name.to_owned(), false)))
        .chain(k.saved.get(g.name).into_iter().flatten().map(|(n, _)| (n.clone(), true)))
        .collect();
    let mut tray = row().key("knobs-presets").w_full().flex_wrap().gap(2.0).padding(2.0).radius(8.0).fill(st.inset);
    for (i, (name, saved)) in names.into_iter().enumerate() {
        let on = name == active;
        let drifted = on && k.drifted(g, &name);
        // Only saved presets get a delete handler, so only they pay for its name copy.
        let (g1, n1, n2) = (*g, name.clone(), saved.then(|| name.clone()));
        let shown = if name == DEFAULT { g.default_label.to_owned() } else { name };
        let mut chip = row()
            .key(format!("knobs-preset-{i}"))
            .role("button")
            .label(shown.clone())
            .grow(1.0)
            .min_w(52.0)
            .h(24.0)
            .px(8.0)
            .gap(5.0)
            .center()
            .radius(6.0)
            .fill(if on { st.raised } else { Color::TRANSPARENT })
            .hover(st.fill_hover)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                lens(s).apply(&g1, &n1);
            })
            .child(text(shown).font(CHIP).color(if on { st.fg } else { st.fg2 }));
        if drifted {
            chip = chip.child(el().key("drift").w(4.0).h(4.0).radius(2.0).fill(st.fg3));
        }
        if let Some(n2) = n2 {
            let g2 = *g;
            chip = chip.help("Right-click to delete").on_secondary_press(move |s: &mut S, _, tx: &mut Tx| {
                tx.instant();
                lens(s).delete(&g2, &n2);
            });
        }
        tray = tray.child(chip);
    }
    let g = *g;
    tray.child(
        row()
            .key("knobs-save")
            .role("button")
            .label("Save preset")
            .help("Save preset")
            .w(28.0)
            .h(24.0)
            .center()
            .radius(6.0)
            .hover(st.fill_hover)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                lens(s).save(&g);
            })
            .child(text("+").font(TITLE).color(st.fg3)),
    )
}

fn readout(d: &Knob, v: f32) -> String {
    let span = d.max - d.min;
    if d.step >= 1.0 || span > 20.0 {
        format!("{v:.0}")
    } else if span > 2.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

fn slider<S: 'static>(cx: Ctx<'_, S>, id: Id, d: Knob) -> El {
    let i = id.i;
    let (k, st, lens) = (cx.k, cx.st, cx.lens);
    let v = k.get(&d);
    let frac = if d.max > d.min { (v - d.min) / (d.max - d.min) } else { 0.0 };
    let hot = k.hot.as_deref() == Some(d.name);
    let held = k.drag.as_deref() == Some(d.name);
    let changed = (v - d.default).abs() > 1e-4;
    let tint = if held { st.slider_active } else if hot { st.slider_hover } else { st.slider };
    hovers(el().key(format!("knobs-knob-{i}")).role("slider").label(d.title()).w_full().h(ROW).fill(if hot || held { st.fill_hover } else { Color::TRANSPARENT }), lens, id, d)
        .on_drag(move |s: &mut S, g: &mut Drag, tx: &mut Tx| {
            tx.instant();
            let k = lens(s);
            let span = d.max - d.min;
            match g.phase {
                Phase::Down => {
                    k.close_menu();
                    k.checkpoint();
                    touch(k, id);
                    g.data = k.get(&d);
                    k.drag = Some(d.name.to_owned());
                }
                Phase::Move => k.set(&d, g.data + g.dx / g.w.max(1.0) * span),
                Phase::Up => {
                    if g.cancelled() {
                        k.set(&d, g.data);
                    } else if g.dx.abs() < 2.0 && g.dy.abs() < 2.0 {
                        k.set(&d, d.min + (g.x / g.w.max(1.0)).clamp(0.0, 1.0) * span);
                    }
                    if k.undo.back() == Some(&k.values) {
                        k.undo.pop_back();
                    }
                    k.drag = None;
                }
            }
        })
        .child(
            row().key("fill").absolute(0.0, 0.0).w_frac(frac).h(ROW).fill(tint).child(spacer()).child(
                el().key("handle")
                    .w(3.0)
                    .min_w(3.0)
                    .h(ROW - 12.0)
                    .mt(6.0)
                    .radius(1.5)
                    .fill(st.handle)
                    .opacity(if held { 0.95 } else if hot { 0.65 } else { 0.0 }),
            ),
        )
        .child(
            row()
                .key("text")
                .absolute(0.0, 0.0)
                .w_full()
                .h(ROW)
                .px(PAD)
                .gap(8.0)
                .center_y()
                .child(text(d.title()).font(LABEL).color(st.fg2).truncate_fade().shrink())
                .child(spacer())
                .child(text(readout(&d, v)).font(VALUE).color(if hot || held || changed { st.fg } else { st.fg2 })),
        )
}

/// How a choice lays out at a card width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// Few short options that fit beside the label on one row: a segmented control.
    Segmented,
    /// Many options, or options too wide for one row: a compact single-row dropdown menu.
    Dropdown,
}

pub(crate) fn shape(d: &Knob, w: f32, dot: bool) -> Shape {
    let n = d.labels.len();
    if n <= MAX_SEGMENTED {
        let inline_need: f32 = d.labels.iter().map(|l| text_w(l, CHIP) + 2.0 * OPT_PAD).sum::<f32>()
            + OPT_GAP * (n.saturating_sub(1)) as f32
            + 2.0 * WELL
            + if dot { 9.0 } else { 0.0 };
        if inline_need + text_w(d.title(), LABEL) + (2.0 * PAD - 4.0) + 16.0 <= w {
            return Shape::Segmented;
        }
    }
    Shape::Dropdown
}

fn choice<S: 'static>(cx: Ctx<'_, S>, id: Id, d: Knob, keyed: bool) -> El {
    let lens = cx.lens;
    // A click anywhere on the row, not only on an option, puts the keyboard on it for ←→.
    hovers(choice_row(cx, id, d, keyed), lens, id, d).on_press(move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        touch(lens(s), id);
    })
}

fn choice_row<S: 'static>(cx: Ctx<'_, S>, id: Id, d: Knob, keyed: bool) -> El {
    let i = id.i;
    let (k, st, lens, w) = (cx.k, cx.st, cx.lens, cx.w);
    let at = d.choice_index(k.get(&d));
    let settled = k.settled.as_ref().and_then(|m| m.get(d.name)).map(|v| d.choice_index(d.clamp(*v)));
    let shape = shape(&d, w, settled.is_some());
    let open = k.choice_open(id.group, d.name);
    let title = text(d.title()).font(LABEL).color(st.fg2).truncate_fade().shrink().min_w(0.0);

    match shape {
        Shape::Segmented => {
            let seg_key = if open { choice_anchor_key(id.g, id.i) } else { "seg".to_owned() };
            let mut seg = row().key(seg_key).h(26.0).padding(WELL).gap(OPT_GAP).radius(7.0).fill(st.inset);
            for (j, &label) in d.labels.iter().enumerate() {
                let on = j == at;
                let opt = row()
                    .key(format!("opt-{j}"))
                    .role("button")
                    .label(label)
                    .h(22.0)
                    .px(OPT_PAD)
                    .gap(5.0)
                    .center()
                    .radius(5.0)
                    .fill(if on { st.raised } else { Color::TRANSPARENT })
                    .hover(st.fill_hover)
                    .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
                        tx.instant();
                        let k = lens(s);
                        if inside {
                            k.hot = Some(d.name.to_owned());
                            k.hot_opt = Some((d.name.to_owned(), j));
                        } else if k.hot_opt.as_ref().is_some_and(|(n, o)| *n == d.name && *o == j) {
                            k.hot_opt = None;
                        }
                    })
                    .on_press(move |s: &mut S, tx: &mut Tx| {
                        tx.instant();
                        let k = lens(s);
                        k.close_menu();
                        k.change(&d, d.choice_value(j));
                        touch(k, id);
                    })
                    .child(text(label).font(CHIP).color(if on { st.fg } else { st.fg2 }).truncate_fade().shrink())
                    .children((settled == Some(j)).then(|| el().key("current").w(4.0).h(4.0).radius(2.0).fill(st.fg3)))
                    .children((keyed && j < 9).then(|| text(DIGITS[j]).key("digit").font(DIGIT).color(st.fg3).absolute(1.5, 1.5)));
                seg = seg.child(opt);
            }
            row()
                .key(format!("knobs-knob-{i}"))
                .w_full()
                .h(ROW + 4.0)
                .pl(PAD)
                .pr(PAD - 4.0)
                .gap(8.0)
                .center_y()
                .child(title)
                .child(spacer())
                .child(seg)
        }
        Shape::Dropdown => {
            let anchor = choice_anchor_key(id.g, id.i);
            let current_label = d.labels.get(at).copied().unwrap_or("");
            let changed = (k.get(&d) - d.default).abs() > 1e-4;
            let max_trigger_w = ((w - 2.0 * PAD - 48.0).max(88.0)).min(w * 0.64);
            let trigger = row()
                .key(anchor)
                .role("button")
                .label([d.title(), ": ", current_label].concat())
                .expanded(open)
                .h(26.0)
                .max_w(max_trigger_w)
                .pl(9.0)
                .pr(7.0)
                .gap(6.0)
                .center_y()
                .radius(7.0)
                .fill(if open { st.fill_selected } else { st.inset })
                .hover(st.fill_hover)
                .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
                    tx.instant();
                    let k = lens(s);
                    if inside {
                        k.hot = Some(d.name.to_owned());
                        k.hot_opt = Some((d.name.to_owned(), at));
                    } else if k.hot_opt.as_ref().is_some_and(|(n, o)| *n == d.name && *o == at) {
                        k.hot_opt = None;
                    }
                })
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    let k = lens(s);
                    let cur = d.choice_index(k.get(&d));
                    touch(k, id);
                    k.step_menu(MenuEvent::ToggleChoice {
                        group: id.group,
                        knob: d.name,
                        current: cur,
                    });
                })
                .child(
                    text(current_label)
                        .font(CHIP)
                        .color(if open || changed { st.fg } else { st.fg2 })
                        .truncate_fade()
                        .shrink()
                        .min_w(0.0),
                )
                .children((settled == Some(at)).then(|| el().key("current").w(4.0).h(4.0).radius(2.0).fill(st.fg3)))
                .child(icon(&icons::CARET_DOWN, 11.0).color(if open { st.fg } else { st.fg3 }));

            row()
                .key(format!("knobs-knob-{i}"))
                .w_full()
                .h(ROW + 4.0)
                .pl(PAD)
                .pr(PAD - 4.0)
                .gap(8.0)
                .center_y()
                .child(title)
                .child(spacer())
                .child(trigger)
        }
    }
}