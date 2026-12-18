//! A small preferences window with a playground (⌘⇧D): its scenes, a live page, a story with its
//! own state and timer, and an overlay, grouped by type, with triggers, variants (1–9) and a
//! side-column control. "Controls" nests groups inside it by path ("Controls/Switches/Toggle")
//! and comes first in the list. Every group starts folded but the open story's, and a click on
//! a group's header folds or unfolds it; / filters the list. "Every device" scrolls its stage,
//! and "Windows/Preferences" fills it edge to edge.
//!
//! `cargo run -p playground` shows the bar along the bottom; `-- --playground "Upload"` opens
//! the playground at that story, and `-- --snap out.png --playground` renders it headless;
//! `--variant "Long names"` beside `--playground "Many devices"` picks a variant.

#![forbid(unsafe_code)]

mod ambient_fps_story;
mod any_handlers;
mod any_press;
mod emoji_family_story;
mod haptics_story;
mod inline_box_story;
mod live_tail_story;
mod mount;
mod pick;
mod pointer_lock;
mod positioned_text_story;
mod reveal_fps_story;
mod scroll_anchor_story;
mod stories;
mod text_indent_story;
mod virtual_items_story;

use std::time::Duration;

use rune::tok::{self, Theme, motion, radius, type_};
mod hover_press;
mod loops_press;
mod press_pointer;

use rune::{App, AppSpec, Color, Cx, El, ElementInfo, Playground, Stage, Story, col, el, row, text};
use stories::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Sync,
    Devices,
}

const SECTIONS: [(Section, &str); 3] = [(Section::General, "General"), (Section::Sync, "Sync"), (Section::Devices, "Devices")];

struct Prefs {
    section: Section,
    launch_at_login: bool,
    sounds: bool,
    sync: bool,
    wifi_only: bool,
    devices: Vec<&'static str>,
}

fn init() -> Prefs {
    Prefs { section: Section::General, launch_at_login: true, sounds: false, sync: true, wifi_only: true, devices: vec!["Studio desk", "Travel laptop"] }
}

#[allow(clippy::type_complexity)]
static SCENES: &[(&str, fn(&mut Prefs))] = &[
    ("Sections/General", |s| s.section = Section::General),
    ("Sections/Sync paused", |s| { s.section = Section::Sync; s.sync = false; }),
    ("Lists/Many devices", |s| {
        s.section = Section::Devices;
        s.devices.extend(["Kitchen tablet", "Spare phone", "Lab machine", "Old desktop"]);
    }),
];

fn view(s: &Prefs, cx: &mut Cx<Prefs>) -> El {
    let t = tok::theme(cx.system_dark());
    let accent = tok::accent(0, cx.system_dark());
    let nav = col().key("nav").w(176.0).h_full().pt(if cx.titlebar_inset() > 0.0 { 44.0 } else { 12.0 }).px(8.0).gap(2.0)
        .children(SECTIONS.iter().map(|&(section, name)| {
            let on = s.section == section;
            row().key(name).w_full().h(28.0).px(10.0).center_y().radius(radius::SM)
                .fill(if on { t.control_track } else { Color::TRANSPARENT })
                .hover(if on { t.control_track } else { t.hover })
                .child(text(name).font(type_::BODY).color(t.text))
                .role("tab").label(name)
                .on_press(move |s: &mut Prefs| s.section = section)
        }));
    let body = match s.section {
        Section::General => col().gap(8.0)
            .child(switch_row(t, accent, "launch", "Open at login", s.launch_at_login, |s| s.launch_at_login = !s.launch_at_login))
            .child(switch_row(t, accent, "sounds", "Play sounds", s.sounds, |s| s.sounds = !s.sounds)),
        Section::Sync => col().gap(8.0)
            .child(switch_row(t, accent, "sync", "Sync across devices", s.sync, |s| s.sync = !s.sync))
            .child(switch_row(t, accent, "wifi", "Only on Wi-Fi", s.wifi_only && s.sync, |s| s.wifi_only = !s.wifi_only).opacity(if s.sync { 1.0 } else { 0.5 }))
            .children((!s.sync).then(|| text("Changes stay on this device until sync is back on.").font(type_::BODY).color(t.text_secondary).px(4.0))),
        Section::Devices => devices(s, cx),
    };
    let title = SECTIONS.iter().find(|(section, _)| *section == s.section).map_or("", |(_, name)| name);
    row().w_full().h_full().fill(t.bg)
        .child(nav)
        .child(el().w(1.0).h_full().fill(t.separator))
        .child(col().key("content").grow(1.0).h_full().padding(24.0).gap(16.0)
            .child(text(title).font(type_::TITLE).color(t.text))
            .child(body))
}

/// The playground's live devices page: the list, drawn from the real state.
fn devices_page(s: &Prefs, cx: &mut Cx<Prefs>) -> El {
    col().w_full().h_full().padding(24.0).child(devices(s, cx))
}

/// The "Every device" story: more devices than the stage is tall, on a scrolling stage.
fn every_device() -> Prefs {
    Prefs { devices: EVERY_DEVICE.to_vec(), ..init() }
}

const EVERY_DEVICE: [&str; 24] = [
    "Studio desk", "Travel laptop", "Kitchen tablet", "Spare phone", "Lab machine", "Old desktop",
    "Living room TV", "Garage Pi", "Work phone", "Reading tablet", "Build server", "Test phone",
    "Backup drive", "Guest laptop", "Car display", "Watch", "Office printer", "Media box",
    "Shared iPad", "Loaner laptop", "Render node", "Home server", "Second monitor hub", "Field kit",
];

fn devices(s: &Prefs, cx: &mut Cx<Prefs>) -> El {
    let t = tok::theme(cx.system_dark());
    col().key("devices").w_full().radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border)
        .children(s.devices.iter().enumerate().map(|(i, name)| {
            let line = (i > 0).then(|| el().w_full().h(1.0).fill(t.separator));
            col().key(format!("device-{i}")).w_full()
                .children(line)
                .child(row().w_full().h(36.0).px(12.0).center_y().justify_between()
                    .child(text(*name).font(type_::BODY).color(t.text))
                    .child(text(if i == 0 { "This device" } else { "Synced" }).font(type_::LABEL).color(t.text_secondary)))
        }))
}

fn switch_row(t: Theme, accent: Color, key: &str, label: &'static str, on: bool, flip: fn(&mut Prefs)) -> El {
    switch(t, accent, key, label, on, flip)
}

/// A labelled switch on any state, `flip` turning it.
fn switch<S: 'static>(t: Theme, accent: Color, key: &str, label: &'static str, on: bool, flip: fn(&mut S)) -> El {
    let (w, h, k) = (34.0, 20.0, 16.0);
    let knob = el().size(k, k).absolute(if on { w - k - 2.0 } else { 2.0 }, 2.0).radius(k / 2.0).fill(t.knob).shadow(1.0, 3.0, t.knob_shadow);
    row().key(key.to_owned()).w_full().h(44.0).px(12.0).center_y().justify_between()
        .radius(radius::MD).fill(t.card).outline(1.0, 0.0, t.card_border)
        .child(text(label).font(type_::BODY).color(t.text))
        .child(el().size(w, h).radius(h / 2.0).fill(if on { accent } else { t.control_off }).motion(motion::SNAPPY).child(knob))
        .role("switch").label(label)
        .on_press(move |s: &mut S| flip(s))
}

fn configured_reveal_fps() -> f32 {
    let extra = rune::extra_args();
    for pair in extra.windows(2) {
        if pair[0] == "--reveal-fps" && let Ok(hz) = pair[1].parse::<f32>() {
            return hz;
        }
    }
    rune::env::var("RUNE_REVEAL_FPS").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0)
}

impl ElementInspector {
    fn capture(&mut self, elements: &[ElementInfo]) {
        self.total = elements.len();
        self.bordered = elements.iter().filter(|e| e.border_color.is_some()).count();
        self.clipped = elements.iter().filter(|e| e.clips).count();
        self.highlight = true;
        self.rows = INSPECT_KEYS.iter().filter_map(|&key| {
            let e = elements.iter().find(|e| e.key.as_deref() == Some(key))?;
            let mut parts = Vec::new();
            if let Some(b) = e.border_color { parts.push(format!("border {}", b.hex())); }
            if let Some(d) = &e.description { parts.push(format!("desc '{d}'")); }
            if let Some([w, h]) = e.text_size {
                parts.push(format!("text {w:.0}×{h:.0}{}", if e.text_cut { " (cut)" } else { "" }));
            }
            if e.inset != [0.0; 4] { parts.push(format!("inset {:?}", e.inset.map(|v| v.round() as i32))); }
            if e.clips { parts.push(format!("clips axes={:?}", e.scroll_axes)); }
            Some(InspectedRow {
                key: key.to_owned(),
                fill: e.fill,
                border: e.border_color,
                detail: if parts.is_empty() { format!("fill {}", e.fill.hex()) } else { parts.join(" · ") },
            })
        }).collect();
    }
}

fn main() {
    let spec = AppSpec { scenes: SCENES, ..AppSpec::new("Preferences", (640.0, 420.0), init, view) };
    App::new(spec)
        .reveal_fps(configured_reveal_fps())
        .playground(
            Playground::<Prefs>::new()
                // This example is also the release binary for the motion audit.
                .enabled(true)
                .page("Lists/Live devices", devices_page)
                .trigger("Lists/Many devices", 'a', "Add device", |s, _| s.devices.push("New device"))
                .trigger("Lists/Many devices", 'x', "Remove the last", |s, _| { s.devices.pop(); })
                .side("Lists/Many devices", device_count)
                .variant("Lists/Many devices", "Six", |_| {})
                .variant("Lists/Many devices", "Just this one", |s| s.devices.truncate(1))
                .variant("Lists/Many devices", "Long names", |s| {
                    s.devices = vec!["Studio desk in the back office", "Travel laptop (borrowed for the conference)", "Kitchen tablet"];
                })
                .story(Story::new("Lists/Every device", every_device, devices).stage(Stage::Scroll))
                .story(scroll_anchor_story::anchor_story())
                .story(virtual_items_story::story())
                .story(live_tail_story::story())
                .story(
                    Story::new("Layout/Display scale", scale_readout_init, scale_readout_view)
                        .trigger('z', "Cycle zoom", |s, _| {
                            let i = ZOOM_STEPS.iter().position(|z| (s.zoom - z).abs() < 1e-3).unwrap_or(0);
                            s.zoom = ZOOM_STEPS[(i + 1) % ZOOM_STEPS.len()];
                        })
                        .variant("100% zoom", |_| {})
                        .variant("150% zoom", |s| s.zoom = 1.5)
                        .variant("200% zoom", |s| s.zoom = 2.0),
                )
                .story(Story::new("Windows/Preferences", init, view).stage(Stage::Fill))
                .story(
                    Story::new("Progress/Upload", upload_init, upload_view)
                        .poll(upload_poll)
                        .trigger('r', "Run, pause, resume", upload_replay)
                        .trigger('f', "Finish", |u, _| { u.progress = 100; u.running = false; })
                        .variant("From the start", |_| {})
                        .variant("Half done", |u| u.progress = 48),
                )
                .story(
                    Story::overlay("Toasts/Sync toast", &toast(), || Toast { message: "Synced 3 devices", failed: false })
                        .trigger('e', "Fail", |s, _| { s.message = "Sync failed, retrying"; s.failed = true; })
                        .variant("Synced", |_| {})
                        .variant("Failed", |s| { s.message = "Sync failed, retrying"; s.failed = true; }),
                )
                .story(
                    Story::new("Controls/Buttons/Hover & press", hover_press::HoverPressDemo::default, hover_press::view)
                        .trigger('p', "Toggle popup cover", |s, _| s.popup_open = !s.popup_open)
                        .trigger('t', "Toggle hover_passes_below", |s, _| s.pass_through = !s.pass_through)
                        .variant("Closed", |_| {})
                        .variant("Popup blocking", |s| { s.popup_open = true; s.pass_through = false; })
                        .variant("Pass-through cover", |s| { s.popup_open = true; s.pass_through = true; }),
                )
                .story(
                    Story::new("Controls/Popups/Passive press observer", any_press::AnyPressDemo::default, any_press::view)
                        .trigger('o', "Toggle popup", |s, _| s.popup_open = !s.popup_open)
                        .variant("Open", |_| {})
                        .variant("Closed", |s| s.popup_open = false),
                )
                .story(
                    Story::new("Controls/Pointer/Pointer lock", pointer_lock::PointerLockDemo::default, pointer_lock::view)
                        .trigger('e', "Toggle pointer lock", |s, _| s.enabled = !s.enabled)
                        .variant("Enabled", |_| {})
                        .variant("Disabled", |s| s.enabled = false),
                )
                .story(
                    Story::new("Controls/Buttons/Press cursor & bounds", press_pointer::PressPointerDemo::default, press_pointer::view)
                        .trigger('c', "Toggle press_cursor", |s, _| s.pointer_default = !s.pointer_default)
                        .variant("Pointer cursor on", |_| {})
                        .variant("Default cursor (off)", |s| s.pointer_default = false),
                )
                .story(
                    Story::new("Controls/Motion/Loops & press offset", loops_press::LoopsPressDemo::default, loops_press::view)
                        .trigger('r', "Replay 2× shimmer", |s, _| s.shimmer_gen = s.shimmer_gen.wrapping_add(1))
                        .trigger('p', "Toggle repeating pulse", |s, _| s.pulsing = !s.pulsing)
                        .variant("Active", |_| {})
                        .variant("Pulse paused", |s| s.pulsing = false),
                )
                .story(ambient_fps_story::story())
                .story(
                    Story::new("Controls/Switches/Toggle", || Switch { on: true, dimmed: false, label: "Sync across devices" }, switch_story)
                        .trigger('t', "Flip", |s, _| s.on = !s.on)
                        .variant("On", |_| {})
                        .variant("Off", |s| s.on = false)
                        .variant("Dimmed", |s| s.dimmed = true),
                )
                .story(Story::new("Controls/Switches/Long label", || Switch { on: false, dimmed: false, label: "Only sync over Wi-Fi when on battery" }, switch_story))
                .story(
                    Story::new("Controls/Focus card", FocusCard::default, focus_card_view)
                        .variant("Resting", |_| {})
                        .variant("Card focused", |s| { s.card_a_focused = true; s.group_within = true; s.focus_visible = true; }),
                )
                .story(
                    Story::new("Controls/State-independent handlers", any_handlers::AnyHandlersDemo::default, any_handlers::view)
                        .trigger('w', "Toggle strip width", |s, _| s.wide = !s.wide)
                        .trigger('s', "Toggle offscreen spacer", |s, _| s.top_spacer = !s.top_spacer)
                        .variant("Visible & compact", |_| {})
                        .variant("Wide strip", |s| s.wide = true)
                        .variant("Offscreen", |s| s.top_spacer = true),
                )
                .story(Story::new("Controls/Rows/Two devices", device_rows(&["Studio desk", "Travel laptop"]), devices))
                .story(Story::new("Controls/Rows/One device", device_rows(&["Studio desk"]), devices))
                .story(Story::new("Controls/Rows/Long names", device_rows(&["Studio desk in the back office", "Travel laptop (borrowed for the conference)"]), devices))
                .story(
                    Story::new("Layout/Fit & fractions", layout_demo_init, layout_demo_view)
                        .trigger('a', "Cycle alignment", |s, _| s.align = (s.align + 1) % 4)
                        .trigger('s', "Cycle split", |s, _| {
                            s.split = if s.split < 0.3 { 0.4 } else if s.split < 0.55 { 0.65 } else { 0.25 };
                        })
                        .variant("40 / 60 · stretch", |_| {})
                        .variant("25 / 75 · centred col", |s| { s.align = 1; s.split = 0.25; })
                        .variant("65 / 35 · row center_y", |s| { s.align = 3; s.split = 0.65; }),
                )
                .story(haptics_story::story())
                .story(text_indent_story::story())
                .story(positioned_text_story::story())
                .story(inline_box_story::story())
                .story(emoji_family_story::story())
                .story(reveal_fps_story::story())
                .story(
                    Story::new("Text/Runtime font", RuntimeFont::default, runtime_font_view)
                        .trigger('l', "Register font bytes", |s, play| {
                            s.families = rune::text::add_font(RUNTIME_FONT);
                            s.active = !s.families.is_empty();
                            play.wake_after(Duration::ZERO);
                        })
                        .trigger('r', "Use Inter", |s, _| s.active = false)
                        .variant("Before load", |_| {})
                        .variant("Loaded", |s| {
                            s.families = rune::text::add_font(RUNTIME_FONT);
                            s.active = !s.families.is_empty();
                        }),
                )
                .story(
                    Story::new("Layout/Element inspector", ElementInspector::default, inspector_view)
                        .poll(inspector_poll)
                        .trigger('i', "Inspect frame", |s, play| {
                            s.pending_inspect = true;
                            play.wake_after(Duration::ZERO);
                        })
                        .variant("Idle", |_| {})
                        .variant("Inspected", |s| s.pending_inspect = true),
                )
                .story(
                    Story::new("Lifecycle/On mount", mount::MountDemo::default, mount::view)
                        .trigger('t', "Toggle tooltip", |s, _| {
                            s.show_tip = !s.show_tip;
                            if !s.show_tip {
                                s.status.clear();
                            }
                        })
                        .trigger('r', "Rebuild view", |s, _| s.rebuilds += 1)
                        .variant("Hidden", |_| {})
                        .variant("Shown", |s| *s = mount::MountDemo::shown()),
                )
                .story(
                    Story::new("Layout/Pointer pick", pick::PointerPick::default, pick::view)
                        .poll(pick::poll)
                        .trigger('m', "Cycle pick mode", |s, _| s.mode = s.mode.next())
                        .variant("Interactive (row)", |s| *s = pick::PointerPick::with_probe(pick::PickMode::Interactive, "pick-row-1"))
                        .variant("All (passive layer)", |s| *s = pick::PointerPick::with_probe(pick::PickMode::All, "pick-row-1"))
                        .variant("Drop target", |s| *s = pick::PointerPick::with_probe(pick::PickMode::DropTargets, "pick-drop-zone"))
                        .variant("Tilted (local coords)", |s| *s = pick::PointerPick::with_probe(pick::PickMode::Interactive, "pick-rotated")),
                )
                .group_order(&["Controls"])
                .start_folded(true)
                .sizes(&[("Compact", (420.0, 300.0)), ("Wide", (900.0, 560.0))]),
        )
        .ambient_fps(configured_ambient_fps())
        .run();
}

fn configured_ambient_fps() -> f32 {
    let extra = rune::extra_args();
    for pair in extra.windows(2) {
        if pair[0] == "--ambient-fps" && let Ok(hz) = pair[1].parse::<f32>() {
            return hz;
        }
    }
    rune::env::var("RUNE_AMBIENT_FPS").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn runtime_font_story_registers_font_bytes_and_updates_sample_width() {
        let mut rt = Runtime::new(RuntimeFont::default(), runtime_font_view, (520.0, 300.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let width_of = |rt: &Runtime<RuntimeFont>, key: &str| {
            rt.elements().iter().find(|e| e.key.as_deref() == Some(key)).unwrap().target[2]
        };
        let before_w = width_of(&rt, "sample-text");
        assert!(rt.state.families.is_empty());

        let tree = rt.accessibility_json();
        let tree_text = tree.to_string();
        assert!(tree_text.contains("Register font bytes"), "button has accessible label");

        let (x, y) = rt.find("register-font").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.families, vec!["IBM Plex Mono"]);
        assert!(rt.state.active);
        let after_w = width_of(&rt, "sample-text");
        assert!((after_w - before_w).abs() > 5.0, "sample text width updated: {before_w} -> {after_w}");
    }

    #[test]
    fn element_inspector_story_reads_presented_elements_via_tx() {
        let mut rt = Runtime::new(ElementInspector::default(), inspector_view, (560.0, 320.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.state.rows.is_empty());
        assert_eq!(rt.presented_focus_key(), None);

        let (x, y) = rt.find("inspect-btn").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);

        assert_eq!(rt.presented_focus_key(), Some("inspect-btn"));
        assert!(rt.state.highlight);
        assert!(rt.state.bordered >= 1, "bordered card should be counted");
        assert!(rt.state.clipped >= 1, "scroll box should be counted");
        assert_eq!(rt.state.rows.len(), INSPECT_KEYS.len());
        let card = rt.state.rows.iter().find(|r| r.key == "sample-card").unwrap();
        assert!(card.border.is_some());
        let pill = rt.state.rows.iter().find(|r| r.key == "sample-pill").unwrap();
        assert!(pill.detail.contains("Deploys the active build"));
        let trunc = rt.state.rows.iter().find(|r| r.key == "sample-trunc").unwrap();
        assert!(trunc.detail.contains("(cut)"));
    }

    #[test]
    fn focus_card_story_tracks_focus_change_within_and_modality() {
        use rune::{Key, KeyEvent, Mods};

        let mut rt = Runtime::new(FocusCard::default(), focus_card_view, (460.0, 260.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(!rt.state.card_a_focused && !rt.state.group_within && rt.state.transitions == 0);

        let tree = rt.accessibility_json().to_string();
        assert!(tree.contains("Primary card") && tree.contains("Secondary card"));

        // Tab focuses card-a with keyboard focus-visible modality.
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(rt.state.card_a_focused && rt.state.group_within && rt.state.focus_visible && rt.state.last_within_group);

        // Clicking card-b moves focus with pointer modality (focus_visible == false) while group_within stays true.
        let (bx, by) = rt.find("card-b").unwrap();
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.card_a_focused && rt.state.card_b_focused && rt.state.group_within && !rt.state.focus_visible);

        // Clicking Blur drops focus and clears group_within.
        let (rx, ry) = rt.find("blur-btn").unwrap();
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.card_b_focused && !rt.state.group_within);
    }

    #[test]
    fn mount_story_reflects_on_mount_and_chained_badge_in_same_frame() {
        let mut rt = Runtime::new(mount::MountDemo::default(), mount::view, (460.0, 260.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!((rt.state.mounts, rt.state.child_mounts), (0, 0));

        // Clicking Show tooltip mounts the panel and chained badge in the very same frame.
        let (tx, ty) = rt.find("toggle-tip").unwrap();
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.frame(1.0 / 60.0);
        assert_eq!((rt.state.mounts, rt.state.child_mounts), (1, 1));
        let status = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("mount-tip-status")).and_then(|e| e.text);
        assert_eq!(status.as_deref(), Some("Mounted (#1) in same frame"));
        let badge = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("mount-chain-text")).and_then(|e| e.text);
        assert_eq!(badge.as_deref(), Some("chain #1"));
        assert!(rt.accessibility_json().to_string().contains("Mounted (#1) in same frame"));

        // Rebuilding the view does not re-fire on_mount.
        let (rx, ry) = rt.find("rebuild-tip").unwrap();
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(1.0 / 60.0);
        assert_eq!((rt.state.rebuilds, rt.state.mounts, rt.state.child_mounts), (1, 1, 1));

        // Hiding and showing again re-fires both (even while the exit transition is still running).
        let (tx, ty) = rt.find("toggle-tip").unwrap();
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.frame(1.0 / 60.0);
        let (tx, ty) = rt.find("toggle-tip").unwrap();
        rt.pointer_down(tx, ty);
        rt.pointer_up(tx, ty);
        rt.frame(1.0 / 60.0);
        assert_eq!((rt.state.mounts, rt.state.child_mounts), (2, 2));
    }
}
