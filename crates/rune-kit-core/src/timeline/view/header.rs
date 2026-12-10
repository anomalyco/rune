//! Default fixed track header: tone swatch, name, and lock / mute / solo flags.

use rune::{El, el, row, text};

use crate::Kit;
use crate::timeline::paint::TimelineTheme;
use crate::timeline::types::TimelineTrack;

pub(super) fn default_track_header(track: &TimelineTrack, theme: TimelineTheme, k: &Kit) -> El {
    let accent = theme.marker_tone(track.tone);
    let mut header = row()
        .w_full()
        .h_full()
        .px(8.0)
        .gap(6.0)
        .items_center()
        .justify_between()
        .child(
            row()
                .gap(6.0)
                .items_center()
                .min_w(0.0)
                .grow(1.0)
                .child(el().size(3.0, 18.0).radius(1.5).fill(accent).shrink())
                .child(
                    text(track.name.clone())
                        .font(k.ty.small_medium)
                        .color(if track.locked { k.c.text_muted } else { k.c.text_base })
                        .truncate(),
                ),
        );

    let flags = match (track.locked, track.muted, track.solo) {
        (false, false, false) => "",
        (true, false, false) => "L",
        (false, true, false) => "M",
        (false, false, true) => "S",
        (true, true, false) => "LM",
        (true, false, true) => "LS",
        (false, true, true) => "MS",
        (true, true, true) => "LMS",
    };
    if !flags.is_empty() {
        header = header.child(text(flags).font(k.ty.mono).color(k.c.text_faint).shrink());
    }
    header
}
