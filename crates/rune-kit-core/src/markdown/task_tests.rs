//! In-progress task items (`- [~] text`): which items become one, how their box draws and lines
//! up with `[ ]` and `[x]` at every depth, and what pressing it reports.

use super::render::Lead;
use super::*;
use rune::{Cx, Env, Runtime};

/// Each item as `list(depth,marker):text` and each paragraph as `para:text`, in document order.
fn summary(src: &str) -> Vec<String> {
    fn walk(blocks: &[Block], tasks: &[Option<(TaskState, usize)>], t: &mut usize, depth: usize, out: &mut Vec<String>) {
        for b in blocks {
            match b {
                Block::Para(inl) => out.push(format!("para:{}", unpadded(&inl.text))),
                Block::List { start, items } => {
                    for (k, item) in items.iter().enumerate() {
                        let task = tasks[*t];
                        *t += 1;
                        let mark = match (task, start) {
                            (Some((state, _)), _) => state.marker().to_owned(),
                            (None, Some(n)) => format!("{}.", n + k as u64),
                            (None, None) => "•".to_owned(),
                        };
                        let (first, rest) = match item.split_first() {
                            Some((Block::Para(inl), rest)) => (unpadded(&inl.text), rest),
                            _ => (String::new(), &item[..]),
                        };
                        out.push(format!("list({depth},{mark}):{first}"));
                        walk(rest, tasks, t, depth + 1, out);
                    }
                }
                _ => out.push("other".to_owned()),
            }
        }
    }
    let (blocks, _, tasks, ..) = parse_doc(src, true);
    let mut out = Vec::new();
    walk(&blocks, &tasks, &mut 0, 0, &mut out);
    out
}

/// `opencode-ios`'s `MarkdownTaskItemTests`: every bullet (`-`, `*`, `+`) at any depth whose
/// text opens `[~]`, a blank and more becomes in progress; nothing else does.
#[test]
fn in_progress_items_need_a_bullet_a_blank_and_text() {
    let src = "- [ ] Open item
- [~] Wave 2 PR 3b
* [~] Star active item
  - [~] Nested active subitem
    + [~] Plus deeper subitem
- [x] Done item
- [~]no-space stays bullet
- [~]
- [~]\t
1. [~] Numbered stays numbered

Inline foo[~]bar stays prose.

[~] inline text stays prose.
";
    assert_eq!(summary(src), [
        "list(0,[ ]):Open item",
        "list(0,[~]):Wave 2 PR 3b",
        "list(0,[~]):Star active item",
        "list(1,[~]):Nested active subitem",
        "list(2,[~]):Plus deeper subitem",
        "list(0,[x]):Done item",
        "list(0,•):[~]no-space stays bullet",
        "list(0,•):[~]",
        "list(0,•):[~]",
        "list(0,1.):[~] Numbered stays numbered",
        "para:Inline foo[~]bar stays prose.",
        "para:[~] inline text stays prose.",
    ]);
}

/// The box's offset is its `[`, like a GFM box's, so a caller can rewrite it in place.
#[test]
fn an_in_progress_box_reports_where_its_bracket_is() {
    let src = "- [ ] a\n- [~] b\n  * [~]   c\n- [x] d\n";
    let (_, _, tasks, ..) = parse_doc(src, true);
    let found: Vec<_> = tasks.iter().flatten().map(|&(state, at)| (state, &src[at..at + 3])).collect();
    assert_eq!(found, [
        (TaskState::Open, "[ ]"),
        (TaskState::Active, "[~]"),
        (TaskState::Active, "[~]"),
        (TaskState::Done, "[x]"),
    ]);
}

/// Text split around the box (`[`, `~`, `]` arrive as separate events), styles, code and a `~`
/// that could pair with the box's all keep the item's text exactly as written after it.
#[test]
fn the_box_leaves_the_items_text_and_styles_whole() {
    let (blocks, _, tasks, ..) = parse_doc("- [~] **Bold** `libs/tear` and *em*\n- [~]  `W1A` first\n- [~] a~\n- [~] ~~gone~~ kept\n", true);
    let Some(Block::List { items, .. }) = blocks.first() else { panic!("a list: {blocks:?}") };
    let para = |k: usize| match items[k].first() {
        Some(Block::Para(inl)) => inl.clone(),
        other => panic!("item {k} is {other:?}"),
    };
    let first = para(0);
    assert_eq!(unpadded(&first.text), "Bold libs/tear and em");
    let styled = |inl: &Inline, style: Style| -> Vec<String> {
        inl.spans.iter().filter(|s| s.2 == style).map(|s| inl.text[s.0 as usize..s.1 as usize].to_owned()).collect()
    };
    assert_eq!(styled(&first, Style::Strong), ["Bold"]);
    assert_eq!(styled(&first, Style::Code), ["libs/tear"]);
    assert_eq!(styled(&first, Style::Em), ["em"]);
    assert_eq!(styled(&para(1), Style::Code), ["W1A"], "code right after the box");
    assert_eq!(unpadded(&para(2).text), "a~", "a `~` after the box stays literal and strikes nothing");
    assert!(styled(&para(2), Style::Strike).is_empty());
    assert_eq!(styled(&para(3), Style::Strike), ["gone"], "strikethrough after the box still strikes");
    assert!(tasks.iter().all(|t| matches!(t, Some((TaskState::Active, _)))), "{tasks:?}");
}

/// Streaming `- [~]` shows a plain bullet until its text arrives, and every prefix parses the
/// same through the stream cache as whole.
#[test]
fn a_streamed_in_progress_item_matches_a_whole_parse() {
    let doc = "Plan\n\n- [x] Wave 1\n- [~] Wave 2 `W2A`\n  - [~] nested `libs/tear`\n  - [ ] later\n- [~]\n\nDone";
    for end in (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)) {
        let src = &doc[..end];
        let (blocks, _, tasks, starts, maps) = doc_cached(src);
        let (want, _, want_tasks, _, want_starts, want_maps) = parse_doc(src, true);
        assert_eq!(*blocks, want, "blocks of {src:?}");
        assert_eq!(&*tasks, &want_tasks[..], "tasks of {src:?}");
        assert_eq!(&*starts, &want_starts[..], "starts of {src:?}");
        assert_eq!(&*maps, &want_maps[..], "maps of {src:?}");
    }
    assert_eq!(summary("- [~]"), ["list(0,•):[~]"]);
    assert_eq!(summary("- [~] W"), ["list(0,[~]):W"]);
}

#[test]
fn copying_writes_the_in_progress_box_back() {
    assert_eq!(Lead::Task(TaskState::Active).marker(), "- [~] ");
    assert_eq!(Lead::Task(TaskState::Open).marker(), "- [ ] ");
    assert_eq!(Lead::Task(TaskState::Done).marker(), "- [x] ");
}

struct Doc {
    style: MarkdownStyle,
    toggled: Vec<(usize, bool)>,
}

const DOC: &str = "- [ ] Open `W1A`
- [~] Active `W1A`
- [x] Done `W1A`
- **Nested:**
  - [x] Nested done `libs/tear`
  - [~] Nested active `libs/tear`
  - [ ] Nested open
    - [~] Deep active
";

fn view(d: &Doc, _: &mut Cx<Doc>) -> El {
    col().w(640.0).child(
        Markdown::new(DOC)
            .on_task(|s: &mut Doc, _, at, checked| s.toggled.push((at, checked)))
            .render(&d.style)
            .key("md"),
    )
}

/// The in-progress box sits exactly where `[ ]` and `[x]` do at each depth, keeps the
/// checkbox-to-text gap, and its dot is centred on whole pixels at 2x.
#[test]
fn in_progress_boxes_line_up_with_open_and_done_ones() {
    let on = Color { r: 0.45, g: 0.45, b: 0.45, a: 1.0 };
    let off = Color { r: 0.25, g: 0.25, b: 0.25, a: 1.0 };
    let styles = [
        ("default", MarkdownStyle::neutral(true).list_nested_indent(16.0, 28.0)),
        ("13pt", MarkdownStyle::neutral(true).list(32.0, 8.0).list_markers_outside(true).list_nested_indent(16.0, 28.0).task_checkbox(13.0, 2.0, 12.0, Some(4.0), on, Color::WHITE, off, on)),
        ("dash", MarkdownStyle::neutral(false).task_active(TaskActiveMark::Dash, Color::BLACK, Color::TRANSPARENT, off)),
        ("ring", MarkdownStyle::neutral(false).task_checkbox(13.0, 3.0, 12.0, None, on, Color::WHITE, off, on).task_active(TaskActiveMark::Ring, Color::BLACK, off, on)),
    ];
    for (label, style) in styles {
        let size = style.task.size;
        let mut rt = Runtime::new(Doc { style, toggled: Vec::new() }, view, (640.0, 400.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let els = rt.elements();
        let rect = |needle: &str| els.iter().find(|e| e.text.as_deref().is_some_and(|t| t.starts_with(needle))).unwrap_or_else(|| panic!("{label}: no {needle:?}")).clone();
        let control = |needle: &str| {
            let text = rect(needle);
            let prefix = text.path.rsplit_once("/#1/b0").expect("item paragraph").0.to_owned();
            let ctrl = els.iter().find(|e| e.path == format!("{prefix}/control")).unwrap_or_else(|| panic!("{label}: no box for {needle:?}")).clone();
            let active = els.iter().find(|e| e.path == format!("{prefix}/control/active")).cloned();
            (text.rect, ctrl.rect, active.map(|a| a.rect))
        };
        for row in [["Open", "Active", "Done"], ["Nested done", "Nested active", "Nested open"]] {
            let [a, b, c] = row.map(control);
            for (name, (t, ctrl, _)) in [(row[0], a), (row[2], c)] {
                assert!((ctrl[0] - b.1[0]).abs() < 0.01 && (ctrl[1] - t[1] - (b.1[1] - b.0[1])).abs() < 0.01, "{label}: {name} box {ctrl:?} vs in-progress {:?}", b.1);
                assert!((t[0] - b.0[0]).abs() < 0.01, "{label}: {name} text starts where in-progress text does");
                assert!(a.2.is_none() && c.2.is_none(), "{label}: only in-progress boxes carry the mark");
            }
            let (_, ctrl, mark) = b;
            let mark = mark.unwrap_or_else(|| panic!("{label}: {} has no mark", row[1]));
            assert_eq!(ctrl[2], size);
            for axis in [0, 1] {
                let inset = mark[axis] - ctrl[axis];
                let far = ctrl[axis] + ctrl[axis + 2] - (mark[axis] + mark[axis + 2]);
                assert!((inset - far).abs() < 0.01, "{label}: mark centred on axis {axis}: {mark:?} in {ctrl:?}");
                assert_eq!((inset * 2.0).fract(), 0.0, "{label}: mark inset {inset} lands on a whole 2x pixel");
            }
        }
        let (_, deep, mark) = control("Deep active");
        assert!(mark.is_some() && deep[0] > control("Nested active").1[0], "{label}: deeper in-progress box moves in");
    }
}

/// Pressing an in-progress box checks it, at its `[`'s offset; the tree calls it mixed.
#[test]
fn pressing_an_in_progress_box_checks_it() {
    let mut rt = Runtime::new(Doc { style: MarkdownStyle::neutral(true), toggled: Vec::new() }, view, (640.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let ctrl = rt.elements().into_iter().find(|e| e.path.ends_with("md/b0/i1/control")).expect("in-progress box").rect;
    let pt = (ctrl[0] + ctrl[2] * 0.5, ctrl[1] + ctrl[3] * 0.5);
    rt.pointer_move(pt.0, pt.1);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    let at = DOC.find("[~]").unwrap();
    assert_eq!(rt.state.toggled, [(at, true)]);
}
/// Read-only GFM task items (`on_task.is_none()` or `tasks_read_only(true)`) memoise across
/// streaming token updates without rebuilding settled prefix task rows.
#[test]
fn readonly_task_items_memoise_across_streaming_updates() {
    use super::memo::{block_builds, reset_block_builds};

    struct StreamTasks {
        src: String,
        read_only_with_cb: bool,
    }
    fn stream_view(s: &StreamTasks, _: &mut Cx<StreamTasks>) -> El {
        let style = MarkdownStyle::neutral(true);
        let mut md = Markdown::new(&s.src).streaming(true).key("tasks-md");
        if s.read_only_with_cb {
            md = md.on_task(|_: &mut StreamTasks, _, _, _| {}).tasks_read_only();
        }
        col().w_full().child(md.render(&style))
    }

    for read_only_with_cb in [false, true] {
        let mut src = String::new();
        for i in 0..24 {
            let box_str = match i % 3 {
                0 => "[x]",
                1 => "[~]",
                _ => "[ ]",
            };
            src.push_str(&format!("- {box_str} Task item {i}\n"));
        }
        src.push_str("- [ ] Streaming tail");

        let mut rt = Runtime::new(
            StreamTasks { src, read_only_with_cb },
            stream_view,
            (640.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        // Appending tokens to the open tail item must keep all 24 settled read-only task items
        // memoised (0 settled item builds).
        reset_block_builds();
        rt.update(|s, _| s.src.push_str(" more words"));
        rt.frame(1.0 / 60.0);
        assert_eq!(
            block_builds(),
            0,
            "settled read-only task items (read_only_with_cb={read_only_with_cb}) must hit memo on tail token",
        );

        // Starting a new tail item bumps `real_n` without rebuilding earlier settled task items,
        // and updates `position_in_set` cleanly.
        reset_block_builds();
        rt.update(|s, _| s.src.push_str("\n- [ ] Brand new item"));
        rt.frame(1.0 / 60.0);
        assert_eq!(
            block_builds(),
            1,
            "only the newly settled prior tail item builds; earlier 24 task items stay memoised",
        );
        let els = rt.elements();
        assert!(
            els.iter().any(|e| e.text.as_deref() == Some("Brand new item")),
            "newly appended task item must render",
        );
    }
}

#[test]
fn task_row_text_toggles_once_links_and_subtasks_stay_isolated_and_bare_tasks_get_fallback_label() {
    use rune::rune_json::Value;

    const SRC: &str = "- [ ] Plain task\n- [ ] Read [the guide](https://example.com/guide)\n  - [x] Subtask\n- [ ]\n- [x]   \n";

    #[derive(Default)]
    struct App {
        toggled: Vec<(usize, bool)>,
        links: Vec<String>,
    }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        col().w(640.0).child(
            Markdown::new(SRC)
                .on_task(|s: &mut App, _, at, checked| s.toggled.push((at, checked)))
                .on_link(|s: &mut App, url| s.links.push(url.to_owned()))
                .render(&MarkdownStyle::neutral(true))
                .key("md"),
        )
    }
    fn click(rt: &mut Runtime<App>, x: f32, y: f32) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    fn find_a11y<'a>(v: &'a Value, pred: &dyn Fn(&Value) -> bool) -> Option<&'a Value> {
        if pred(v) {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, pred))
    }
    fn collect_role<'a>(v: &'a Value, role: &str, out: &mut Vec<&'a Value>) {
        if v["role"] == role {
            out.push(v);
        }
        for c in v["children"].as_array().into_iter().flatten() {
            collect_role(c, role, out);
        }
    }

    let mut rt = Runtime::new(App::default(), view, (640.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let plain_at = SRC.find("[ ] Plain").unwrap();
    let linked_at = SRC.find("[ ] Read").unwrap();
    let sub_at = SRC.find("[x] Subtask").unwrap();
    let els = rt.elements();
    let by_text = |prefix: &str| {
        els.iter()
            .find(|e| e.text.as_deref().is_some_and(|t| t.starts_with(prefix)))
            .unwrap_or_else(|| panic!("missing text starting with {prefix:?}"))
            .rect
    };

    // Clicking ordinary task text toggles once.
    let plain_r = by_text("Plain task");
    click(&mut rt, plain_r[0] + 10.0, plain_r[1] + plain_r[3] * 0.5);
    assert_eq!(rt.state.toggled, [(plain_at, true)]);

    // Clicking the 16x16 checkbox indicator directly toggles once (no double-toggle).
    let ctrl_r = els.iter().find(|e| e.path.ends_with("md/b0/i0/control")).unwrap().rect;
    click(&mut rt, ctrl_r[0] + ctrl_r[2] * 0.5, ctrl_r[1] + ctrl_r[3] * 0.5);
    assert_eq!(rt.state.toggled.len(), 2, "direct checkbox click must not double-toggle");
    assert_eq!(rt.state.toggled[1], (plain_at, true));

    // Clicking non-link text on a linked task row toggles it; clicking the link opens only the link.
    let tree = rt.accessibility_json();
    let link_node = find_a11y(&tree, &|v| v["key"] == "https://example.com/guide").expect("link node");
    let lb: Vec<f32> = link_node["bounds"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
    let read_r = by_text("Read ");
    assert!(read_r[0] + 4.0 < lb[0], "probe point must lie strictly left of link: read={read_r:?} link={lb:?}");
    click(&mut rt, read_r[0] + 4.0, read_r[1] + read_r[3] * 0.5);
    assert_eq!(rt.state.toggled.last(), Some(&(linked_at, true)));
    assert!(rt.state.links.is_empty());

    let before_link = rt.state.toggled.len();
    click(&mut rt, lb[0] + lb[2] * 0.5, lb[1] + lb[3] * 0.5);
    assert_eq!(rt.state.links, ["https://example.com/guide"]);
    assert_eq!(rt.state.toggled.len(), before_link, "clicking a link must not toggle the task");

    // Clicking nested subtask text toggles only the subtask, not the enclosing task.
    let sub_r = by_text("Subtask");
    click(&mut rt, sub_r[0] + 10.0, sub_r[1] + sub_r[3] * 0.5);
    assert_eq!(rt.state.toggled.len(), before_link + 1);
    assert_eq!(rt.state.toggled.last(), Some(&(sub_at, false)));

    // Bare and whitespace-only task items get a non-empty "Task" fallback label.
    let mut cbs = Vec::new();
    collect_role(&tree, "check-box", &mut cbs);
    let names: Vec<_> = cbs.iter().map(|c| c["name"].as_str().unwrap_or("")).collect();
    assert_eq!(names, ["Plain task", "Read the guide", "Subtask", "Task", "Task"]);
}

/// Every [`TaskActiveMark`] lands on whole-point insets in both odd and even task boxes so `Dash`
/// stays sharp at 1x and 2x (1 pt tall in a 13 pt box, 2 pt tall in a 16 pt box).
#[test]
fn active_marks_sit_on_whole_point_insets_in_odd_and_even_boxes() {
    struct Single {
        style: MarkdownStyle,
    }
    fn single_view(s: &Single, _: &mut Cx<Single>) -> El {
        col().w(320.0).child(Markdown::new("- [~] Active\n").render(&s.style).key("md"))
    }

    let on = Color { r: 0.45, g: 0.45, b: 0.45, a: 1.0 };
    let off = Color { r: 0.25, g: 0.25, b: 0.25, a: 1.0 };
    for scale in [1.0f32, 2.0] {
        for (size, want_dash_h) in [(12.0f32, 2.0f32), (13.0, 1.0), (15.0, 1.0), (16.0, 2.0)] {
            for mark_kind in [TaskActiveMark::Dot, TaskActiveMark::Dash, TaskActiveMark::Ring] {
                let style = MarkdownStyle::neutral(false)
                    .list(32.0, 8.0)
                    .task_checkbox(size, 2.0, 12.0, Some(4.0), on, Color::WHITE, off, on)
                    .task_active(mark_kind, Color::BLACK, Color::TRANSPARENT, off);
                let mut rt = Runtime::new(Single { style }, single_view, (320.0, 120.0), Env::new(false, scale));
                rt.frame(0.0);
                let els = rt.elements();
                let ctrl = els.iter().find(|e| e.path.ends_with("md/b0/i0/control")).expect("task box").rect;
                let mark = els.iter().find(|e| e.path.ends_with("md/b0/i0/control/active")).expect("active mark").rect;
                assert_eq!(ctrl[2], size);
                assert_eq!(ctrl[3], size);
                for axis in [0, 1] {
                    let inset = mark[axis] - ctrl[axis];
                    let far = ctrl[axis] + ctrl[axis + 2] - (mark[axis] + mark[axis + 2]);
                    assert!(
                        (inset - far).abs() < 0.01,
                        "scale={scale} size={size} {mark_kind:?}: mark centred on axis {axis}: {mark:?} in {ctrl:?}",
                    );
                    assert_eq!(
                        inset.fract(),
                        0.0,
                        "scale={scale} size={size} {mark_kind:?}: inset {inset} must be a whole point",
                    );
                }
                if mark_kind == TaskActiveMark::Dash {
                    assert_eq!(mark[3], want_dash_h, "scale={scale} size={size}: dash height");
                }
            }
        }
    }
}
