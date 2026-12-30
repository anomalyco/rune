use super::*;
use crate::el::{col, el};
use crate::{Ime, RetainedRegion, TextEdit, TextStyle};

const REST_GAP: f32 = 62.0;

struct ImeChat {
    rows: usize,
    edit: TextEdit,
    region: RetainedRegion,
    retained: bool,
    single_line: bool,
    dock_h: Option<f32>,
    changes: usize,
}

impl ImeChat {
    fn new(text: &str, retained: bool) -> Self {
        let mut edit = TextEdit::new(text);
        edit.focused = true;
        edit.set_caret(text.len());
        Self {
            rows: 40,
            edit,
            region: RetainedRegion::new(),
            retained,
            single_line: false,
            dock_h: None,
            changes: 0,
        }
    }
}

fn composer_field(s: &ImeChat) -> El {
    let field = crate::text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
        .key("composer")
        .w_full()
        .wrap_anywhere()
        .animate_edit_layout()
        .on_edit(|s: &mut ImeChat| &mut s.edit)
        .on_input_change(|s: &mut ImeChat, tx: &mut Tx| {
            s.changes += 1;
            tx.follow_edge();
            if s.retained
                && let Some(tok) = s.region.mount_token()
            {
                tx.retained_only(tok);
            }
        })
        .on_submit(|s: &mut ImeChat, _| {
            s.edit.clear();
            s.rows += 1;
        });
    if s.single_line { field.single_line() } else { field }
}

fn view(s: &ImeChat, _: &mut Cx<ImeChat>) -> El {
    let mut stack = col().key("stack").w_full().pb(REST_GAP).growth(GrowthSpec::default());
    for i in 0..s.rows {
        stack = stack.child(el().key(format!("r{i}")).w_full().h(40.0));
    }
    let scroll = col()
        .key("scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: true })
        .child(stack);
    let editor = if s.retained {
        s.region.view("composer-region", |s: &ImeChat, _| {
            col().key("composer-pad").w_full().child(composer_field(s))
        })
    } else {
        col().key("composer-pad").w_full().child(composer_field(s))
    };
    let mut dock = col().key("composer-dock").w_full().shrink().min_h(0.0).child(editor);
    if let Some(h) = s.dock_h {
        dock = dock.child(el().key("extra-dock").w_full().h(h));
    }
    col().key("root").w_full().h_full().child(scroll).child(dock)
}

fn make_rt(state: ImeChat) -> Runtime<ImeChat> {
    let mut rt = Runtime::new(state, view, (240.0, 420.0), Env::new(true, 1.0));
    rt.motion.motion_needs_cause = true;
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn rects(rt: &Runtime<ImeChat>) -> std::collections::HashMap<String, [f32; 4]> {
    rt.elements().into_iter().filter_map(|e| Some((e.key?, e.rect))).collect()
}

fn gap(rt: &Runtime<ImeChat>) -> f32 {
    let r = rects(rt);
    let (vp, last) = (r["scroll"], r[&format!("r{}", rt.state.rows - 1)]);
    vp[1] + vp[3] - (last[1] + last[3])
}

fn scroll_state<'a>(rt: &'a Runtime<ImeChat>, key: &str) -> &'a ScrollState {
    let i = rt.scroll_viewport(key).unwrap();
    &rt.scroll.scrolls[&rt.tree.node(i).id]
}

fn step_and_record(rt: &mut Runtime<ImeChat>, frames: usize, dt: f64) -> (f32, f32, f32) {
    let mut min_gap = f32::INFINITY;
    let mut max_gap = f32::NEG_INFINITY;
    let mut worst_slack = 0.0f32;
    for _ in 0..frames {
        rt.frame(dt);
        let g = gap(rt);
        min_gap = min_gap.min(g);
        max_gap = max_gap.max(g);
        let sh = scroll_state(rt, "scroll").slack.height();
        if sh.abs() > worst_slack.abs() {
            worst_slack = sh;
        }
    }
    (min_gap, max_gap, worst_slack)
}

/// A wrapping IME preedit on a multi-line `animate_edit_layout` composer does not fire
/// `on_input_change`, yet pinned rows above it must ride the composer's growing edge with zero
/// borrowed negative slack across both the preedit frames and the following commit.
#[test]
fn ime_preedit_wrap_and_commit_keeps_pinned_rows_on_composer_edge() {
    for retained in [false, true] {
        let mut rt = make_rt(ImeChat::new("hello world ", retained));
        let h0 = rects(&rt)["composer"][3];
        assert!((gap(&rt) - REST_GAP).abs() < 0.05, "retained={retained}: rest gap {}", gap(&rt));

        let pre = "zhongwen shurufa ceshi huanhang";
        rt.ime(Ime::Preedit(pre.into(), Some((pre.len(), pre.len())), Vec::new()));
        let (min_pre, max_pre, slack_pre) = step_and_record(&mut rt, 6, 1.0 / 60.0);
        assert_eq!(rt.state.changes, 0, "preedit alone must not fire on_input_change");

        rt.ime(Ime::Commit("zhongwen shurufa ceshi huanhang".into()));
        let (min_com, max_com, slack_com) = step_and_record(&mut rt, 60, 1.0 / 60.0);
        assert_eq!(rt.state.changes, 1, "commit fires on_input_change once");
        let h1 = rects(&rt)["composer"][3];
        assert!(h1 > h0 + 10.0, "retained={retained}: composer must wrap ({h0} -> {h1})");

        let min_g = min_pre.min(min_com);
        let max_g = max_pre.max(max_com);
        assert!(
            (min_g - REST_GAP).abs() < 0.05 && (max_g - REST_GAP).abs() < 0.05,
            "retained={retained}: gap drifted from {REST_GAP} to [{min_g:.3}, {max_g:.3}] (slack pre={slack_pre:.3}, commit={slack_com:.3})"
        );
    }
}

/// Cancelling a wrapped IME preedit unwraps the composer back to one line without leaving
/// positive slack hovering under the last pinned row.
#[test]
fn ime_preedit_cancel_unwrap_keeps_pinned_rows_on_composer_edge() {
    let mut rt = make_rt(ImeChat::new("hello world ", false));
    let h0 = rects(&rt)["composer"][3];
    let pre = "zhongwen shurufa ceshi huanhang";
    rt.ime(Ime::Preedit(pre.into(), Some((pre.len(), pre.len())), Vec::new()));
    let _ = step_and_record(&mut rt, 60, 1.0 / 60.0);
    let h_wrapped = rects(&rt)["composer"][3];
    assert!(h_wrapped > h0 + 10.0, "preedit wrapped composer ({h0} -> {h_wrapped})");

    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    let (min_g, max_g, worst_slack) = step_and_record(&mut rt, 60, 1.0 / 60.0);
    assert_eq!(rt.state.changes, 0, "cancelling preedit must not fire on_input_change");
    assert!((rects(&rt)["composer"][3] - h0).abs() < 0.5, "composer unwrapped back to {h0}");
    assert!(
        (min_g - REST_GAP).abs() < 0.05 && (max_g - REST_GAP).abs() < 0.05,
        "cancel gap drifted from {REST_GAP} to [{min_g:.3}, {max_g:.3}] (slack={worst_slack:.3})"
    );
}

/// A direct `Ime::Commit` that wraps a `RetainedRegion` composer (falling back from
/// `Tx::retained_only` to a full commit) keeps pinned rows flush with the composer edge.
#[test]
fn ime_direct_commit_wrap_keeps_pinned_rows_on_composer_edge() {
    let mut rt = make_rt(ImeChat::new("hello world ", true));
    let h0 = rects(&rt)["composer"][3];
    rt.ime(Ime::Commit("zhongwen shurufa ceshi huanhang".into()));
    let (min_g, max_g, worst_slack) = step_and_record(&mut rt, 60, 1.0 / 60.0);
    assert!(rects(&rt)["composer"][3] > h0 + 10.0, "commit wrapped composer");
    assert!(
        (min_g - REST_GAP).abs() < 0.05 && (max_g - REST_GAP).abs() < 0.05,
        "direct commit gap drifted from {REST_GAP} to [{min_g:.3}, {max_g:.3}] (slack={worst_slack:.3})"
    );
}

/// Repeated preedit + commit bursts crossing multiple line wraps never drift from the rest gap.
#[test]
fn ime_repeated_preedit_and_commit_keeps_pinned_rows_on_composer_edge() {
    let mut rt = make_rt(ImeChat::new("", true));
    let h0 = rects(&rt)["composer"][3];
    let mut min_g = f32::INFINITY;
    let mut max_g = f32::NEG_INFINITY;
    let mut worst_slack = 0.0f32;
    for _ in 0..8 {
        let pre = "nihaoshijie ";
        rt.ime(Ime::Preedit(pre.into(), Some((pre.len(), pre.len())), Vec::new()));
        let (a, b, s) = step_and_record(&mut rt, 4, 1.0 / 60.0);
        min_g = min_g.min(a);
        max_g = max_g.max(b);
        if s.abs() > worst_slack.abs() { worst_slack = s; }

        rt.ime(Ime::Commit("你好世界".into()));
        let (a, b, s) = step_and_record(&mut rt, 4, 1.0 / 60.0);
        min_g = min_g.min(a);
        max_g = max_g.max(b);
        if s.abs() > worst_slack.abs() { worst_slack = s; }
    }
    let (a, b, s) = step_and_record(&mut rt, 60, 1.0 / 60.0);
    min_g = min_g.min(a);
    max_g = max_g.max(b);
    if s.abs() > worst_slack.abs() { worst_slack = s; }
    assert!(rects(&rt)["composer"][3] > h0 + 10.0, "8 commits wrapped composer");
    assert!(
        (min_g - REST_GAP).abs() < 0.05 && (max_g - REST_GAP).abs() < 0.05,
        "repeated IME gap drifted from {REST_GAP} to [{min_g:.3}, {max_g:.3}] (slack={worst_slack:.3})"
    );
}

/// A single-line `animate_edit_layout` field cannot wrap on preedit, so its IME composition
/// must not arm `slack.follow` on an unrelated shrinking dock below a pinned viewport.
#[test]
fn single_line_ime_preedit_does_not_arm_follow_edge() {
    let mut state = ImeChat::new("", false);
    state.single_line = true;
    state.dock_h = Some(120.0);
    let mut rt = make_rt(state);
    rt.update(|s, tx| {
        s.dock_h = Some(40.0);
        tx.motion_curve(rune_motion::Curve::tween(0.3, rune_motion::Easing::EASE_OUT));
    });
    rt.frame(1.0 / 60.0);
    assert!(!scroll_state(&rt, "scroll").slack.follow);
    rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(!scroll_state(&rt, "scroll").slack.follow, "single-line preedit must not set follow");
}
