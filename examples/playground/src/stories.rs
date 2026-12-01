//! The playground's stories: their own state and views, plus the live devices page's parts.

use std::time::Duration;

use rune::tok::{self, motion, radius, type_};
use rune::{Align, Color, Cx, El, Family, OverlaySpec, Play, ScreenEdge, ScrollSpec, TextStyle, Tx, col, el, row, text};

use crate::{Prefs, init, switch};

/// The "Controls/Switches" stories' own state: one switch.
pub(crate) struct Switch {
    pub(crate) on: bool,
    pub(crate) dimmed: bool,
    pub(crate) label: &'static str,
}

pub(crate) fn switch_story(s: &Switch, cx: &mut Cx<Switch>) -> El {
    let t = tok::theme(cx.system_dark());
    let accent = tok::accent(0, cx.system_dark());
    col().w_full().h_full().center().child(
        col().w(300.0).child(switch(t, accent, "switch", s.label, s.on, |s: &mut Switch| s.on = !s.on).opacity(if s.dimmed { 0.5 } else { 1.0 })),
    )
}

/// The "Controls/Rows" stories: the devices list on its own.
pub(crate) fn device_rows(devices: &'static [&'static str]) -> impl Fn() -> Prefs {
    move || Prefs { devices: devices.to_vec(), ..init() }
}

/// The "Upload" story's own state: a pretend upload ticking along on a timer.
pub(crate) struct Upload {
    pub(crate) progress: u32,
    pub(crate) running: bool,
    last: f64,
}

pub(crate) fn upload_init() -> Upload {
    Upload { progress: 0, running: false, last: 0.0 }
}

/// One step every 0.1 s while running: `wake_after` asks for the next frame, whose poll steps.
pub(crate) fn upload_poll(u: &mut Upload, t: f64, tx: &mut Tx) -> bool {
    if !u.running { return false; }
    tx.wake_after(Duration::from_millis(100));
    if t - u.last < 0.1 { return false; }
    u.last = t;
    u.progress = (u.progress + 4).min(100);
    u.running = u.progress < 100;
    true
}

pub(crate) fn upload_view(u: &Upload, cx: &mut Cx<Upload>) -> El {
    let t = tok::theme(cx.system_dark());
    let accent = tok::accent(0, cx.system_dark());
    let label = match (u.running, u.progress) {
        (true, _) => "Pause",
        (false, 100) => "Again",
        (false, 0) => "Start",
        (false, _) => "Resume",
    };
    let track = 240.0;
    col().w_full().h_full().center().gap(12.0)
        .child(text(format!("Uploading backup · {}%", u.progress)).font(type_::BODY).color(t.text))
        .child(el().w(track).h(6.0).radius(3.0).fill(t.control_track)
            .child(el().w(track * u.progress as f32 / 100.0).h(6.0).radius(3.0).fill(accent).motion(motion::SNAPPY)))
        .child(row().key("upload-toggle").h(28.0).px(14.0).center().radius(radius::SM).fill(t.control_track).hover(t.hover)
            .child(text(label).font(type_::LABEL).color(t.text))
            .role("button").label(label)
            .on_press_tx(|u: &mut Upload, tx: &mut Tx| {
                if u.progress == 100 { u.progress = 0; }
                u.running = !u.running;
                tx.wake_after(Duration::ZERO);
            }))
}

/// The toast an app shows over the desktop when a sync finishes, previewed as a story.
pub(crate) struct Toast {
    pub(crate) message: &'static str,
    pub(crate) failed: bool,
}

pub(crate) fn toast_view(s: &Toast, cx: &mut Cx<Toast>) -> El {
    let t = tok::theme(cx.system_dark());
    el().w_full().h_full().center()
        .child(row().h(36.0).px(16.0).gap(8.0).center_y().radius(18.0).fill(t.card).outline(1.0, 0.0, t.card_border).shadow(4.0, 16.0, t.shadow_soft)
            .child(el().size(8.0, 8.0).radius(4.0).fill(tok::accent(if s.failed { 3 } else { 4 }, cx.system_dark())))
            .child(text(s.message).font(type_::BODY).color(t.text)))
}

pub(crate) static TOAST: OverlaySpec<Toast> = OverlaySpec {
    name: "Sync toast",
    size: (320.0, 64.0),
    edge: ScreenEdge::Top,
    margin: 12.0,
    align: Align::Center,
    inset: 0.0,
    interactive: false,
    view: toast_view,
};

/// The "Many devices" scene's own control in the side column: how many devices it lists.
pub(crate) fn device_count(s: &Prefs, cx: &mut Cx<Prefs>) -> El {
    let t = tok::theme(cx.system_dark());
    let step = |key: &str, label: &'static str, f: fn(&mut Prefs)| {
        row().key(key.to_owned()).size(24.0, 24.0).center().radius(radius::SM).hover(t.hover).press(t.press)
            .child(text(label).font(type_::BODY).color(t.text))
            .role("button").label(label)
            .on_press(move |s: &mut Prefs| f(s))
    };
    row().key("device-count").w_full().h(36.0).pl(12.0).pr(6.0).gap(2.0).center_y().radius(radius::LG).fill(t.card).outline(1.0, 0.0, t.card_border)
        .child(text("Devices").font(type_::BODY).color(t.text))
        .child(el().grow(1.0))
        .child(text(s.devices.len().to_string()).font(type_::BODY).color(t.text_secondary).pr(6.0))
        .child(step("fewer", "−", |s| { if s.devices.len() > 1 { s.devices.pop(); } }))
        .child(step("more", "+", |s| s.devices.push("New device")))
}

/// The "Layout/Display scale" story: a fixed-point surface whose `on_layout_tx` computes its
/// backing pixel size from `tx.scale()` and re-fires whenever display scale or zoom changes.
pub(crate) struct ScaleReadout {
    size_pt: [f32; 2],
    scale: f32,
    pub(crate) zoom: f32,
    reports: usize,
}

pub(crate) fn scale_readout_init() -> ScaleReadout {
    ScaleReadout { size_pt: [0.0, 0.0], scale: 1.0, zoom: 1.0, reports: 0 }
}

pub(crate) const ZOOM_STEPS: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

pub(crate) fn scale_readout_view(s: &ScaleReadout, cx: &mut Cx<ScaleReadout>) -> El {
    cx.zoom(s.zoom);
    let t = tok::theme(cx.system_dark());
    let accent = tok::accent(0, cx.system_dark());
    let px_w = (s.size_pt[0] * s.scale).round() as u32;
    let px_h = (s.size_pt[1] * s.scale).round() as u32;
    let zoom_btn = |key: &'static str, label: &'static str, z: f32| {
        let on = (s.zoom - z).abs() < 1e-3;
        row().key(key).h(26.0).px(10.0).center().radius(radius::SM)
            .fill(if on { accent } else { t.control_track })
            .hover(if on { accent } else { t.hover })
            .child(text(label).font(type_::LABEL).color(if on { Color::WHITE } else { t.text }))
            .focusable(true).role("button").label(format!("Zoom {label}"))
            .on_press(move |s: &mut ScaleReadout| s.zoom = z)
    };
    col().w_full().h_full().center().gap(12.0)
        .child(
            col().key("pixel-surface").size(220.0, 120.0).center().gap(4.0)
                .radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border)
                .on_layout_tx(|s: &mut ScaleReadout, [_, _, w, h], tx| {
                    s.size_pt = [w, h];
                    s.scale = tx.scale();
                    s.reports += 1;
                })
                .child(text(format!("{px_w} × {px_h} px")).font(type_::TITLE).color(t.text))
                .child(text(format!(
                    "{:.0} × {:.0} pt @ {:.2}× · {} report{}",
                    s.size_pt[0], s.size_pt[1], s.scale, s.reports, if s.reports == 1 { "" } else { "s" }
                )).font(type_::LABEL).color(t.text_secondary)),
        )
        .child(
            row().gap(6.0).center_y()
                .child(zoom_btn("zoom-100", "100%", 1.0))
                .child(zoom_btn("zoom-125", "125%", 1.25))
                .child(zoom_btn("zoom-150", "150%", 1.5))
                .child(zoom_btn("zoom-200", "200%", 2.0)),
        )
}

pub(crate) const RUNTIME_FONT: &[u8] = include_bytes!("../../../crates/rune/assets/IBMPlexMono-Regular.ttf");
pub(crate) const RUNTIME_SAMPLE: &str = "Hamburgefonstiv 0123456789";

/// The "Text/Runtime font" story: registers bundled font bytes at runtime via `Tx::add_font`.
#[derive(Default)]
pub(crate) struct RuntimeFont {
    pub(crate) families: Vec<String>,
    pub(crate) active: bool,
}

pub(crate) fn runtime_font_view(s: &RuntimeFont, cx: &mut Cx<RuntimeFont>) -> El {
    let t = tok::theme(cx.system_dark());
    let sample_style = TextStyle::new(18.0, 400.0).family(if s.active { Family::Named("IBM Plex Mono") } else { Family::Sans });
    let (sample_w, _) = rune::text::measure(RUNTIME_SAMPLE, &[], sample_style, None);
    let status = if s.families.is_empty() {
        "Not registered yet — sample uses Inter".to_owned()
    } else {
        format!("Registered: {} · width {:.1} pt", s.families.join(", "), sample_w)
    };
    col().w_full().h_full().center().gap(14.0).padding(24.0)
        .child(
            col().key("sample-card").w(360.0).padding(16.0).gap(8.0).radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border)
                .child(row().child(text(RUNTIME_SAMPLE).key("sample-text").font(sample_style).color(t.text)))
                .child(text(status).key("sample-status").font(type_::LABEL).color(t.text_secondary)),
        )
        .child(
            row().gap(8.0)
                .child(
                    row().key("register-font").h(28.0).px(12.0).center().radius(radius::SM).fill(t.control_track).hover(t.hover)
                        .child(text("Register font bytes").font(type_::LABEL).color(t.text))
                        .role("button").label("Register font bytes").focusable(true)
                        .on_press_tx(|s: &mut RuntimeFont, tx: &mut Tx| {
                            s.families = tx.add_font(RUNTIME_FONT);
                            s.active = !s.families.is_empty();
                        }),
                )
                .child(
                    row().key("use-inter").h(28.0).px(12.0).center().radius(radius::SM).fill(t.control_track).hover(t.hover)
                        .child(text("Use Inter").font(type_::LABEL).color(t.text))
                        .role("button").label("Use Inter").focusable(true)
                        .on_press(|s: &mut RuntimeFont| s.active = false),
                ),
        )
}

/// R on the upload: start over, then pause part way and pick up again, on the logical clock.
pub(crate) fn upload_replay(u: &mut Upload, play: &mut Play<'_, Upload>) {
    u.running = true;
    play.wake_after(Duration::ZERO);
    play.after(0.6, |u, _| u.running = false);
    play.after(1.2, |u, play| {
        u.running = true;
        play.wake_after(Duration::ZERO);
    });
}

/// The "Layout/Fit & fractions" story: `w_fit`, `h_fit`, `self_auto`, and `h_frac`.
pub(crate) struct LayoutDemo {
    pub(crate) align: usize,
    pub(crate) split: f32,
}

pub(crate) fn layout_demo_init() -> LayoutDemo {
    LayoutDemo { align: 0, split: 0.4 }
}

pub(crate) fn layout_demo_view(s: &LayoutDemo, cx: &mut Cx<LayoutDemo>) -> El {
    let t = tok::theme(cx.system_dark());
    let accent = tok::accent(0, cx.system_dark());
    let accent2 = tok::accent(4, cx.system_dark());
    let pill = |key: &str, label: &str, bg: Color| {
        row().key(key.to_owned()).w_fit().h(28.0).px(12.0).center_y().radius(14.0).fill(bg)
            .child(text(label).font(type_::LABEL).color(Color::WHITE))
    };
    let align_label = match s.align % 4 {
        0 => "col() · default stretch",
        1 => "col().items_center()",
        2 => "col().items_end()",
        _ => "row().center_y()",
    };
    let fit_box = match s.align % 4 {
        0 => col().w_full().gap(8.0)
            .child(row().h(28.0).px(12.0).center_y().radius(radius::SM).fill(t.control_track)
                .child(text("Default child (stretches)").font(type_::LABEL).color(t.text_secondary)))
            .child(pill("fit-pill", "w_fit() pill hugs content", accent))
            .child(row().h(28.0).px(12.0).center_y().radius(radius::SM).fill(t.control_track).self_start().self_auto()
                .child(text("self_start().self_auto() restores stretch").font(type_::LABEL).color(t.text))),
        1 => col().w_full().items_center().gap(8.0)
            .child(pill("fit-pill", "w_fit() centred by col", accent))
            .child(pill("auto-pill", "self_start().self_auto() centred", accent2).self_start().self_auto()),
        2 => col().w_full().items_end().gap(8.0)
            .child(pill("fit-pill", "w_fit() aligned end", accent))
            .child(pill("auto-pill", "self_start().self_auto() aligned end", accent2).self_start().self_auto()),
        _ => row().w_full().h(72.0).center_y().gap(8.0)
            .child(pill("fit-pill", "w_fit() centred in row", accent))
            .child(col().h_fit().px(10.0).py(6.0).radius(radius::SM).fill(t.control_track)
                .child(text("h_fit() chip").font(type_::LABEL).color(t.text))),
    };
    let top_pct = (s.split * 100.0).round() as u32;
    let bot_pct = 100 - top_pct;
    let frac_box = row().w_full().h(140.0).gap(12.0)
        .child(col().grow(1.0).h_full().radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border).padding(6.0)
            .child(row().w_full().h_frac(s.split).px(10.0).center_y().radius(radius::SM).fill(accent)
                .child(text(format!("h_frac({:.2}) · {top_pct}%", s.split)).font(type_::LABEL).color(Color::WHITE)))
            .child(row().w_full().h_frac(1.0 - s.split).px(10.0).center_y().radius(radius::SM).fill(t.control_track)
                .child(text(format!("h_frac({:.2}) · {bot_pct}%", 1.0 - s.split)).font(type_::LABEL).color(t.text))))
        .child(row().w(140.0).h_full().padding(8.0).gap(6.0).radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border)
            .child(el().w(8.0).radius(4.0).fill(t.control_track))
            .child(col().h_fit().px(8.0).py(6.0).radius(radius::SM).fill(accent2)
                .child(text("h_fit()").font(type_::LABEL).color(Color::WHITE))));

    col().w_full().h_full().center().padding(20.0).child(
        col().w(420.0).gap(16.0)
            .child(col().w_full().gap(6.0)
                .child(text(format!("w_fit / self_auto — {align_label}")).font(type_::LABEL).color(t.text_secondary))
                .child(col().w_full().padding(12.0).radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border).child(fit_box)))
            .child(col().w_full().gap(6.0)
                .child(text("h_frac split & h_fit in stretching row").font(type_::LABEL).color(t.text_secondary))
                .child(frac_box)),
    )
}

/// One sampled element captured by `Tx::read_elements` in the "Layout/Element inspector" story.
#[derive(Clone)]
pub(crate) struct InspectedRow {
    pub(crate) key: String,
    pub(crate) fill: Color,
    pub(crate) border: Option<Color>,
    pub(crate) detail: String,
}

/// The "Layout/Element inspector" story: inspects the presented frame via `Tx::read_elements`
/// and highlights sample elements' fills, borders, descriptions, text metrics, and clips.
#[derive(Default)]
pub(crate) struct ElementInspector {
    pub(crate) total: usize,
    pub(crate) bordered: usize,
    pub(crate) clipped: usize,
    pub(crate) highlight: bool,
    pub(crate) pending_inspect: bool,
    pub(crate) rows: Vec<InspectedRow>,
}

pub(crate) fn inspector_poll(s: &mut ElementInspector, _t: f64, tx: &mut Tx) -> bool {
    if std::mem::take(&mut s.pending_inspect) {
        tx.read_elements::<ElementInspector>(|s, elements, _| s.capture(elements));
    }
    false
}

pub(crate) const INSPECT_KEYS: [&str; 4] = ["sample-pill", "sample-card", "sample-trunc", "sample-scroll"];

pub(crate) fn inspector_view(s: &ElementInspector, cx: &mut Cx<ElementInspector>) -> El {
    let t = tok::theme(cx.system_dark());
    let accent = tok::accent(0, cx.system_dark());
    let green = tok::accent(4, cx.system_dark());
    let hi = |el: El| if s.highlight { el.outline(1.0, 2.0, accent) } else { el };

    let samples = row().w_full().gap(10.0).center_y()
        .child(hi(
            row().key("sample-pill").h(32.0).px(12.0).center().radius(16.0).fill(accent)
                .role("button").label("Deploy").description("Deploys the active build").focusable(true)
                .child(text("Deploy").font(type_::LABEL).color(Color::WHITE)),
        ))
        .child(hi(
            col().key("sample-card").size(104.0, 44.0).padding(8.0).center().radius(radius::SM)
                .fill(t.card).border(1.5, green).border_layout()
                .child(text("Bordered").font(type_::LABEL).color(t.text)),
        ))
        .child(hi(
            row().key("sample-trunc-wrap").w(96.0).h(32.0).px(8.0).center_y().radius(radius::SM).fill(t.card)
                .child(text("Long label that truncates cleanly").key("sample-trunc").font(type_::LABEL).color(t.text).truncate()),
        ))
        .child(hi(
            col().key("sample-scroll").size(96.0, 44.0).padding(6.0).gap(4.0).radius(radius::SM)
                .fill(t.card).scroll(ScrollSpec::default())
                .child(text("Row 1").font(type_::LABEL).color(t.text))
                .child(text("Row 2").font(type_::LABEL).color(t.text_secondary))
                .child(text("Row 3").font(type_::LABEL).color(t.text_secondary)),
        ));

    let summary = if s.rows.is_empty() {
        "Press Inspect frame to snapshot ElementInfo via Tx::read_elements".to_owned()
    } else {
        format!("{} elements · {} bordered · {} clipping", s.total, s.bordered, s.clipped)
    };

    let swatch = |c: Color| el().size(12.0, 12.0).radius(3.0).fill(c).border(1.0, t.card_border);
    let report = col().w_full().padding(12.0).gap(6.0).radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border)
        .child(text(summary).key("inspect-summary").font(type_::LABEL).color(t.text_secondary))
        .children(s.rows.iter().map(|r| {
            row().w_full().gap(8.0).center_y()
                .child(swatch(r.fill))
                .children(r.border.map(swatch))
                .child(text(r.key.clone()).font(type_::LABEL).color(t.text))
                .child(text(r.detail.clone()).font(type_::LABEL).color(t.text_secondary).truncate())
        }));

    col().w_full().h_full().center().padding(20.0).child(
        col().w(480.0).gap(14.0)
            .child(samples)
            .child(
                row().gap(8.0)
                    .child(
                        row().key("inspect-btn").h(28.0).px(12.0).center().radius(radius::SM).fill(t.control_track).hover(t.hover)
                            .role("button").label("Inspect frame").description("Reads presented ElementInfo list").focusable(true)
                            .child(text("Inspect frame").font(type_::LABEL).color(t.text))
                            .on_press_tx(|_: &mut ElementInspector, tx: &mut Tx| {
                                tx.read_elements::<ElementInspector>(|s, elements, _| s.capture(elements));
                            }),
                    )
                    .child(
                        row().key("clear-inspect").h(28.0).px(12.0).center().radius(radius::SM).fill(t.control_track).hover(t.hover)
                            .role("button").label("Clear").focusable(true)
                            .child(text("Clear").font(type_::LABEL).color(t.text))
                            .on_press(|s: &mut ElementInspector| *s = ElementInspector::default()),
                    ),
            )
            .child(report),
    )
}

/// The "Controls/Focus card" story: focusable cards styled via `El::on_focus_change`,
/// `El::on_focus_within_change`, `El::focus_border`, `Tx::focus_within`, and `Tx::focus_visible`.
#[derive(Default)]
pub(crate) struct FocusCard {
    pub(crate) card_a_focused: bool,
    pub(crate) card_b_focused: bool,
    pub(crate) group_within: bool,
    pub(crate) focus_visible: bool,
    pub(crate) last_within_group: bool,
    pub(crate) transitions: usize,
}

pub(crate) fn focus_card_view(s: &FocusCard, cx: &mut Cx<FocusCard>) -> El {
    let t = tok::theme(cx.system_dark());
    let accent = tok::accent(0, cx.system_dark());
    let card = |key: &'static str, title: &'static str, subtitle: &'static str, focused: bool, is_a: bool| {
        col().key(key).w(170.0).padding(12.0).gap(4.0).radius(radius::MD)
            .fill(if focused { t.control_track } else { t.card })
            .border(1.5, t.card_border)
            .focus_border(accent)
            .no_focus_ring()
            .focusable(true)
            .role("button")
            .label(title)
            .on_focus_change(move |s: &mut FocusCard, on, tx: &mut Tx| {
                if is_a { s.card_a_focused = on; } else { s.card_b_focused = on; }
                s.focus_visible = on && tx.focus_visible();
                s.last_within_group = tx.focus_within("focus-group");
                s.transitions += 1;
            })
            .child(text(title).font(type_::BODY).color(t.text))
            .child(text(subtitle).font(type_::LABEL).color(t.text_secondary))
            .child(text(if focused {
                if s.focus_visible { "Keyboard focus" } else { "Pointer focus" }
            } else {
                "Idle"
            }).font(type_::LABEL).color(if focused { accent } else { t.text_secondary }))
    };
    let status = format!(
        "group within: {} · focus_visible: {} · transitions: {}",
        s.group_within, s.focus_visible, s.transitions
    );
    col().w_full().h_full().center().padding(20.0).gap(12.0)
        .child(
            col().key("focus-group").padding(14.0).gap(10.0).radius(radius::LG)
                .fill(t.bg)
                .border(1.0, if s.group_within { accent } else { t.card_border })
                .on_focus_within_change(|s: &mut FocusCard, within, tx: &mut Tx| {
                    s.group_within = within;
                    s.last_within_group = tx.focus_within("focus-group");
                })
                .child(text(if s.group_within { "Card group · focus within" } else { "Card group · click or Tab to focus" })
                    .key("group-header").font(type_::LABEL).color(if s.group_within { accent } else { t.text_secondary }))
                .child(
                    row().gap(10.0)
                        .child(card("card-a", "Primary card", "Tab shows accent border", s.card_a_focused, true))
                        .child(card("card-b", "Secondary card", "Click keeps rest border", s.card_b_focused, false)),
                ),
        )
        .child(
            row().gap(10.0).center_y()
                .child(
                    row().key("blur-btn").h(26.0).px(10.0).center().radius(radius::SM).fill(t.control_track).hover(t.hover)
                        .role("button").label("Blur").focusable(true)
                        .on_press_tx(|_: &mut FocusCard, tx: &mut Tx| tx.blur())
                        .child(text("Blur").font(type_::LABEL).color(t.text)),
                )
                .child(text(status).key("focus-status").font(type_::LABEL).color(t.text_secondary)),
        )
}

