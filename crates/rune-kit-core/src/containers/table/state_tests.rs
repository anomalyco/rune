use super::*;

#[test]
fn selection_width_and_hidden_round_trips_across_clear_and_reset() {
    let mut st = TableState::new();
    st.set_column_width("name", 180.0);
    st.set_column_width("size", 90.0);
    st.set_column_width("bad", f32::NAN);
    st.set_column_width("neg", -12.0);
    assert_eq!(st.column_width("name"), Some(180.0));
    assert_eq!(st.column_width("size"), Some(90.0));
    assert_eq!(st.column_width("bad"), None);
    assert_eq!(st.column_width("neg"), Some(0.0));

    st.hide_column("size");
    assert!(st.is_column_hidden("size"));
    assert_eq!(st.column_width("size"), Some(90.0));

    st.laid_out.insert("name".to_owned(), 180.0);
    assert_eq!(st.laid_out_width("name"), Some(180.0));

    st.select("r1");
    assert_eq!(st.selected_len(), 1);
    assert!(st.is_selected("r1"));
    assert_eq!(st.selected().collect::<Vec<_>>(), vec!["r1"]);
    assert_eq!(st.cursor(), Some("r1"));
    assert_eq!(st.anchor(), Some("r1"));

    // clear_selection drops selected rows but preserves cursor, anchor, and column state.
    st.clear_selection();
    assert_eq!(st.selected_len(), 0);
    assert!(!st.is_selected("r1"));
    assert_eq!(st.selected().next(), None);
    assert_eq!(st.cursor(), Some("r1"));
    assert_eq!(st.anchor(), Some("r1"));
    assert_eq!(st.column_width("name"), Some(180.0));
    assert!(st.is_column_hidden("size"));
    assert_eq!(st.laid_out_width("name"), Some(180.0));

    st.select("r2");
    assert_eq!(st.selected_len(), 1);
    assert!(st.is_selected("r2"));
    assert!(!st.is_selected("r1"));

    // reset_selection also clears cursor and anchor while preserving column state.
    st.reset_selection();
    assert_eq!(st.selected_len(), 0);
    assert!(!st.is_selected("r2"));
    assert_eq!(st.cursor(), None);
    assert_eq!(st.anchor(), None);
    assert_eq!(st.column_width("name"), Some(180.0));
    assert_eq!(st.column_width("size"), Some(90.0));
    assert!(st.is_column_hidden("size"));
    assert_eq!(st.laid_out_width("name"), Some(180.0));

    // Selection, widths, and visibility continue round-tripping cleanly after reset.
    st.select("r3");
    assert_eq!(st.selected().collect::<Vec<_>>(), vec!["r3"]);
    assert_eq!(st.cursor(), Some("r3"));
    assert_eq!(st.anchor(), Some("r3"));

    st.set_column_width("name", 220.0);
    assert_eq!(st.column_width("name"), Some(220.0));
    st.reset_column_width("name");
    assert_eq!(st.column_width("name"), None);

    st.show_column("size");
    assert!(!st.is_column_hidden("size"));
    assert_eq!(st.column_width("size"), Some(90.0));
    st.set_column_hidden("name", true);
    assert!(st.is_column_hidden("name"));
    st.set_column_hidden("name", false);
    assert!(!st.is_column_hidden("name"));
}

fn assert_siphash_map<K, V>(_: &std::collections::HashMap<K, V>) {}
fn assert_siphash_set<V>(_: &std::collections::HashSet<V>) {}

#[test]
fn siphash_maps_borrowed_default_keys_and_inplace_updates() {
    let mut st = TableState::new();
    assert_siphash_map(&st.widths);
    assert_siphash_map(&st.laid_out);
    assert_siphash_set(&st.hidden);

    assert!(matches!(st.key, Cow::Borrowed("table")));
    assert!(matches!(st.viewport_key, Cow::Borrowed("table/viewport")));
    assert!(matches!(st.viewport_bar_key, Cow::Borrowed("table/viewport-scroll-area/viewport")));

    st = st.key("orders-grid");
    assert_eq!(st.key, "orders-grid");
    assert_eq!(st.viewport_key, "orders-grid/viewport");
    assert_eq!(st.viewport_bar_key, "orders-grid/viewport-scroll-area/viewport");
    let vp_ptr = st.viewport_key.as_ptr();
    let bar_ptr = st.viewport_bar_key.as_ptr();
    st = st.key("t1");
    assert_eq!(st.viewport_key, "t1/viewport");
    assert_eq!(st.viewport_bar_key, "t1/viewport-scroll-area/viewport");
    assert_eq!(st.viewport_key.as_ptr(), vp_ptr);
    assert_eq!(st.viewport_bar_key.as_ptr(), bar_ptr);

    assert_eq!(st.sort_click("name"), SortDir::Ascending);
    let sort_ptr = st.sort.as_ref().expect("active sort").0.as_ptr();
    assert_eq!(st.sort_click("name"), SortDir::Descending);
    assert_eq!(st.sort.as_ref().expect("active sort").0.as_ptr(), sort_ptr);
    assert_eq!(st.sort_click("size"), SortDir::Ascending);
    assert_eq!(st.sort(), Some(("size", SortDir::Ascending)));

    let mut rt = rune::Runtime::new(
        TableState::new(),
        |_: &TableState, _| rune::col(),
        (200.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    rt.update(|s, tx| s.report_column_width("name", 100.0, false, tx));
    rt.frame(0.0);
    let key_ptr = rt.state.laid_out.get_key_value("name").expect("laid_out entry").0.as_ptr();
    rt.update(|s, tx| s.report_column_width("name", 160.0, true, tx));
    rt.frame(0.0);
    assert_eq!(rt.state.laid_out_width("name"), Some(160.0));
    assert_eq!(rt.state.laid_out.get_key_value("name").expect("laid_out entry").0.as_ptr(), key_ptr);

    let tbl = super::super::Table::new_static(|_: &()| 0, |_: &(), _| Cow::Borrowed(""))
        .key("static-grid")
        .column(TableColumn::new("a", "A").flex(0.25))
        .column(TableColumn::new("b", "B").flex(0.25));
    assert_siphash_map(&tbl.core.header_els);
    let vis = tbl.visible_columns(&());
    let vis_ids: Vec<&str> = vis.iter().map(TableColumn::id).collect();
    assert_eq!(vis_ids, ["a", "b"]);
    drop(tbl.build(&(), &crate::Kit::neutral(true)));
}

#[test]
fn visible_columns_flex_spill_and_visible_index_boundaries() {
    // Exercise SmallVec<FlexItem, 16> both inline (4) and spilled (20) with fractional flex weights.
    for count in [4_usize, 20_usize] {
        let cols: Vec<TableColumn> = (0..count)
            .map(|i| TableColumn::new(format!("c{i}"), format!("C{i}")).flex(0.02).min(1.0))
            .collect();
        let mut st = TableState::new();
        st.header_width = 1000.0;
        st.set_column_width("c0", 120.0);
        let vis = st.visible_columns(&cols);
        assert_eq!(vis.len(), count);
        assert!(vis[0].layout_flex.is_none());
        assert!(vis[1].layout_flex.is_some());
        // Table::visible_columns clears stale layout_flex when TableState is absent.
        let mut tbl = super::super::Table::new_opt(
            |_: &()| None,
            |_: &mut ()| None,
            |_: &()| 0,
            |_: &(), _| Cow::Borrowed(""),
        );
        for c in vis {
            tbl = tbl.column(c);
        }
        assert!(tbl.visible_columns(&()).iter().all(|c| c.layout_flex.is_none()));
    }

    // Exercise visible_index_in across linear, SipHash, 128-bit inline boundary, and > 128 heap spill.
    for count in [6_usize, 12_usize, 128_usize, 135_usize] {
        let cols: Vec<TableColumn> = (0..count)
            .map(|i| TableColumn::new(format!("c{i}"), format!("C{i}")))
            .collect();
        let mut st = TableState::new();
        st.hide_column("c0");
        for order in [
            &["c9", "c2"][..],
            &["c2", "ghost", "c5", "c2", "c1", "c4", "c3", "c63", "c64", "c127"][..],
        ] {
            st.set_column_order(order.iter().copied());
            let vis: Vec<String> = st.visible_columns(&cols).into_iter().map(|c| c.id().to_owned()).collect();
            for target in ["c0", "c1", "c2", "c3", "c5", "c63", "c64", "c127", "c134", "missing"] {
                let expected = vis.iter().position(|id| id == target);
                assert_eq!(st.live_visible_index(&cols, target), expected, "count={count} target={target}");
            }
        }
        st.move_column(&cols, 1, 1);
    }
}
