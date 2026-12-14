use crate::el::el;
use crate::motion_gate::{self, Run};
use crate::runtime::Runtime;
use crate::runtime::motion::props::{P_HOVER, P_PRESS};
use crate::titlebar::{Caption, CaptionButton, CaptionState, linux};
use crate::{Cx, El, Env};
use rune_motion::prop;

fn blank_view(_: &(), _: &mut Cx<()>) -> El {
    el().key("root").w_full().h_full()
}

fn linux_floating_caption() -> Caption {
    Caption::own_frame(
        36.0,
        linux::ButtonLayout::default(),
        linux::WindowState {
            maximized: false,
            full_screen: false,
            resizable: true,
            minimizable: true,
            maximizable: true,
            tiled: linux::Sides::NONE,
        },
    )
}

fn node_idx(rt: &Runtime<()>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
}

fn is_descendant(rt: &Runtime<()>, mut idx: usize, ancestor: usize) -> bool {
    while let Some(parent) = rt.tree.nodes[idx].parent() {
        if parent == ancestor {
            return true;
        }
        idx = parent;
    }
    false
}

fn try_descendant_idx(rt: &Runtime<()>, ancestor_key: &str, key: &str) -> Option<usize> {
    let ancestor = node_idx(rt, ancestor_key);
    rt.tree
        .nodes
        .iter()
        .enumerate()
        .find(|&(i, n)| is_descendant(rt, i, ancestor) && n.key.as_deref() == Some(key))
        .map(|(i, _)| i)
}

fn descendant_idx(rt: &Runtime<()>, ancestor_key: &str, key: &str) -> usize {
    try_descendant_idx(rt, ancestor_key, key)
        .unwrap_or_else(|| panic!("missing descendant {key} under {ancestor_key}"))
}

fn descendant_opacity(rt: &Runtime<()>, ancestor_key: &str, key: &str) -> f32 {
    let Some(idx) = try_descendant_idx(rt, ancestor_key, key) else {
        return 0.0;
    };
    let node = &rt.tree.nodes[idx];
    if !rt.scene.contains(node.id) {
        return 0.0;
    }
    rt.scene.get(node.id, prop::OPACITY).unwrap_or(node.vis.opacity)
}

#[test]
fn set_caption_gates_asked_motion_to_state_transitions_only() {
    let mut rt = Runtime::new((), blank_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().frame.pending.asked_motion);

    // Initial mount (`None -> Some`) must not request motion.
    let mut cap = Caption::new(36.0);
    rt.set_caption(Some(cap));
    assert!(!rt.core().frame.pending.asked_motion, "initial mount must not set asked_motion");
    rt.frame(0.0);

    // Non-state updates (`maximized`, `height`, `mirrored`, `edges`) leave `asked_motion` untouched.
    cap.maximized = true;
    rt.set_caption(Some(cap));
    assert!(!rt.core().frame.pending.asked_motion, "maximize toggle must not set asked_motion");
    rt.frame(1.0 / 60.0);

    cap.height = 44.0;
    rt.set_caption(Some(cap));
    assert!(!rt.core().frame.pending.asked_motion, "height change must not set asked_motion");
    rt.frame(1.0 / 60.0);

    cap.mirrored = !cap.mirrored;
    rt.set_caption(Some(cap));
    assert!(!rt.core().frame.pending.asked_motion, "mirror change must not set asked_motion");
    rt.frame(1.0 / 60.0);

    cap.edges = linux::Sides { top: true, bottom: true, left: true, right: true };
    rt.set_caption(Some(cap));
    assert!(!rt.core().frame.pending.asked_motion, "edges change must not set asked_motion");
    rt.frame(1.0 / 60.0);

    // State transition (`Idle -> Hovered`) must request motion, then drain on frame.
    cap.state = CaptionState::Hovered(CaptionButton::Minimize);
    rt.set_caption(Some(cap));
    assert!(rt.core().frame.pending.asked_motion, "state transition must set asked_motion");
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().frame.pending.asked_motion, "frame must drain asked_motion");

    // Unmount (`Some -> None`) must not request motion.
    rt.set_caption(None);
    assert!(!rt.core().frame.pending.asked_motion, "unmount must not set asked_motion");
}

#[test]
fn windows_caption_hover_snaps_in_fades_out_150ms_and_drops_instantly_on_press() {
    let win_caption = Caption::new(36.0);
    let mut rt = Runtime::new((), blank_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.set_caption(Some(win_caption));
    rt.frame(0.0);

    assert!(descendant_opacity(&rt, "rune-caption-minimize", "hover-wash").abs() < 1e-4);
    assert!(descendant_opacity(&rt, "rune-caption-minimize", "press-wash").abs() < 1e-4);

    // Hover enter snaps immediately (0 ms).
    rt.set_caption(Some(Caption {
        state: CaptionState::Hovered(CaptionButton::Minimize),
        ..win_caption
    }));
    rt.frame(0.0);
    assert!(
        (descendant_opacity(&rt, "rune-caption-minimize", "hover-wash") - 1.0).abs() < 1e-4,
        "hover enter must snap to 1.0 at 0 ms",
    );
    assert!(descendant_opacity(&rt, "rune-caption-minimize", "press-wash").abs() < 1e-4);

    // Hover leave fades linearly over 150 ms: ~0.5 at 75 ms, 0.0 at 150 ms.
    rt.set_caption(Some(win_caption));
    rt.frame(0.0);
    assert!((descendant_opacity(&rt, "rune-caption-minimize", "hover-wash") - 1.0).abs() < 1e-4);
    rt.frame(0.075);
    let mid = descendant_opacity(&rt, "rune-caption-minimize", "hover-wash");
    assert!((mid - 0.5).abs() < 0.02, "expected ~0.5 at 75 ms hover leave midpoint, got {mid}");
    rt.frame(0.075);
    let end = descendant_opacity(&rt, "rune-caption-minimize", "hover-wash");
    assert!(end.abs() < 1e-4, "expected 0.0 at 150 ms hover leave settle, got {end}");

    // Press start snaps hover-wash to 0.0 immediately and press-wash to 1.0 immediately.
    rt.set_caption(Some(Caption {
        state: CaptionState::Hovered(CaptionButton::Minimize),
        ..win_caption
    }));
    rt.frame(0.0);
    assert!((descendant_opacity(&rt, "rune-caption-minimize", "hover-wash") - 1.0).abs() < 1e-4);

    rt.set_caption(Some(Caption {
        state: CaptionState::Pressed { button: CaptionButton::Minimize, over: true },
        ..win_caption
    }));
    rt.frame(0.0);
    assert!(
        descendant_opacity(&rt, "rune-caption-minimize", "hover-wash").abs() < 1e-4,
        "press start must drop hover-wash immediately",
    );
    assert!(
        (descendant_opacity(&rt, "rune-caption-minimize", "press-wash") - 1.0).abs() < 1e-4,
        "press start must raise press-wash immediately",
    );

    // Dragging off while still holding drops press-wash immediately without fading hover-wash back in.
    rt.set_caption(Some(Caption {
        state: CaptionState::Pressed { button: CaptionButton::Minimize, over: false },
        ..win_caption
    }));
    rt.frame(0.0);
    assert!(descendant_opacity(&rt, "rune-caption-minimize", "hover-wash").abs() < 1e-4);
    assert!(descendant_opacity(&rt, "rune-caption-minimize", "press-wash").abs() < 1e-4);

    // Mid-fade press (Hovered -> Idle -> Pressed while hover-wash is still fading toward 0.0),
    // both on a normal animated commit and combined with a simultaneous Tx::instant() commit,
    // must unmount hover-wash on frame 0 so it never stacks under press-wash.
    for with_tx_instant in [false, true] {
        rt.set_caption(Some(Caption {
            state: CaptionState::Hovered(CaptionButton::Minimize),
            ..win_caption
        }));
        rt.frame(0.0);
        assert!(
            (descendant_opacity(&rt, "rune-caption-minimize", "hover-wash") - 1.0).abs() < 1e-4,
            "with_tx_instant={with_tx_instant}: hover-wash must snap to 1.0 before leave",
        );

        rt.set_caption(Some(win_caption));
        rt.frame(0.0);
        rt.frame(0.075);
        let hover_wash_id = rt.tree.nodes[descendant_idx(&rt, "rune-caption-minimize", "hover-wash")].id;
        let mid_before_press = descendant_opacity(&rt, "rune-caption-minimize", "hover-wash");
        assert!(
            (mid_before_press - 0.5).abs() < 0.02,
            "with_tx_instant={with_tx_instant}: expected ~0.5 mid-fade before press, got {mid_before_press}",
        );
        assert!(rt.scene.store().is_animating(hover_wash_id, prop::OPACITY));

        if with_tx_instant {
            rt.update(|_, tx| tx.instant());
        }
        rt.set_caption(Some(Caption {
            state: CaptionState::Pressed { button: CaptionButton::Minimize, over: true },
            ..win_caption
        }));
        rt.frame(0.0);
        assert!(
            !rt.scene.contains(hover_wash_id),
            "with_tx_instant={with_tx_instant}: mid-fade press must unmount hover-wash on frame 0",
        );
        assert!(
            descendant_opacity(&rt, "rune-caption-minimize", "hover-wash").abs() < 1e-4,
            "with_tx_instant={with_tx_instant}: hover-wash opacity must be 0.0 on frame 0",
        );
        assert!(
            (descendant_opacity(&rt, "rune-caption-minimize", "press-wash") - 1.0).abs() < 1e-4,
            "with_tx_instant={with_tx_instant}: press-wash must raise immediately",
        );
        rt.frame(0.05);
        assert!(!rt.scene.contains(hover_wash_id));
        assert!(descendant_opacity(&rt, "rune-caption-minimize", "hover-wash").abs() < 1e-4);

        // Returning to Idle after press remounts hover-wash cleanly at 0.0.
        rt.set_caption(Some(win_caption));
        rt.frame(0.0);
        assert!(descendant_opacity(&rt, "rune-caption-minimize", "hover-wash").abs() < 1e-4);
    }
}

#[test]
fn windows_close_symbol_crossfades_100ms_under_dissolve() {
    let win_caption = Caption::new(36.0);
    let mut rt = Runtime::new((), blank_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.set_caption(Some(win_caption));
    rt.frame(0.0);

    let symbols_idx = descendant_idx(&rt, "rune-caption-close", "symbols");
    assert!((descendant_opacity(&rt, "rune-caption-close", "symbol") - 1.0).abs() < 1e-4);
    assert!(descendant_opacity(&rt, "rune-caption-close", "symbol-active").abs() < 1e-4);
    assert!(
        !rt.core().paint.dissolve_scratch().get(symbols_idx).copied().unwrap_or(false),
        "no dissolve isolation at rest",
    );

    // Hover Close snaps the symbol to active white immediately.
    rt.set_caption(Some(Caption {
        state: CaptionState::Hovered(CaptionButton::Close),
        ..win_caption
    }));
    rt.frame(0.0);
    assert!(descendant_opacity(&rt, "rune-caption-close", "symbol").abs() < 1e-4);
    assert!((descendant_opacity(&rt, "rune-caption-close", "symbol-active") - 1.0).abs() < 1e-4);

    // Leaving Close cross-fades the two symbols linearly over 100 ms under dissolve.
    rt.set_caption(Some(win_caption));
    rt.frame(0.0);
    rt.frame(0.05);
    let base_mid = descendant_opacity(&rt, "rune-caption-close", "symbol");
    let active_mid = descendant_opacity(&rt, "rune-caption-close", "symbol-active");
    assert!((base_mid - 0.5).abs() < 0.02, "expected ~0.5 base symbol at 50 ms, got {base_mid}");
    assert!((active_mid - 0.5).abs() < 0.02, "expected ~0.5 active symbol at 50 ms, got {active_mid}");
    let symbols_mid = descendant_idx(&rt, "rune-caption-close", "symbols");
    assert!(
        rt.core().paint.dissolve_scratch().get(symbols_mid).copied().unwrap_or(false),
        "dissolve layer must be active during cross-fade",
    );

    rt.frame(0.05);
    assert!((descendant_opacity(&rt, "rune-caption-close", "symbol") - 1.0).abs() < 1e-4);
    assert!(descendant_opacity(&rt, "rune-caption-close", "symbol-active").abs() < 1e-4);
    let symbols_end = descendant_idx(&rt, "rune-caption-close", "symbols");
    assert!(
        !rt.core().paint.dissolve_scratch().get(symbols_end).copied().unwrap_or(false),
        "dissolve layer must release once settled",
    );
}

#[test]
fn linux_round_button_hover_and_press_ease_200ms_with_proportional_reversal() {
    let mut rt = Runtime::new((), blank_view, (400.0, 200.0), Env::new(true, 1.0));
    rt.set_caption(Some(linux_floating_caption()));
    rt.frame(0.0);

    let close_idx = node_idx(&rt, "rune-caption-close");
    let close_id = rt.tree.nodes[close_idx].id;
    let rect = rt.drawn_box(close_idx);
    let (cx, cy) = ((rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5);

    // Hover eases in over 200 ms ease-out-quad (cubic-bezier(0.25, 0.46, 0.45, 0.94): ~0.771 at 100 ms).
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    assert!(rt.scene.get(close_id, P_HOVER).unwrap_or(0.0).abs() < 1e-4, "hover must not snap at 0 ms");
    rt.frame(0.10);
    let hover_mid = rt.scene.get(close_id, P_HOVER).unwrap_or(0.0);
    assert!(
        (hover_mid - 0.771).abs() < 0.03,
        "expected ~0.771 ease-out-quad midpoint at 100 ms, got {hover_mid}",
    );
    rt.frame(0.10);
    assert!(
        (rt.scene.get(close_id, P_HOVER).unwrap_or(0.0) - 1.0).abs() < 1e-4,
        "hover must settle to 1.0 at 200 ms",
    );

    // Press also eases over 200 ms instead of snapping.
    rt.pointer_down(cx, cy);
    rt.frame(0.0);
    assert!(rt.scene.get(close_id, P_PRESS).unwrap_or(0.0).abs() < 1e-4, "press must not snap at 0 ms");
    rt.frame(0.10);
    let press_mid = rt.scene.get(close_id, P_PRESS).unwrap_or(0.0);
    assert!(
        (press_mid - 0.771).abs() < 0.03,
        "expected ~0.771 ease-out-quad press midpoint at 100 ms, got {press_mid}",
    );
    rt.frame(0.10);
    assert!((rt.scene.get(close_id, P_PRESS).unwrap_or(0.0) - 1.0).abs() < 1e-4);

    // Settle back to rest, then test mid-way proportional reversal.
    rt.pointer_up(cx, cy);
    rt.pointer_leave();
    rt.frame(0.25);
    assert!(rt.scene.get(close_id, P_HOVER).unwrap_or(0.0).abs() < 1e-4);
    assert!(rt.scene.get(close_id, P_PRESS).unwrap_or(0.0).abs() < 1e-4);

    // Enter hover for 50 ms (~0.453 progress), then reverse: proportional duration is ~90.7 ms,
    // so it must still be moving at 45 ms and already settled by 100 ms (well before 200 ms).
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    rt.frame(0.05);
    let before_reverse = rt.scene.get(close_id, P_HOVER).unwrap_or(0.0);
    assert!(
        (before_reverse - 0.453).abs() < 0.03,
        "expected ~0.453 at 50 ms before reversal, got {before_reverse}",
    );

    rt.pointer_leave();
    rt.frame(0.0);
    rt.frame(0.045);
    let returning = rt.scene.get(close_id, P_HOVER).unwrap_or(0.0);
    assert!(
        returning > 0.01 && returning < before_reverse,
        "proportional reversal must still be returning at 45 ms, got {returning}",
    );
    rt.frame(0.055);
    let settled = rt.scene.get(close_id, P_HOVER).unwrap_or(0.0);
    assert!(
        settled.abs() < 1e-4 && !rt.scene.store().is_animating(close_id, P_HOVER),
        "proportional reversal must settle by 100 ms (< 200 ms full duration), got {settled}",
    );
}

#[test]
fn caption_buttons_pass_motion_gate_cleanly() {
    // 1. Windows caption buttons: hover enter/leave + Close press/release cross-fade.
    let win_caption = Caption::new(36.0);
    let mut win_rt = Runtime::new((), blank_view, (400.0, 200.0), Env::new(true, 1.0));
    win_rt.set_caption(Some(win_caption));
    let mut win_run = Run::new(win_rt, 120.0);
    win_run.idle(0.1);
    win_run.step();
    win_run.act("hover minimize", |rt| {
        rt.set_caption(Some(Caption {
            state: CaptionState::Hovered(CaptionButton::Minimize),
            ..win_caption
        }));
    });
    win_run.play(0.25);
    win_run.act("leave minimize", |rt| rt.set_caption(Some(win_caption)));
    win_run.play(0.075);
    win_run.act("press minimize mid-fade", |rt| {
        rt.set_caption(Some(Caption {
            state: CaptionState::Pressed { button: CaptionButton::Minimize, over: true },
            ..win_caption
        }));
    });
    win_run.play(0.25);
    win_run.act("release minimize", |rt| rt.set_caption(Some(win_caption)));
    win_run.play(0.25);
    win_run.act("hover close", |rt| {
        rt.set_caption(Some(Caption {
            state: CaptionState::Hovered(CaptionButton::Close),
            ..win_caption
        }));
    });
    win_run.play(0.25);
    win_run.act("press close", |rt| {
        rt.set_caption(Some(Caption {
            state: CaptionState::Pressed { button: CaptionButton::Close, over: true },
            ..win_caption
        }));
    });
    win_run.play(0.25);
    win_run.act("release close", |rt| rt.set_caption(Some(win_caption)));
    win_run.play(0.25);
    let win_findings = motion_gate::check(&win_run.rec);
    assert!(
        win_findings.is_empty(),
        "Windows caption buttons must pass motion_gate cleanly: {win_findings:#?}",
    );

    // 2. Linux round caption buttons: hover enter, press, release, leave.
    let mut linux_rt = Runtime::new((), blank_view, (400.0, 200.0), Env::new(true, 1.0));
    linux_rt.set_caption(Some(linux_floating_caption()));
    let mut linux_run = Run::new(linux_rt, 120.0);
    linux_run.idle(0.1);
    linux_run.step();
    let close_idx = node_idx(&linux_run.rt, "rune-caption-close");
    let rect = linux_run.rt.drawn_box(close_idx);
    let (cx, cy) = ((rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5);
    linux_run.act("hover round close", |rt| rt.pointer_move(cx, cy));
    linux_run.play(0.25);
    linux_run.act("press round close", |rt| rt.pointer_down(cx, cy));
    linux_run.play(0.25);
    linux_run.act("release round close", |rt| rt.pointer_up(cx, cy));
    linux_run.play(0.25);
    linux_run.act("leave round close", |rt| rt.pointer_leave());
    linux_run.play(0.25);
    let linux_findings = motion_gate::check(&linux_run.rec);
    assert!(
        linux_findings.is_empty(),
        "Linux round caption buttons must pass motion_gate cleanly: {linux_findings:#?}",
    );
}
