use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::rc::Rc;

use rune::clipboard::MemoryClipboard;
use rune::memo::MemoVerifyMode;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, VirtualSelectionEndpoint, col};

use super::{AnsiLog, LogView};
use crate::Kit;

const DT: f64 = 1.0 / 120.0;
const SCROLL_PATH: &str = "log/scroll";
const LIST_PATH: &str = "log/scroll/rows";

type RecordedPieces = Rc<RefCell<Vec<(String, Option<String>)>>>;

#[derive(Clone)]
enum CopyHook {
    None,
    Record(RecordedPieces),
    Document,
}

struct App {
    log: Rc<AnsiLog>,
    stick_bottom: bool,
    line_numbers: bool,
    wrap: bool,
    selectable: bool,
    builds: Option<Rc<Cell<usize>>>,
    hook: CopyHook,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut lv = LogView::new(|st: &App| st.log.as_ref())
        .stick_bottom(s.stick_bottom)
        .line_numbers(s.line_numbers)
        .wrap(s.wrap)
        .selectable(s.selectable)
        .height(240.0);
    if let Some(ref counter) = s.builds {
        let counter = counter.clone();
        lv = lv.line_highlights(move |_, _| {
            counter.set(counter.get() + 1);
            Vec::new()
        });
    }
    let mut el = lv.build(s, &k).key("log");
    match &s.hook {
        CopyHook::None => {}
        CopyHook::Record(slot) => {
            let slot = slot.clone();
            el = el.selection_copy(move |sel| {
                *slot.borrow_mut() =
                    sel.texts().iter().map(|t| (t.path().to_owned(), t.key().map(str::to_owned))).collect();
                None
            });
        }
        CopyHook::Document => {
            let snap = s.log.clone();
            el = el.virtual_document_copy(snap.revision(), move |r| snap.copy_virtual_range(r));
        }
    }
    col().w_full().h_full().child(el)
}

fn make_app(log: AnsiLog, builds: Option<Rc<Cell<usize>>>, hook: CopyHook) -> App {
    App {
        log: Rc::new(log),
        stick_bottom: false,
        line_numbers: false,
        wrap: false,
        selectable: true,
        builds,
        hook,
    }
}

fn spawn(app: App, scale: f32) -> (Runtime<App>, MemoryClipboard) {
    let mut rt = Runtime::new(app, view, (420.0, 320.0), Env::new(true, scale));
    rt.set_system_reduced_motion(true);
    rt.verify_memos(MemoVerifyMode::STRICT);
    let cb = rune::clipboard::memory();
    rt.use_clipboard(&cb);
    settle(&mut rt);
    (rt, cb)
}

fn settle(rt: &mut Runtime<App>) {
    let mut frames = 0usize;
    while rt.frame(DT) {
        frames += 1;
        assert!(frames <= 100, "runtime did not settle within 100 frames");
    }
}

fn select_all(rt: &mut Runtime<App>) {
    rt.update(|_, tx| tx.select_all_text(LIST_PATH));
    settle(rt);
}

fn set_host_selection(rt: &mut Runtime<App>, a: VirtualSelectionEndpoint, b: VirtualSelectionEndpoint) {
    assert!(rt.set_virtual_selection(a, b));
    settle(rt);
}

fn copy_text(rt: &mut Runtime<App>, cb: &MemoryClipboard) -> String {
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    settle(rt);
    cb.text().map(|s| s.to_string()).unwrap_or_default()
}

fn scroll_frac(rt: &mut Runtime<App>, frac: f64) {
    let max_y = rt.scroll_max_f64(SCROLL_PATH).expect("scroll max").1;
    rt.update(move |_, tx| {
        tx.scroll_to(SCROLL_PATH, 0.0, (max_y * frac) as f32);
        tx.instant();
    });
    settle(rt);
}

fn mounted_count(rt: &Runtime<App>) -> usize {
    rt.elements().iter().filter(|e| !e.exiting && e.path.ends_with("/cell/text")).count()
}

fn is_mounted(rt: &Runtime<App>, seq: usize) -> bool {
    let target = format!("{LIST_PATH}/l-{seq}/cell/text");
    rt.elements().iter().any(|e| !e.exiting && e.path == target)
}

fn make_numbered_log(n: usize) -> AnsiLog {
    let mut log = AnsiLog::with_max_lines(n);
    let mut buf = String::with_capacity(n * 20);
    for i in 0..n {
        writeln!(buf, "line {i:08} hello").expect("format line");
    }
    log.push(&buf);
    log
}

fn slice_lines(log: &AnsiLog, r0: usize, b0: usize, r1: usize, b1: usize) -> String {
    let mut out = String::new();
    for r in r0..=r1 {
        if r > r0 {
            out.push('\n');
        }
        let text = log.line(r).expect("line").text();
        out.push_str(&text[if r == r0 { b0 } else { 0 }..if r == r1 { b1 } else { text.len() }]);
    }
    out
}

fn ep(seq: usize, byte: usize) -> VirtualSelectionEndpoint {
    VirtualSelectionEndpoint::new(LIST_PATH, format!("l-{seq}"), "cell/text", byte)
}

#[test]
fn plain_copy_matches_built_baseline_skips_interior_builds_and_preserves_cap_and_ownership() {
    for n in [256usize, 10_321] {
        let log = make_numbered_log(n);
        let expected = log.plain_text();
        let fast_builds = Rc::new(Cell::new(0usize));
        let base_builds = Rc::new(Cell::new(0usize));
        let pieces: RecordedPieces = Rc::default();

        let (mut fast_rt, fast_cb) = spawn(make_app(log.clone(), Some(fast_builds.clone()), CopyHook::None), 1.333);
        let (mut base_rt, base_cb) =
            spawn(make_app(log, Some(base_builds.clone()), CopyHook::Record(pieces.clone())), 1.333);
        select_all(&mut fast_rt);
        select_all(&mut base_rt);

        let fast_mounted = mounted_count(&fast_rt);
        let base_mounted = mounted_count(&base_rt);
        assert_eq!(fast_mounted, base_mounted, "n={n}");
        assert!(fast_mounted > 0 && fast_mounted < 120, "n={n} mounted={fast_mounted}");
        assert_eq!(Rc::strong_count(&fast_rt.state.log), 1, "n={n} before copy");

        fast_builds.set(0);
        base_builds.set(0);
        let fast_copied = copy_text(&mut fast_rt, &fast_cb);
        let base_copied = copy_text(&mut base_rt, &base_cb);

        let min_base = n.saturating_sub(base_mounted + 1).min(10_000);
        assert_eq!(fast_builds.get(), 0, "n={n} plain Copy must not rebuild interior unmounted rows");
        assert!(base_builds.get() >= min_base, "n={n} baseline builds={}", base_builds.get());
        assert_eq!(fast_copied, base_copied, "n={n} byte-for-byte parity with built baseline");
        assert!(expected.starts_with(&fast_copied), "n={n}");

        let expected_lines = if n == 256 { 256 } else { fast_mounted + 10_000 };
        assert_eq!(fast_copied.lines().count(), expected_lines, "n={n}");
        assert_eq!(fast_copied.len(), expected_lines * 20 - 1, "n={n}");
        assert_eq!(fast_copied == expected.trim_end(), n < 10_000, "n={n}");

        assert_eq!(fast_rt.selected_text().as_deref(), Some(fast_copied.as_str()), "n={n}");
        assert_eq!(fast_builds.get(), 0, "n={n} selected_text must stay on fast path");

        let recorded = pieces.borrow();
        assert_eq!(recorded.len(), expected_lines, "n={n} selection_copy pieces");
        assert_eq!(recorded[0], ("scroll/rows/l-0/cell/text".to_owned(), Some("text".to_owned())));
        drop(recorded);

        assert_eq!(Rc::strong_count(&fast_rt.state.log), 1, "n={n} after copy");
        let ptr_before = Rc::as_ptr(&fast_rt.state.log);
        fast_builds.set(0);
        fast_rt.update(|s, tx| {
            Rc::make_mut(&mut s.log).push("next\n");
            tx.instant();
        });
        settle(&mut fast_rt);

        assert_eq!(Rc::strong_count(&fast_rt.state.log), 1, "n={n} after eviction append");
        assert_eq!(Rc::as_ptr(&fast_rt.state.log), ptr_before, "n={n} Rc::make_mut must not clone log");
        assert_eq!(fast_rt.state.log.line_count(), n, "n={n}");
        assert_eq!(fast_rt.state.log.evicted_lines(), 1, "n={n}");
        assert!(fast_builds.get() <= fast_mounted + 16, "n={n} eviction builds={}", fast_builds.get());

        fast_cb.set_text("marker");
        assert_eq!(copy_text(&mut fast_rt, &fast_cb), "marker", "n={n} stale selection after eviction");
    }
}

#[test]
fn partial_endpoints_scrolled_middle_and_unhydrated_prefix_host_copy() {
    let n = 300usize;
    let log = make_numbered_log(n);
    let expected_all = log.plain_text();
    let expected_all = expected_all.trim_end();

    // SelectAll then scroll to middle so both endpoints are offscreen pinned.
    let mid_builds = Rc::new(Cell::new(0usize));
    let (mut mid_rt, mid_cb) = spawn(make_app(log.clone(), Some(mid_builds.clone()), CopyHook::None), 1.0);
    select_all(&mut mid_rt);
    scroll_frac(&mut mid_rt, 0.5);
    assert!(!is_mounted(&mid_rt, 0) && !is_mounted(&mid_rt, n - 1));
    mid_builds.set(0);
    assert_eq!(copy_text(&mut mid_rt, &mid_cb), expected_all);
    assert_eq!(mid_builds.get(), 0);

    // SelectAll pinned at bottom: start offscreen pinned, end mounted.
    let bot_builds = Rc::new(Cell::new(0usize));
    let mut bot_app = make_app(log.clone(), Some(bot_builds.clone()), CopyHook::None);
    bot_app.stick_bottom = true;
    let (mut bot_rt, bot_cb) = spawn(bot_app, 1.0);
    select_all(&mut bot_rt);
    assert!(!is_mounted(&bot_rt, 0) && is_mounted(&bot_rt, n - 1));
    bot_builds.set(0);
    assert_eq!(copy_text(&mut bot_rt, &bot_cb), expected_all);
    assert_eq!(bot_builds.get(), 0);

    // Unhydrated-prefix host read: virtual_selection_text reads off-prefix rows without hydrating.
    let (ep_0, ep_240) = (ep(0, 5), ep(240, 7));
    let want_top = slice_lines(&log, 0, 5, 240, 7);
    let builds = Rc::new(Cell::new(0usize));
    let base_builds = Rc::new(Cell::new(0usize));
    let pieces: RecordedPieces = Rc::default();
    let (mut rt, cb) = spawn(make_app(log.clone(), Some(builds.clone()), CopyHook::None), 1.0);
    let (mut base_rt, base_cb) =
        spawn(make_app(log.clone(), Some(base_builds.clone()), CopyHook::Record(pieces.clone())), 1.0);
    assert!(is_mounted(&rt, 0) && !is_mounted(&rt, 240));
    assert!(rt.core().commit.virtuals.get(LIST_PATH).expect("virtual list").has_unhydrated_prefix());
    builds.set(0);
    assert_eq!(rt.virtual_selection_text(&ep_0, &ep_240).as_deref(), Some(want_top.as_str()));
    assert_eq!(builds.get(), 1, "only unmounted end row should build on unhydrated prefix");
    assert!(
        rt.core().commit.virtuals.get(LIST_PATH).expect("virtual list").has_unhydrated_prefix(),
        "virtual_selection_text must keep prefix unhydrated",
    );

    // Host-driven partial endpoints: mounted->unmounted (settle flushes set_virtual_selection's dirty commit).
    set_host_selection(&mut rt, ep_0.clone(), ep_240.clone());
    set_host_selection(&mut base_rt, ep_0.clone(), ep_240.clone());
    builds.set(0);
    base_builds.set(0);
    assert_eq!(copy_text(&mut rt, &cb), want_top);
    assert_eq!(copy_text(&mut base_rt, &base_cb), want_top);
    assert_eq!(builds.get(), 1, "only unmounted end row should build");
    assert!(base_builds.get() > 100);
    assert_eq!(pieces.borrow().len(), 241);
    assert_eq!(pieces.borrow()[0].0, "scroll/rows/l-0/cell/text");
    assert_eq!(pieces.borrow()[240].0, "scroll/rows/l-240/cell/text");

    builds.set(0);
    assert_eq!(rt.selected_text().as_deref(), Some(want_top.as_str()));
    assert_eq!(builds.get(), 1);
    builds.set(0);
    assert_eq!(rt.virtual_selection_text(&ep_0, &ep_240).as_deref(), Some(want_top.as_str()));
    assert_eq!(builds.get(), 1);

    // Host-driven scrolled middle: both endpoints unmounted.
    let (ep_5, ep_290) = (ep(5, 5), ep(290, 7));
    scroll_frac(&mut rt, 0.5);
    assert!(!is_mounted(&rt, 5) && !is_mounted(&rt, 290));
    set_host_selection(&mut rt, ep_5, ep_290);
    builds.set(0);
    assert_eq!(copy_text(&mut rt, &cb), slice_lines(&log, 5, 5, 290, 7));
    assert_eq!(builds.get(), 2, "only the two unmounted endpoints should build");

    // Host-driven unmounted->mounted (scrolled to bottom, including reversed order).
    let (ep_50, ep_last) = (ep(50, 5), ep(299, 7));
    let want_bot = slice_lines(&log, 50, 5, 299, 7);
    scroll_frac(&mut rt, 1.0);
    assert!(!is_mounted(&rt, 50) && is_mounted(&rt, 299));
    set_host_selection(&mut rt, ep_50.clone(), ep_last.clone());
    builds.set(0);
    assert_eq!(copy_text(&mut rt, &cb), want_bot);
    assert_eq!(builds.get(), 1, "only unmounted start row should build");
    builds.set(0);
    assert_eq!(rt.virtual_selection_text(&ep_last, &ep_50).as_deref(), Some(want_bot.as_str()));
    assert_eq!(builds.get(), 1);
}

#[test]
fn empty_lines_ansi_osc8_line_numbers_and_wrap_match_baseline() {
    let mut raw = String::from("\n\n");
    for i in 0..250usize {
        match i % 5 {
            0 => writeln!(raw, "\x1b[1;31mERR\x1b[0m \x1b[38;5;42mcoded\x1b[0m {i}").expect("format sgr"),
            1 => writeln!(raw, "\x1b]8;;https://example.com/{i}\x1b\\link {i}\x1b]8;;\x1b\\ tail").expect("format osc8"),
            2 => writeln!(raw, "café 日本語 🚀 {i}").expect("format utf8"),
            3 => raw.push_str("\n\n\n"),
            _ => writeln!(raw, "{i:03} {}", "x".repeat(96)).expect("format long"),
        }
    }
    raw.push_str("\n\n");
    let log = AnsiLog::parse(&raw);

    for (line_numbers, wrap) in [(false, false), (true, false), (false, true), (true, true)] {
        let fast_builds = Rc::new(Cell::new(0usize));
        let base_builds = Rc::new(Cell::new(0usize));
        let mut fast_app = make_app(log.clone(), Some(fast_builds.clone()), CopyHook::None);
        (fast_app.line_numbers, fast_app.wrap) = (line_numbers, wrap);
        let mut base_app = make_app(log.clone(), Some(base_builds.clone()), CopyHook::Record(Rc::default()));
        (base_app.line_numbers, base_app.wrap) = (line_numbers, wrap);

        let (mut fast_rt, fast_cb) = spawn(fast_app, 1.0);
        let (mut base_rt, base_cb) = spawn(base_app, 1.0);
        select_all(&mut fast_rt);
        select_all(&mut base_rt);

        fast_builds.set(0);
        base_builds.set(0);
        let fast_copied = copy_text(&mut fast_rt, &fast_cb);
        let base_copied = copy_text(&mut base_rt, &base_cb);
        assert_eq!(fast_builds.get(), 0, "line_numbers={line_numbers} wrap={wrap}");
        assert!(base_builds.get() > 100, "line_numbers={line_numbers} wrap={wrap}");
        assert_eq!(fast_copied, base_copied, "line_numbers={line_numbers} wrap={wrap}");
        assert!(!fast_copied.contains('\x1b') && !fast_copied.contains("https://example.com"));
        assert!(fast_copied.contains("link 1 tail") && fast_copied.contains("\n\n\n\n"));
        assert!(!fast_copied.starts_with('\n') && !fast_copied.ends_with('\n'));
    }
}

#[test]
fn virtual_document_copy_overrides_fast_path_and_strict_memo_path_holds() {
    let log = make_numbered_log(10_321);
    let expected = log.plain_text();
    let (mut doc_rt, doc_cb) = spawn(make_app(log.clone(), None, CopyHook::Document), 1.0);
    select_all(&mut doc_rt);
    let doc_copied = copy_text(&mut doc_rt, &doc_cb);
    assert_eq!(doc_copied, expected.trim_end());
    assert_eq!(doc_copied.lines().count(), 10_321);

    let (mut memo_rt, memo_cb) = spawn(make_app(log, None, CopyHook::None), 1.0);
    select_all(&mut memo_rt);
    let mounted = mounted_count(&memo_rt);
    assert_eq!(Rc::strong_count(&memo_rt.state.log), 1);
    assert_eq!(copy_text(&mut memo_rt, &memo_cb).lines().count(), mounted + 10_000);
    assert_eq!(Rc::strong_count(&memo_rt.state.log), 1);

    memo_rt.update(|s, tx| {
        s.selectable = false;
        tx.instant();
    });
    settle(&mut memo_rt);
    memo_cb.set_text("marker");
    assert_eq!(copy_text(&mut memo_rt, &memo_cb), "marker");
}
