#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::sync::Arc;

use core::mem::size_of;
use taffy::geometry::{Line, Rect, Size};
use taffy::style::{
    AlignItems, AlignSelf, BoxSizing, Contain, CoreStyle, Dimension, Direction, Display,
    FlexDirection, FlexboxContainerStyle, FlexboxItemStyle, GridAutoFlow, GridContainerStyle,
    GridItemStyle, GridPlacement, Overflow, Position, Style, TextAlign,
};
use taffy::style_helpers::{TaffyZero, auto, fr, length, line, percent, span};

use super::cold::{BoxModelStyle, ColdStyle};
use super::CompactStyle;
use crate::LayoutStore;

fn assert_is_box_model(cs: &CompactStyle, ctx: &str) {
    assert!(
        matches!(cs.extra.as_deref(), Some(ColdStyle::BoxModel(_))),
        "{ctx}: expected ColdStyle::BoxModel, got {:?}",
        cs.extra
    );
}

fn assert_is_full(cs: &CompactStyle, ctx: &str) {
    assert!(
        matches!(cs.extra.as_deref(), Some(ColdStyle::Full(_))),
        "{ctx}: expected ColdStyle::Full, got {:?}",
        cs.extra
    );
}

#[test]
fn compact_and_cold_style_size_locks() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(size_of::<CompactStyle>(), 64);
    assert!(size_of::<CompactStyle>() <= 64);
    assert!(
        size_of::<BoxModelStyle>() <= 128,
        "BoxModelStyle grew to {} B",
        size_of::<BoxModelStyle>()
    );
    assert!(
        size_of::<ColdStyle>() <= 160,
        "ColdStyle grew to {} B (Full variant must stay boxed)",
        size_of::<ColdStyle>()
    );
    assert!(
        size_of::<ColdStyle>() < size_of::<Style>() / 2,
        "ColdStyle ({}) must stay far smaller than taffy::Style ({})",
        size_of::<ColdStyle>(),
        size_of::<Style>()
    );
}

#[test]
fn box_model_round_trips_all_setters_and_collapses_inline() {
    let base_taffy = || Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Row,
        flex_shrink: 0.0,
        position: Position::Relative,
        ..Style::DEFAULT
    };

    // Margins (left, right, top, bottom, x, y).
    let mut cs = CompactStyle::rune_base(FlexDirection::Row);
    let mut ts = base_taffy();
    cs.set_margin_left(6.5);
    cs.set_margin_right(8.25);
    cs.set_margin_top(4.0);
    cs.set_margin_bottom(12.75);
    ts.margin = Rect {
        left: length(6.5),
        right: length(8.25),
        top: length(4.0),
        bottom: length(12.75),
    };
    assert_is_box_model(&cs, "margins");
    assert_eq!(cs.to_style(), ts);
    assert_eq!(CoreStyle::margin(&cs), ts.margin);
    assert!(cs == ts);
    assert_eq!(cs, CompactStyle::from_style(ts.clone()));
    cs.set_margin_x(0.0);
    cs.set_margin_y(0.0);
    assert_eq!(cs.heap_bytes(), 0, "clearing margins collapses back to inline");
    assert_eq!(cs.to_style(), base_taffy());

    // Absolute inset & position (including Fixed / Sticky via from_style).
    let mut cs = CompactStyle::rune_base(FlexDirection::Row);
    let inset = Rect {
        left: length(10.0),
        right: percent(0.15),
        top: auto(),
        bottom: length(24.5),
    };
    cs.set_absolute_inset(inset);
    let mut ts = base_taffy();
    ts.position = Position::Absolute;
    ts.inset = inset;
    assert_is_box_model(&cs, "absolute inset");
    assert_eq!(cs.position(), Position::Absolute);
    assert_eq!(cs.inset(), inset);
    assert_eq!(cs.to_style(), ts);
    assert!(cs == ts);
    assert_eq!(cs, CompactStyle::from_style(ts));

    for pos in [Position::Fixed, Position::Sticky] {
        let mut s = base_taffy();
        s.position = pos;
        let mut fixed = CompactStyle::from_style(s.clone());
        assert_is_box_model(&fixed, "fixed/sticky position");
        assert_eq!(fixed.position(), pos);
        assert_eq!(fixed.to_style(), s);
        assert!(fixed == s);
        fixed.set_position_absolute();
        assert_eq!(fixed.position(), Position::Absolute);
        assert_eq!(fixed.heap_bytes(), 0, "switching Fixed/Sticky to Absolute collapses inline");
    }

    // Borders ([top, right, bottom, left] argument order).
    let mut cs = CompactStyle::rune_base(FlexDirection::Row);
    cs.set_border([1.0, 2.0, 3.0, 4.0]);
    let mut ts = base_taffy();
    ts.border = Rect {
        top: length(1.0),
        right: length(2.0),
        bottom: length(3.0),
        left: length(4.0),
    };
    assert_is_box_model(&cs, "border");
    assert_eq!(CoreStyle::border(&cs), ts.border);
    assert_eq!(cs.to_style(), ts);
    assert!(cs == ts);
    cs.set_border([0.0; 4]);
    assert_eq!(cs.heap_bytes(), 0, "clearing border collapses inline");

    // Non-bf16 gap, flex_grow, flex_shrink, and non-zero/auto flex_basis.
    let mut cs = CompactStyle::rune_base(FlexDirection::Column);
    cs.set_gap(10.123, 5.456);
    cs.set_flex_grow(0.333_333);
    cs.set_flex_shrink(0.777_777);
    cs.set_flex_basis(percent(0.4));
    let mut ts = Style {
        display: Display::Flex,
        flex_direction: FlexDirection::Column,
        position: Position::Relative,
        gap: Size {
            width: length(10.123),
            height: length(5.456),
        },
        flex_grow: 0.333_333,
        flex_shrink: 0.777_777,
        flex_basis: percent(0.4),
        ..Style::DEFAULT
    };
    assert_is_box_model(&cs, "non-bf16 flex/gap");
    assert_eq!(FlexboxContainerStyle::gap(&cs), ts.gap);
    assert_eq!(FlexboxItemStyle::flex_grow(&cs), ts.flex_grow);
    assert_eq!(FlexboxItemStyle::flex_shrink(&cs), ts.flex_shrink);
    assert_eq!(FlexboxItemStyle::flex_basis(&cs), ts.flex_basis);
    assert_eq!(cs.to_style(), ts);
    assert!(cs == ts);
    assert_eq!(cs, CompactStyle::from_style(ts.clone()));

    cs.set_grow(0.1234);
    ts.flex_grow = 0.1234;
    ts.flex_shrink = 1.0;
    ts.flex_basis = Dimension::ZERO;
    assert_is_box_model(&cs, "non-bf16 set_grow");
    assert_eq!(cs.to_style(), ts);

    cs.set_gap(8.0, 4.0);
    cs.set_grow(1.5);
    assert_eq!(cs.heap_bytes(), 0, "restoring bf16 gap/grow collapses inline");

    // Aspect ratio, contain, justify_items, justify_self, grid_auto_flow, grid placement.
    let mut cs = CompactStyle::rune_base(FlexDirection::Row);
    cs.set_aspect_ratio(Some(16.0 / 9.0));
    cs.set_contain(Contain::CONTENT);
    cs.set_justify_items(AlignItems::CENTER);
    cs.set_justify_self(Some(AlignSelf::END));
    cs.set_grid_auto_flow(GridAutoFlow::ColumnDense);
    cs.set_grid_place(2, 3, 1, 2);
    let mut ts = base_taffy();
    ts.aspect_ratio = Some(16.0 / 9.0);
    ts.contain = Contain::CONTENT;
    ts.justify_items = AlignItems::CENTER;
    ts.justify_self = Some(AlignSelf::END);
    ts.grid_auto_flow = GridAutoFlow::ColumnDense;
    ts.grid_column = Line {
        start: line(3),
        end: span(3),
    };
    ts.grid_row = Line {
        start: line(2),
        end: span(2),
    };
    assert_is_box_model(&cs, "aspect/contain/grid-placement");
    assert_eq!(cs.aspect_ratio(), ts.aspect_ratio);
    assert_eq!(cs.contain(), ts.contain);
    assert_eq!(GridContainerStyle::justify_items(&cs), ts.justify_items);
    assert_eq!(GridItemStyle::justify_self(&cs), ts.justify_self);
    assert_eq!(GridContainerStyle::grid_auto_flow(&cs), ts.grid_auto_flow);
    assert_eq!(GridItemStyle::grid_column(&cs), ts.grid_column);
    assert_eq!(GridItemStyle::grid_row(&cs), ts.grid_row);
    assert_eq!(cs.to_style(), ts);
    assert!(cs == ts);
    assert_eq!(cs, CompactStyle::from_style(ts));

    let mut cell = CompactStyle::rune_base(FlexDirection::Row);
    cell.set_grid_cell(4);
    assert_is_box_model(&cell, "set_grid_cell");
    assert_eq!(
        GridItemStyle::grid_column(&cell),
        Line {
            start: line(5),
            end: span(1),
        }
    );
    assert_eq!(
        GridItemStyle::grid_row(&cell),
        Line {
            start: line(1),
            end: span(1),
        }
    );
}

#[test]
fn full_upgrade_for_grid_templates_and_exotic_fields_and_demotion_back() {
    // Grid container tracks upgrade from BoxModel to Full while preserving BoxModel fields.
    let mut cs = CompactStyle::rune_base(FlexDirection::Row);
    cs.set_margin_x(8.0);
    assert_is_box_model(&cs, "before grid upgrade");

    cs.set_equal_columns(3);
    assert_is_full(&cs, "after set_equal_columns");
    assert_eq!(cs.display(), Display::Grid);
    assert_eq!(
        CoreStyle::margin(&cs),
        Rect {
            left: length(8.0),
            right: length(8.0),
            top: length(0.0),
            bottom: length(0.0),
        }
    );
    let expected = Style {
        display: Display::Grid,
        position: Position::Relative,
        flex_shrink: 0.0,
        margin: Rect {
            left: length(8.0),
            right: length(8.0),
            top: length(0.0),
            bottom: length(0.0),
        },
        grid_template_columns: vec![fr(1.0); 3],
        ..Style::DEFAULT
    };
    assert_eq!(cs.to_style(), expected);
    assert!(cs == expected);

    // Clearing grid tracks + Display::Grid demotes cleanly back to BoxModel (not Full).
    cs.modify_cold(|s| {
        s.display = Display::Flex;
        s.grid_template_columns.clear();
    });
    assert_is_box_model(&cs, "demoted back to BoxModel after clearing grid tracks");
    assert_eq!(CoreStyle::margin(&cs).left, length(8.0));

    // Exotic dimension (`min_content`), BoxSizing::ContentBox, Direction::Rtl, TextAlign,
    // and named GridPlacement all select ColdStyle::Full and round-trip faithfully.
    let mut exotic = CompactStyle::rune_base(FlexDirection::Row);
    exotic.set_width(Dimension::min_content());
    assert_is_full(&exotic, "min_content width");
    assert_eq!(exotic.size().width, Dimension::min_content());

    let named_grid_item = Style {
        grid_column: Line {
            start: GridPlacement::NamedLine("sidebar".into(), 1),
            end: GridPlacement::NamedSpan("content".into(), 2),
        },
        ..Style::DEFAULT
    };
    let named_cs = CompactStyle::from_style(named_grid_item.clone());
    assert_is_full(&named_cs, "named grid placement");
    assert_eq!(named_cs.to_style(), named_grid_item);
    assert!(named_cs == named_grid_item);

    let full_flags = Style {
        box_sizing: BoxSizing::ContentBox,
        direction: Direction::Rtl,
        text_align: TextAlign::LegacyCenter,
        scrollbar_width: 12.0,
        ..Style::DEFAULT
    };
    let full_cs = CompactStyle::from_style(full_flags.clone());
    assert_is_full(&full_cs, "content-box/rtl/text-align");
    assert_eq!(full_cs.to_style(), full_flags);
    assert!(full_cs == full_flags);
}

#[test]
fn arc_sharing_cow_mutation_and_deduped_storage_stats() {
    // 1. BoxModel clones share the exact same Arc allocation and compare equal via Arc::ptr_eq.
    let mut a = CompactStyle::rune_base(FlexDirection::Row);
    a.set_margin_y(6.0);
    a.set_border([1.0, 1.0, 1.0, 1.0]);
    assert_is_box_model(&a, "shared box model");

    let b = a.clone();
    let ptr_a = Arc::as_ptr(a.extra.as_ref().unwrap());
    let ptr_b = Arc::as_ptr(b.extra.as_ref().unwrap());
    assert_eq!(ptr_a, ptr_b, "cloned CompactStyle must share Arc<ColdStyle>");
    assert_eq!(Arc::strong_count(a.extra.as_ref().unwrap()), 2);
    assert_eq!(a, b);

    // Mutating a hot inline field on a BoxModel clone keeps Arc shared while PartialEq diverges.
    let mut c = a.clone();
    c.set_width(length(180.0));
    c.set_pad_left(10.0);
    c.set_overflow(Overflow::Hidden, Overflow::Clip);
    assert!(
        Arc::ptr_eq(a.extra.as_ref().unwrap(), c.extra.as_ref().unwrap()),
        "hot inline mutations on BoxModel must not clone Arc<ColdStyle>"
    );
    assert_ne!(a, c, "Arc::ptr_eq fast path must still check inline fields on BoxModel");

    // Mutating a cold field on a shared BoxModel copy-on-writes without touching original `a`.
    let mut d = a.clone();
    d.set_margin_left(20.0);
    assert!(!Arc::ptr_eq(a.extra.as_ref().unwrap(), d.extra.as_ref().unwrap()));
    assert_eq!(CoreStyle::margin(&a).left, length(0.0));
    assert_eq!(CoreStyle::margin(&d).left, length(20.0));
    assert_ne!(a, d);

    // 2. Full clones share Arc and copy-on-write on both modify_cold and sync setters.
    let mut g1 = CompactStyle::rune_base(FlexDirection::Row);
    g1.set_equal_columns(4);
    let g2 = g1.clone();
    assert!(Arc::ptr_eq(g1.extra.as_ref().unwrap(), g2.extra.as_ref().unwrap()));
    assert_eq!(g1, g2);

    let mut g3 = g1.clone();
    g3.set_align_items(AlignItems::CENTER);
    assert!(!Arc::ptr_eq(g1.extra.as_ref().unwrap(), g3.extra.as_ref().unwrap()));
    assert_eq!(g1.to_style().align_items, AlignItems::NORMAL);
    assert_eq!(g3.to_style().align_items, AlignItems::CENTER);
    assert_ne!(g1, g3);

    // 3. heap_bytes_dedup and LayoutStore::storage_stats count shared Arcs once.
    let mut seen = HashSet::new();
    let bm_bytes = a.heap_bytes();
    assert!(bm_bytes > 0 && bm_bytes <= 192, "BoxModel Arc bytes={bm_bytes}");
    assert_eq!(a.heap_bytes_dedup(&mut seen), bm_bytes);
    assert_eq!(b.heap_bytes_dedup(&mut seen), 0, "second clone shares Arc -> 0 extra bytes");
    assert_eq!(c.heap_bytes_dedup(&mut seen), 0, "inline-modified clone still shares Arc");
    assert_eq!(d.heap_bytes_dedup(&mut seen), bm_bytes, "COW clone owns distinct Arc");

    let mut store = LayoutStore::new();
    store.begin_commit();
    let mark_root = store.begin_children();
    for i in 0..32u64 {
        let m = store.begin_children();
        let (slot, _) = store.sync_node(100 + i, (i + 1) as u32, a.clone(), None, false, m, false);
        store.push_child(slot);
    }
    let (mut root, _) = store.sync_node(1, 0, g1.clone(), None, false, mark_root, false);
    store.end_commit(&mut root, |_, _| {});

    let stats = store.storage_stats();
    assert_eq!(
        stats.cold_style_bytes,
        bm_bytes + g1.heap_bytes(),
        "32 shared BoxModel clones + 1 Full grid container must count each Arc exactly once"
    );
}
