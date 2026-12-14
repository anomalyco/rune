//! Reproducible 7,300-item virtualized image shelf sample app and GPU benchmark probe.

#![forbid(unsafe_code)]

mod layout;
mod probes;
mod tiles;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune::{
    Align, App, AppHandle, AppSpec, Color, ColorScheme, CpuFirst, Cursor, Cx, El, GrowthSpec, Key,
    KeyEvent, PresentedOutcome, ScrollSpec, TextEdit, TextStyle, Tx, col, el, oklch, oklcha, row,
    text, text_input,
};

use crate::layout::{
    CARD_FOOTER_H, CARD_GAP, FILTER_BAR_H, HEADER_H, LayoutMode, MasonryPlan, Palette, SHELF_PAD,
    STRIP_H, UNIFORM_CARD_H, UNIFORM_MEDIA_H, WINDOW_H, WINDOW_W, build_card, shelf_columns,
};
use crate::probes::{
    FirstPixelsPhase, FrameKind, IdleRamPhase, MAX_DISCARD_RETRIES, ProbeKind, ProbeRecorder,
    ProbeState, SHELF_SCROLL_KEY, ScrollStep, emit_json_line, first_pixels_json, idle_ram_json,
    parse_args,
};
use crate::tiles::{Catalog, ITEM_COUNT, TAGS, format_prefixed_usize, tile_mask_bit};

const TAG_KEYS: [&str; 8] = [
    "tag-Architecture",
    "tag-Landscape",
    "tag-Portrait",
    "tag-Minimal",
    "tag-Botanical",
    "tag-Editorial",
    "tag-Abstract",
    "tag-Coastal",
];

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

struct AppState {
    catalog: Catalog,
    mode: LayoutMode,
    search: TextEdit,
    last_query: String,
    tag_filter: Option<u8>,
    visible: Vec<usize>,
    filter_version: u64,
    selected_id: Option<usize>,
    masonry: RefCell<MasonryPlan>,
    viewport_size: Cell<(f32, f32)>,
    scroll_y: Cell<f32>,
    status_cache: RefCell<Option<((LayoutMode, usize, Option<usize>), Rc<str>)>>,
    handle: AppHandle<AppState>,
    probe: ProbeState,
    recorder: Rc<RefCell<ProbeRecorder>>,
    exit_code: Rc<Cell<i32>>,
    boot_instant: Instant,
    boot_age: Duration,
}

impl AppState {
    fn new(
        mode: LayoutMode,
        probe: ProbeKind,
        handle: AppHandle<AppState>,
        recorder: Rc<RefCell<ProbeRecorder>>,
        exit_code: Rc<Cell<i32>>,
        boot_instant: Instant,
        boot_age: Duration,
    ) -> Self {
        let catalog = Catalog::build();
        let visible: Vec<usize> = (0..catalog.items.len()).collect();
        let masonry = MasonryPlan::build(&catalog, &visible, WINDOW_W - SHELF_PAD * 2.0, 1, 1);
        Self {
            catalog, mode, search: TextEdit::new(""), last_query: String::new(), tag_filter: None,
            visible, filter_version: 1, selected_id: None, masonry: RefCell::new(masonry),
            viewport_size: Cell::new((WINDOW_W, WINDOW_H)), scroll_y: Cell::new(0.0),
            status_cache: RefCell::new(None), handle, probe: ProbeState::from_kind(probe),
            recorder, exit_code, boot_instant, boot_age,
        }
    }

    fn fail_and_quit(&self, msg: &str, tx: &mut Tx) {
        self.recorder.borrow_mut().current_kind = FrameKind::Ignore;
        eprintln!("shelf-bench: {msg}");
        self.exit_code.set(1);
        tx.quit();
    }

    fn rebuild_filter(&mut self) {
        self.last_query.clone_from(&self.search.text);
        self.visible = self.catalog.filter_indices(&self.last_query, self.tag_filter);
        self.filter_version = self.filter_version.wrapping_add(1);
    }

    fn set_mode(&mut self, next: LayoutMode, tx: &mut Tx) {
        if self.mode != next {
            self.mode = next;
            self.scroll_y.set(0.0);
            tx.scroll_to_y(SHELF_SCROLL_KEY, 0.0);
            tx.instant();
        }
    }

    fn toggle_tag(&mut self, tag: Option<u8>, tx: &mut Tx) {
        self.tag_filter = if self.tag_filter == tag { None } else { tag };
        self.rebuild_filter();
        self.scroll_y.set(0.0);
        tx.scroll_to_y(SHELF_SCROLL_KEY, 0.0);
    }

    fn clear_filters(&mut self, tx: &mut Tx) {
        self.search = TextEdit::new("");
        self.tag_filter = None;
        self.rebuild_filter();
        self.scroll_y.set(0.0);
        tx.scroll_to_y(SHELF_SCROLL_KEY, 0.0);
    }

    /// Keeps `scroll_y` tracked across interactive wheel/scrollbar remounts without attaching a
    /// scrollport observer that would block `PoseOnly`.
    fn note_mounted_band(&self, band_y: f32, band_h: f32) {
        let vp_h = (self.viewport_size.get().1 - HEADER_H - FILTER_BAR_H).max(1.0);
        let cur = self.scroll_y.get();
        if band_y > cur + vp_h * 3.0 {
            self.scroll_y.set((band_y - vp_h * 2.0).max(0.0));
        } else if band_y + band_h < cur - vp_h * 2.0 {
            self.scroll_y.set((band_y + vp_h * 1.5).max(0.0));
        }
    }

    /// Bitmask of procedural tile indices intersecting the currently visible shelf viewport.
    fn visible_tile_mask(&self) -> u128 {
        let (win_w, win_h) = self.viewport_size.get();
        let vp_h = (win_h - HEADER_H - FILTER_BAR_H).max(0.0);
        let scroll_y = self.scroll_y.get().max(0.0);
        let vis_top = scroll_y - SHELF_PAD;
        let vis_bot = scroll_y + vp_h - SHELF_PAD;
        if vis_bot <= 0.0 || self.visible.is_empty() {
            return 0;
        }
        let mut mask = 0u128;
        match self.mode {
            LayoutMode::Masonry => {
                let plan = self.masonry.borrow();
                let first = ((vis_top.max(0.0) / STRIP_H).floor() as usize).min(plan.strips.len());
                let last = ((vis_bot / STRIP_H).ceil() as usize).min(plan.strips.len());
                for strip in &plan.strips[first.saturating_sub(1)..last] {
                    for placed in &plan.cards[strip.start..strip.end] {
                        if placed.y < vis_bot && placed.y + placed.media_h + CARD_FOOTER_H > vis_top {
                            mask |= tile_mask_bit(self.catalog.items[placed.catalog_idx].tile_index);
                        }
                    }
                }
            }
            LayoutMode::Uniform => {
                let avail_w = (win_w - SHELF_PAD * 2.0).max(320.0);
                let (cols, _) = shelf_columns(avail_w);
                let stride = UNIFORM_CARD_H + CARD_GAP;
                let total_rows = self.visible.len().div_ceil(cols);
                let first = (((vis_top - UNIFORM_CARD_H).max(0.0) / stride).floor() as usize).min(total_rows);
                let last = ((vis_bot / stride).ceil() as usize).min(total_rows);
                for row in first..last {
                    let row_top = row as f32 * stride;
                    if row_top < vis_bot && row_top + UNIFORM_CARD_H > vis_top {
                        let start = row * cols;
                        let end = (start + cols).min(self.visible.len());
                        for &cat_idx in &self.visible[start..end] {
                            mask |= tile_mask_bit(self.catalog.items[cat_idx].tile_index);
                        }
                    }
                }
            }
        }
        mask
    }

    fn status_text(&self, cols: usize) -> Rc<str> {
        let key = (self.mode, cols, self.selected_id);
        let mut cache = self.status_cache.borrow_mut();
        if let Some((cached_key, cached_text)) = cache.as_ref()
            && *cached_key == key
        {
            return Rc::clone(cached_text);
        }
        let text: Rc<str> = match self.selected_id.and_then(|id| self.catalog.items.get(id)) {
            Some(item) => format!(
                "Selected: {} · {} · #{:06x}",
                item.title_display(),
                item.tag,
                item.palette_seed & 0xFF_FFFF,
            )
            .into(),
            None => {
                format!("Mode: {} · {cols} cols · Click any card to inspect", self.mode.as_str())
                    .into()
            }
        };
        *cache = Some((key, Rc::clone(&text)));
        text
    }
}

fn on_first_pixels_presented(s: &mut AppState, outcome: PresentedOutcome, tx: &mut Tx) {
    tx.live_only();
    let ProbeState::FirstPixels(phase) = &mut s.probe else { return };
    let FirstPixelsPhase::Armed { discards } = phase else { return };
    if outcome.is_discarded() {
        *discards += 1;
        if *discards < MAX_DISCARD_RETRIES {
            tx.after_presented(on_first_pixels_presented);
            tx.wake_after(Duration::ZERO);
        } else {
            *phase = FirstPixelsPhase::Done;
            s.fail_and_quit("--first-pixels aborted after repeated discarded presentations", tx);
        }
        return;
    }
    *phase = FirstPixelsPhase::Done;
    emit_json_line(&first_pixels_json(s.mode, s.boot_age + s.boot_instant.elapsed()));
    tx.quit();
}

fn on_idle_ram_presented(s: &mut AppState, outcome: PresentedOutcome, tx: &mut Tx) {
    tx.live_only();
    let ProbeState::IdleRam(phase) = &mut s.probe else { return };
    let IdleRamPhase::Armed { secs, discards } = phase else { return };
    if outcome.is_discarded() {
        *discards += 1;
        if *discards < MAX_DISCARD_RETRIES {
            tx.after_presented(on_idle_ram_presented);
            tx.wake_after(Duration::ZERO);
        } else {
            *phase = IdleRamPhase::Done;
            s.fail_and_quit("--idle-ram aborted after repeated discarded presentations", tx);
        }
        return;
    }
    let wait_secs = *secs;
    *phase = IdleRamPhase::Waiting { secs: wait_secs };
    let handle = s.handle.clone();
    std::thread::spawn(move || {
        if wait_secs > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait_secs));
        }
        handle.update(move |s: &mut AppState, tx: &mut Tx| {
            tx.live_only();
            if let ProbeState::IdleRam(phase) = &mut s.probe
                && let IdleRamPhase::Waiting { secs } = *phase
            {
                *phase = IdleRamPhase::Done;
                emit_json_line(&idle_ram_json(s.mode, secs));
                tx.quit();
            }
        });
    });
}

fn on_scroll_presented(s: &mut AppState, outcome: PresentedOutcome, tx: &mut Tx) {
    tx.live_only();
    let mode = s.mode;
    let ProbeState::ScrollBench(machine) = &mut s.probe else { return };
    if outcome.is_discarded() {
        s.recorder.borrow_mut().discard_pending();
        machine.discards += 1;
        if machine.discards < MAX_DISCARD_RETRIES {
            tx.after_presented(on_scroll_presented);
            tx.wake_after(Duration::ZERO);
        } else {
            s.fail_and_quit("--scroll-bench aborted after repeated discarded presentations", tx);
        }
        return;
    }
    machine.discards = 0;
    s.recorder.borrow_mut().commit_presented();
    match machine.next_step() {
        ScrollStep::MoveTo { y, kind } => {
            s.scroll_y.set(y);
            s.recorder.borrow_mut().current_kind = kind;
            tx.scroll_to_y(SHELF_SCROLL_KEY, y);
            tx.after_presented(on_scroll_presented);
            tx.wake_after(Duration::ZERO);
        }
        ScrollStep::HoldQuiet => {
            s.recorder.borrow_mut().current_kind = FrameKind::Quiet;
            tx.after_presented(on_scroll_presented);
            tx.wake_after(Duration::ZERO);
        }
        ScrollStep::Finish => {
            s.recorder.borrow_mut().current_kind = FrameKind::Ignore;
            let result = s.recorder.borrow().scroll_json(mode);
            match result {
                Ok(json) => { emit_json_line(&json); tx.quit(); }
                Err(msg) => s.fail_and_quit(&msg, tx),
            }
        }
    }
}

fn on_static_presented(s: &mut AppState, outcome: PresentedOutcome, tx: &mut Tx) {
    tx.live_only();
    let mode = s.mode;
    let ProbeState::StaticRepaint(machine) = &mut s.probe else { return };
    if outcome.is_discarded() {
        s.recorder.borrow_mut().discard_pending();
        machine.discards += 1;
        if machine.discards < MAX_DISCARD_RETRIES {
            tx.after_presented(on_static_presented);
            tx.wake_after(Duration::ZERO);
        } else {
            s.fail_and_quit("--static-repaint aborted after repeated discarded presentations", tx);
        }
        return;
    }
    machine.discards = 0;
    s.recorder.borrow_mut().commit_presented();
    if let Some(kind) = machine.on_presented() {
        s.recorder.borrow_mut().current_kind = kind;
        tx.after_presented(on_static_presented);
        tx.wake_after(Duration::ZERO);
    } else {
        s.recorder.borrow_mut().current_kind = FrameKind::Ignore;
        let result = s.recorder.borrow().static_json(mode);
        match result {
            Ok(json) => { emit_json_line(&json); tx.quit(); }
            Err(msg) => s.fail_and_quit(&msg, tx),
        }
    }
}

fn poll(s: &mut AppState, _clock: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if s.search.text != s.last_query {
        s.rebuild_filter();
        s.scroll_y.set(0.0);
        tx.scroll_to_y(SHELF_SCROLL_KEY, 0.0);
        changed = true;
    }
    match &mut s.probe {
        ProbeState::FirstPixels(phase) => {
            if *phase == FirstPixelsPhase::Pending {
                *phase = FirstPixelsPhase::Armed { discards: 0 };
                tx.live_only();
                tx.after_presented(on_first_pixels_presented);
            }
        }
        ProbeState::IdleRam(phase) => {
            if let IdleRamPhase::Pending { secs } = *phase {
                *phase = IdleRamPhase::Armed { secs, discards: 0 };
                tx.live_only();
                tx.after_presented(on_idle_ram_presented);
            }
        }
        ProbeState::ScrollBench(machine) => {
            if machine.begin() {
                s.catalog.warm_all_tiles();
                s.recorder.borrow_mut().current_kind = FrameKind::Ignore;
                tx.live_only();
                tx.after_presented(on_scroll_presented);
                tx.wake_after(Duration::ZERO);
            }
        }
        ProbeState::StaticRepaint(machine) => {
            if machine.begin() {
                s.recorder.borrow_mut().current_kind = FrameKind::Ignore;
                tx.live_only();
                tx.after_presented(on_static_presented);
                tx.wake_after(Duration::ZERO);
            }
        }
        _ => {}
    }
    changed
}

fn on_rest(s: &mut AppState, _tx: &mut Tx) -> bool {
    let visible = s.visible_tile_mask();
    s.catalog.prune_unshown_tiles(visible);
    false
}

fn on_key(s: &mut AppState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if tx.text_focused() {
        if ev.key == Key::Escape && !s.search.text.is_empty() {
            s.clear_filters(tx);
            return true;
        }
        return false;
    }
    match &ev.key {
        Key::Home => { s.scroll_y.set(0.0); tx.scroll_to(SHELF_SCROLL_KEY, 0.0, 0.0); true }
        Key::Escape if s.selected_id.is_some() => { s.selected_id = None; true }
        Key::Escape if !s.search.text.is_empty() || s.tag_filter.is_some() => { s.clear_filters(tx); true }
        Key::Text(ch) if ch == "1" => { s.set_mode(LayoutMode::Masonry, tx); true }
        Key::Text(ch) if ch == "2" => { s.set_mode(LayoutMode::Uniform, tx); true }
        _ => false,
    }
}

fn mode_pill(label: &'static str, active: bool, target: LayoutMode, p: Palette) -> El {
    let key = if target == LayoutMode::Masonry { "mode-masonry" } else { "mode-uniform" };
    row().key(key).h(28.0).px(12.0).center().radius(6.0)
        .fill(if active { p.pill_active } else { Color::TRANSPARENT })
        .hover(if active { Color::TRANSPARENT } else { oklcha(1.0, 0.0, 0.0, 0.06) })
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState, tx: &mut Tx| s.set_mode(target, tx))
        .child(
            text(label)
                .font(TextStyle::new(12.0, if active { 600.0 } else { 500.0 }))
                .color(if active { oklch(0.99, 0.0, 0.0) } else { p.text_muted }),
        )
}

fn header_bar(s: &AppState, p: Palette) -> El {
    let count: Cow<'static, str> = if s.visible.len() == ITEM_COUNT {
        Cow::Borrowed("7300 items")
    } else {
        Cow::Owned(format!("{} / {ITEM_COUNT}", s.visible.len()))
    };
    let brand = row().gap(10.0).items_center()
        .child(el().size(10.0, 10.0).radius(5.0).fill(p.accent))
        .child(text("Shelf Bench").font(TextStyle::new(14.5, 600.0)).color(p.text))
        .child(
            row().key("count-badge").h(22.0).px(8.0).center().radius(11.0)
                .fill(p.pill_bg).border(1.0, p.card_border)
                .child(text(count).font(TextStyle::new(11.0, 500.0)).color(p.text_muted)),
        );
    let search_field = text_input(&s.search, TextStyle::new(12.5, 400.0))
        .key("search-input").single_line().h(32.0).grow(1.0).px(10.0).align_y(Align::Center)
        .color(p.text).placeholder("Filter 7,300 cards by title or tag…", p.text_muted)
        .on_edit(|s: &mut AppState| &mut s.search);
    let mut search_box = row().w(320.0).h(32.0).radius(8.0).items_center()
        .fill(p.bg).border(1.0, p.card_border).child(search_field);
    if !s.search.text.is_empty() {
        search_box = search_box.child(
            row().key("clear-search").size(26.0, 26.0).mr(3.0).center().radius(6.0)
                .hover(oklcha(1.0, 0.0, 0.0, 0.08)).cursor(Cursor::Pointer)
                .on_press(|s: &mut AppState, tx: &mut Tx| s.clear_filters(tx))
                .child(text("×").font(TextStyle::new(14.0, 500.0)).color(p.text_muted)),
        );
    }
    let mode_toggle = row().key("mode-toggle").h(34.0).padding(3.0).gap(2.0).items_center()
        .radius(8.0).fill(p.pill_bg).border(1.0, p.card_border)
        .child(mode_pill("Masonry", s.mode == LayoutMode::Masonry, LayoutMode::Masonry, p))
        .child(mode_pill("Uniform", s.mode == LayoutMode::Uniform, LayoutMode::Uniform, p));
    let top_btn = row().key("jump-top").h(32.0).px(12.0).center().radius(8.0)
        .fill(p.pill_bg).border(1.0, p.card_border).hover(oklcha(1.0, 0.0, 0.0, 0.06))
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut AppState, tx: &mut Tx| { s.scroll_y.set(0.0); tx.scroll_to(SHELF_SCROLL_KEY, 0.0, 0.0); })
        .child(text("Top").font(TextStyle::new(12.0, 500.0)).color(p.text));

    row().key("header").w_full().h(HEADER_H).px(SHELF_PAD).gap(14.0).items_center().justify_between()
        .fill(p.bar).border(1.0, p.card_border)
        .child(brand).child(search_box)
        .child(row().gap(10.0).items_center().child(mode_toggle).child(top_btn))
}

fn filter_bar(s: &AppState, cols: usize, p: Palette) -> El {
    let mut chips = row().gap(6.0).items_center()
        .child(tag_chip("tag-All", "All", None, s.tag_filter.is_none(), p));
    for (idx, &label) in TAGS.iter().enumerate() {
        let tag = Some(idx as u8);
        chips = chips.child(tag_chip(TAG_KEYS[idx], label, tag, s.tag_filter == tag, p));
    }
    row().key("filter-bar").w_full().h(FILTER_BAR_H).px(SHELF_PAD).gap(12.0)
        .items_center().justify_between().fill(p.bg)
        .child(chips)
        .child(text(s.status_text(cols)).font(TextStyle::new(11.5, 400.0)).color(p.text_muted).truncate())
}

fn tag_chip(key: &'static str, label: &'static str, tag: Option<u8>, active: bool, p: Palette) -> El {
    row().key(key).h(24.0).px(10.0).center().radius(12.0)
        .fill(if active { p.accent.alpha(0.22) } else { p.pill_bg })
        .border(1.0, if active { p.accent } else { p.card_border })
        .hover(oklcha(1.0, 0.0, 0.0, 0.05)).cursor(Cursor::Pointer)
        .on_press(move |s: &mut AppState, tx: &mut Tx| s.toggle_tag(tag, tx))
        .child(
            text(label)
                .font(TextStyle::new(11.0, if active { 600.0 } else { 500.0 }))
                .color(if active { p.text } else { p.text_muted }),
        )
}

fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let p = Palette::dark();
    let win = cx.window_size();
    s.viewport_size.set(win);
    let avail_w = (win.0 - SHELF_PAD * 2.0).max(320.0);
    let (uniform_cols, uniform_col_w) = shelf_columns(avail_w);
    let active_cols = match s.mode {
        LayoutMode::Masonry => {
            let mut plan = s.masonry.borrow_mut();
            plan.ensure(&s.catalog, &s.visible, avail_w, s.filter_version);
            plan.cols
        }
        LayoutMode::Uniform => uniform_cols,
    };

    let shelf_body = if s.visible.is_empty() {
        col().key("empty-state").w_full().h(360.0).center().gap(12.0)
            .child(text("No matching cards").font(TextStyle::new(15.0, 600.0)).color(p.text))
            .child(
                row().key("reset-filters").h(32.0).px(14.0).center().radius(8.0)
                    .fill(p.accent).cursor(Cursor::Pointer)
                    .on_press(|s: &mut AppState, tx: &mut Tx| s.clear_filters(tx))
                    .child(text("Reset filters").font(TextStyle::new(12.0, 600.0)).color(oklch(0.99, 0.0, 0.0))),
            )
    } else if s.mode == LayoutMode::Masonry {
        let (strip_count, plan_version) = {
            let plan = s.masonry.borrow();
            (plan.strips.len(), plan.version)
        };
        col().key("masonry-shelf").w_full().px(SHELF_PAD).py(SHELF_PAD).growth(GrowthSpec::default())
            .virtual_rows_key_with(
                strip_count,
                STRIP_H,
                |_: &AppState, i, emit| {
                    let mut buf = [0u8; 24];
                    emit(format_prefixed_usize(b"ms-", i, &mut buf));
                },
                move |s: &AppState, i| build_masonry_strip(s, i, p),
            )
            .virtual_row_heights(|s: &AppState, i| s.masonry.borrow().strips.get(i).map_or(STRIP_H, |st| st.h))
            .virtual_row_heights_version(plan_version)
            .virtual_rows_version(plan_version)
            .virtual_overscan(2.0, 0.5)
    } else {
        let version = (s.filter_version, uniform_cols, uniform_col_w.round() as u32);
        col().key("uniform-shelf").w_full().px(SHELF_PAD).py(SHELF_PAD).gap(CARD_GAP)
            .virtual_grid(
                s.visible.len(),
                (uniform_col_w, UNIFORM_CARD_H),
                |s: &AppState, i| Cow::Borrowed(s.catalog.uniform_key(s.visible[i])),
                move |s: &AppState, i| {
                    if i % uniform_cols == 0 {
                        let row_y = SHELF_PAD + (i / uniform_cols) as f32 * (UNIFORM_CARD_H + CARD_GAP);
                        s.note_mounted_band(row_y, UNIFORM_CARD_H);
                    }
                    let item = &s.catalog.items[s.visible[i]];
                    let id = item.id;
                    let pixels = s.catalog.tile(item.tile_index);
                    build_card(item, pixels, uniform_col_w, UNIFORM_MEDIA_H, s.selected_id == Some(id), p, move |st: &mut AppState| {
                        st.selected_id = if st.selected_id == Some(id) { None } else { Some(id) };
                    })
                },
            )
            .virtual_grid_cols(uniform_cols)
            .virtual_rows_version(version)
            .virtual_overscan(2.0, 0.5)
    };

    col().w_full().h_full().fill(p.bg)
        .child(header_bar(s, p))
        .child(filter_bar(s, active_cols, p))
        .child(
            col().key(SHELF_SCROLL_KEY).w_full().grow(1.0).min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(shelf_body),
        )
}

fn build_masonry_strip(s: &AppState, strip_idx: usize, p: Palette) -> El {
    let plan = s.masonry.borrow();
    let Some(strip) = plan.strips.get(strip_idx).copied() else {
        return el().w_full().h(STRIP_H);
    };
    s.note_mounted_band(SHELF_PAD + strip.y, strip.h);
    let cards: Vec<El> = plan.cards[strip.start..strip.end]
        .iter()
        .map(|placed| {
            let item = &s.catalog.items[placed.catalog_idx];
            let id = item.id;
            let pixels = s.catalog.tile(item.tile_index);
            build_card(item, pixels, placed.w, placed.media_h, s.selected_id == Some(id), p, move |st: &mut AppState| {
                st.selected_id = if st.selected_id == Some(id) { None } else { Some(id) };
            })
            .key(s.catalog.masonry_key(id))
            .absolute(placed.x, placed.y - strip.y)
        })
        .collect();
    el().w_full().h(strip.h).children(cards)
}

fn main() {
    let boot_age = rune::process_age().unwrap_or_default();
    let boot_instant = rune::time::now();
    let cfg = parse_args(std::env::args().skip(1)).unwrap_or_else(|err| {
        eprintln!("shelf-bench: {err}");
        std::process::exit(2);
    });
    let recorder = Rc::new(RefCell::new(ProbeRecorder::default()));
    let exit_code = Rc::new(Cell::new(0i32));
    let spec = AppSpec {
        min_size: Some((720.0, 520.0)),
        poll: Some(poll),
        on_key: Some(on_key),
        scenes: &[
            ("masonry", |s: &mut AppState| s.mode = LayoutMode::Masonry),
            ("uniform", |s: &mut AppState| s.mode = LayoutMode::Uniform),
        ],
        ..AppSpec::without_init("Shelf Bench", (WINDOW_W, WINDOW_H), view)
    };
    let mut app = App::new(spec).color_scheme(ColorScheme::Dark).on_rest(on_rest);
    app = if cfg.probe.is_benchmark() {
        app.cpu_first(CpuFirst::Off).args(Vec::new())
    } else {
        app.args(cfg.passthrough)
    };
    if cfg.probe.needs_frame_metrics() {
        let (stage_rec, encoded_rec) = (Rc::clone(&recorder), Rc::clone(&recorder));
        app = app
            .on_frame_stage(move |ev| stage_rec.borrow_mut().on_stage(ev))
            .on_frame_encoded(move |frame| encoded_rec.borrow_mut().on_encoded(frame));
    }
    let handle = app.handle();
    let (mode, probe) = (cfg.mode, cfg.probe);
    let state_exit = Rc::clone(&exit_code);
    app.init(move || AppState::new(mode, probe, handle, recorder, state_exit, boot_instant, boot_age))
        .run();
    if exit_code.get() != 0 {
        std::process::exit(exit_code.get());
    }
}