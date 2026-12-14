//! Deterministic [`Runtime::frame_snapshot`] unit tests for tooltip text runs, keycap fills,
//! keycap text/icon emission, RTL & mid-fade geometry, diagnostics, and `.secure()` redaction.

use crate::el::Shadow;
use crate::{
    Color, Cx, Direction, El, Env, FrameSnapshot, HelpKey, HelpLook, Icon, PaintCommand,
    PaintTextRun, RoundedBox, Runtime, col, el,
};

static MONO_ICON: Icon = Icon {
    name: "snap-tip-mono",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};

static COLOR_ICON: Icon = Icon {
    name: "snap-tip-color",
    view: 16.0,
    body: r##"<circle cx="8" cy="8" r="6" fill="#ff3366"/>"##,
};

struct RtlGuard {
    _lock: crate::labels::LabelsGuard,
    prev: bool,
}

impl RtlGuard {
    fn set(rtl: bool) -> Self {
        let lock = crate::labels::test_lock();
        let prev = crate::labels::rtl();
        crate::labels::set_direction(if rtl { Direction::Rtl } else { Direction::Ltr });
        Self { _lock: lock, prev }
    }
}

impl Drop for RtlGuard {
    fn drop(&mut self) {
        crate::labels::set_direction(if self.prev { Direction::Rtl } else { Direction::Ltr });
    }
}

fn assert_balanced(snap: &FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => depth += 1,
            PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

fn open_tip_snapshot<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) -> FrameSnapshot {
    let _ = rt.frame_snapshot(0.0);
    rt.pointer_move(x, y);
    let _ = rt.frame_snapshot(1.0 / 60.0);
    let delay = rt.core().help_delay;
    rt.frame_snapshot(delay + 0.1).snapshot
}

fn fills_with_role(snap: &FrameSnapshot, want: &str) -> Vec<(RoundedBox, Color)> {
    snap.commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Fill { element_index: None, key: None, role, shape, color, .. }
                if *role == want =>
            {
                Some((*shape, *color))
            }
            _ => None,
        })
        .collect()
}

fn tooltip_runs(snap: &FrameSnapshot) -> Vec<&PaintTextRun> {
    snap.commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.element_index.is_none() && r.key.is_none() => Some(r),
            _ => None,
        })
        .collect()
}

fn tooltip_icons(snap: &FrameSnapshot) -> Vec<([f32; 4], &str, Option<Color>)> {
    snap.commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Icon { element_index: None, rect, name, tint, .. } => {
                Some((*rect, name.as_ref(), *tint))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn plain_and_multi_row_keycap_tooltips_emit_runs_and_keycaps_without_diagnostics_or_atlas_uploads() {
    let _ltr = RtlGuard::set(false);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("plain")
                    .size(40.0, 20.0)
                    .pin(Some(20.0), Some(20.0), None, None)
                    .help("Copy link"),
            )
            .child(
                el().key("multi")
                    .size(40.0, 20.0)
                    .pin(Some(90.0), Some(20.0), None, None)
                    .help("Save")
                    .help_keys(["Enter"])
                    .help_row("Send")
                    .help_keys([HelpKey::cmd(), HelpKey::text("K")]),
            )
    }

    let mut rt = Runtime::new((), view, (360.0, 240.0), Env::new(true, 2.0));

    // Plain tooltip under default HelpLook::system: card fill, border, text run, 0 diagnostics, 0 uploads.
    let plain = open_tip_snapshot(&mut rt, 30.0, 30.0);
    assert_balanced(&plain);
    assert!(plain.diagnostics.is_empty(), "unexpected diagnostics: {:?}", plain.diagnostics);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().images.copies, 0);
    assert_eq!(rt.core().instances.len(), 0);
    assert_eq!(fills_with_role(&plain, "tooltip").len(), 1);
    assert!(fills_with_role(&plain, "tooltip_keycap").is_empty());
    assert!(plain.commands.iter().any(|c| matches!(c, PaintCommand::Border { element_index: None, .. })));
    let plain_runs = tooltip_runs(&plain);
    assert_eq!(plain_runs.len(), 1);
    assert_eq!(plain_runs[0].display.as_ref(), "Copy link");
    assert_eq!(&plain_runs[0].display[plain_runs[0].bytes.clone()], "Copy link");
    assert!(!plain_runs[0].clusters.is_empty());
    assert!(!plain_runs[0].resolved_family.is_empty());

    // Multi-row tooltip with text and icon keycaps under default HelpLook::system.
    rt.pointer_move(110.0, 30.0);
    let _ = rt.frame_snapshot(1.0 / 60.0);
    let delay = rt.core().help_delay;
    let multi = rt.frame_snapshot(delay + 0.1).snapshot;
    assert_balanced(&multi);
    assert!(multi.diagnostics.is_empty(), "unexpected diagnostics: {:?}", multi.diagnostics);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().images.copies, 0);
    assert_eq!(rt.core().instances.len(), 0);
    assert_eq!(fills_with_role(&multi, "tooltip").len(), 1);
    let caps = fills_with_role(&multi, "tooltip_keycap");
    assert_eq!(caps.len(), 3, "1 cap on row 0 + 2 caps on row 1");
    let runs = tooltip_runs(&multi);
    let find_run = |text: &str| {
        runs.iter()
            .copied()
            .find(|r| &r.display[r.bytes.clone()] == text)
            .unwrap_or_else(|| panic!("missing tooltip run {text:?} in {runs:?}"))
    };
    let save = find_run("Save");
    let send = find_run("Send");
    let enter = find_run("Enter");
    let key_k = find_run("K");
    assert_eq!(save.line_index, 0);
    assert!(send.line_index >= 1);
    assert!(send.baseline_origin[1] > save.baseline_origin[1]);
    assert!(enter.baseline_origin[0] > save.baseline_origin[0]);
    assert!(key_k.baseline_origin[0] > send.baseline_origin[0]);

    let icons = tooltip_icons(&multi);
    assert_eq!(icons.len(), 1, "expected 1 command icon keycap: {icons:?}");
    let (icon_rect, _, tint) = icons[0];
    assert!(icon_rect[2] > 0.0 && icon_rect[3] > 0.0);
    let icon_tint = tint.expect("monochrome modifier icon must be tinted");
    assert!(
        (icon_tint.a - HelpLook::system(true).key.ink.a).abs() < 1e-3,
        "monochrome keycap icon alpha {} must match key.ink.a {}",
        icon_tint.a,
        HelpLook::system(true).key.ink.a
    );
    assert!(icon_rect[0] >= caps[1].0.rect[0] && icon_rect[0] + icon_rect[2] <= caps[1].0.rect[0] + caps[1].0.rect[2] + 0.5);
}

#[test]
fn arrow_and_shadow_keep_diagnostics_while_emitting_tooltip_text_and_keycaps() {
    let _ltr = RtlGuard::set(false);

    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(HelpLook::system(true).arrow(5.0).shadows([Shadow {
            x: 0.0,
            y: 2.0,
            blur: 6.0,
            spread: 0.0,
            color: Color::BLACK.alpha(0.35),
            inset: false,
        }]));
        el().w_full().h_full().child(
            el().key("run")
                .size(40.0, 20.0)
                .pin(Some(40.0), Some(40.0), None, None)
                .help("Run")
                .help_keys([HelpKey::icon(&MONO_ICON, "Cmd").size(10.0), HelpKey::text("R")]),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    let snap = open_tip_snapshot(&mut rt, 60.0, 50.0);
    assert_balanced(&snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().images.copies, 0);

    let feats: Vec<&str> = snap.diagnostics.iter().map(|d| d.feature).collect();
    assert!(feats.contains(&"shadow"), "expected shadow diagnostic: {feats:?}");
    assert!(feats.contains(&"tooltip"), "expected arrow tooltip diagnostic: {feats:?}");

    assert_eq!(fills_with_role(&snap, "tooltip").len(), 1);
    assert_eq!(fills_with_role(&snap, "tooltip_keycap").len(), 2);
    let runs = tooltip_runs(&snap);
    assert!(runs.iter().any(|r| &r.display[r.bytes.clone()] == "Run"));
    assert!(runs.iter().any(|r| &r.display[r.bytes.clone()] == "R"));
    let icons = tooltip_icons(&snap);
    assert_eq!(icons.len(), 1);
    assert_eq!(icons[0].1, "snap-tip-mono");
}

#[test]
fn rtl_layout_and_mid_fade_scale_emit_balanced_scaled_commands() {
    let _rtl = RtlGuard::set(true);

    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(HelpLook::system(true).delay(0.0).fade(0.2, 0.2, 0.9));
        el().w_full().h_full().child(
            el().key("search")
                .size(40.0, 20.0)
                .pin(Some(120.0), Some(40.0), None, None)
                .help("Search")
                .help_keys([HelpKey::icon(&COLOR_ICON, "Badge").size(10.0), HelpKey::text("K")]),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    let _ = rt.frame_snapshot(0.0);
    rt.pointer_move(140.0, 50.0);
    let _ = rt.frame_snapshot(0.01); // opens at t = 0
    let mid = rt.frame_snapshot(0.05).snapshot; // mid fade-in: 0 < alpha < 1, 0.9 < scale < 1
    let settled = rt.frame_snapshot(0.3).snapshot; // settled: alpha == 1, scale == 1

    assert_balanced(&mid);
    assert_balanced(&settled);
    assert!(mid.diagnostics.is_empty(), "mid diagnostics: {:?}", mid.diagnostics);
    assert!(settled.diagnostics.is_empty(), "settled diagnostics: {:?}", settled.diagnostics);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().images.copies, 0);

    // RTL places keycaps to the left of the row words.
    let settled_caps = fills_with_role(&settled, "tooltip_keycap");
    assert_eq!(settled_caps.len(), 2);
    let settled_search = tooltip_runs(&settled)
        .into_iter()
        .find(|r| &r.display[r.bytes.clone()] == "Search")
        .expect("settled Search run");
    for (cap_shape, _) in &settled_caps {
        assert!(
            cap_shape.rect[0] + cap_shape.rect[2] <= settled_search.baseline_origin[0] + 0.5,
            "RTL keycap {:?} must sit left of words {:?}",
            cap_shape.rect,
            settled_search.baseline_origin
        );
    }

    // Mid-fade scales card, keycaps, and text origin about pivot, attenuates alpha, and wraps color icon opacity cleanly.
    let mid_card = fills_with_role(&mid, "tooltip")[0];
    let settled_card = fills_with_role(&settled, "tooltip")[0];
    assert!(mid_card.0.rect[2] < settled_card.0.rect[2]);
    assert!(mid_card.0.rect[3] < settled_card.0.rect[3]);
    assert!(mid_card.1.a > 0.0 && mid_card.1.a < settled_card.1.a);

    let mid_caps = fills_with_role(&mid, "tooltip_keycap");
    assert_eq!(mid_caps.len(), 2);
    assert!(mid_caps[0].0.rect[2] < settled_caps[0].0.rect[2]);
    assert!(mid_caps[0].1.a > 0.0 && mid_caps[0].1.a < settled_caps[0].1.a);

    let scale_ratio = mid_card.0.rect[2] / settled_card.0.rect[2];
    let alpha_ratio = mid_card.1.a / settled_card.1.a;
    let mid_search = tooltip_runs(&mid)
        .into_iter()
        .find(|r| &r.display[r.bytes.clone()] == "Search")
        .expect("mid Search run");
    assert!(mid_search.color.a > 0.0 && mid_search.color.a < settled_search.color.a);
    assert_ne!(mid_search.baseline_origin, settled_search.baseline_origin);
    assert!(mid_search.style.size < settled_search.style.size);
    assert!(
        ((mid_search.style.size / settled_search.style.size) - scale_ratio).abs() < 0.02,
        "mid-fade row font size {} vs settled {} must track scale ratio {scale_ratio}",
        mid_search.style.size,
        settled_search.style.size
    );
    let settled_key = tooltip_runs(&settled)
        .into_iter()
        .find(|r| &r.display[r.bytes.clone()] == "K")
        .expect("settled K run");
    let mid_key = tooltip_runs(&mid)
        .into_iter()
        .find(|r| &r.display[r.bytes.clone()] == "K")
        .expect("mid K run");
    assert!(mid_key.style.size < settled_key.style.size);
    assert!(
        ((mid_key.style.size / settled_key.style.size) - scale_ratio).abs() < 0.02,
        "mid-fade keycap font size {} vs settled {} must track scale ratio {scale_ratio}",
        mid_key.style.size,
        settled_key.style.size
    );
    let settled_icon_op = settled
        .commands
        .iter()
        .find_map(|c| match c { PaintCommand::PushOpacityGroup(a) => Some(*a), _ => None })
        .expect("settled color keycap icon must carry key.ink.a opacity group");
    let expected_ink_a = HelpLook::system(true).key.ink.a;
    assert!(
        (settled_icon_op - expected_ink_a).abs() < 1e-3,
        "settled color keycap icon opacity {settled_icon_op} must match key.ink.a {expected_ink_a}"
    );
    let mid_icon_op = mid
        .commands
        .iter()
        .find_map(|c| match c { PaintCommand::PushOpacityGroup(a) => Some(*a), _ => None })
        .expect("mid-fade color keycap icon must carry key.ink.a * alpha opacity group");
    assert!(mid_icon_op > 0.0 && mid_icon_op < settled_icon_op);
    assert!(
        (mid_icon_op - expected_ink_a * alpha_ratio).abs() < 1e-2,
        "mid-fade color keycap icon opacity {mid_icon_op} must match key.ink.a * alpha ({})",
        expected_ink_a * alpha_ratio
    );
}

#[test]
fn secure_tooltip_emits_zero_commands_and_diagnostics_while_active_and_leaving() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.help_look(
            HelpLook::system(true)
                .delay(0.0)
                .fade(0.0, 0.2, 0.9)
                .arrow(5.0)
                .shadows([Shadow {
                    x: 0.0,
                    y: 2.0,
                    blur: 6.0,
                    spread: 0.0,
                    color: Color::BLACK.alpha(0.35),
                    inset: false,
                }]),
        );
        el().w_full()
            .h_full()
            .child(
                el().key("sec-direct")
                    .size(40.0, 20.0)
                    .pin(Some(20.0), Some(20.0), None, None)
                    .secure()
                    .help("SECRET_TIP")
                    .help_keys(["S"]),
            )
            .child(
                col()
                    .key("sec-box")
                    .size(60.0, 30.0)
                    .pin(Some(100.0), Some(20.0), None, None)
                    .secure()
                    .child(
                        el().key("sec-child")
                            .size(40.0, 20.0)
                            .help("SECRET_SUBTREE")
                            .help_keys([HelpKey::cmd(), HelpKey::text("X")]),
                    ),
            )
    }

    let assert_redacted = |snap: &FrameSnapshot, label: &str| {
        assert_balanced(snap);
        assert!(snap.diagnostics.is_empty(), "{label}: leaked diagnostics {:?}", snap.diagnostics);
        assert!(fills_with_role(snap, "tooltip").is_empty(), "{label}: leaked tooltip card fill");
        assert!(fills_with_role(snap, "tooltip_keycap").is_empty(), "{label}: leaked tooltip keycap fill");
        assert!(tooltip_runs(snap).is_empty(), "{label}: leaked tooltip text runs");
        assert!(tooltip_icons(snap).is_empty(), "{label}: leaked tooltip icons");
        assert!(
            !snap.commands.iter().any(|c| matches!(c, PaintCommand::Border { element_index: None, .. })),
            "{label}: leaked tooltip border"
        );
        for cmd in &snap.commands {
            if let PaintCommand::Text(r) = cmd {
                assert!(!r.display.contains("SECRET_TIP") && !r.display.contains("SECRET_SUBTREE"), "{label}: leaked secret text {r:?}");
            }
        }
    };

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    let _ = rt.frame_snapshot(0.0);

    for (x, y, tag) in [(40.0, 30.0, "direct"), (120.0, 30.0, "subtree")] {
        rt.pointer_move(x, y);
        let active = rt.frame_snapshot(0.01).snapshot;
        assert!(rt.help_tooltip().is_some(), "{tag}: tooltip should be open");
        assert_redacted(&active, &format!("{tag}-active"));

        rt.pointer_move(280.0, 220.0);
        let start_leave = rt.frame_snapshot(0.01).snapshot;
        assert!(rt.core().pointer.help_leaving(), "{tag}: tooltip should enter leaving fade-out");
        assert_redacted(&start_leave, &format!("{tag}-leaving-start"));

        let mid_leave = rt.frame_snapshot(0.05).snapshot;
        assert!(rt.core().pointer.help_leaving(), "{tag}: tooltip should still be fading out");
        assert_redacted(&mid_leave, &format!("{tag}-leaving-mid"));

        let _ = rt.frame_snapshot(0.3);
        assert!(!rt.core().pointer.help_leaving(), "{tag}: fade-out should complete");
    }
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert_eq!(rt.core().images.copies, 0);
}
