//! Event wiring for [`super::ColorPicker`]: bridges headless plane/hue/swatch emissions into hex
//! & RGB input syncing and attaches format-switcher, hex, and RGB channel field handlers.

use std::cell::Cell;
use std::rc::Rc;

use rune::{EditLens, StateAccess, Tx, TxHandler};
use rune_headless::{ColorOutcome, Lens, Notify, NumberFieldLens, NumberFieldValueHandler};

use super::input::{HexEvent, clamp_u8, step_hex};
use super::{ColorInputState, ColorPicker, Hsv};
use crate::{Button, NumberField, TextInput};

pub(super) type ChangeFn = Notify<Hsv>;
pub(super) type InputsLens = Lens<ColorInputState>;

pub(super) fn pin_lens<T, F: for<'a> Fn(StateAccess<'a>) -> &'a mut T + 'static>(f: F) -> F {
    f
}

/// The handlers of one build: what changes the colour, and the colour last emitted in this frame.
pub(super) struct Wiring {
    pub(super) live: Rc<Cell<Hsv>>,
    pub(super) change: Option<ChangeFn>,
    pub(super) commit: Option<ChangeFn>,
    pub(super) cancel: Option<ChangeFn>,
    pub(super) lens: Option<EditLens>,
    pub(super) inputs_lens: Option<InputsLens>,
}

impl Wiring {
    /// Unified emitter attached to [`rune_headless::ColorPicker::on_hsv_event`]: syncs value
    /// fields, fires `on_change`, and fires `on_commit` or `on_cancel` according to `outcome`.
    pub(super) fn hsv_emitter(&self) -> impl Fn(StateAccess<'_>, Hsv, ColorOutcome, &mut Tx) + 'static {
        let change = self.change.clone();
        let commit = self.commit.clone();
        let cancel = self.cancel.clone();
        let lens = self.lens.clone();
        let inputs_lens = self.inputs_lens.clone();
        let live = Rc::clone(&self.live);
        move |mut s, hsv, outcome, tx| {
            live.set(hsv);
            if let Some(lens) = &lens
                && let Some(edit) = lens.try_call(s.reborrow())
            {
                ColorPicker::sync_hex(edit, hsv);
            }
            if let Some(inputs_lens) = &inputs_lens {
                inputs_lens(s.reborrow()).sync(hsv);
            }
            if let Some(f) = &change {
                f(s.reborrow(), hsv, tx);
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
        }
    }

    pub(super) fn format_toggle(&self, b: Button, lens: InputsLens) -> Button {
        let live = Rc::clone(&self.live);
        b.on_press_handler(TxHandler::from_erased(move |s, _tx| {
            let st = lens(s);
            st.sync(live.get());
            st.toggle_format();
        }))
    }

    /// Standalone `hex_field`: typing changes the colour without touching the field; Return
    /// tidies and commits a valid code (or reverts invalid input); blur does the same when the
    /// text differs from the current canonical `#rrggbb` code.
    pub(super) fn hex(&self, t: TextInput, lens: EditLens) -> TextInput {
        let typed_lens = lens.clone();
        let typed_live = Rc::clone(&self.live);
        let typed_change = self.change.clone();
        let on_type = TxHandler::from_erased(move |mut s, tx| {
            let next = {
                let Some(edit) = typed_lens.try_call(s.reborrow()) else {
                    return;
                };
                let Some(parsed) = Hsv::from_hex(&edit.text) else {
                    return;
                };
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
            let lens = lens.clone();
            let live = Rc::clone(&self.live);
            let change = self.change.clone();
            let commit = self.commit.clone();
            TxHandler::from_erased(move |mut s, tx| {
                let cur = live.get();
                let cur_code = cur.hex();
                let parsed = {
                    let Some(edit) = lens.try_call(s.reborrow()) else {
                        return;
                    };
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
                        f(s.reborrow(), next, tx);
                    }
                    if let Some(f) = &commit {
                        f(s, next, tx);
                    }
                }
            })
        };

        let on_submit = make_commit(true);
        let on_blur = make_commit(false);
        t.on_edit_lens(lens)
            .on_change_handler(on_type)
            .on_submit_handler(on_submit)
            .on_blur_handler(on_blur)
    }

    /// Hex field inside `ColorInputState`: keeps `rgb` synced on live valid edits and uses
    /// `HexDraft` so blur commits any edited draft once without double-firing after Return.
    pub(super) fn inputs_hex(&self, t: TextInput, lens: InputsLens) -> TextInput {
        let typed_lens = Rc::clone(&lens);
        let typed_live = Rc::clone(&self.live);
        let typed_change = self.change.clone();
        let on_type = TxHandler::from_erased(move |mut s, tx| {
            let next = {
                let st = typed_lens(s.reborrow());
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
            TxHandler::from_erased(move |mut s, tx| {
                let cur = live.get();
                let parsed = {
                    let st = lens(s.reborrow());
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
                        f(s.reborrow(), next, tx);
                    }
                    if let Some(f) = &commit {
                        f(s, next, tx);
                    }
                }
            })
        };

        let on_submit = make_commit(true);
        let on_blur = make_commit(false);
        let edit_lens = EditLens::from_erased(pin_lens(move |s| &mut lens(s).hex));
        t.on_edit_lens(edit_lens)
            .on_change_handler(on_type)
            .on_submit_handler(on_submit)
            .on_blur_handler(on_blur)
    }

    pub(super) fn rgb_channel(&self, field: NumberField, lens: InputsLens, channel: usize) -> NumberField {
        let change_live = Rc::clone(&self.live);
        let change_cb = self.change.clone();
        let change_inputs = Rc::clone(&lens);
        let on_change = NumberFieldValueHandler::from_erased(move |mut s, v, tx| {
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
            change_inputs(s.reborrow()).sync_hex(next);
            if let Some(f) = &change_cb {
                f(s, next, tx);
            }
        });

        let commit_live = Rc::clone(&self.live);
        let commit_cb = self.commit.clone();
        let commit_inputs = Rc::clone(&lens);
        let on_commit = NumberFieldValueHandler::from_erased(move |mut s, v, tx| {
            let Some(v) = v else { return };
            let cur = commit_live.get();
            let mut rgb = cur.to_srgb8();
            rgb[channel] = clamp_u8(v);
            let next = if rgb == cur.to_srgb8() { cur } else { Hsv::from_srgb8(rgb).keep_hue(cur) };
            commit_live.set(next);
            commit_inputs(s.reborrow()).sync_hex(next);
            if let Some(f) = &commit_cb {
                f(s, next, tx);
            }
        });

        let nf_lens = NumberFieldLens::from_erased(pin_lens(move |s| &mut lens(s).rgb[channel]));
        field
            .on_edit_lens(nf_lens)
            .on_change_handler(on_change)
            .on_commit_handler(on_commit)
    }
}
