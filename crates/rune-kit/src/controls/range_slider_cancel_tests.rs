use rune::accesskit::{Action, ActionData};
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CancelWire {
    None,
    AfterChange,
    BeforeChange,
    CancelPlain,
    CancelOnly,
}

struct CancelHarness {
    committed_low: f32,
    committed_high: f32,
    preview: Option<(RangeHandle, f32)>,
    range: RangeInclusive<f32>,
    step: f32,
    min_gap: f32,
    rtl: bool,
    disabled: bool,
    wire: CancelWire,
    events: Vec<(RangeHandle, f32, bool)>,
    cancels: u32,
    cancel_tx_calls: u32,
}

impl Default for CancelHarness {
    fn default() -> Self {
        Self {
            committed_low: 20.0,
            committed_high: 80.0,
            preview: None,
            range: 0.0..=100.0,
            step: 0.0,
            min_gap: 0.0,
            rtl: false,
            disabled: false,
            wire: CancelWire::AfterChange,
            events: Vec::new(),
            cancels: 0,
            cancel_tx_calls: 0,
        }
    }
}

impl CancelHarness {
    fn display_pair(&self) -> (f32, f32) {
        match self.preview {
            Some((RangeHandle::Low, v)) => (v, self.committed_high),
            Some((RangeHandle::High, v)) => (self.committed_low, v),
            None => (self.committed_low, self.committed_high),
        }
    }
}

fn cancel_view(s: &CancelHarness, _: &mut Cx<CancelHarness>) -> El {
    let k = Kit::neutral(true);
    let (low, high) = s.display_pair();
    let mut slider = RangeSlider::new("clip", low, high)
        .range(s.range.clone())
        .step(s.step)
        .min_gap(s.min_gap)
        .label("Clip")
        .width(180.0)
        .disabled(s.disabled);

    let change = |s: &mut CancelHarness, handle: RangeHandle, v: f32, done: bool| {
        s.events.push((handle, v, done));
        if done {
            match handle {
                RangeHandle::Low => s.committed_low = v,
                RangeHandle::High => s.committed_high = v,
            }
            s.preview = None;
        } else {
            s.preview = Some((handle, v));
        }
    };
    let cancel_tx = |s: &mut CancelHarness, tx: &mut Tx| {
        tx.instant();
        s.preview = None;
        s.cancels += 1;
        s.cancel_tx_calls += 1;
    };
    let cancel_plain = |s: &mut CancelHarness| {
        s.preview = None;
        s.cancels += 1;
    };

    slider = match s.wire {
        CancelWire::None => slider.on_change(change),
        CancelWire::AfterChange => slider.on_change(change).on_cancel_tx(cancel_tx),
        CancelWire::BeforeChange => slider.on_cancel_tx(cancel_tx).on_change(change),
        CancelWire::CancelPlain => slider.on_change(change).on_cancel(cancel_plain),
        CancelWire::CancelOnly => slider.on_cancel(cancel_plain),
    };

    let mut root = col().w(360.0).padding(20.0).child(slider.build(&k));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn mount(s: CancelHarness) -> Runtime<CancelHarness> {
    let mut rt = Runtime::new(s, cancel_view, (400.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt
}

fn rect_of(rt: &Runtime<CancelHarness>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn press_key(rt: &mut Runtime<CancelHarness>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn on_cancel_replaces_cancel_on_change_for_both_handles_and_wire_orders() {
    for wire in [CancelWire::AfterChange, CancelWire::BeforeChange, CancelWire::CancelPlain] {
        let mut rt = mount(CancelHarness { wire, ..Default::default() });
        let r = rect_of(&rt, "clip");
        let y = r[1] + r[3] * 0.5;
        let expect_tx = wire != CancelWire::CancelPlain;

        // Escape cancels a Low knob drag without emitting on_change(Low, pre, true).
        let lk = rect_of(&rt, "low-knob");
        let lk_cx = lk[0] + lk[2] * 0.5;
        rt.pointer_down(lk_cx, y);
        rt.pointer_move(lk_cx + 40.0, y);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.preview, Some((RangeHandle::Low, v)) if v > 30.0));
        let before = rt.state.events.len();
        press_key(&mut rt, Key::Escape);
        assert_eq!(rt.state.cancels, 1);
        assert_eq!(rt.state.cancel_tx_calls, u32::from(expect_tx));
        assert_eq!(rt.state.preview, None);
        assert_eq!(rt.state.committed_low, 20.0);
        assert_eq!(rt.state.events.len(), before, "on_cancel suppresses on_change(Low, pre, true)");
        rt.pointer_up(lk_cx + 40.0, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.cancels, 1, "release after Escape does not re-fire on_cancel");
        assert_eq!(rt.state.events.len(), before, "release after Escape does not commit");

        // Lost pointer cancels a High knob drag without emitting on_change(High, pre, true).
        let hk = rect_of(&rt, "high-knob");
        let hk_cx = hk[0] + hk[2] * 0.5;
        rt.pointer_down(hk_cx, y);
        rt.pointer_move(hk_cx - 40.0, y);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.preview, Some((RangeHandle::High, v)) if v < 70.0));
        let before = rt.state.events.len();
        rt.cancel_pointer();
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.cancels, 2);
        assert_eq!(rt.state.preview, None);
        assert_eq!(rt.state.committed_high, 80.0);
        assert_eq!(rt.state.events.len(), before, "on_cancel suppresses on_change(High, pre, true)");

        // Track-click jump on Low followed immediately by Escape invokes on_cancel.
        rt.pointer_down(r[0] + 12.0, y);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.preview, Some((RangeHandle::Low, v)) if v < 10.0));
        let before = rt.state.events.len();
        press_key(&mut rt, Key::Escape);
        assert_eq!(rt.state.cancels, 3);
        assert_eq!(rt.state.preview, None);
        assert_eq!(rt.state.committed_low, 20.0);
        assert_eq!(rt.state.events.len(), before);
        rt.pointer_up(r[0] + 12.0, y);
        rt.frame(1.0 / 60.0);

        // Settle springs before grabbing knobs again (CancelPlain does not call tx.instant()).
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        // Touch cancel on High invokes on_cancel without committing.
        let hk2 = rect_of(&rt, "high-knob");
        let hk2_cx = hk2[0] + hk2[2] * 0.5;
        rt.touch(1, TouchPhase::Started, hk2_cx, y, 0.10);
        rt.touch(1, TouchPhase::Moved, hk2_cx - 40.0, y, 0.12);
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.preview, Some((RangeHandle::High, v)) if v < 70.0));
        let before = rt.state.events.len();
        rt.touch(1, TouchPhase::Cancelled, hk2_cx - 40.0, y, 0.14);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.cancels, 4);
        assert_eq!(rt.state.preview, None);
        assert_eq!(rt.state.committed_high, 80.0);
        assert_eq!(rt.state.events.len(), before);
        assert_eq!(rt.state.cancel_tx_calls, if expect_tx { 4 } else { 0 });

        // Releasing on the starting value commits done=true instead of firing on_cancel.
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let lk2 = rect_of(&rt, "low-knob");
        let lk2_cx = lk2[0] + lk2[2] * 0.5;
        rt.pointer_down(lk2_cx, y);
        rt.pointer_up(lk2_cx, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.cancels, 4, "normal release on starting value does not fire on_cancel");
        assert_eq!(rt.state.events.last(), Some(&(RangeHandle::Low, 20.0, true)));

        // Normal drag release commits the new value and does not fire on_cancel.
        rt.pointer_down(lk2_cx, y);
        rt.pointer_move(lk2_cx + 30.0, y);
        rt.pointer_up(lk2_cx + 30.0, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.cancels, 4);
        assert!(rt.state.committed_low > 30.0);
        assert_eq!(rt.state.events.last().map(|e| (e.0, e.2)), Some((RangeHandle::Low, true)));
    }
}

#[test]
fn legacy_restore_cancel_only_disabled_and_keyboard_a11y_semantics() {
    // Without on_cancel: cancelled drags keep calling on_change(handle, pre, true).
    let mut legacy = mount(CancelHarness { wire: CancelWire::None, ..Default::default() });
    let r = rect_of(&legacy, "clip");
    let y = r[1] + r[3] * 0.5;
    let lk = rect_of(&legacy, "low-knob");
    legacy.pointer_down(lk[0] + lk[2] * 0.5, y);
    legacy.pointer_move(lk[0] + lk[2] * 0.5 + 40.0, y);
    legacy.frame(1.0 / 60.0);
    press_key(&mut legacy, Key::Escape);
    assert_eq!(legacy.state.committed_low, 20.0);
    assert_eq!(legacy.state.events.last(), Some(&(RangeHandle::Low, 20.0, true)));
    legacy.pointer_up(lk[0] + lk[2] * 0.5 + 40.0, y);
    legacy.frame(1.0 / 60.0);

    // Cancel-only (no on_change): Escape on Low and cancel_pointer on High both fire on_cancel.
    let mut only = mount(CancelHarness { wire: CancelWire::CancelOnly, ..Default::default() });
    let r = rect_of(&only, "clip");
    let y = r[1] + r[3] * 0.5;
    let lk = rect_of(&only, "low-knob");
    only.pointer_down(lk[0] + lk[2] * 0.5, y);
    only.pointer_move(lk[0] + lk[2] * 0.5 + 30.0, y);
    only.frame(1.0 / 60.0);
    press_key(&mut only, Key::Escape);
    assert_eq!(only.state.cancels, 1);
    assert!(only.state.events.is_empty());
    only.pointer_up(lk[0] + lk[2] * 0.5 + 30.0, y);
    only.frame(1.0 / 60.0);

    let hk = rect_of(&only, "high-knob");
    only.pointer_down(hk[0] + hk[2] * 0.5, y);
    only.pointer_move(hk[0] + hk[2] * 0.5 - 30.0, y);
    only.frame(1.0 / 60.0);
    only.cancel_pointer();
    only.frame(1.0 / 60.0);
    assert_eq!(only.state.cancels, 2);
    assert!(only.state.events.is_empty());

    // Normal release on cancel-only slider does not fire on_cancel.
    only.pointer_down(lk[0] + lk[2] * 0.5, y);
    only.pointer_move(lk[0] + lk[2] * 0.5 + 20.0, y);
    only.pointer_up(lk[0] + lk[2] * 0.5 + 20.0, y);
    only.frame(1.0 / 60.0);
    assert_eq!(only.state.cancels, 2);

    // Disabled RangeSlider suppresses both on_change and on_cancel.
    let mut dis = mount(CancelHarness {
        disabled: true,
        wire: CancelWire::AfterChange,
        ..Default::default()
    });
    let r = rect_of(&dis, "clip");
    let y = r[1] + r[3] * 0.5;
    dis.pointer_down(r[0] + 40.0, y);
    dis.pointer_move(r[0] + 70.0, y);
    press_key(&mut dis, Key::Escape);
    dis.cancel_pointer();
    dis.frame(1.0 / 60.0);
    assert_eq!(dis.state.cancels, 0);
    assert!(dis.state.events.is_empty());

    // Keyboard stepping and AccessKit actions keep working when on_cancel is wired.
    let mut kbd = mount(CancelHarness {
        step: 5.0,
        min_gap: 10.0,
        wire: CancelWire::BeforeChange,
        ..Default::default()
    });
    kbd.update(|_, tx| tx.focus("clip-low", true));
    kbd.frame(0.0);
    press_key(&mut kbd, Key::Right);
    assert_eq!(kbd.state.committed_low, 25.0);
    press_key(&mut kbd, Key::Home);
    assert_eq!(kbd.state.committed_low, 0.0);
    press_key(&mut kbd, Key::End);
    assert_eq!(kbd.state.committed_low, 70.0);
    assert!(kbd.accessibility_action("clip-high", Action::Increment, None));
    kbd.frame(1.0 / 60.0);
    assert_eq!(kbd.state.committed_high, 85.0);
    assert!(kbd.accessibility_action("clip-high", Action::Decrement, None));
    kbd.frame(1.0 / 60.0);
    assert_eq!(kbd.state.committed_high, 80.0);
    assert!(kbd.accessibility_action(
        "clip-low",
        Action::SetValue,
        Some(ActionData::NumericValue(33.0)),
    ));
    kbd.frame(1.0 / 60.0);
    assert_eq!(kbd.state.committed_low, 35.0);
    assert_eq!(kbd.state.cancels, 0);
}

#[test]
fn on_cancel_supports_rtl_and_restores_live_value_before_rebuild() {
    // RTL drag cancel on High handle fires on_cancel without committing.
    let mut rtl = mount(CancelHarness { rtl: true, wire: CancelWire::AfterChange, ..Default::default() });
    let r = rect_of(&rtl, "clip");
    let y = r[1] + r[3] * 0.5;
    let hk = rect_of(&rtl, "high-knob");
    let hk_cx = hk[0] + hk[2] * 0.5;
    rtl.pointer_down(hk_cx, y);
    rtl.pointer_move(hk_cx + 40.0, y);
    rtl.frame(1.0 / 60.0);
    assert!(matches!(rtl.state.preview, Some((RangeHandle::High, v)) if v < 70.0));
    let before = rtl.state.events.len();
    press_key(&mut rtl, Key::Escape);
    assert_eq!(rtl.state.cancels, 1);
    assert_eq!(rtl.state.preview, None);
    assert_eq!(rtl.state.committed_high, 80.0);
    assert_eq!(rtl.state.events.len(), before);

    // Mid-drag rebuild followed by same-frame cancel + re-press restores `live_low` before rebuild:
    // the second press at the original knob centre must not emit a track-jump preview event.
    let mut rt = mount(CancelHarness {
        step: 10.0,
        wire: CancelWire::AfterChange,
        ..Default::default()
    });
    let r = rect_of(&rt, "clip");
    let y = r[1] + r[3] * 0.5;
    let lk = rect_of(&rt, "low-knob");
    let lk_cx = lk[0] + lk[2] * 0.5;
    rt.pointer_down(lk_cx, y);
    rt.pointer_move(lk_cx + 60.0, y);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.preview, Some((RangeHandle::Low, v)) if v >= 50.0));
    let after_move = rt.state.events.len();
    rt.cancel_pointer();
    rt.pointer_down(lk_cx, y);
    rt.pointer_up(lk_cx, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.cancels, 1);
    assert_eq!(
        rt.state.events.len(),
        after_move + 1,
        "re-pressing pre-drag knob centre after same-frame cancel emits only the done=true commit",
    );
    assert_eq!(rt.state.events.last(), Some(&(RangeHandle::Low, 20.0, true)));
    assert_eq!(rt.state.committed_low, 20.0);
}
