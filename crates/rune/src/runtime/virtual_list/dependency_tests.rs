use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Tracked, col, region, text};

struct State {
    values: Vec<Tracked<u32>>,
    bottom: bool,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    col().key("scroll").size(200.0, 120.0).scroll(ScrollSpec { stick_bottom: s.bottom })
        .child(region("rows", || col().w_full().growth(GrowthSpec::default())
            .virtual_overscan(0.0, 0.0)
            .virtual_rows(s.values.len(), 20.0,
                |_: &State, i| format!("r{i}").into(),
                |s: &State, i| text(format!("{}", *s.values[i])).key("text").selectable(true).h(20.0))))
}

fn runtime(bottom: bool) -> Runtime<State> {
    let mut rt = Runtime::new(State { values: (0..1_000).map(Tracked::new).collect(), bottom },
        view, (200.0, 120.0), Env::default());
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

#[test]
fn virtual_list_transient_selection_builds_do_not_pollute_pinned_reads() {
    let mut rt = runtime(false);
    let (core, app) = rt.split_mut();
    let path = "scroll/rows";
    let source = core.commit.virtuals[path].selection.pins.source().unwrap().rebuild().unwrap().clone();
    let before = source.deps.as_ref().unwrap().len();
    for row in 100..200 {
        core.build_unmounted_row(&app, path, row, &mut Vec::new(), &mut Vec::new());
    }
    assert_eq!(source.deps.as_ref().unwrap().len(), before, "copy and span probes are transient");
    core.pin_offscreen_row(&app, path, 100);
    assert_eq!(source.deps.as_ref().unwrap().len(), before + 1);
    // There is no real selection in this fixture: synchronizing clears this temporary pin.
    core.sync_selection_pins();
    assert_eq!(source.deps.as_ref().unwrap().len(), before, "unpin evicts reads immediately");
    drop(app);
    Tracked::touch(&rt.state.values[100]);
    assert!(rt.commit.virtuals[path].row_reads.hold());

    let (core, app) = rt.split_mut();
    core.pin_offscreen_row(&app, path, 100);
    drop(app);
    Tracked::touch(&rt.state.values[100]);
    assert!(!rt.commit.virtuals[path].row_reads.hold(), "a still-pinned row remains reactive");
}

#[test]
fn virtual_list_upward_remounts_bound_reads_to_mounted_and_pinned_rows() {
    let mut rt = runtime(true);
    let path = "scroll/rows";
    let source = rt.commit.virtuals[path].selection.pins.source().unwrap().rebuild().unwrap().clone();
    let rebuilds = rt.stats.rebuilds;
    for _ in 0..30 {
        rt.wheel(100.0, 60.0, 200.0);
        rt.frame(1.0 / 60.0);
        let list = &rt.commit.virtuals[path];
        assert!(source.deps.as_ref().unwrap().len() <= list.mounted_indices().count() + list.selection.pins.rows().len());
    }
    assert_eq!(rt.stats.rebuilds, rebuilds, "scrolling must stay on the remount path");
    Tracked::touch(&rt.state.values[999]);
    assert!(rt.commit.virtuals[path].row_reads.hold(), "a row left at the bottom no longer contributes reads");
}
