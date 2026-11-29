use std::cell::Cell;

use rune::{Cx, Env, Runtime};

use super::*;

/// 500 rows that count the items asked for, as the list builds them.
struct Counting {
    items: Vec<PopupItem>,
    built: Rc<Cell<usize>>,
}

impl PopupRows for Counting {
    fn len(&self) -> usize { self.items.len() }
    fn id(&self, i: usize) -> &str { &self.items[i].id }
    fn disabled(&self, i: usize) -> bool { self.items[i].disabled }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> {
        self.built.set(self.built.get() + 1);
        Cow::Borrowed(&self.items[i])
    }
}

struct App {
    built: Rc<Cell<usize>>,
    active: Option<usize>,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let items = (0..500).map(|i| PopupItem::new(format!("{i}"), format!("Item {i}"))).collect();
    let mut list = PopupListCore::new("big".into(), String::new());
    list.rows = Some(Rc::new(Counting { items, built: s.built.clone() }));
    list.active = s.active;
    let handlers = PopupHandlers::<App> { on_active: None, on_choose: None, on_close: None };
    col().w_full().h_full().child(list.build_list(&Kit::neutral(true), &handlers))
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() { break; }
    }
}

fn options(rt: &Runtime<App>) -> Vec<rune::ElementInfo> {
    rt.elements().into_iter().filter(|e| !e.exiting && e.role == "option").collect()
}

#[test]
fn a_500_item_list_builds_only_the_rows_it_mounts() {
    let mut rt = Runtime::new(App { built: Rc::new(Cell::new(0)), active: None }, view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);
    let row_h = Kit::neutral(true).popup_row_metrics().height;
    // The 240 point viewport and two viewports' overscan below it.
    let window = (3.0 * 240.0 / row_h).ceil() as usize + 1;
    rt.state.built.set(0);
    rt.update(|_, _| {});
    settle(&mut rt);
    let built = rt.state.built.get();
    assert!(built > 0 && built <= window, "a commit built {built} rows of 500 (window {window})");
    let mounted = options(&rt);
    assert!(mounted.len() <= window && mounted.len() < 500);
    let first = mounted.iter().find(|e| e.key.as_deref() == Some("big-option-0")).expect("the first row");
    assert_eq!(first.label.as_deref(), Some("Item 0"));
}

#[test]
fn moving_the_active_row_far_down_reveals_it_without_building_the_rest() {
    let mut rt = Runtime::new(App { built: Rc::new(Cell::new(0)), active: Some(0) }, view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.state.built.set(0);
    rt.update(|s, _| s.active = Some(400));
    settle(&mut rt);
    let row = options(&rt).into_iter().find(|e| e.key.as_deref() == Some("big-option-400")).expect("the active row is built");
    let list = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("viewport")).expect("viewport").rect;
    assert!(row.rect[1] >= list[1] - 0.5 && row.rect[1] + row.rect[3] <= list[1] + list[3] + 0.5, "{:?} in {:?}", row.rect, list);
    assert!(rt.state.built.get() < 250, "built {}", rt.state.built.get());
}
