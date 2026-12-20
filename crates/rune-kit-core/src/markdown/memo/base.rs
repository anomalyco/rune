//! Per-render memo base digest ([`Renderer`] and [`Markdown`] config hashed once per
//! `with_renderer` scope) and the test-only block build counters.

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::hash::Hash;

use super::super::Markdown;
use super::super::render::Renderer;
use super::PairHasher;

struct BaseEntry {
    addr: usize,
    digest: (u64, u64),
    block: PairHasher,
    item: PairHasher,
    table_row: PairHasher,
}

#[inline]
fn seeded_tag(tag: u8, digest: (u64, u64)) -> PairHasher {
    let mut h = PairHasher::new();
    (tag, digest).hash(&mut h);
    h
}

impl BaseEntry {
    fn new(r: &Renderer<'_>) -> Self {
        let digest = compute_base(r);
        Self {
            addr: std::ptr::from_ref(r).addr(),
            digest,
            block: seeded_tag(1, digest),
            item: seeded_tag(2, digest),
            table_row: seeded_tag(4, digest),
        }
    }
}

rune_core::tls::thread_local! {
    // Scoped synchronous build cursor restored on `Drop` by `with_renderer`; never persists past a render.
    static BASE: RefCell<Option<BaseEntry>> = const { RefCell::new(None) };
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
    struct Reset(Option<BaseEntry>);
    impl Drop for Reset {
        fn drop(&mut self) {
            BASE.with_borrow_mut(|slot| *slot = self.0.take());
        }
    }
    let entry = BaseEntry::new(r);
    let _reset = Reset(BASE.with_borrow_mut(|slot| slot.replace(entry)));
    f()
}

/// Compiler-checked destructuring of every [`Renderer`] and [`Markdown`] field: adding one fails
/// to compile here until it is either hashed in the base or guarded per block/link below.
fn compute_base(r: &Renderer<'_>) -> (u64, u64) {
    let Renderer {
        cfg, tail_para_closed: _, s, sources: _, source_base: _, next_source: _, next_diff: _, tasks: _, task_base: _, next_task: _,
        current_block_key: _, current_top_block: _, doc_id, fence_doc: _, verified_stream: _, code_frame: _, trailing_last_line: _, flow: _,
        settled_greedy_tail: _, pad_cache: _, code_tpl_cache: _,
    } = r;
    let Markdown {
        // Stable block paths change only the outer groups, never a cached block.
        stable_block_paths: _,
        src: _, key: _, stream_key: _, style: _, block_keys: _, highlights, dialect, input_transform: _, reveal, reveal_unit, reveal_caret: _, streaming, streaming_motion, windowed,
        on_link: _, on_link_secondary: _, on_link_hover: _, link_keys: _, link_menu, link_look: _, link_help: _,
        on_task: _, tasks_read_only, link_ring: _, link_targets: _, code_link: _, text_links: _, inline_text, inline_text_key: _, selectable, copy_source: _, copy_html: _, mono_tab_columns,
        scroll_wide, wrap_code: _, wrap_anywhere, tentative: _, highlighter: _,
        renderers: _, diagram_frame: _, diagram_frame_key: _,
        code_frame: _, code_frame_key: _, diff_frame: _, code_wrap: _, code_wrap_key: _,
        quote_frame: _, link_favicon: _, link_pill: _, emoji: _, images: _, on_image: _, missing_image,
        trailing_last_line: _, justify, reveal_lines, heading_level_offset,
    } = *cfg;
    let mut h = PairHasher::new();
    // `InlineTextCtx::style()` exposes `text_width` to memoizable `on_inline_text` callbacks.
    super::super::style::hash::hash_style(*s, inline_text.is_some(), &mut h);
    (
        highlights,
        reveal.to_bits(),
        *reveal_unit,
        *dialect,
        [*streaming, *streaming_motion, *windowed, *tasks_read_only, *selectable, *scroll_wide, *wrap_anywhere, *link_menu, *justify],
        if *windowed { *doc_id } else { None },
        reveal_lines.map(f32::to_bits),
        *missing_image,
        *mono_tab_columns,
        *heading_level_offset,
    ).hash(&mut h);
    r.hash_inline_text_meta(&mut h);
    h.finish128()
}

impl Renderer<'_> {
    pub(in crate::markdown) fn base_hash(&self) -> (u64, u64) {
        let addr = std::ptr::from_ref(self).addr();
        BASE.with_borrow(|slot| slot.as_ref().filter(|e| e.addr == addr).map(|e| e.digest))
            .unwrap_or_else(|| compute_base(self))
    }

    #[inline]
    pub(in crate::markdown) fn block_hasher(&self) -> PairHasher {
        let addr = std::ptr::from_ref(self).addr();
        BASE.with_borrow(|slot| slot.as_ref().filter(|e| e.addr == addr).map(|e| e.block.clone()))
            .unwrap_or_else(|| seeded_tag(1, compute_base(self)))
    }

    #[inline]
    pub(in crate::markdown) fn item_hasher(&self) -> PairHasher {
        let addr = std::ptr::from_ref(self).addr();
        BASE.with_borrow(|slot| slot.as_ref().filter(|e| e.addr == addr).map(|e| e.item.clone()))
            .unwrap_or_else(|| seeded_tag(2, compute_base(self)))
    }

    #[inline]
    pub(in crate::markdown) fn table_row_hasher(&self) -> PairHasher {
        let addr = std::ptr::from_ref(self).addr();
        BASE.with_borrow(|slot| slot.as_ref().filter(|e| e.addr == addr).map(|e| e.table_row.clone()))
            .unwrap_or_else(|| seeded_tag(4, compute_base(self)))
    }
}
