//! Per-render memo base digest ([`Renderer`] and [`Markdown`] config hashed once per
//! `with_renderer` scope) and the test-only block build counters.

use std::cell::Cell;
use std::hash::Hash;

use super::super::Markdown;
use super::super::render::Renderer;
use super::PairHasher;

rune_core::tls::thread_local! {
    // Scoped synchronous build cursor restored on `Drop` by `with_renderer`; never persists past a render.
    static BASE: Cell<Option<(usize, (u64, u64))>> = const { Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    static BLOCK_BUILDS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(in crate::markdown) fn reset_block_builds() { BLOCK_BUILDS.set(0); }
#[cfg(test)]
pub(in crate::markdown) fn block_builds() -> usize { BLOCK_BUILDS.get() }
#[inline]
pub(in crate::markdown) fn note_block_build() {
    #[cfg(test)]
    BLOCK_BUILDS.set(BLOCK_BUILDS.get() + 1);
}
#[inline]
#[cfg_attr(not(test), allow(unused_variables))]
pub(in crate::markdown) fn note_block_builds(n: usize) {
    #[cfg(test)]
    BLOCK_BUILDS.set(BLOCK_BUILDS.get() + n);
}

pub(in crate::markdown) fn with_renderer<R>(r: &Renderer<'_>, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<(usize, (u64, u64))>);
    impl Drop for Reset { fn drop(&mut self) { BASE.set(self.0); } }
    let _reset = Reset(BASE.replace(Some((std::ptr::from_ref(r).addr(), compute_base(r)))));
    f()
}

/// Compiler-checked destructuring of every [`Renderer`] and [`Markdown`] field: adding one fails
/// to compile here until it is either hashed in the base or guarded per block/link below.
fn compute_base(r: &Renderer<'_>) -> (u64, u64) {
    let Renderer {
        cfg, tail_para_closed: _, s, sources: _, source_base: _, next_source: _, next_diff: _, tasks: _, task_base: _, next_task: _, list_numbers: _,
        current_block_key: _, current_top_block: _, doc_id, fence_doc: _, verified_stream: _, code_frame: _, block_tables: _, table_wire: _, active_table: _, trailing_last_line: _, flow: _,
        settled_greedy_tail: _, allow_inner_memo: _, pad_cache: _, code_cell_tpl: _,
    } = r;
    let Markdown {
        // Stable block paths and `on_visible_blocks` affect only outer containers, never a cached block.
        stable_block_paths: _, on_visible_blocks: _, on_visible_blocks_key: _,
        src: _, key: _, stream_key: _, style: _, block_keys: _, highlights, dialect, input_transform: _, reveal, reveal_unit, reveal_caret: _, streaming, streaming_motion, windowed,
        on_link: _, on_link_call: _, on_highlight, on_link_secondary: _, on_link_hover: _, link_keys, link_menu, link_look: _, link_help: _,
        on_task: _, tasks_read_only, link_ring: _, link_targets: _, code_link: _, text_links: _, inline_text, inline_text_key: _, selectable, drag_selection, word_at, copy_source: _, copy_source_with: _, copy_html: _, mono_tab_columns,
        scroll_wide, wrap_code: _, wrap_anywhere, word_break, tentative: _, highlighter: _,
        renderers: _, diagram_frame: _, diagram_frame_key: _,
        code_frame: _, code_frame_key: _, diff_frame: _, code_wrap: _, code_wrap_key: _,
        quote_frame: _, alert_title: _, alert_title_key: _, details: _, table_frame: _, table_header_cell: _, table_frame_key: _, table_collapsed: _, table_column_hidden: _, table_state_key: _, link_favicon: _, link_mark: _, link_pill: _, emoji: _, images: _, on_image: _, missing_image,
        trailing_last_line: _, justify, reveal_lines, heading_level_offset, preserve_list_numbers,
    } = *cfg;
    let mut h = PairHasher::new();
    // `InlineTextCtx::style()` exposes `text_width` to memoizable `on_inline_text` callbacks.
    super::super::style::hash::hash_style(*s, inline_text.is_some(), &mut h);
    (
        highlights,
        reveal.to_bits(),
        *reveal_unit,
        *dialect,
        [*streaming, *streaming_motion, *windowed, *tasks_read_only, *selectable, *drag_selection, *scroll_wide, *wrap_anywhere, *link_menu, *justify, *preserve_list_numbers],
        if *windowed { *doc_id } else { None },
        reveal_lines.map(f32::to_bits),
        *missing_image,
        *mono_tab_columns,
        *word_break,
        *heading_level_offset,
    ).hash(&mut h);
    word_at.as_ref().map(|w| w.type_id).hash(&mut h);
    on_highlight.as_ref().map(|w| (w.type_id, link_keys.on_highlight)).hash(&mut h);
    r.hash_inline_text_meta(&mut h);
    h.finish128()
}

impl Renderer<'_> {
    pub(in crate::markdown) fn base_hash(&self) -> (u64, u64) {
        let addr = std::ptr::from_ref(self).addr();
        match BASE.get() {
            Some((a, d)) if a == addr => d,
            _ => compute_base(self),
        }
    }
}
