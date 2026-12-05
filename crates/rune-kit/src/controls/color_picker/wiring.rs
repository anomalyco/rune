//! Event wiring for [`super::ColorPicker`]: bridges headless plane/hue/swatch emissions into hex
//! & RGB input syncing and attaches format-switcher, hex, and RGB channel field handlers.

use std::cell::Cell;
use std::rc::Rc;

use rune::{StateAccess, Tx};
use rune_headless::ColorOutcome;

use super::bind::{Bind, ChangeFn, Erased, InputsLensFn, LensFn, OptNumFn};
use super::input::{HexEvent, clamp_u8, step_hex};
use super::{ColorPicker, Hsv};
use crate::{Button, NumberField, TextInput};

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
    /// Unified emitter attached to [`rune_headless::ColorPicker::on_hsv_event`]: syncs value
    /// fields, fires `on_change`, and fires `on_commit` or `on_cancel` according to `outcome`.
    pub(super) fn hsv_emitter(&self) -> impl Fn(StateAccess<'_>, Hsv, ColorOutcome, &mut Tx) + 'static {
        let bind = Rc::clone(&self.bind);
        let change = self.change.clone();
        let commit = self.commit.clone();
        let cancel = self.cancel.clone();
        let lens = self.lens.clone();
        let inputs_lens = self.inputs_lens.clone();
        let live = Rc::clone(&self.live);
        move |access, hsv, outcome, tx| {
            live.set(hsv);
            bind.with_state(access, &mut |s| {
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
                    ColorOutcome::Live => {}
                    ColorOutcome::Commit => {
                        if let Some(f) = &commit {
                            f(s, hsv, tx);
                        }
                    }
                    ColorOutcome::Cancel => {
                        if let Some(f) = &cancel {
                            f(s, hsv, tx);
                        }
                    }
                }
            });
        }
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