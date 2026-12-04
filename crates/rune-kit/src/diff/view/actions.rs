//! Gutter drag state and event handlers for line selection, comments, gap expansion, and file collapse.

use rune::Phase;

use super::*;

#[derive(Clone, Copy)]
pub(super) struct GutterDrag {
    pub(super) file: usize,
    pub(super) at: LineRef,
    pub(super) side: Side,
    pub(super) unified: bool,
    pub(super) row_at: u32,
}

pub(super) fn number_drag(st: &mut DiffState, d: &Drag, tx: &Tx, drag: GutterDrag) -> Option<Option<LineRange>> {
    let GutterDrag { file: f, at, side, unified, row_at } = drag;
    match d.phase {
        Phase::Down => {
            st.press_line(f, at, tx.mods().shift);
            None
        }
        Phase::Move => {
            let r = st.row_from(row_at, d.y)?;
            let r = st.rows[r as usize];
            if r.file() != f {
                return None;
            }
            // Unified rows hold one side or both: keep to the pressed side where it can.
            let to = st.row_line(r, side).map(|n| LineRef::new(side, n)).or_else(|| {
                let other = if side == Side::Old { Side::New } else { Side::Old };
                unified.then(|| st.row_line(r, other).map(|n| LineRef::new(other, n))).flatten()
            });
            if let Some(to) = to {
                st.drag_to(f, to);
            }
            None
        }
        Phase::Up => {
            if d.cancelled() {
                st.cancel_line();
                return None;
            }
            Some(st.release_line())
        }
    }
}

pub(super) fn comment_lines(st: &DiffState, f: usize, at: LineRef) -> LineRange {
    match st.selection() {
        Some(sel) if sel.file == f && st.contains(&sel, at) => sel,
        _ => LineRange::line(f, at),
    }
}

pub(super) fn expand_ends(st: &mut DiffState, f: usize, gap: usize, first: bool, last: bool) {
    let ends: &[Expand] = match (first, last) {
        (true, _) => &[Expand::Up],
        (_, true) => &[Expand::Down],
        _ => &[Expand::Down, Expand::Up],
    };
    for &how in ends {
        st.expand(f, gap, how);
    }
}

pub(super) fn toggle_file(st: &mut DiffState, f: usize, sticky: bool, tx: &mut Tx) -> Option<bool> {
    if f >= st.files().len() {
        return None;
    }
    let expanded = st.collapsed(f);
    st.set_collapsed(f, !expanded);
    if sticky {
        st.scroll_to_file(f, tx);
    }
    Some(expanded)
}

/// An annotation's widget, keyed by its id so it keeps its state as rows come and go.
pub(super) fn note(el: El, a: &Annotation) -> El {
    col().key(format!("a.{}", a.id)).w_full().child(el)
}
