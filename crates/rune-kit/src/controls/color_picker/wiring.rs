//! Event wiring for [`super::ColorPicker`]: attaches drag, keyboard, assistive, swatch,
//! format-switcher, hex, and RGB channel handlers through the type-erased state witness.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Drag, El, Key, KeyEvent, Phase, Tx};

use super::bind::{Bind, ChangeFn, Erased, InputsLensFn, LensFn, OptNumFn};
use super::hsv::unit;
use super::input::{HexEvent, clamp_u8, step_hex};
use super::{ColorPicker, Hsv, STEP, clamp_hue, pack, snap, unpack};
use crate::{Button, NumberField, TextInput};

#[derive(Clone, Copy)]
enum Outcome {
    Live,
    Commit,
    Cancel,
}

/// The handlers of one build: what changes the colour, and the colour last emitted in this frame.
pub(super) struct Wiring {
    pub(super) bind: Rc<dyn Bind>,
    pub(super) live: Rc<Cell<Hsv>>,
    pub(super) change: Option<ChangeFn>,
    pub(super) commit: Option<ChangeFn>,
    pub(super) cancel: Option<ChangeFn>,
    pub(super) lens: Option<LensFn>,
    pub(super) inputs_lens: Option<InputsLensFn>,
}

impl Wiring {
    /// A change from the picker's own parts: value fields follow, `on_change` fires, and
    /// `on_commit` or `on_cancel` fires according to `outcome`.
    fn emitter(&self) -> impl Fn(&mut Erased, Hsv, Outcome, &mut Tx) + 'static {
        let change = self.change.clone();
        let commit = self.commit.clone();
        let cancel = self.cancel.clone();
        let lens = self.lens.clone();
        let inputs_lens = self.inputs_lens.clone();
        let live = Rc::clone(&self.live);
        move |s, hsv, outcome, tx| {
            live.set(hsv);
            if let Some(lens) = &lens {
                ColorPicker::sync_hex(lens(s), hsv);
            }
            if let Some(inputs_lens) = &inputs_lens {
                inputs_lens(s).sync(hsv);
            }
            if let Some(f) = &change {
                f(s, hsv, tx);
            }
            match outcome {
                Outcome::Live => {}
                Outcome::Commit => {
                    if let Some(f) = &commit {
                        f(s, hsv, tx);
                    }
                }
                Outcome::Cancel => {
                    if let Some(f) = &cancel {
                        f(s, hsv, tx);
                    }
                }
            }
        }
    }

    pub(super) fn square(&self, e: El) -> El {
        let emit = Rc::new(self.emitter());
        let live = Rc::clone(&self.live);
        let at = |d: &Drag, base: Hsv| Hsv {
            s: if d.w > 0.0 { unit(d.x / d.w) } else { 0.0 },
            v: if d.h > 0.0 { 1.0 - unit(d.y / d.h) } else { 0.0 },
            ..base
        };
        let (em, lv) = (Rc::clone(&emit), Rc::clone(&live));
        let e = self.bind.drag(
            e,
            Rc::new(move |s, d, tx| {
                let base = lv.get();
                match d.phase {
                    Phase::Down => {
                        d.data = pack(base.s, base.v);
                        em(s, at(d, base), Outcome::Live, tx);
                    }
                    Phase::Move => {
                        tx.instant();
                        em(s, at(d, base), Outcome::Live, tx);
                    }
                    Phase::Up if d.cancelled() => {
                        let (sat, val) = unpack(d.data);
                        em(s, Hsv { s: sat, v: val, ..base }, Outcome::Cancel, tx);
                    }
                    Phase::Up => em(s, at(d, base), Outcome::Commit, tx),
                }
            }),
        );
        let (em, lv) = (Rc::clone(&emit), Rc::clone(&live));
        let e = self.bind.key(
            e,
            Rc::new(move |s, ev: &KeyEvent, tx| {
                if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
                    return false;
                }
                let step = if ev.mods.shift { STEP * 10.0 } else { STEP };
                let (ds, dv) = match ev.key {
                    Key::Left => (-step, 0.0),
                    Key::Right => (step, 0.0),
                    Key::Up => (0.0, step),
                    Key::Down => (0.0, -step),
                    Key::PageUp => (0.0, STEP * 10.0),
                    Key::PageDown => (0.0, -STEP * 10.0),
                    _ => return false,
                };
                let cur = lv.get();
                em(s, Hsv { s: snap(cur.s + ds), v: snap(cur.v + dv), ..cur }, Outcome::Commit, tx);
                true
            }),
        );
        let (em, lv) = (Rc::clone(&emit), Rc::clone(&live));
        let e = self.bind.step(
            e,
            Rc::new(move |s, delta, tx| {
                let cur = lv.get();
                em(s, Hsv { s: snap(cur.s + delta as f32 * STEP), ..cur }, Outcome::Commit, tx);
            }),
        );
        let (em, lv) = (Rc::clone(&emit), Rc::clone(&live));
        let e = self.bind.step_limit(
            e,
            Rc::new(move |s, max, tx| {
                em(s, Hsv { s: if max { 1.0 } else { 0.0 }, ..lv.get() }, Outcome::Commit, tx);
            }),
        );
        self.bind.set_value(
            e,
            Rc::new(move |s, target, tx| {
                emit(s, Hsv { s: unit(target as f32 / 100.0), ..live.get() }, Outcome::Commit, tx);
            }),
        )
    }

    pub(super) fn hue(&self, e: El) -> El {
        let emit = Rc::new(self.emitter());
        let live = Rc::clone(&self.live);
        let at = |d: &Drag, base: Hsv| Hsv { h: if d.w > 0.0 { unit(d.x / d.w) * 360.0 } else { 0.0 }, ..base };
        let (em, lv) = (Rc::clone(&emit), Rc::clone(&live));
        let e = self.bind.drag(
            e,
            Rc::new(move |s, d, tx| {
                let base = lv.get();
                match d.phase {
                    Phase::Down => {
                        d.data = base.h;
                        em(s, at(d, base), Outcome::Live, tx);
                    }
                    Phase::Move => {
                        tx.instant();
                        em(s, at(d, base), Outcome::Live, tx);
                    }
                    Phase::Up if d.cancelled() => em(s, Hsv { h: d.data, ..base }, Outcome::Cancel, tx),
                    Phase::Up => em(s, at(d, base), Outcome::Commit, tx),
                }
            }),
        );
        let (em, lv) = (Rc::clone(&emit), Rc::clone(&live));
        let e = self.bind.step(
            e,
            Rc::new(move |s, delta, tx| {
                let cur = lv.get();
                em(s, Hsv { h: clamp_hue(cur.h.round() + delta as f32), ..cur }, Outcome::Commit, tx);
            }),
        );
        let (em, lv) = (Rc::clone(&emit), Rc::clone(&live));
        let e = self.bind.step_limit(
            e,
            Rc::new(move |s, max, tx| {
                em(s, Hsv { h: if max { 360.0 } else { 0.0 }, ..lv.get() }, Outcome::Commit, tx);
            }),
        );
        self.bind.set_value(
            e,
            Rc::new(move |s, target, tx| {
                emit(s, Hsv { h: clamp_hue(target as f32), ..live.get() }, Outcome::Commit, tx);
            }),
        )
    }

    pub(super) fn swatch(&self, e: El, color: Hsv) -> El {
        let emit = self.emitter();
        self.bind.press(e, Rc::new(move |s, tx| emit(s, color, Outcome::Commit, tx)))
    }

    pub(super) fn format_toggle(&self, b: Button, lens: InputsLensFn) -> Button {
        let live = Rc::clone(&self.live);
        self.bind.button_press(
            b,
            Rc::new(move |s, _tx| {
                let st = lens(s);
                st.sync(live.get());
                st.toggle_format();
            }),
        )
    }

    /// Standalone `hex_field`: typing changes the colour without touching the field; Return
    /// tidies and commits a valid code (or reverts invalid input); blur does the same when the
    /// text differs from the current canonical `#rrggbb` code.
    pub(super) fn hex(&self, t: TextInput, lens: LensFn) -> TextInput {
        let typed_lens = Rc::clone(&lens);
        let typed_live = Rc::clone(&self.live);
        let typed_change = self.change.clone();
        let on_type = Rc::new(move |s: &mut Erased, tx: &mut Tx| {
            let next = {
                let Some(parsed) = Hsv::from_hex(&typed_lens(s).text) else { return };
                let cur = typed_live.get();
                let next = parsed.keep_hue(cur);
                if next.hex() == cur.hex() {
                    return;
                }
                next
            };
            typed_live.set(next);
            if let Some(f) = &typed_change {
                f(s, next, tx);
            }
        });

        let make_commit = |force: bool| {
            let lens = Rc::clone(&lens);
            let live = Rc::clone(&self.live);
            let change = self.change.clone();
            let commit = self.commit.clone();
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let cur = live.get();
                let cur_code = cur.hex();
                let parsed = {
                    let edit = lens(s);
                    if !force && edit.text == cur_code {
                        return;
                    }
                    let parsed = Hsv::from_hex(&edit.text).map(|n| n.keep_hue(cur));
                    match parsed {
                        Some(next) => edit.replace_text(next.hex()),
                        None => edit.replace_text(cur_code),
                    }
                    parsed
                };
                if let Some(next) = parsed {
                    live.set(next);
                    if next.hex() != cur.hex()
                        && let Some(f) = &change
                    {
                        f(s, next, tx);
                    }
                    if let Some(f) = &commit {
                        f(s, next, tx);
                    }
                }
            })
        };

        self.bind.hex(t, on_type, make_commit(true), make_commit(false))
    }

    /// Hex field inside `ColorInputState`: keeps `rgb` synced on live valid edits and uses
    /// `HexDraft` so blur commits any edited draft once without double-firing after Return.
    pub(super) fn inputs_hex(&self, t: TextInput, lens: InputsLensFn) -> TextInput {
        let typed_lens = Rc::clone(&lens);
        let typed_live = Rc::clone(&self.live);
        let typed_change = self.change.clone();
        let on_type = Rc::new(move |s: &mut Erased, tx: &mut Tx| {
            let next = {
                let st = typed_lens(s);
                step_hex(&mut st.hex_draft, HexEvent::Edited);
                let Some(parsed) = Hsv::from_hex(&st.hex.text) else { return };
                let cur = typed_live.get();
                let next = parsed.keep_hue(cur);
                if next.hex() == cur.hex() {
                    return;
                }
                st.sync_rgb(next);
                next
            };
            typed_live.set(next);
            if let Some(f) = &typed_change {
                f(s, next, tx);
            }
        });

        let make_commit = |force: bool| {
            let lens = Rc::clone(&lens);
            let live = Rc::clone(&self.live);
            let change = self.change.clone();
            let commit = self.commit.clone();
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let cur = live.get();
                let parsed = {
                    let st = lens(s);
                    if step_hex(&mut st.hex_draft, HexEvent::CommitAsked { force }).is_empty() {
                        return;
                    }
                    let parsed = Hsv::from_hex(&st.hex.text).map(|n| n.keep_hue(cur));
                    match parsed {
                        Some(next) => {
                            let code = next.hex();
                            if st.hex.text != code {
                                st.hex.replace_text(code);
                            }
                            st.sync_rgb(next);
                        }
                        None => st.hex.replace_text(cur.hex()),
                    }
                    step_hex(&mut st.hex_draft, HexEvent::Settled);
                    parsed
                };
                if let Some(next) = parsed {
                    live.set(next);
                    if next.hex() != cur.hex()
                        && let Some(f) = &change
                    {
                        f(s, next, tx);
                    }
                    if let Some(f) = &commit {
                        f(s, next, tx);
                    }
                }
            })
        };

        let on_submit = make_commit(true);
        let on_blur = make_commit(false);
        self.bind.hex_input(t, lens, on_type, on_submit, on_blur)
    }

    pub(super) fn rgb_channel(&self, field: NumberField, lens: InputsLensFn, channel: usize) -> NumberField {
        let change_live = Rc::clone(&self.live);
        let change_cb = self.change.clone();
        let change_inputs = Rc::clone(&lens);
        let on_change: OptNumFn = Rc::new(move |s: &mut Erased, v: Option<f64>, tx: &mut Tx| {
            let Some(v) = v else { return };
            let cur = change_live.get();
            let mut rgb = cur.to_srgb8();
            let ch = clamp_u8(v);
            if rgb[channel] == ch {
                return;
            }
            rgb[channel] = ch;
            let next = Hsv::from_srgb8(rgb).keep_hue(cur);
            change_live.set(next);
            change_inputs(s).sync_hex(next);
            if let Some(f) = &change_cb {
                f(s, next, tx);
            }
        });

        let commit_live = Rc::clone(&self.live);
        let commit_cb = self.commit.clone();
        let commit_inputs = Rc::clone(&lens);
        let on_commit: OptNumFn = Rc::new(move |s: &mut Erased, v: Option<f64>, tx: &mut Tx| {
            let Some(v) = v else { return };
            let cur = commit_live.get();
            let mut rgb = cur.to_srgb8();
            rgb[channel] = clamp_u8(v);
            let next = if rgb == cur.to_srgb8() { cur } else { Hsv::from_srgb8(rgb).keep_hue(cur) };
            commit_live.set(next);
            commit_inputs(s).sync_hex(next);
            if let Some(f) = &commit_cb {
                f(s, next, tx);
            }
        });

        self.bind.number_field(field, lens, channel, on_change, on_commit)
    }
}

