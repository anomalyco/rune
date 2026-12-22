//! Headless tests for endpoint-based document copy (`El::virtual_document_copy`,
//! `VirtualDocumentCopyRange`, `VirtualDocumentEndpoint`, `Tx::virtual_document_selection`,
//! `SelectionChange::virtual_document_selection`, and `Runtime::virtual_document_selection`).
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::runtime::ElementInfo;
use crate::{
    Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, PhysicalInput, Runtime, ScrollSpec, TextStyle,
    VirtualDocumentCopyRange, col, row, text,
};

const ROW_H: f32 = 24.0;

fn mono() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(20.0)
}

fn tick<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(1.0 / 60.0);
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..20 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn command<S: 'static>(rt: &mut Runtime<S>, c: char) {
    rt.key(KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } });
    tick(rt);
}

fn find_path<S: 'static>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element {suffix}"))
}

fn glyphs_at<S: 'static>(rt: &Runtime<S>, suffix: &str) -> Vec<(f32, f32)> {
    let e = find_path(rt, suffix);
    let sn = rt.spatial_nodes();
    let mut out: Vec<(f32, f32)> = rt
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
        .map(|i| {
            let off = sn.get(usize::from(i.spatial_id())).map_or([0.0, 0.0], |n| n.offset);
            ((i.rect[0] + off[0] + i.rect[2] / 2.0) / 2.0, (i.rect[1] + off[1] + i.rect[3] / 2.0) / 2.0)
        })
        .filter(|&(x, y)| {
            x >= e.rect[0] && x <= e.rect[0] + e.rect[2] && y >= e.rect[1] && y <= e.rect[1] + e.rect[3]
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

fn before(g: (f32, f32)) -> (f32, f32) {
    (g.0 - 3.0, g.1)
}

fn primary_text<S: 'static>(rt: &mut Runtime<S>) -> Option<String> {
    if !std::mem::take(&mut rt.core_mut().edit.primary.claim) {
        return None;
    }
    rt.core_mut().edit.primary.wanted = true;
    let (core, mut app) = rt.split_mut();
    core.serve_primary(&mut app);
    core.edit.primary.served.take().filter(|t| !t.is_empty())
}

/// Shared backing document where each line has fixed width so byte offsets slice in O(1).
struct DocBuffer {
    lines: Vec<String>,
    line_starts: Vec<usize>,
    raw: String,
}

impl DocBuffer {
    fn new(count: usize, pad_bytes: usize) -> Self {
        let pad = "x".repeat(pad_bytes);
        let mut lines = Vec::with_capacity(count);
        let mut line_starts = Vec::with_capacity(count);
        let mut raw = String::with_capacity(count * (pad_bytes + 18));
        for i in 0..count {
            line_starts.push(raw.len());
            let line = if pad.is_empty() {
                format!("line-{i:05}: hello world")
            } else {
                format!("line-{i:05}:{pad}")
            };
            raw.push_str(&line);
            if i + 1 < count {
                raw.push('\n');
            }
            lines.push(line);
        }
        Self { lines, line_starts, raw }
    }

    fn slice(&self, range: &VirtualDocumentCopyRange) -> Option<String> {
        let s = range.start();
        let e = range.end();
        let a = self.line_starts.get(s.row_index())?.checked_add(s.byte_offset())?;
        let b = self.line_starts.get(e.row_index())?.checked_add(e.byte_offset())?;
        self.raw.get(a..b).map(str::to_owned)
    }
}

struct DocState {
    doc: Rc<DocBuffer>,
    keys: Vec<String>,
    revision: u64,
    built_rows: Rc<Cell<usize>>,
    copy_calls: Rc<Cell<usize>>,
    last_range: Rc<RefCell<Option<VirtualDocumentCopyRange>>>,
    decline_copy: bool,
    with_selection_copy: bool,
    provider_on_ancestor: bool,
    with_header: bool,
    with_inner_row_copy: bool,
    root_is_text: bool,
    watch_changes: bool,
    change_events: Vec<(bool, bool, Option<VirtualDocumentCopyRange>)>,
    seen_tx_range: Option<VirtualDocumentCopyRange>,
    seen_tx_text: Option<(String, bool)>,
}

impl DocState {
    fn new(count: usize, pad_bytes: usize) -> Self {
        let doc = Rc::new(DocBuffer::new(count, pad_bytes));
        let keys = (0..count).map(|i| format!("chunk-{i}")).collect();
        Self {
            doc,
            keys,
            revision: 1,
            built_rows: Rc::new(Cell::new(0)),
            copy_calls: Rc::new(Cell::new(0)),
            last_range: Rc::new(RefCell::new(None)),
            decline_copy: false,
            with_selection_copy: false,
            provider_on_ancestor: false,
            with_header: false,
            with_inner_row_copy: false,
            root_is_text: true,
            watch_changes: false,
            change_events: Vec::new(),
            seen_tx_range: None,
            seen_tx_text: None,
        }
    }

    fn reset_counters(&self) {
        self.built_rows.set(0);
        self.copy_calls.set(0);
    }
}

fn doc_view(s: &DocState, _: &mut Cx<DocState>) -> El {
    let built_rows = s.built_rows.clone();
    let root_is_text = s.root_is_text;
    let with_inner_row_copy = s.with_inner_row_copy;
    let doc = s.doc.clone();
    let copy_calls = s.copy_calls.clone();
    let last_range = s.last_range.clone();
    let decline = s.decline_copy;
    let rev = s.revision;

    let provider = move |range: &VirtualDocumentCopyRange| -> Option<String> {
        copy_calls.set(copy_calls.get() + 1);
        *last_range.borrow_mut() = Some(range.clone());
        if decline {
            return None;
        }
        doc.slice(range)
    };

    let mut list = col()
        .key("timeline")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.keys.len(),
            ROW_H,
            |s: &DocState, i| s.keys[i].as_str().into(),
            move |s: &DocState, i| {
                built_rows.set(built_rows.get() + 1);
                let line = s.doc.lines[i].as_str();
                if root_is_text {
                    let mut t = text(line).font(mono()).w_full().h(ROW_H).selectable(true);
                    if with_inner_row_copy && i == 1 {
                        t = t.selection_copy(|sel| Some(format!("INNER:{}", sel.text())));
                    }
                    t
                } else {
                    let head = text(format!("H{i:02}")).key("head").font(mono()).w(60.0).selectable(true);
                    let body = text(line).key("body").font(mono()).w_full().selectable(true);
                    let cells = row().key("cells").w_full().children([head, body]);
                    let mut r = col().w_full().h(ROW_H).child(cells);
                    if with_inner_row_copy && i == 1 {
                        r = r.selection_copy(|sel| Some(format!("INNER:{}", sel.text())));
                    }
                    r
                }
            },
        );

    if !s.provider_on_ancestor {
        list = list.selection_group(true).virtual_document_copy(rev, provider);
        if s.with_selection_copy {
            list = list.selection_copy(|sel| Some(format!("FALLBACK:{}", sel.text())));
        }
        if s.watch_changes {
            list = list.on_selection_change(|s: &mut DocState, change, _| {
                s.change_events.push((
                    change.started(),
                    change.cleared(),
                    change.virtual_document_selection().cloned(),
                ));
            });
        }
        return col().w_full().h_full().child(
            col().key("scroll").w_full().grow(1.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
        );
    }

    let mut wrapper = col().key("doc-wrap").w_full().selection_group(true).virtual_document_copy(rev, provider);
    if s.with_selection_copy {
        wrapper = wrapper.selection_copy(|sel| Some(format!("FALLBACK:{}", sel.text())));
    }
    if s.watch_changes {
        wrapper = wrapper.on_selection_change(|s: &mut DocState, change, _| {
            s.change_events.push((
                change.started(),
                change.cleared(),
                change.virtual_document_selection().cloned(),
            ));
        });
    }
    if s.with_header {
        wrapper = wrapper.child(text("HEADER").key("hdr").font(mono()).w_full().h(ROW_H).selectable(true));
    }
    wrapper = wrapper.child(list);

    col().w_full().h_full().child(
        col().key("scroll").w_full().grow(1.0).scroll(ScrollSpec { stick_bottom: false }).child(wrapper),
    )
}

fn spawn(state: DocState) -> Runtime<DocState> {
    let mut rt = Runtime::new(state, doc_view, (800.0, 240.0), Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt.state.reset_counters();
    rt
}

#[test]
fn cmd_a_and_cmd_c_copy_over_12000_rows_and_5_mib_without_building_middle_rows() {
    // 12,000 rows * ~450 bytes ≈ 5.4 MiB: exceeds both MAX_VIRTUAL_COPY_ROWS (10,000) and
    // MAX_VIRTUAL_COPY_BYTES (4 MiB).
    let count = 12_000;
    let state = DocState::new(count, 440);
    assert!(state.doc.raw.len() > 5 * 1024 * 1024);
    let expected_len = state.doc.raw.len();
    let expected_first = state.doc.lines[0].clone();
    let expected_last = state.doc.lines[count - 1].clone();

    let mut rt = spawn(state);
    let clipboard = crate::clipboard::memory();
    rt.use_clipboard(&clipboard);

    // Jump to the middle so neither first nor last row is mounted.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 6_000.0 * ROW_H));
    settle(&mut rt);
    let mounted = rt.commit.virtuals["#0/scroll/timeline"].range.clone();
    assert!(!mounted.contains(&0) && !mounted.contains(&(count - 1)), "mounted: {mounted:?}");
    rt.state.reset_counters();

    // Select all builds only the endpoint rows (row 0 and row count-1), never intermediate rows.
    command(&mut rt, 'a');
    assert_eq!(rt.state.copy_calls.get(), 0, "Cmd+A must not invoke virtual_document_copy eagerly");
    assert!(
        rt.state.built_rows.get() <= 4,
        "Cmd+A built {} rows; must only touch endpoint rows",
        rt.state.built_rows.get()
    );
    rt.state.reset_counters();

    // Ordinary handler turn that ignores tx.text_selection() builds 0 rows and makes 0 copy calls.
    assert!(!rt.update_if(|s, tx| {
        s.seen_tx_range = tx.virtual_document_selection().cloned();
        false
    }));
    assert_eq!(rt.state.built_rows.get(), 0);
    assert_eq!(rt.state.copy_calls.get(), 0);
    let range = rt.state.seen_tx_range.clone().expect("virtual_document_selection present");
    assert_eq!(range.revision(), 1);
    assert_eq!(range.list_path(), "");
    assert!(!range.backward());
    assert_eq!(range.start().row_index(), 0);
    assert_eq!(range.start().row_key(), "chunk-0");
    assert_eq!(range.start().child_path(), "");
    assert_eq!(range.start().byte_offset(), 0);
    assert_eq!(range.end().row_index(), count - 1);
    assert_eq!(range.end().row_key(), format!("chunk-{}", count - 1));
    assert_eq!(range.end().child_path(), "");
    assert_eq!(range.end().byte_offset(), expected_last.len());
    assert_eq!(range.anchor(), range.start());
    assert_eq!(range.focus(), range.end());

    // Cmd+C copies the entire >5 MiB backing buffer with ZERO row builds and ONE provider call.
    command(&mut rt, 'c');
    assert_eq!(rt.state.built_rows.get(), 0, "Cmd+C must not build intermediate virtual rows");
    assert_eq!(rt.state.copy_calls.get(), 1, "Cmd+C should invoke provider exactly once");
    let copied = clipboard.text().expect("clipboard text written");
    assert_eq!(copied.len(), expected_len);
    assert!(copied.starts_with(&expected_first));
    assert!(copied.ends_with(&expected_last));
}

#[test]
fn offscreen_anchor_forward_and_backward_selection_orders_endpoints_without_building_middle() {
    let mut rt = spawn(DocState::new(300, 0));
    let clipboard = crate::clipboard::memory();
    rt.use_clipboard(&clipboard);

    // Anchor inside row 2 ("line-00002: hello world").
    let r2 = glyphs_at(&rt, "chunk-2");
    let p_start = before(r2[11]); // before 'h' in "hello"
    rt.pointer_move(p_start.0, p_start.1);
    rt.pointer_down(p_start.0, p_start.1);
    rt.pointer_up(p_start.0, p_start.1);
    tick(&mut rt);

    // Scroll far down so row 2 unmounts and row 250 is visible.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 248.0 * ROW_H));
    settle(&mut rt);
    let mounted = rt.commit.virtuals["#0/scroll/timeline"].range.clone();
    assert!(!mounted.contains(&2) && mounted.contains(&250), "mounted: {mounted:?}");
    rt.state.reset_counters();

    // Shift-click inside row 250.
    let r250 = glyphs_at(&rt, "chunk-250");
    let p_end = (r250[15].0 + 3.0, r250[15].1);
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_move(p_end.0, p_end.1);
    rt.pointer_down(p_end.0, p_end.1);
    rt.pointer_up(p_end.0, p_end.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    tick(&mut rt);
    assert_eq!(rt.state.copy_calls.get(), 0);
    assert_eq!(rt.state.built_rows.get(), 0);

    command(&mut rt, 'c');
    assert_eq!(rt.state.built_rows.get(), 0, "no intermediate rows built on forward copy");
    let fwd = rt.state.last_range.borrow().clone().expect("forward range");
    assert!(!fwd.backward());
    assert_eq!(fwd.start().row_index(), 2);
    assert_eq!(fwd.start().row_key(), "chunk-2");
    assert_eq!(fwd.end().row_index(), 250);
    assert_eq!(fwd.end().row_key(), "chunk-250");
    assert_eq!(fwd.anchor(), fwd.start());
    assert_eq!(fwd.focus(), fwd.end());
    let expected_fwd = rt.state.doc.slice(&fwd).expect("valid forward slice");
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(expected_fwd.as_str()));

    // Backward selection: anchor at row 250, scroll back up to row 2, Shift-click row 2.
    rt.pointer_move(p_end.0, p_end.1);
    rt.pointer_down(p_end.0, p_end.1);
    rt.pointer_up(p_end.0, p_end.1);
    tick(&mut rt);
    rt.update(|_, tx| tx.scroll_to_y("scroll", 0.0));
    settle(&mut rt);
    rt.state.reset_counters();

    let r2_again = glyphs_at(&rt, "chunk-2");
    let p_start_again = before(r2_again[11]);
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_move(p_start_again.0, p_start_again.1);
    rt.pointer_down(p_start_again.0, p_start_again.1);
    rt.pointer_up(p_start_again.0, p_start_again.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    tick(&mut rt);

    command(&mut rt, 'c');
    assert_eq!(rt.state.built_rows.get(), 0, "no intermediate rows built on backward copy");
    let bwd = rt.state.last_range.borrow().clone().expect("backward range");
    assert!(bwd.backward());
    assert_eq!(bwd.start().row_index(), 2);
    assert_eq!(bwd.end().row_index(), 250);
    assert_eq!(bwd.anchor(), bwd.end());
    assert_eq!(bwd.focus(), bwd.start());
    assert_eq!(bwd.start().byte_offset(), fwd.start().byte_offset());
    assert_eq!(bwd.end().byte_offset(), fwd.end().byte_offset());
    let expected_bwd = rt.state.doc.slice(&bwd).expect("valid backward slice");
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(expected_bwd.as_str()));
}

#[test]
fn nested_child_path_same_row_and_collapsed_caret_behave_cleanly() {
    let mut state = DocState::new(80, 0);
    state.root_is_text = false;
    let mut rt = spawn(state);

    // Collapsed caret yields None and does not invoke virtual_document_copy.
    let g = glyphs_at(&rt, "chunk-1/cells/body");
    rt.pointer_move(before(g[2]).0, before(g[2]).1);
    rt.pointer_down(before(g[2]).0, before(g[2]).1);
    rt.pointer_up(before(g[2]).0, before(g[2]).1);
    tick(&mut rt);
    assert!(rt.virtual_document_selection().is_none());
    assert!(rt.copy_text().is_none());
    assert_eq!(rt.state.copy_calls.get(), 0);

    // Single-text selection inside a nested keyed child reports exact child_path.
    rt.update(|_, tx| tx.select_text("chunk-1/cells/body", 5..10));
    tick(&mut rt);
    let single = rt.virtual_document_selection().expect("single-text range");
    assert_eq!(single.start().row_index(), 1);
    assert_eq!(single.start().row_key(), "chunk-1");
    assert_eq!(single.start().child_path(), "cells/body");
    assert_eq!(single.start().byte_offset(), 5);
    assert_eq!(single.end().child_path(), "cells/body");
    assert_eq!(single.end().byte_offset(), 10);
    assert_eq!(rt.copy_text().as_deref(), Some("00001"));

    // Scrolling that single-text selection offscreen preserves its endpoints and copy output.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 70.0 * ROW_H));
    settle(&mut rt);
    let off = rt.virtual_document_selection().expect("offscreen single-text range");
    assert_eq!(off, single);
    assert_eq!(rt.copy_text().as_deref(), Some("00001"));
}

#[test]
fn tx_text_selection_and_on_selection_change_stay_lazy_until_read() {
    let mut state = DocState::new(200, 0);
    state.watch_changes = true;
    let mut rt = spawn(state);

    rt.update(|_, tx| tx.select_all_text("timeline"));
    tick(&mut rt);
    tick(&mut rt);
    assert_eq!(rt.state.copy_calls.get(), 0, "on_selection_change reading endpoints must not materialize text");
    assert_eq!(rt.state.change_events.len(), 1);
    let (started, cleared, ref watched_range) = rt.state.change_events[0];
    assert!(started && !cleared);
    assert_eq!(watched_range.as_ref().map(|r| (r.start().row_index(), r.end().row_index())), Some((0, 199)));

    // Scrolling does not spuriously re-fire on_selection_change or call the provider.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 100.0 * ROW_H));
    settle(&mut rt);
    assert_eq!(rt.state.change_events.len(), 1);
    assert_eq!(rt.state.copy_calls.get(), 0);
    rt.state.reset_counters();

    // Reading tx.text_selection() materializes ONCE via OnceCell and caches across repeated reads.
    assert!(!rt.update_if(|s, tx| {
        let first = tx.text_selection().expect("lazy text_selection").text().to_owned();
        let second = tx.text_selection().expect("cached text_selection");
        assert_eq!(first, second.text());
        s.seen_tx_text = Some((first, second.truncated()));
        false
    }));
    assert_eq!(rt.state.built_rows.get(), 0);
    assert_eq!(rt.state.copy_calls.get(), 1);
    let (text, truncated) = rt.state.seen_tx_text.clone().expect("seen tx text");
    assert!(!truncated);
    assert_eq!(text, rt.state.doc.raw);

    // Clearing fires cleared=true without calling the provider.
    rt.state.reset_counters();
    rt.update(|_, tx| tx.clear_text_selection());
    tick(&mut rt);
    tick(&mut rt);
    assert_eq!(rt.state.copy_calls.get(), 0);
    assert_eq!(rt.state.change_events.last().map(|&(s, c, _)| (s, c)), Some((false, true)));
}

#[test]
fn returning_none_falls_back_to_selection_copy_or_drawn_text() {
    let mut state = DocState::new(40, 0);
    state.decline_copy = true;
    state.with_selection_copy = true;
    let mut rt = spawn(state);
    rt.update(|_, tx| tx.select_all_text("timeline"));
    tick(&mut rt);

    let copied = rt.copy_text().expect("fallback selection_copy");
    assert_eq!(rt.state.copy_calls.get(), 1);
    assert_eq!(copied, format!("FALLBACK:{}", rt.state.doc.raw));

    // Without selection_copy, falls back to drawn text.
    rt.state.with_selection_copy = false;
    rt.update(|_, _| {});
    tick(&mut rt);
    rt.state.copy_calls.set(0);
    assert_eq!(rt.copy_text().as_deref(), Some(rt.state.doc.raw.as_str()));
    assert_eq!(rt.state.copy_calls.get(), 1);
}

#[test]
fn ancestor_provider_relative_list_path_and_outside_endpoint_fallback() {
    let mut state = DocState::new(50, 0);
    state.provider_on_ancestor = true;
    state.with_header = true;
    let mut rt = spawn(state);

    // Selection inside the virtual list gets relative list_path "timeline".
    rt.update(|_, tx| tx.select_text("chunk-1", 0..4));
    tick(&mut rt);
    let r = rt.virtual_document_selection().expect("inside virtual list");
    assert_eq!(r.list_path(), "timeline");
    assert_eq!(rt.copy_text().as_deref(), Some("line"));
    assert_eq!(rt.state.copy_calls.get(), 1);

    // Select all includes the non-virtual HEADER above the list -> provider does NOT trigger.
    rt.state.copy_calls.set(0);
    rt.update(|_, tx| tx.select_all_text("doc-wrap"));
    tick(&mut rt);
    assert!(rt.virtual_document_selection().is_none());
    let copied = rt.copy_text().expect("stock copy across header + list");
    assert_eq!(rt.state.copy_calls.get(), 0);
    assert!(copied.starts_with("HEADER\nline-00000:"));
}

#[test]
fn inner_mounted_row_selection_copy_wins_over_outer_virtual_document_copy() {
    let mut state = DocState::new(30, 0);
    state.with_inner_row_copy = true;
    let mut rt = spawn(state);

    rt.update(|_, tx| tx.select_text("chunk-1", 0..4));
    tick(&mut rt);
    assert_eq!(rt.copy_text().as_deref(), Some("INNER:line"));
    assert_eq!(rt.state.copy_calls.get(), 0, "inner row selection_copy should run first");
}

#[test]
fn prepend_updates_row_index_and_revision_bump_drops_stale_cross_row_selection() {
    let mut rt = spawn(DocState::new(100, 0));

    // Anchor row 2, Shift-click row 50 (cross-row selection).
    let r2 = glyphs_at(&rt, "chunk-2");
    let p2 = before(r2[5]);
    assert!(p2.0 > 0.0, "anchor point inside row 2: {p2:?}");
    rt.pointer_move(p2.0, p2.1);
    rt.pointer_down(p2.0, p2.1);
    rt.pointer_up(p2.0, p2.1);
    tick(&mut rt);
    rt.update(|_, tx| tx.scroll_to_y("scroll", 48.0 * ROW_H));
    settle(&mut rt);
    let r50 = glyphs_at(&rt, "chunk-50");
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_move(before(r50[4]).0, before(r50[4]).1);
    rt.pointer_down(before(r50[4]).0, before(r50[4]).1);
    rt.pointer_up(before(r50[4]).0, before(r50[4]).1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    tick(&mut rt);
    let initial = rt.virtual_document_selection().expect("selection established before prepend");
    assert_eq!((initial.start().row_index(), initial.end().row_index()), (2, 50));

    // Prepend 3 rows above the selection without bumping revision -> indices shift by +3.
    rt.update(|s, _| {
        let mut new_lines = vec![
            "prep-0".to_owned(),
            "prep-1".to_owned(),
            "prep-2".to_owned(),
        ];
        new_lines.extend(s.doc.lines.iter().cloned());
        let mut line_starts = Vec::with_capacity(new_lines.len());
        let mut raw = String::new();
        for (i, l) in new_lines.iter().enumerate() {
            line_starts.push(raw.len());
            raw.push_str(l);
            if i + 1 < new_lines.len() {
                raw.push('\n');
            }
        }
        s.doc = Rc::new(DocBuffer { lines: new_lines, line_starts, raw });
        s.keys.splice(0..0, ["prep-0".to_owned(), "prep-1".to_owned(), "prep-2".to_owned()]);
    });
    tick(&mut rt);

    let shifted = rt.virtual_document_selection().expect("selection survives prepend");
    assert_eq!(shifted.start().row_key(), "chunk-2");
    assert_eq!(shifted.start().row_index(), 5);
    assert_eq!(shifted.end().row_key(), "chunk-50");
    assert_eq!(shifted.end().row_index(), 53);

    // Bumping revision (e.g. offscreen middle chunk edited) drops the stale cross-row selection
    // even though endpoint texts and row keys are unchanged.
    rt.update(|s, _| s.revision = 2);
    tick(&mut rt);
    assert!(rt.virtual_document_selection().is_none(), "revision bump must prune stale cross-row selection");
}

#[test]
fn primary_selection_claims_lazily_and_serves_via_virtual_document_copy() {
    let mut rt = spawn(DocState::new(500, 0));
    rt.state.reset_counters();

    command(&mut rt, 'a');
    {
        let (core, mut app) = rt.split_mut();
        core.note_primary_selection(&mut app);
    }
    assert_eq!(rt.state.copy_calls.get(), 0, "primary claim must stay lazy until requested");
    rt.state.reset_counters();

    let served = primary_text(&mut rt).expect("primary selection served");
    assert_eq!(rt.state.built_rows.get(), 0, "serving primary selection must not build middle rows");
    assert_eq!(rt.state.copy_calls.get(), 1);
    assert_eq!(served, rt.state.doc.raw);
}

#[test]
fn size_invariants_preserved() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[derive(Clone, Copy)]
enum MultiRowKind {
    Bullets,
    Cells,
}

struct MultiRowState {
    kind: MultiRowKind,
    keys: Vec<String>,
    copy_calls: Rc<Cell<usize>>,
    custom_answer: Rc<RefCell<Option<String>>>,
    read_in_change: bool,
    change_seen: Vec<(String, usize, bool, bool)>,
    tx_seen: Option<(String, usize, bool, bool)>,
}

fn multi_row_view(s: &MultiRowState, _: &mut Cx<MultiRowState>) -> El {
    let kind = s.kind;
    let copy_calls = s.copy_calls.clone();
    let custom_answer = s.custom_answer.clone();
    let row_h = match kind {
        MultiRowKind::Bullets => 96.0,
        MultiRowKind::Cells => ROW_H,
    };
    let list = col()
        .key("list")
        .w_full()
        .growth(GrowthSpec::default())
        .selection_group(true)
        .virtual_document_copy(1, move |_| {
            copy_calls.set(copy_calls.get() + 1);
            custom_answer.borrow().clone()
        })
        .on_selection_change(|s: &mut MultiRowState, change, _| {
            if !s.read_in_change {
                return;
            }
            if let Some(sel) = change.selection() {
                s.change_seen.push((
                    sel.text().to_owned(),
                    sel.texts().len(),
                    sel.truncated(),
                    sel.backward(),
                ));
            }
        })
        .virtual_rows(
            s.keys.len(),
            row_h,
            |s: &MultiRowState, i| s.keys[i].as_str().into(),
            move |_, i| {
                let mk = |k: &'static str, label: String| {
                    text(label).key(k).font(mono()).h(ROW_H).selectable(true)
                };
                match kind {
                    MultiRowKind::Bullets => col().w_full().h(row_h).children([
                        mk("p0", format!("b{i}-one")).w_full(),
                        mk("p1", format!("b{i}-two")).w_full(),
                        mk("p2", format!("b{i}-three")).w_full(),
                        mk("p3", format!("b{i}-four")).w_full(),
                    ]),
                    MultiRowKind::Cells => row().w_full().h(row_h).children([
                        mk("p0", format!("c{i}a")).w(80.0),
                        mk("p1", format!("c{i}b")).w(80.0),
                        mk("p2", format!("c{i}c")).w(80.0),
                        mk("p3", format!("c{i}d")).w(80.0),
                    ]),
                }
            },
        );
    col().w_full().h_full().child(
        col().key("scroll").w_full().grow(1.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
    )
}

fn spawn_multi(kind: MultiRowKind, count: usize) -> Runtime<MultiRowState> {
    let state = MultiRowState {
        kind,
        keys: (0..count).map(|i| format!("r{i}")).collect(),
        copy_calls: Rc::new(Cell::new(0)),
        custom_answer: Rc::new(RefCell::new(None)),
        read_in_change: false,
        change_seen: Vec::new(),
        tx_seen: None,
    };
    let mut rt = Runtime::new(state, multi_row_view, (480.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);
    settle(&mut rt);
    rt.state.copy_calls.set(0);
    rt
}

fn select_span(rt: &mut Runtime<MultiRowState>, start_suffix: &str, end_suffix: &str) {
    let a = glyphs_at(rt, start_suffix);
    let b = glyphs_at(rt, end_suffix);
    let backward = a[0].1 > b[0].1 + 1.0 || ((a[0].1 - b[0].1).abs() <= 1.0 && a[0].0 > b[0].0);
    let p0 = if backward { (a[a.len() - 1].0 + 4.0, a[a.len() - 1].1) } else { before(a[0]) };
    let p1 = if backward { before(b[0]) } else { (b[b.len() - 1].0 + 4.0, b[b.len() - 1].1) };
    rt.pointer_move(p0.0, p0.1);
    rt.pointer_down(p0.0, p0.1);
    rt.pointer_up(p0.0, p0.1);
    tick(rt);
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_move(p1.0, p1.1);
    rt.pointer_down(p1.0, p1.1);
    rt.pointer_up(p1.0, p1.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    tick(rt);
}

#[test]
fn declining_provider_keeps_all_mounted_same_row_bullets_and_stays_lazy() {
    let mut rt = spawn_multi(MultiRowKind::Bullets, 60);
    select_span(&mut rt, "r0/p0", "r0/p3");
    assert_eq!(rt.state.copy_calls.get(), 0, "selection change without reading selection stays lazy");

    let expected = "b0-one\nb0-two\nb0-three\nb0-four";
    rt.update(|s, tx| {
        let first = tx.text_selection().expect("mounted fallback selection");
        let second = tx.text_selection().expect("cached fallback selection");
        assert_eq!(first.text(), second.text());
        s.tx_seen = Some((first.text().to_owned(), first.texts().len(), first.truncated(), first.backward()));
    });
    assert_eq!(rt.state.copy_calls.get(), 1, "provider invoked once and cached");
    assert_eq!(rt.state.tx_seen, Some((expected.to_owned(), 4, false, false)));

    let full = rt.selection().expect("runtime selection");
    assert_eq!(full.text(), expected);
    assert_eq!(full.texts().len(), 4);
    assert!(!full.truncated());

    // SelectionChange::selection() also yields all 4 bullets with truncated() == false
    // (once on press and once on release when dragging flips from true to false).
    // Advance past the double-click window before clicking the same end-of-line point.
    rt.frame(1.0);
    rt.update(|_, tx| tx.clear_text_selection());
    tick(&mut rt);
    rt.state.read_in_change = true;
    rt.state.copy_calls.set(0);
    select_span(&mut rt, "r0/p3", "r0/p0");
    assert!(!rt.state.change_seen.is_empty());
    assert_eq!(rt.state.copy_calls.get(), rt.state.change_seen.len());
    let last = rt.state.change_seen.last().cloned().expect("change selection");
    assert_eq!(last, (expected.to_owned(), 4, false, true));
}

#[test]
fn declining_provider_preserves_tabs_mounted_and_in_same_pinned_offscreen_row() {
    let mut rt = spawn_multi(MultiRowKind::Cells, 120);
    rt.state.read_in_change = true;
    select_span(&mut rt, "r0/p0", "r0/p3");
    let expected = "c0a\tc0b\tc0c\tc0d";
    assert_eq!(rt.state.change_seen.last().cloned(), Some((expected.to_owned(), 4, false, false)));

    // Scroll far down so r0 unmounts and becomes a single pinned offscreen row.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 100.0 * ROW_H));
    settle(&mut rt);
    let mounted = rt.commit.virtuals["#0/scroll/list"].range.clone();
    assert!(!mounted.contains(&0), "r0 must be offscreen, mounted={mounted:?}");

    rt.state.copy_calls.set(0);
    rt.update(|s, tx| {
        let sel = tx.text_selection().expect("pinned same-row fallback");
        s.tx_seen = Some((sel.text().to_owned(), sel.texts().len(), sel.truncated(), sel.backward()));
    });
    assert_eq!(rt.state.copy_calls.get(), 1);
    assert_eq!(rt.state.tx_seen, Some((expected.to_owned(), 4, false, false)));
}

#[test]
fn declining_provider_stays_truncated_across_unmounted_middle_rows() {
    let mut state = DocState::new(200, 0);
    state.decline_copy = true;
    let mut rt = spawn(state);
    rt.update(|_, tx| tx.select_all_text("timeline"));
    tick(&mut rt);
    assert_eq!(rt.state.copy_calls.get(), 0);

    rt.update(|s, tx| {
        let sel = tx.text_selection().expect("unmounted fallback");
        s.seen_tx_text = Some((sel.text().to_owned(), sel.truncated()));
    });
    assert_eq!(rt.state.copy_calls.get(), 1);
    let (_, truncated) = rt.state.seen_tx_text.clone().expect("seen tx text");
    assert!(truncated, "unmounted middle rows must still report truncated()");
}

#[test]
fn provider_some_on_mounted_multi_row_keeps_custom_text_and_all_mounted_pieces() {
    let mut rt = spawn_multi(MultiRowKind::Cells, 40);
    *rt.state.custom_answer.borrow_mut() = Some("CUSTOM".to_owned());
    select_span(&mut rt, "r0/p0", "r2/p3");
    assert_eq!(rt.state.copy_calls.get(), 0);

    rt.update(|s, tx| {
        let sel = tx.text_selection().expect("provider selection");
        s.tx_seen = Some((sel.text().to_owned(), sel.texts().len(), sel.truncated(), sel.backward()));
    });
    assert_eq!(rt.state.copy_calls.get(), 1);
    assert_eq!(rt.state.tx_seen, Some(("CUSTOM".to_owned(), 12, false, false)));
}

#[test]
fn host_mounted_declining_provider_matches_host_byte_cap_and_truncation() {
    use crate::{TextSelection, VirtualSelectionEndpoint};
    let cap = super::virtual_selection::MAX_VIRTUAL_COPY_BYTES;
    let prefix: Rc<str> = "p".repeat(cap - 24).into();
    let calls = Rc::new(Cell::new(0usize));
    struct S { prefix: Rc<str>, calls: Rc<Cell<usize>>, tx_sel: Option<TextSelection> }
    let mut rt = Runtime::new(
        S { prefix, calls: calls.clone(), tx_sel: None },
        |s: &S, _| {
            let calls_cb = s.calls.clone();
            col().w_full().h_full().child(
                col().key("scroll").w_full().grow(1.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("list").w_full().growth(GrowthSpec::default()).selection_group(true)
                        .virtual_document_copy(1, move |_| { calls_cb.set(calls_cb.get() + 1); None })
                        .virtual_rows(
                            20, ROW_H, |_: &S, i| format!("r{i}").into(),
                            |s: &S, i| match i {
                                0 => text("0123456789abcdef").copy_prefix(s.prefix.clone()).font(mono()).w_full().h(ROW_H).selectable(true),
                                1 => text("ABCDEFGHIJKLMNOP").font(mono()).w_full().h(ROW_H).selectable(true),
                                _ => text("tail").font(mono()).w_full().h(ROW_H).selectable(true),
                            },
                        ),
                ),
            )
        },
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);
    let lp = "#0/scroll/list";
    assert!(rt.set_virtual_selection(
        VirtualSelectionEndpoint::new(lp, "r0", "", 0),
        VirtualSelectionEndpoint::new(lp, "r2", "", 4),
    ));
    assert!(!rt.core().selection_spans_unmounted());
    assert_eq!(calls.get(), 0, "provider must stay lazy before reading text_selection");

    rt.update(|s, tx| s.tx_sel = tx.text_selection().cloned());
    assert_eq!(calls.get(), 1);
    let tx_sel = rt.state.tx_sel.clone().expect("capped tx selection");
    let host_sel = rt.selection().expect("capped host selection");
    let copied = rt.copy_text().expect("capped copy text");
    assert!(tx_sel.truncated(), "exceeding 4 MiB must set truncated()");
    assert_eq!(tx_sel.text().len(), cap);
    assert_eq!(tx_sel.texts().len(), 2, "row after cap must not be collected");
    assert_eq!(tx_sel, host_sel);
    assert_eq!(tx_sel.text(), copied.as_str());
}

#[test]
fn host_mounted_declining_provider_matches_horizontal_virtual_item_separator() {
    use crate::{TextSelection, VirtualSelectionEndpoint};
    struct S { change_sel: Option<TextSelection>, tx_sel: Option<TextSelection> }
    let mut rt = Runtime::new(
        S { change_sel: None, tx_sel: None },
        |_: &S, _| {
            row().w_full().h_full().child(
                row().key("strip").size(480.0, 48.0).scroll_x().child(
                    row().key("cols").h_full().selection_group(true)
                        .virtual_document_copy(1, |_| None)
                        .on_selection_change(|s: &mut S, change, _| {
                            s.change_sel = change.selection().cloned();
                        })
                        .virtual_cols(
                            12, 120.0, |_: &S, i| format!("c{i}").into(),
                            |_: &S, i| row().w(120.0).h(48.0).children([
                                text(format!("c{i}a")).key("a").font(mono()).w(50.0).h(24.0).selectable(true),
                                text(format!("c{i}b")).key("b").font(mono()).w(50.0).h(24.0).selectable(true),
                            ]),
                        ),
                ),
            )
        },
        (480.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt);
    let lp = "#0/strip/cols";
    assert!(rt.set_virtual_selection(
        VirtualSelectionEndpoint::new(lp, "c0", "a", 0),
        VirtualSelectionEndpoint::new(lp, "c2", "b", 3),
    ));
    tick(&mut rt);
    assert!(!rt.core().selection_spans_unmounted());
    let n0b = rt.core().selection_live("#0/strip/cols/c0/b").expect("c0/b mounted");
    let n1a = rt.core().selection_live("#0/strip/cols/c1/a").expect("c1/a mounted");
    assert!(rt.core().beside(n0b, n1a), "adjacent horizontal items must sit side by side");

    rt.update(|s, tx| s.tx_sel = tx.text_selection().cloned());
    let expected = "c0a\tc0b\nc1a\tc1b\nc2a\tc2b";
    let host_sel = rt.selection().expect("host selection");
    let copied = rt.copy_text().expect("copy text");
    assert_eq!(host_sel.text(), expected);
    assert_eq!(copied, expected);
    assert_eq!(rt.state.change_sel.as_ref(), Some(&host_sel));
    assert_eq!(rt.state.tx_sel.as_ref(), Some(&host_sel));
    assert!(!host_sel.truncated());
}
