use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, Env, Runtime, col, el, text};

use crate::{Case, Markdown, MarkdownStyle, markdown};

const SAMPLE: &str = "Intro\n\n| Name | `Code` | Notes |\n| --- | --- | --- |\n| Alpha | `a.b` | first |\n| Beta | `c.d` | second |\n";

fn find_key<S>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

#[test]
fn table_frame_exposes_plain_headers_and_key() {
    let seen = Rc::new(RefCell::new(None));
    let seen_c = Rc::clone(&seen);
    let _ = Markdown::new(SAMPLE)
        .scroll_wide(true)
        .table_frame_key(1u64)
        .table_frame(move |card, f| {
            *seen_c.borrow_mut() = Some((
                f.key.to_owned(),
                f.sub_index,
                f.top_level,
                f.open,
                f.row_count,
                f.column_count,
                f.headers.to_vec(),
                f.hidden_columns.to_vec(),
                f.collapsed,
                f.has_highlight,
            ));
            card
        })
        .render(&MarkdownStyle::neutral(true).text_width(600.0));
    let info = seen.borrow().clone().expect("table_frame called");
    assert_eq!(info.0, "b1");
    assert_eq!(info.1, 0);
    assert!(info.2);
    assert!(!info.3);
    assert_eq!(info.4, 2);
    assert_eq!(info.5, 3);
    assert_eq!(info.6, vec!["Name", "Code", "Notes"]);
    assert!(info.7.is_empty());
    assert!(!info.8);
    assert!(!info.9);
}

#[test]
fn collapsed_table_skips_body_and_caps_centered_bar() {
    struct State {
        collapsed: bool,
        style: MarkdownStyle,
    }
    let mut rt = Runtime::new(
        State {
            collapsed: true,
            style: MarkdownStyle::neutral(true).text_width(1120.0).prose_width(600.0).prose_center(true),
        },
        |s: &State, _: &mut Cx<State>| {
            let collapsed = s.collapsed;
            col().w(1200.0).child(
                Markdown::new(SAMPLE)
                    .key("doc")
                    .scroll_wide(true)
                    .table_collapsed(move |k, sub| collapsed && k == "b1" && sub == 0)
                    .table_state_key(collapsed)
                    .table_frame_key(1u64)
                    .table_frame(|card, f| {
                        if f.collapsed {
                            col().key("tbl-collapsed").w_full().h(36.0).child(text("summary"))
                        } else {
                            col().key("tbl-open").w_full().child(card)
                        }
                    })
                    .render(&s.style),
            )
        },
        (1200.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let bar = find_key(&rt, "tbl-collapsed").expect("collapsed bar mounted");
    assert!(find_key(&rt, "tbl-open").is_none(), "expanded table omitted");
    assert!((bar.rect[2] - 600.0).abs() <= 1.0, "collapsed bar matches prose_width, got {}", bar.rect[2]);
    assert!(rt.elements().into_iter().all(|e| e.role != "cell"), "no body cells mounted while collapsed");

    rt.update(|s, _tx| s.collapsed = false);
    rt.frame(0.016);
    assert!(find_key(&rt, "tbl-open").is_some(), "expanded table mounted after state_key change");
    assert!(rt.elements().into_iter().any(|e| e.role == "cell"), "body cells mounted after expand");
}

#[test]
fn hiding_columns_filters_cells_clamps_last_column_and_preserves_original_index() {
    struct State {
        hide: Vec<usize>,
        style: MarkdownStyle,
        seen: Rc<RefCell<Vec<(usize, String, bool)>>>,
    }
    let header_seen = Rc::new(RefCell::new(Vec::<(usize, String, bool)>::new()));
    let mut rt = Runtime::new(
        State { hide: vec![1], style: MarkdownStyle::neutral(true).text_width(600.0), seen: Rc::clone(&header_seen) },
        |s: &State, _: &mut Cx<State>| {
            s.seen.borrow_mut().clear();
            let hide = Rc::new(s.hide.clone());
            let h_cb = Rc::clone(&hide);
            let hs_in = Rc::clone(&s.seen);
            col().w(600.0).child(
                Markdown::new(SAMPLE)
                    .key("doc")
                    .scroll_wide(true)
                    .table_column_hidden(move |k, sub, col_idx| k == "b1" && sub == 0 && h_cb.contains(&col_idx))
                    .table_state_key(&*hide)
                    .table_frame_key(1u64)
                    .table_header_cell(move |cell, info| {
                        hs_in.borrow_mut().push((info.column, info.title.to_owned(), info.can_hide));
                        cell
                    })
                    .table_frame(|card, _f| col().key("tbl-wrap").w_full().child(card))
                    .render(&s.style),
            )
        },
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(*header_seen.borrow(), vec![(0, "Name".into(), true), (2, "Notes".into(), true)]);
    let cell_count = rt.elements().into_iter().filter(|e| e.role == "cell").count();
    assert_eq!(cell_count, 4, "2 rows x 2 visible cols = 4 cells");

    rt.update(|s, tx| { tx.instant(); s.hide = vec![0, 1, 2]; });
    rt.frame(0.016);
    assert_eq!(*header_seen.borrow(), vec![(0, "Name".into(), false)]);
    let cells: Vec<_> = rt.elements().into_iter().filter(|e| e.role == "cell" && !e.exiting).map(|e| e.path).collect();
    assert_eq!(cells.len(), 2, "2 rows x 1 clamped col = 2 cells: {cells:?}");

    rt.update(|s, tx| { tx.instant(); s.hide.clear(); });
    rt.frame(0.032);
    assert_eq!(
        *header_seen.borrow(),
        vec![(0, "Name".into(), true), (1, "Code".into(), true), (2, "Notes".into(), true)]
    );
}

#[test]
fn table_frame_reports_highlight_in_collapsed_cell() {
    let seen = Rc::new(RefCell::new(false));
    let seen_c = Rc::clone(&seen);
    let hits = markdown::find(SAMPLE, "second", Case::Insensitive);
    let _ = Markdown::new(SAMPLE)
        .scroll_wide(true)
        .highlights(hits)
        .table_collapsed(|_, _| true)
        .table_state_key(true)
        .table_frame_key(1u64)
        .table_frame(move |_card, f| {
            *seen_c.borrow_mut() = f.has_highlight;
            el()
        })
        .render(&MarkdownStyle::neutral(true).text_width(600.0));
    assert!(*seen.borrow(), "highlight inside collapsed table is reported");
}

#[test]
fn nested_tables_receive_distinct_sub_indices() {
    let src = "> | A | B |\n> | - | - |\n> | 1 | 2 |\n>\n> | C | D |\n> | - | - |\n> | 3 | 4 |\n";
    let seen = Rc::new(RefCell::new(Vec::<(String, usize, bool)>::new()));
    let seen_c = Rc::clone(&seen);
    let _ = Markdown::new(src)
        .table_frame_key(1u64)
        .table_frame(move |card, f| {
            seen_c.borrow_mut().push((f.key.to_owned(), f.sub_index, f.top_level));
            card
        })
        .render(&MarkdownStyle::neutral(true).text_width(500.0));
    assert_eq!(*seen.borrow(), vec![("b0".into(), 0, false), ("b0".into(), 1, false)]);
}

#[test]
fn centered_table_frame_keeps_card_width_for_narrow_table() {
    struct State {
        style: MarkdownStyle,
    }
    let mut rt = Runtime::new(
        State {
            style: MarkdownStyle::neutral(true)
                .text_width(1120.0)
                .prose_width(600.0)
                .prose_center(true)
                .table_full_width(false),
        },
        |s: &State, _: &mut Cx<State>| {
            col().w(1120.0).child(
                Markdown::new("| A | B |\n| - | - |\n| 1 | 2 |\n")
                    .key("doc")
                    .scroll_wide(true)
                    .table_frame_key(1u64)
                    .table_frame(|card, _| col().key("wrap").w_full().child(card.key("inner")))
                    .render(&s.style),
            )
        },
        (1120.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let wrap = find_key(&rt, "wrap").expect("wrap");
    let inner = find_key(&rt, "inner").expect("inner");
    assert!((wrap.rect[2] - inner.rect[2]).abs() <= 1.0, "wrap={} inner={}", wrap.rect[2], inner.rect[2]);
    assert!(wrap.rect[2] < 300.0, "narrow hugged table stays compact: {}", wrap.rect[2]);
    assert!((wrap.rect[0] - 260.0).abs() < 0.5, "it starts at the centred measure's edge, x=260: {:?}", wrap.rect);
}

#[test]
fn frame_key_change_rebuilds_cached_table_frame() {
    struct State {
        ver: u64,
        style: MarkdownStyle,
    }
    let mut rt = Runtime::new(
        State { ver: 1, style: MarkdownStyle::neutral(true).text_width(600.0) },
        |s: &State, _: &mut Cx<State>| {
            let ver = s.ver;
            col().w(600.0).child(
                Markdown::new(SAMPLE)
                    .key("doc")
                    .scroll_wide(true)
                    .table_frame_key(ver)
                    .table_frame(move |card, _| {
                        col().w_full().child(card).child(el().key(format!("badge-{ver}")))
                    })
                    .render(&s.style),
            )
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(find_key(&rt, "badge-1").is_some());
    rt.update(|s, tx| { tx.instant(); s.ver = 2; });
    rt.frame(0.016);
    assert!(find_key(&rt, "badge-2").is_some());
}

#[test]
fn windowed_table_hiding_column_updates_mounted_rows() {
    let mut src = String::from("| ColA | ColB | ColC |
| --- | --- | --- |
");
    for i in 0..48 {
        src.push_str(&format!("| a{i} | b{i} | c{i} |\n"));
    }
    struct State {
        src: String,
        hide_b: bool,
        style: MarkdownStyle,
    }
    let mut rt = Runtime::new(
        State { src, hide_b: false, style: MarkdownStyle::neutral(true).text_width(600.0) },
        |s: &State, _: &mut Cx<State>| {
            let hide_b = s.hide_b;
            col().w(600.0).h(300.0).scroll(rune::ScrollSpec::default()).child(
                Markdown::new(s.src.as_str())
                    .key("doc")
                    .windowed(true)
                    .scroll_wide(true)
                    .table_column_hidden(move |_, _, col_idx| hide_b && col_idx == 1)
                    .table_state_key(hide_b)
                    .table_frame_key(1u64)
                    .table_frame(|card, _| card)
                    .render(&s.style),
            )
        },
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("b0")));
    rt.update(|s, tx| { tx.instant(); s.hide_b = true; });
    rt.frame(0.016);
    assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some("b0")));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("c0")));
}