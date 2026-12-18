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
