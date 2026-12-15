//! Arrow-key steps in visual order and Home/End targets on a [`TextEdit`].

use super::*;

impl TextEdit {
    /// Where Left (Right when `right`) moves the caret, by a character or a `word`, when the
    /// text moves visually (`CaretMotion`): across the line as it's drawn, and at the line's
    /// edge on the way its paragraph runs, so Left leaves a right-to-left line forward. `None`
    /// when it moves by the logical order.
    pub(super) fn visual_step_on(&self, layout: Option<TextFlow<'_>>, right: bool, word: bool, platform: KeyPlatform) -> Option<(usize, Affinity)> {
        use crate::caret_motion::{Arrow, Landing, visual_in};
        let arrow = match (right, word) {
            (false, false) => Arrow::Left,
            (true, false) => Arrow::Right,
            (false, true) => Arrow::WordLeft,
            (true, true) => Arrow::WordRight,
        };
        let l = layout?;
        let hidden = self.is_masked();
        let cur_disp = self.display_index(self.focus);
        let (landing, flow) = visual_in(l, cur_disp, self.affinity, arrow, hidden)?;
        Some(match landing {
            // Off macOS a word forward goes on past the spaces after it, as Chromium's lands at the
            // next word's start: to the right where the text runs left to right (Ctrl+Right), to
            // the left where it runs right to left (Ctrl+Left).
            Landing::At(mut j, mut side) if word && !platform.mac() => {
                let step = if right { Arrow::Right } else { Arrow::Left };
                while crate::caret_motion::space_ahead(l, j, side, right)
                    && let Some((Landing::At(k, s), _)) = visual_in(l, j, side, step, hidden)
                {
                    (j, side) = (k, s);
                }
                (self.model_index_stepping(j, j >= cur_disp), side)
            }
            Landing::At(j, side) => (self.model_index_stepping(j, j >= cur_disp), side),
            Landing::Edge => {
                let forward = right == (flow == Flow::Ltr);
                let i = match (forward, word) {
                    (true, false) => self.next_visible_char(self.focus),
                    (true, true) => self.next_word_on(self.focus, platform),
                    (false, false) => self.prev_visible_char(self.focus),
                    (false, true) => self.prev_word(self.focus),
                };
                (i, Affinity::Downstream)
            }
        })
    }

    /// Target byte offset and caret affinity for `Key::Home` (`!end`) or `Key::End` (`end`) with
    /// modifiers `m` on `macos`: document start/end by default on macOS, or visual line start/end
    /// when `line_home_end` is enabled and neither Cmd nor Ctrl is held.
    pub(crate) fn home_end_target_with_affinity(
        &self,
        layout: Option<TextFlow<'_>>,
        end: bool,
        m: Mods,
        macos: bool,
    ) -> (usize, Affinity) {
        if crate::caret_motion::home_end_is_doc(m, macos, self.line_home_end) {
            (if end { self.text.len() } else { 0 }, Affinity::Downstream)
        } else {
            self.line_edge_with_affinity(layout, end)
        }
    }

    #[cfg(test)]
    pub(crate) fn home_end_target(&self, layout: Option<TextFlow<'_>>, end: bool, m: Mods, macos: bool) -> usize {
        self.home_end_target_with_affinity(layout, end, m, macos).0
    }

    pub(crate) fn line_edge(&self, layout: Option<TextFlow<'_>>, end: bool) -> usize {
        self.line_edge_with_affinity(layout, end).0
    }

    pub(crate) fn line_edge_with_affinity(
        &self,
        layout: Option<TextFlow<'_>>,
        end: bool,
    ) -> (usize, Affinity) {
        if self.is_masked() {
            return (if end { self.text.len() } else { 0 }, Affinity::Downstream);
        }
        if let Some(l) = layout {
            let (d, side) = l.line_edge_with_affinity(
                self.display_index(self.focus),
                rune_text::affinity_to_parley(self.affinity),
                end,
            );
            return (self.model_index(d), rune_text::affinity_from_parley(side));
        }
        let byte = if self.has_display_transforms() {
            let disp = self.display_plain();
            let d = self.transform_model_to_display(self.focus);
            self.transform_display_to_model(str_line_edge(&disp, d, end))
        } else {
            str_line_edge(&self.text, self.focus, end)
        };
        (byte, Affinity::Downstream)
    }
}
