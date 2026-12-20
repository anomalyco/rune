//! Static repaint, 50k virtual/eager list rebuild, dynamic list churn, and 10k resize benchmarks.

use std::borrow::Cow;
use std::hint::black_box;

use rune::text::TextSystem;
use rune::{
    Color, Cx, El, Env, GrowthSpec, Live, Runtime, ScaledPaint, ScrollSpec, Spring, TextStyle, col,
    el, row, text,
};

use crate::report::{BenchResult, measure};

const BG: Color = Color {
    r: 0.015,
    g: 0.017,
    b: 0.022,
    a: 1.0,
};
const CARD_BG: Color = Color {
    r: 0.045,
    g: 0.052,
    b: 0.068,
    a: 1.0,
};
const BORDER: Color = Color {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 0.09,
};
const ACCENT: Color = Color {
    r: 0.30,
    g: 0.58,
    b: 0.98,
    a: 1.0,
};
const ROW_H: f32 = 34.0;
const LIST_50K: usize = 50_000;
const CHURN_ROWS: usize = 10_000;
const RESIZE_ROWS: usize = 10_000;

fn warmed_fonts() -> TextSystem {
    let mut fonts = TextSystem::default();
    fonts.set_respect_user_font_smoothing(false);
    fonts.layout_rich("Warm fonts", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    for _ in 0..3 {
        fonts.end_commit();
    }
    fonts
}

fn make_runtime<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
) -> Runtime<S> {
    let mut rt = Runtime::with_text(state, view, size, Env::new(true, 2.0), warmed_fonts());
    rt.frame(0.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    rt
}

fn scroll_shell(viewport_key: &'static str, content: El) -> El {
    let vp = col()
        .key(viewport_key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content);
    col().w_full().h_full().fill(BG).child(vp)
}

// ── 1. static_repaint ────────────────────────────────────────────────────────

struct CardItem {
    title: String,
    subtitle: String,
    badge: String,
}

struct StaticState {
    cards: Vec<CardItem>,
}

fn static_view(s: &StaticState, _: &mut Cx<StaticState>) -> El {
    let title_style = TextStyle::new(14.0, 600.0);
    let body_style = TextStyle::new(12.0, 400.0);
    let badge_style = TextStyle::new(11.0, 500.0);
    let cards = s.cards.iter().enumerate().map(|(i, c)| {
        let badge = el()
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .fill(ACCENT.alpha(0.20))
            .child(text(c.badge.as_str()).font(badge_style).color(ACCENT));
        let header = row()
            .w_full()
            .center_y()
            .justify_between()
            .child(text(c.title.as_str()).font(title_style).color(Color::WHITE))
            .child(badge);
        let body = text(c.subtitle.as_str())
            .font(body_style)
            .color(Color::WHITE.alpha(0.72))
            .wrap()
            .w_full();
        col()
            .key(format!("card-{i}"))
            .w(292.0)
            .padding(12.0)
            .gap(6.0)
            .radius(8.0)
            .fill(CARD_BG)
            .border(1.0, BORDER)
            .child(header)
            .child(body)
    });
    let grid = row()
        .key("card-grid")
        .w_full()
        .flex_wrap()
        .gap(12.0)
        .children(cards);
    col()
        .key("static-root")
        .w_full()
        .h_full()
        .fill(BG)
        .padding(16.0)
        .child(grid)
}

pub(crate) fn run_static_repaint(runs: usize) -> BenchResult {
    let cards = (0..48)
        .map(|i| CardItem {
            title: format!("Service Node {i:02}"),
            subtitle: format!(
                "Steady-state telemetry tile {i} reporting latency, throughput, and cache health."
            ),
            badge: format!("OK-{}", 100 + i),
        })
        .collect();
    let mut rt = make_runtime(StaticState { cards }, static_view, (1280.0, 820.0));
    let mut instances = 0usize;
    let mut painted: Option<ScaledPaint> = None;
    let res = measure(
        "static_repaint",
        "frame",
        "us",
        5,
        runs,
        1,
        |_| {
            // Full paint traversal and draw-list emission over the unchanged card tree
            // (bypasses both idle-frame skipping and paint_at_scale's same-scale clone shortcut),
            // reusing `ScaledPaint` backing buffers across steady-state iterations.
            if let Some(buf) = &mut painted {
                rt.paint_rect_at_scale_into([0.0, 0.0, 1280.0, 820.0], 2.0, buf)
                    .expect("static_repaint paint_rect_at_scale_into");
                instances = buf.instances.len();
                black_box(&buf.instances);
            } else {
                let buf = painted.insert(
                    rt.paint_rect_at_scale([0.0, 0.0, 1280.0, 820.0], 2.0)
                        .expect("static_repaint paint_rect_at_scale"),
                );
                instances = buf.instances.len();
                black_box(&buf.instances);
            }
        },
        String::new(),
    );
    BenchResult {
        notes: format!("48 cards, {instances} instances"),
        ..res
    }
}

// ── 2, 3 & 6. list rebuild (50k) and resize (10k) ────────────────────────────

struct ListItem {
    key: String,
    title: String,
    detail: String,
}

struct ListState {
    items: Vec<ListItem>,
    tick: u64,
    virtualized: bool,
    versioned: bool,
}

fn make_list_items(count: usize) -> Vec<ListItem> {
    (0..count)
        .map(|i| ListItem {
            key: format!("row-{i}"),
            title: format!("Item {i:05} - amber lantern orchard quiet harbor"),
            detail: format!("slot-{}", i % 97),
        })
        .collect()
}

fn build_list_row(item: &ListItem, meta: El, bg: Color) -> El {
    let title = text(item.title.as_str())
        .font(TextStyle::new(13.0, 500.0))
        .color(Color::WHITE)
        .grow(1.0)
        .shrink()
        .truncate();
    let meta = meta
        .font(TextStyle::new(12.0, 400.0))
        .color(Color::WHITE.alpha(0.65));
    row()
        .w_full()
        .h(ROW_H)
        .px(12.0)
        .gap(10.0)
        .center_y()
        .fill(bg)
        .child(title)
        .child(meta)
}

fn list_row_for(s: &ListState, i: usize) -> El {
    let item = &s.items[i];
    let hi = !s.versioned && i == (s.tick as usize) % s.items.len();
    let bg = if hi {
        ACCENT.alpha(0.16)
    } else {
        Color::WHITE.alpha(0.03)
    };
    let meta = if s.versioned {
        text(item.detail.as_str())
    } else {
        el::text_fmt(format_args!("{} #{}", item.detail, s.tick))
    };
    build_list_row(item, meta, bg)
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let content = if s.virtualized {
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.items.len(),
                ROW_H,
                |s: &ListState, i| Cow::Borrowed(s.items[i].key.as_str()),
                list_row_for,
            );
        if s.versioned {
            list.virtual_rows_version(0u64)
        } else {
            list
        }
    } else {
        col()
            .key("rows")
            .w_full()
            .children((0..s.items.len()).map(|i| list_row_for(s, i).key(s.items[i].key.as_str())))
    };
    scroll_shell("viewport", content)
}

fn run_rebuild_50k(virtualized: bool, runs: usize) -> BenchResult {
    let name = if virtualized {
        "rebuild_50k_virt"
    } else {
        "rebuild_50k_eager"
    };
    let state = ListState {
        items: make_list_items(LIST_50K),
        tick: 0,
        virtualized,
        versioned: false,
    };
    let mut rt = make_runtime(state, list_view, (1120.0, 760.0));
    let res = measure(
        name,
        "list",
        "ms",
        2,
        runs,
        1,
        |_| {
            rt.state.tick += 1;
            rt.invalidate();
            rt.frame(1.0 / 120.0);
            black_box(rt.instances().len());
        },
        String::new(),
    );
    BenchResult {
        notes: format!("50,000 rows, {} layout nodes", rt.stats.layout_nodes),
        ..res
    }
}

pub(crate) fn run_rebuild_50k_virt(runs: usize) -> BenchResult {
    run_rebuild_50k(true, runs)
}

pub(crate) fn run_rebuild_50k_eager(runs: usize) -> BenchResult {
    run_rebuild_50k(false, runs)
}

pub(crate) fn run_resize_10k(virtualized: bool, runs: usize) -> BenchResult {
    let name = if virtualized {
        "resize_10k_virt"
    } else {
        "resize_10k_eager"
    };
    let state = ListState {
        items: make_list_items(RESIZE_ROWS),
        tick: 0,
        virtualized,
        versioned: true,
    };
    let mut rt = make_runtime(state, list_view, (960.0, 760.0));
    let res = measure(
        name,
        "resize",
        "ms",
        2,
        runs,
        1,
        |step| {
            let width = if step % 2 == 0 { 1280.0 } else { 960.0 };
            rt.set_viewport((width, 760.0), 2.0);
            rt.frame(1.0 / 120.0);
            black_box(rt.instances().len());
        },
        String::new(),
    );
    BenchResult {
        notes: format!(
            "10,000 rows 960px<->1280px, {} layout nodes",
            rt.stats.layout_nodes
        ),
        ..res
    }
}

// ── 4. dynamic_list_churn_virt ───────────────────────────────────────────────

struct ChurnItem {
    key: String,
    label: String,
    rev: u32,
}

struct ChurnState {
    items: Vec<ChurnItem>,
    next_id: usize,
    version: u64,
}

fn churn_view(s: &ChurnState, _: &mut Cx<ChurnState>) -> El {
    let list = col()
        .key("churn-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.items.len(),
            ROW_H,
            |s: &ChurnState, i| Cow::Borrowed(s.items[i].key.as_str()),
            |s: &ChurnState, i| {
                let item = &s.items[i];
                let bg = Color::WHITE.alpha(if item.rev % 2 == 0 { 0.03 } else { 0.06 });
                let label = text(item.label.as_str())
                    .font(TextStyle::new(13.0, 400.0))
                    .color(Color::WHITE)
                    .grow(1.0)
                    .shrink()
                    .truncate();
                let rev = el::text_fmt(format_args!("r{}", item.rev))
                    .font(TextStyle::new(12.0, 500.0))
                    .color(ACCENT);
                row()
                    .w_full()
                    .h(ROW_H)
                    .px(12.0)
                    .gap(8.0)
                    .center_y()
                    .fill(bg)
                    .child(label)
                    .child(rev)
            },
        )
        .virtual_rows_version(s.version);
    scroll_shell("churn-viewport", list)
}

pub(crate) fn run_dynamic_list_churn_virt(runs: usize) -> BenchResult {
    let items: Vec<ChurnItem> = (0..CHURN_ROWS)
        .map(|i| ChurnItem {
            key: format!("c-{i}"),
            label: format!("Event stream record {i:05} ready"),
            rev: 0,
        })
        .collect();
    let state = ChurnState {
        items,
        next_id: CHURN_ROWS,
        version: 0,
    };
    let mut rt = make_runtime(state, churn_view, (1120.0, 760.0));
    let res = measure(
        "dynamic_list_churn_virt",
        "list",
        "ms",
        3,
        runs,
        1,
        |step| {
            let s = &mut rt.state;
            if s.items.len() > 8 {
                s.items.remove(3);
            }
            let id = s.next_id;
            s.next_id += 1;
            s.items.insert(
                1,
                ChurnItem {
                    key: format!("c-{id}"),
                    label: format!("Inserted stream record {id:05} at step {step}"),
                    rev: 1,
                },
            );
            s.items.swap(0, 5);
            let target = (step * 3) % 12;
            s.items[target].rev += 1;
            s.items[target].label = format!(
                "Mutated record {} rev {}",
                s.items[target].key, s.items[target].rev
            );
            s.version += 1;
            rt.invalidate();
            rt.frame(1.0 / 120.0);
            black_box(rt.instances().len());
        },
        String::new(),
    );
    BenchResult {
        notes: format!(
            "{} rows (insert+delete+reorder+mutate), {} layout nodes",
            rt.state.items.len(),
            rt.stats.layout_nodes
        ),
        ..res
    }
}

// ── 5. side_spring_split ─────────────────────────────────────────────────────

struct SideSplitState {
    main: Vec<(String, String, String, String)>,
    side: Vec<(String, String, String)>,
    side_w: Live<f32>,
    dim: Live<f32>,
}

fn side_spring_view(s: &SideSplitState, _: &mut Cx<SideSplitState>) -> El {
    let title_style = TextStyle::new(13.0, 500.0);
    let body_style = TextStyle::new(12.0, 400.0);
    let badge_style = TextStyle::new(11.0, 500.0);
    let main_rows = s.main.iter().enumerate().map(|(i, (title, sub, tag, seq))| {
        let header = row()
            .w_full()
            .center_y()
            .gap(6.0)
            .child(el().size(8.0, 8.0).radius(4.0).fill(ACCENT))
            .child(text(title.as_str()).font(title_style).color(Color::WHITE).grow(1.0))
            .child(el().px(6.0).py(1.0).radius(4.0).fill(ACCENT.alpha(0.18)).child(text(tag.as_str()).font(badge_style).color(ACCENT)))
            .child(el().px(6.0).py(1.0).radius(4.0).fill(Color::WHITE.alpha(0.06)).child(text(seq.as_str()).font(badge_style).color(Color::WHITE.alpha(0.75))));
        col()
            .key(format!("m-{i}"))
            .w_full()
            .max_w(720.0)
            .h(56.0)
            .shrink_by(0.0)
            .px(12.0)
            .py(6.0)
            .gap(4.0)
            .radius(6.0)
            .fill(CARD_BG)
            .border(1.0, BORDER)
            .child(header)
            .child(text(sub.as_str()).font(body_style).color(Color::WHITE.alpha(0.65)))
    });
    let main = col()
        .key("main-pane")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .paint_contained([44.0, 36.0])
        .child(
            col()
                .key("main-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(col().w_full().center().growth(GrowthSpec::default()).gap(8.0).py(12.0).children(main_rows)),
        );
    let side_rows = s.side.iter().enumerate().map(|(i, (label, m1, m2))| {
        row()
            .key(format!("s-{i}"))
            .w_full()
            .h(32.0)
            .shrink_by(0.0)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .fill(CARD_BG)
            .border(1.0, BORDER)
            .child(el().size(14.0, 14.0).radius(3.0).fill(ACCENT.alpha(0.35)))
            .child(text(label.as_str()).font(body_style).color(Color::WHITE).grow(1.0))
            .child(text(m1.as_str()).font(badge_style).color(Color::WHITE.alpha(0.70)))
            .child(el().px(5.0).py(1.0).radius(3.0).fill(ACCENT.alpha(0.15)).child(text(m2.as_str()).font(badge_style).color(ACCENT)))
    });
    let side_col = col()
        .key("side-column")
        .size(440.0, 998.0)
        .shrink_by(0.0)
        .fill(BG)
        .paint_contained_self()
        .child(col().key("context-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).children(side_rows))
        .child(el().key("side-dim").absolute(0.0, 0.0).size(440.0, 998.0).fill(Color::BLACK).live_opacity(s.dim.smooth(Spring::new(0.18, 0.0))));
    let side_region = el()
        .key("side-region")
        .w(0.0)
        .min_w(0.0)
        .h_full()
        .shrink_by(0.0)
        .live_width(s.side_w.smooth(Spring::new(0.3, 0.0)).rest_within(0.25))
        .clip_soft(0.0)
        .motion_snaps()
        .child(side_col);
    row().key("split-root").w_full().h_full().fill(BG).child(main).child(side_region)
}

pub(crate) fn run_side_spring_split(runs: usize) -> BenchResult {
    let tags = ["read", "edit", "bash", "grep"];
    let state = SideSplitState {
        main: (0..120)
            .map(|i| (format!("Timeline message card #{i:03}"), format!("Updated spatial node transform for turn {i}"), tags[i % tags.len()].to_string(), format!("#{i:03}")))
            .collect(),
        side: (0..80)
            .map(|i| (format!("crates/rune/src/module_{i:02}.rs"), format!("+{}", (i * 7) % 90 + 3), format!("{}B", 128 + i * 16)))
            .collect(),
        side_w: Live::new(0.0),
        dim: Live::new(0.0),
    };
    let mut rt = Runtime::with_text(state, side_spring_view, (1520.0, 998.0), Env::new(true, 1.0520834), warmed_fonts());
    rt.frame(0.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let (mut max_sn, mut max_rigid) = (0usize, 0usize);
    let res = measure(
        "side_spring_split",
        "resize",
        "ms",
        8,
        runs,
        1,
        |step| {
            if step % 30 == 0 {
                let open = (step / 30) % 2 == 0;
                rt.state.side_w.set(if open { 440.0 } else { 0.0 });
                rt.state.dim.set(if open { 0.35 } else { 0.0 });
            }
            rt.frame(1.0 / 60.0);
            max_sn = max_sn.max(rt.spatial_nodes().len());
            max_rigid = max_rigid.max(rt.core().paint.spatial.rigid.scopes.len());
            black_box(rt.instances().len());
        },
        String::new(),
    );
    BenchResult {
        notes: format!("1520x998@1.052x, 120+80 rows, {} layout nodes, peak spatial_nodes={}, rigid_scopes={}", rt.stats.layout_nodes, max_sn, max_rigid),
        ..res
    }
}
