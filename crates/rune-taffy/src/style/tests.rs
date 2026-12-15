#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::rc::Rc;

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
    assert_eq!(size_of::<CompactStyle>(), 48);
    assert!(size_of::<CompactStyle>() <= 48);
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
fn rc_sharing_cow_mutation_and_deduped_storage_stats() {
    // 1. BoxModel clones share the exact same Rc allocation and compare equal via Rc::ptr_eq.
    let mut a = CompactStyle::rune_base(FlexDirection::Row);
    a.set_margin_y(6.0);
    a.set_border([1.0, 1.0, 1.0, 1.0]);
    assert_is_box_model(&a, "shared box model");

    let b = a.clone();
    let ptr_a = Rc::as_ptr(a.extra.as_ref().unwrap());
    let ptr_b = Rc::as_ptr(b.extra.as_ref().unwrap());
    assert_eq!(ptr_a, ptr_b, "cloned CompactStyle must share Rc<ColdStyle>");
    assert_eq!(Rc::strong_count(a.extra.as_ref().unwrap()), 2);
    assert_eq!(a, b);

    // Mutating a hot inline field on a BoxModel clone keeps Rc shared while PartialEq diverges.
    let mut c = a.clone();
    c.set_width(length(180.0));
    c.set_pad_left(10.0);
    c.set_overflow(Overflow::Hidden, Overflow::Clip);
    assert!(
        Rc::ptr_eq(a.extra.as_ref().unwrap(), c.extra.as_ref().unwrap()),
        "hot inline mutations on BoxModel must not clone Rc<ColdStyle>"
    );
    assert_ne!(a, c, "Rc::ptr_eq fast path must still check inline fields on BoxModel");

    // Mutating a cold field on a shared BoxModel copy-on-writes without touching original `a`.
    let mut d = a.clone();
    d.set_margin_left(20.0);
    assert!(!Rc::ptr_eq(a.extra.as_ref().unwrap(), d.extra.as_ref().unwrap()));
    assert_eq!(CoreStyle::margin(&a).left, length(0.0));
    assert_eq!(CoreStyle::margin(&d).left, length(20.0));
    assert_ne!(a, d);

    // 2. Full clones share Rc and copy-on-write on both modify_cold and sync setters.
    let mut g1 = CompactStyle::rune_base(FlexDirection::Row);
    g1.set_equal_columns(4);
    let g2 = g1.clone();
    assert!(Rc::ptr_eq(g1.extra.as_ref().unwrap(), g2.extra.as_ref().unwrap()));
    assert_eq!(g1, g2);

    let mut g3 = g1.clone();
    g3.set_align_items(AlignItems::CENTER);
    assert!(!Rc::ptr_eq(g1.extra.as_ref().unwrap(), g3.extra.as_ref().unwrap()));
    assert_eq!(g1.to_style().align_items, AlignItems::NORMAL);
    assert_eq!(g3.to_style().align_items, AlignItems::CENTER);
    assert_ne!(g1, g3);

    // 3. heap_bytes_dedup stays zero-alloc for uniquely owned cold styles and deduplicates shared Rcs.
    let bm_bytes = a.heap_bytes();
    assert!(bm_bytes > 0 && bm_bytes <= 192, "BoxModel Rc bytes={bm_bytes}");

    let mut seen_unshared = HashSet::new();
    assert_eq!(Rc::strong_count(d.extra.as_ref().unwrap()), 1);
    assert_eq!(d.heap_bytes_dedup(&mut seen_unshared), bm_bytes);
    assert_eq!(
        seen_unshared.capacity(),
        0,
        "strong_count == 1 must not allocate in seen_styles"
    );

    let mut seen = HashSet::new();
    assert_eq!(a.heap_bytes_dedup(&mut seen), bm_bytes);
    assert_eq!(b.heap_bytes_dedup(&mut seen), 0, "second clone shares Rc -> 0 extra bytes");
    assert_eq!(c.heap_bytes_dedup(&mut seen), 0, "inline-modified clone still shares Rc");
    assert_eq!(d.heap_bytes_dedup(&mut seen), bm_bytes, "COW clone owns distinct Rc");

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
        "32 shared BoxModel clones + 1 Full grid container must count each Rc exactly once"
    );
}

#[test]
fn cross_tier_partial_eq_matches_semantics_across_full_box_model_and_inline() {
    // 1. BoxModel vs Inline (equal non-canonical BoxModel and unequal BoxModel).
    let mut inline = CompactStyle::rune_base(FlexDirection::Column);
    inline.set_width(length(120.0));
    inline.set_gap(8.0, 4.0);
    inline.set_grow(1.5);
    assert!(inline.extra.is_none());

    let mut bm_same = inline.clone();
    bm_same.extra = Some(Rc::new(ColdStyle::BoxModel(BoxModelStyle::from_inline(&inline))));
    assert_eq!(bm_same, inline);
    assert_eq!(inline, bm_same);

    let mut bm_diff_margin = inline.clone();
    bm_diff_margin.set_margin_left(4.0);
    assert_is_box_model(&bm_diff_margin, "margin differs from inline");
    assert_ne!(bm_diff_margin, inline);
    assert_ne!(inline, bm_diff_margin);

    let mut bm_whole = bm_same.clone();
    bm_whole.set_whole_rows();
    assert_ne!(bm_whole, inline);
    assert_ne!(inline, bm_whole);
    let mut inline_whole = inline.clone();
    inline_whole.set_whole_rows();
    assert_eq!(bm_whole, inline_whole);
    assert_eq!(inline_whole, bm_whole);

    // 2. Full vs BoxModel (both matching and differing).
    let mut bm = CompactStyle::rune_base(FlexDirection::Row);
    bm.set_margin_x(12.0);
    bm.set_border([1.0, 2.0, 3.0, 4.0]);
    bm.set_aspect_ratio(Some(1.5));
    assert_is_box_model(&bm, "bm for cross-tier eq");

    let mut full_same = bm.clone();
    full_same.extra = Some(Rc::new(ColdStyle::Full(Box::new(bm.to_style()))));
    assert_is_full(&full_same, "non-canonical full matching bm");
    assert_eq!(full_same, bm);
    assert_eq!(bm, full_same);

    let mut full_diff = bm.clone();
    full_diff.set_equal_columns(2);
    assert_is_full(&full_diff, "grid full differing from bm");
    assert_ne!(full_diff, bm);
    assert_ne!(bm, full_diff);

    let mut full_same_whole = full_same.clone();
    full_same_whole.set_whole_rows();
    assert_ne!(full_same_whole, bm);
    assert_ne!(bm, full_same_whole);

    // 3. Full vs Inline (matching non-canonical Full and differing Full).
    let mut full_inline = inline.clone();
    full_inline.extra = Some(Rc::new(ColdStyle::Full(Box::new(inline.to_style()))));
    assert_eq!(full_inline, inline);
    assert_eq!(inline, full_inline);
    assert_ne!(full_diff, inline);
    assert_ne!(inline, full_diff);
}

#[test]
fn take_box_placement_handles_unique_and_shared_box_model_and_full_styles() {
    // BoxModel: test both unique (Rc::try_unwrap Ok) and shared (Rc::try_unwrap Err) paths.
    for shared in [false, true] {
        let mut inner = CompactStyle::rune_base(FlexDirection::Column);
        inner.set_width(length(240.0));
        inner.set_margin_x(10.0);
        inner.set_border([1.0, 2.0, 3.0, 4.0]);
        inner.set_aspect_ratio(Some(2.0));
        inner.set_contain(Contain::PAINT);
        inner.set_justify_items(AlignItems::CENTER);
        inner.set_justify_self(Some(AlignSelf::END));
        inner.set_grid_place(1, 2, 0, 3);
        inner.set_overflow(Overflow::Hidden, Overflow::Scroll);
        inner.set_whole_rows();
        assert_is_box_model(&inner, "box model before take_box_placement");

        let snapshot = inner.to_style();
        let keeper = shared.then(|| inner.clone());
        if let Some(ref k) = keeper {
            assert_eq!(Rc::strong_count(k.extra.as_ref().unwrap()), 2);
        }

        let outer = inner.take_box_placement();

        // Outer takes placement/sizing/overflow; inner keeps border/contain/justify_items/whole_rows.
        assert_eq!(outer.size().width, length(240.0));
        assert_eq!(CoreStyle::margin(&outer).left, length(10.0));
        assert_eq!(outer.aspect_ratio(), Some(2.0));
        assert_eq!(GridItemStyle::justify_self(&outer), Some(AlignSelf::END));
        assert_eq!(
            GridItemStyle::grid_column(&outer),
            Line { start: line(2), end: span(2) }
        );
        assert_eq!(outer.overflow(), taffy::geometry::Point { x: Overflow::Hidden, y: Overflow::Scroll });
        assert_eq!(CoreStyle::border(&outer), Rect::zero());
        assert_eq!(outer.contain(), Contain::NONE);
        assert!(!outer.whole_rows());

        assert_eq!(CoreStyle::margin(&inner), Rect::zero());
        assert_eq!(inner.aspect_ratio(), None);
        assert_eq!(GridItemStyle::justify_self(&inner), None);
        assert_eq!(
            GridItemStyle::grid_column(&inner),
            Line { start: GridPlacement::Auto, end: GridPlacement::Auto }
        );
        assert_eq!(CoreStyle::border(&inner).top, length(1.0));
        assert_eq!(inner.contain(), Contain::PAINT);
        assert_eq!(GridContainerStyle::justify_items(&inner), AlignItems::CENTER);
        assert!(inner.whole_rows());
        assert_is_box_model(&inner, "inner retains BoxModel after take_box_placement");

        if let Some(k) = keeper {
            assert_eq!(k.to_style(), snapshot, "shared BoxModel clone must stay untouched");
        }
    }

    // Full (Grid container): test both unique (Ok) and shared (Err) branches.
    for shared in [false, true] {
        let mut inner = CompactStyle::rune_base(FlexDirection::Row);
        inner.set_equal_columns(3);
        inner.set_margin_top(14.0);
        inner.set_aspect_ratio(Some(1.25));
        inner.set_hidden(true);
        inner.set_whole_rows();
        assert_is_full(&inner, "grid full before take_box_placement");

        let snapshot = inner.to_style();
        let keeper = shared.then(|| inner.clone());
        if let Some(ref k) = keeper {
            assert_eq!(Rc::strong_count(k.extra.as_ref().unwrap()), 2);
        }

        let outer = inner.take_box_placement();

        assert_eq!(outer.display(), Display::None);
        assert_eq!(CoreStyle::margin(&outer).top, length(14.0));
        assert_eq!(outer.aspect_ratio(), Some(1.25));
        assert_is_box_model(&outer, "outer from hidden grid collapses to BoxModel");

        assert_eq!(inner.display(), Display::Grid, "hidden grid inner restores Display::Grid");
        assert_eq!(CoreStyle::margin(&inner), Rect::zero());
        assert_eq!(inner.aspect_ratio(), None);
        assert_eq!(inner.to_style().grid_template_columns, vec![fr(1.0); 3]);
        assert!(inner.whole_rows());
        assert_is_full(&inner, "inner keeps Full grid tracks");

        if let Some(k) = keeper {
            assert_eq!(k.to_style(), snapshot, "shared Full clone must stay untouched");
        }
    }
}

#[test]
fn f16_exact_packing_and_cold_spill_preserve_bit_exact_f32_round_trips() {
    use super::half::{ONE_F16, pack_f16_exact, unpack_f16};

    assert_eq!(pack_f16_exact(1.0), Some(ONE_F16));
    assert_eq!(unpack_f16(ONE_F16).to_bits(), 1.0f32.to_bits());
    assert_eq!(pack_f16_exact(0.0).map(|h| unpack_f16(h).to_bits()), Some(0.0f32.to_bits()));
    assert_eq!(pack_f16_exact(-0.0).map(|h| unpack_f16(h).to_bits()), Some((-0.0f32).to_bits()));

    // Every integer in 0..=2048, every half-pixel up to 1024.0, and every quarter-pixel up to
    // 512.0 packs bit-exactly inline.
    for n in 0..=2048u32 {
        let v = n as f32;
        let h = pack_f16_exact(v).expect("integer <= 2048 must fit f16");
        assert_eq!(unpack_f16(h).to_bits(), v.to_bits());
    }
    for n in 0..=2048u32 {
        let v = n as f32 * 0.5;
        let h = pack_f16_exact(v).expect("half-pixel <= 1024 must fit f16");
        assert_eq!(unpack_f16(h).to_bits(), v.to_bits());
    }
    for n in 0..=2048u32 {
        let v = n as f32 * 0.25;
        let h = pack_f16_exact(v).expect("quarter-pixel <= 512 must fit f16");
        assert_eq!(unpack_f16(h).to_bits(), v.to_bits());
    }
    for exact in [-1.0f32, -16.5, 0.125, 0.375, 65504.0, 2.0f32.powi(-14)] {
        let h = pack_f16_exact(exact).expect("normal exact f16");
        assert_eq!(unpack_f16(h).to_bits(), exact.to_bits());
    }

    // Values that cannot round-trip bit-exactly must return None and spill cleanly.
    for non_exact in [
        2049.0f32,
        65536.0,
        100_000.0,
        0.1,
        0.333_333,
        12.345,
        1e-6,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ] {
        assert_eq!(pack_f16_exact(non_exact), None, "{non_exact} must spill");
    }

    // Full f32 `size.width` / `size.height` (4K viewports, animated widths, large virtual spacers)
    // stay 100% inline with zero heap allocation.
    let mut wide = CompactStyle::rune_base(FlexDirection::Column);
    wide.set_width(length(2560.75));
    wide.set_height(length(123_456.78));
    wide.set_min_width(length(320.5));
    wide.set_max_width(length(1920.0));
    wide.set_pad_left(12.5);
    wide.set_pad_right(12.5);
    wide.set_pad_top(8.25);
    wide.set_pad_bottom(8.25);
    wide.set_gap(300.0, 14.5);
    assert_eq!(wide.heap_bytes(), 0, "4K size + f16 min/max/pad/gap must stay inline");
    assert_eq!(wide.size(), Size { width: length(2560.75), height: length(123_456.78) });
    assert_eq!(wide.min_size().width, length(320.5));
    assert_eq!(wide.max_size().width, length(1920.0));
    assert_eq!(wide.inline_length_padding(), Some([12.5, 8.25, 12.5, 8.25]));

    // Virtual-list non-f16 padding (> 65504 px or fine fractions) spills into compact
    // ColdStyle::BoxModel (NOT 552 B ColdStyle::Full), preserves exact f32 + inline_length_padding,
    // and collapses back to inline once restored to f16-exact values.
    let mut vlist = CompactStyle::rune_base(FlexDirection::Column);
    vlist.set_pad_left(8.0);
    vlist.set_pad_top(70_000.5);
    vlist.set_pad_bottom(12.345);
    assert_is_box_model(&vlist, "virtual list large/fractional padding stays in BoxModel");
    assert_eq!(vlist.padding().left, length(8.0));
    assert_eq!(vlist.padding().top, length(70_000.5));
    assert_eq!(vlist.padding().bottom, length(12.345));
    assert_eq!(vlist.inline_length_padding(), Some([8.0, 70_000.5, 0.0, 12.345]));
    let vlist_rt = CompactStyle::from_style(vlist.to_style());
    assert_is_box_model(&vlist_rt, "from_style preserves BoxModel for non-f16 padding");
    assert_eq!(vlist, vlist_rt);
    assert!(vlist == vlist.to_style());
    vlist.set_pad_top(16.0);
    vlist.set_pad_bottom(4.0);
    assert_eq!(vlist.heap_bytes(), 0, "restoring f16-exact padding collapses back inline");
    assert_eq!(vlist.inline_length_padding(), Some([8.0, 16.0, 0.0, 4.0]));

    // Non-f16 min/max lengths spill losslessly to ColdStyle::Full and demote back to BoxModel /
    // inline once restored.
    let mut spilled = CompactStyle::rune_base(FlexDirection::Row);
    spilled.set_pad_left(12.345);
    spilled.set_min_width(length(2049.0));
    spilled.set_max_height(percent(0.333));
    assert_is_full(&spilled, "non-f16 min/max");
    assert_eq!(spilled.padding().left, length(12.345));
    assert_eq!(spilled.min_size().width, length(2049.0));
    assert_eq!(spilled.max_size().height, percent(0.333));
    assert_eq!(spilled.inline_length_padding(), None);
    let round_trip = CompactStyle::from_style(spilled.to_style());
    assert_eq!(spilled, round_trip);
    assert_eq!(round_trip.padding().left, length(12.345));
    assert_eq!(round_trip.min_size().width, length(2049.0));
    assert_eq!(round_trip.max_size().height, percent(0.333));

    spilled.set_min_width(length(2048.0));
    spilled.set_max_height(auto());
    assert_is_box_model(&spilled, "clearing non-f16 min/max demotes to BoxModel while pad is non-f16");
    assert_eq!(spilled.padding().left, length(12.345));
    spilled.set_pad_left(12.0);
    assert_eq!(spilled.heap_bytes(), 0, "restoring f16-exact pad/min/max collapses inline");
    assert_eq!(spilled.inline_length_padding(), Some([12.0, 0.0, 0.0, 0.0]));
}
#[test]
fn take_box_placement_preserves_basis_zero_for_definite_main_axis_and_auto_for_content_sized() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<CompactStyle>(), 48);

    // Inline `.grow(1.0)` on a vertical scrollport preserves `MODE_BASIS_ZERO` on inner.
    let mut grow_inline = CompactStyle::rune_base(FlexDirection::Column);
    grow_inline.set_grow(1.0);
    grow_inline.set_overflow(Overflow::Hidden, Overflow::Scroll);
    assert_eq!(grow_inline.heap_bytes(), 0);
    let grow_outer = grow_inline.take_box_placement();
    assert_eq!(grow_outer.flex_basis(), Dimension::ZERO);
    assert_eq!(grow_outer.flex_grow(), 1.0);
    assert_eq!(grow_inline.flex_basis(), Dimension::ZERO);
    assert_eq!(grow_inline.flex_grow(), 1.0);
    assert_eq!(grow_inline.flex_shrink(), 1.0);
    assert_eq!(grow_inline.size(), Size::auto());
    assert_eq!(grow_inline.heap_bytes(), 0);

    // Inline horizontal-only `.grow(1.0).scroll_x()` with `height: auto` must keep `AUTO` basis
    // on inner so the Column wrapper does not collapse intrinsic height in a non-stretching row.
    let mut grow_scroll_x = CompactStyle::rune_base(FlexDirection::Row);
    grow_scroll_x.set_grow(1.0);
    grow_scroll_x.set_overflow(Overflow::Scroll, Overflow::Hidden);
    let grow_x_outer = grow_scroll_x.take_box_placement();
    assert_eq!(grow_x_outer.flex_basis(), Dimension::ZERO);
    assert_eq!(grow_scroll_x.flex_basis(), Dimension::auto());
    assert_eq!(grow_scroll_x.heap_bytes(), 0);

    // Inline `.h(300.0)` and `.h_full()` (definite main-axis height) set `flex_basis: 0px` on inner
    // while keeping `outer.flex_basis()` at `AUTO`.
    for definite_h in [length(300.0), percent(1.0)] {
        let mut sized = CompactStyle::rune_base(FlexDirection::Column);
        sized.set_height(definite_h);
        sized.set_overflow(Overflow::Hidden, Overflow::Scroll);
        assert_eq!(sized.heap_bytes(), 0);
        let outer = sized.take_box_placement();
        assert_eq!(outer.size().height, definite_h);
        assert_eq!(outer.flex_basis(), Dimension::auto());
        assert_eq!(sized.size().height, Dimension::auto());
        assert_eq!(sized.flex_basis(), Dimension::ZERO);
        assert_eq!(sized.heap_bytes(), 0);
    }

    // Inline content-sized popover (`flex_basis: auto && height: auto`, e.g. `.max_h(240.0)`) keeps
    // `flex_basis: AUTO` on inner so the column wrapper still measures content height.
    let mut popover = CompactStyle::rune_base(FlexDirection::Column);
    popover.set_max_height(length(240.0));
    popover.set_overflow(Overflow::Hidden, Overflow::Scroll);
    let pop_outer = popover.take_box_placement();
    assert_eq!(pop_outer.max_size().height, length(240.0));
    assert_eq!(pop_outer.flex_basis(), Dimension::auto());
    assert_eq!(popover.flex_basis(), Dimension::auto());
    assert_eq!(popover.heap_bytes(), 0);

    // Cold `BoxModel`: definite `height` or vertical-scroll definite `flex_basis` preserve
    // `Dimension::ZERO`; horizontal-only `scroll_x` with auto height and content-sized popovers
    // keep `Dimension::auto()`.
    for (label, configure, expect_zero) in [
        (
            "boxmodel-grow-scroll-y",
            (|s: &mut CompactStyle| {
                s.set_grow(1.0);
                s.set_overflow(Overflow::Hidden, Overflow::Scroll);
                s.set_margin_x(8.0);
            }) as fn(&mut CompactStyle),
            true,
        ),
        (
            "boxmodel-grow-scroll-x",
            (|s: &mut CompactStyle| {
                s.set_grow(1.0);
                s.set_overflow(Overflow::Scroll, Overflow::Hidden);
                s.set_margin_x(8.0);
            }) as fn(&mut CompactStyle),
            false,
        ),
        (
            "boxmodel-height",
            (|s: &mut CompactStyle| {
                s.set_height(length(260.0));
                s.set_margin_x(8.0);
            }) as fn(&mut CompactStyle),
            true,
        ),
        (
            "boxmodel-pct-basis-scroll-y",
            (|s: &mut CompactStyle| {
                s.set_flex_basis(percent(0.5));
                s.set_overflow(Overflow::Hidden, Overflow::Scroll);
                s.set_margin_x(8.0);
            }) as fn(&mut CompactStyle),
            true,
        ),
        (
            "boxmodel-popover-max-h",
            (|s: &mut CompactStyle| {
                s.set_max_height(length(200.0));
                s.set_overflow(Overflow::Hidden, Overflow::Scroll);
                s.set_margin_x(8.0);
            }) as fn(&mut CompactStyle),
            false,
        ),
    ] {
        let mut inner = CompactStyle::rune_base(FlexDirection::Column);
        configure(&mut inner);
        assert_is_box_model(&inner, label);
        let _outer = inner.take_box_placement();
        let expected = if expect_zero {
            Dimension::ZERO
        } else {
            Dimension::auto()
        };
        assert_eq!(inner.flex_basis(), expected, "{label}");
    }

    // Cold `Full` (grid container): definite height -> `Dimension::ZERO`; auto height -> `AUTO`.
    let mut grid_fixed = CompactStyle::rune_base(FlexDirection::Row);
    grid_fixed.set_equal_columns(2);
    grid_fixed.set_height(length(320.0));
    assert_is_full(&grid_fixed, "grid-fixed before");
    let _ = grid_fixed.take_box_placement();
    assert_eq!(grid_fixed.flex_basis(), Dimension::ZERO);

    let mut grid_auto = CompactStyle::rune_base(FlexDirection::Row);
    grid_auto.set_equal_columns(2);
    grid_auto.set_max_height(length(320.0));
    assert_is_full(&grid_auto, "grid-auto before");
    let _ = grid_auto.take_box_placement();
    assert_eq!(grid_auto.flex_basis(), Dimension::auto());
}
#[test]
fn ignores_parent_width_and_height_across_inline_box_model_and_full_tiers() {
    // 1. Default / fixed / auto inline styles ignore both parent axes.
    let base = CompactStyle::rune_base(FlexDirection::Row);
    assert!(base.ignores_parent_width());
    assert!(base.ignores_parent_height());

    let mut fixed = CompactStyle::rune_base(FlexDirection::Column);
    fixed.set_width(length(120.0));
    fixed.set_height(length(40.0));
    fixed.set_min_width(length(32.0));
    fixed.set_max_height(length(200.0));
    fixed.set_padding_all(8.0);
    assert!(fixed.ignores_parent_width());
    assert!(fixed.ignores_parent_height());

    // 2. Inline percentage size / min_size / max_size disable only their own axis.
    for mut s in [
        {
            let mut x = CompactStyle::default();
            x.set_width(percent(0.5));
            x
        },
        {
            let mut x = CompactStyle::default();
            x.set_min_width(percent(0.25));
            x
        },
        {
            let mut x = CompactStyle::default();
            x.set_max_width(percent(0.75));
            x
        },
    ] {
        assert!(!s.ignores_parent_width());
        assert!(s.ignores_parent_height());
        s.set_width(length(50.0));
        s.set_min_width(auto());
        s.set_max_width(auto());
        assert!(s.ignores_parent_width());
    }

    for mut s in [
        {
            let mut x = CompactStyle::default();
            x.set_height(percent(0.5));
            x
        },
        {
            let mut x = CompactStyle::default();
            x.set_min_height(percent(0.25));
            x
        },
        {
            let mut x = CompactStyle::default();
            x.set_max_height(percent(0.75));
            x
        },
    ] {
        assert!(s.ignores_parent_width());
        assert!(!s.ignores_parent_height());
        s.set_height(length(50.0));
        s.set_min_height(auto());
        s.set_max_height(auto());
        assert!(s.ignores_parent_height());
    }

    // 3. Percentage padding on ANY side (including top/bottom!) disables ignores_parent_width
    //    in both inline f16-exact and BoxModel cold f32 tiers.
    let pad_pcts = [
        Rect { left: percent(0.5), right: length(0.0), top: length(0.0), bottom: length(0.0) },
        Rect { left: length(0.0), right: percent(0.5), top: length(0.0), bottom: length(0.0) },
        Rect { left: length(0.0), right: length(0.0), top: percent(0.5), bottom: length(0.0) },
        Rect { left: length(0.0), right: length(0.0), top: length(0.0), bottom: percent(0.5) },
    ];
    for p in pad_pcts {
        let cs = CompactStyle::from_style(Style { padding: p, ..Style::DEFAULT });
        assert!(cs.extra.is_none());
        assert!(!cs.ignores_parent_width(), "inline pct padding {p:?}");
        assert!(cs.ignores_parent_height());
    }
    let cold_pad_pct = CompactStyle::from_style(Style {
        padding: Rect {
            left: length(1.2345),
            right: length(0.0),
            top: percent(0.1),
            bottom: length(0.0),
        },
        ..Style::DEFAULT
    });
    assert_is_box_model(&cold_pad_pct, "cold pct padding");
    assert!(!cold_pad_pct.ignores_parent_width());
    assert!(cold_pad_pct.ignores_parent_height());

    // 4. BoxModel tier: length-only margin/border/padding ignore both axes; pct border, pct margin,
    //    and aspect_ratio disable accordingly.
    let mut bm_len = CompactStyle::rune_base(FlexDirection::Row);
    bm_len.set_margin_x(8.0);
    bm_len.set_margin_y(8.0);
    bm_len.set_border([1.0, 2.0, 3.0, 4.0]);
    bm_len.set_padding_all(1.2345);
    assert_is_box_model(&bm_len, "length-only BoxModel");
    assert!(bm_len.ignores_parent_width());
    assert!(bm_len.ignores_parent_height());

    let bm_border_pct = CompactStyle::from_style(Style {
        border: Rect { left: length(0.0), right: length(0.0), top: percent(0.05), bottom: length(0.0) },
        ..Style::DEFAULT
    });
    assert_is_box_model(&bm_border_pct, "pct border");
    assert!(!bm_border_pct.ignores_parent_width());
    assert!(bm_border_pct.ignores_parent_height());

    let bm_margin_pct = CompactStyle::from_style(Style {
        margin: Rect { left: length(0.0), right: length(0.0), top: length(0.0), bottom: percent(0.1) },
        ..Style::DEFAULT
    });
    assert_is_box_model(&bm_margin_pct, "pct margin");
    assert!(!bm_margin_pct.ignores_parent_width());
    assert!(bm_margin_pct.ignores_parent_height());

    let mut bm_aspect = CompactStyle::rune_base(FlexDirection::Row);
    bm_aspect.set_aspect_ratio(Some(16.0 / 9.0));
    assert_is_box_model(&bm_aspect, "aspect_ratio");
    assert!(!bm_aspect.ignores_parent_width());
    assert!(!bm_aspect.ignores_parent_height());

    // 5. Full tier: length-only Grid/ContentBox ignores both axes; pct width/pad/border/margin/height
    //    or aspect_ratio disables accordingly.
    let mut full_grid = CompactStyle::rune_base(FlexDirection::Row);
    full_grid.set_equal_columns(3);
    full_grid.set_width(length(300.0));
    assert_is_full(&full_grid, "full grid");
    assert!(full_grid.ignores_parent_width());
    assert!(full_grid.ignores_parent_height());

    let full_pct_pad = CompactStyle::from_style(Style {
        box_sizing: BoxSizing::ContentBox,
        padding: Rect { left: length(0.0), right: length(0.0), top: percent(0.1), bottom: length(0.0) },
        ..Style::DEFAULT
    });
    assert_is_full(&full_pct_pad, "full pct pad");
    assert!(!full_pct_pad.ignores_parent_width());
    assert!(full_pct_pad.ignores_parent_height());

    let full_pct_h = CompactStyle::from_style(Style {
        box_sizing: BoxSizing::ContentBox,
        size: Size { width: length(100.0), height: percent(0.5) },
        ..Style::DEFAULT
    });
    assert_is_full(&full_pct_h, "full pct height");
    assert!(full_pct_h.ignores_parent_width());
    assert!(!full_pct_h.ignores_parent_height());

    let full_aspect = CompactStyle::from_style(Style {
        box_sizing: BoxSizing::ContentBox,
        aspect_ratio: Some(1.5),
        ..Style::DEFAULT
    });
    assert_is_full(&full_aspect, "full aspect");
    assert!(!full_aspect.ignores_parent_width());
    assert!(!full_aspect.ignores_parent_height());
}
