//! How each stage layout takes the size picked beside the stage.
use super::*;
use crate::{App, AppSpec, Env, Runtime};

const SIZE: (f32, f32) = (1200.0, 700.0);

#[derive(Default)]
struct Real;

fn real(_: &Real, _: &mut Cx<Real>) -> El {
    text("the app")
}

#[derive(Default)]
struct Card;

fn plain(_: &Card, _: &mut Cx<Card>) -> El {
    el().key("plain")
}

fn tall(_: &Card, _: &mut Cx<Card>) -> El {
    col().key("tall").w_full().children((0..40).map(|_| el().h(40.0)))
}

fn screen(_: &Card, _: &mut Cx<Card>) -> El {
    el().key("screen")
}

fn runtime() -> Runtime<Real> {
    let playground = Playground::<Real>::new()
        .story(Story::new("Cards/Plain", Card::default, plain))
        .story(Story::new("Cards/Tall", Card::default, tall).stage(Stage::Scroll))
        .story(Story::new("Screens/Window", Card::default, screen).stage(Stage::Fill))
        .sizes(&[("Small", (300.0, 200.0))]);
    App::new(AppSpec::new("stage", SIZE, Real::default, real)).playground(playground).headless_runtime(SIZE, Env::new(false, 1.0))
}

/// Opens `story` at the "Small" size; the width and height of the element keyed `key`.
fn size_at_small(story: &str, key: &str) -> (f32, f32) {
    let mut rt = runtime();
    rt.open_playground(story, None);
    rt.update(|_, tx| tx.cold_mut().playground.push(Request::Size(1)));
    rt.frame(1.0 / 60.0);
    let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}"));
    (e.rect[2], e.rect[3])
}

#[test]
fn a_centred_story_takes_the_picked_size() {
    assert_eq!(size_at_small("Cards/Plain", "plain"), (300.0, 200.0));
}

#[test]
fn a_scrolling_story_takes_its_width_inside_the_margin() {
    assert_eq!(size_at_small("Cards/Tall", "tall"), (300.0 - 2.0 * SCROLL_MARGIN, 1600.0));
}

#[test]
fn a_scrolling_story_keeps_the_root_handlers() {
    let mut rt = runtime();
    rt.open_playground("Cards/Tall", None);
    let root = rt.tree.app_root();
    assert_eq!(rt.tree.nodes[root].key.as_deref(), Some("tall"), "the story's root, not the margin around it");
}

#[test]
fn a_fill_story_keeps_the_whole_stage() {
    assert_eq!(size_at_small("Screens/Window", "screen"), (SIZE.0 - SIDEBAR - SIDE - 2.0, SIZE.1));
}

#[test]
fn hot_view_zst_drop_closure_drops_once_on_return_and_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DROPS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    static PROBE_RUNS: AtomicUsize = AtomicUsize::new(0);

    struct DropGuard<const SLOT: usize>;
    impl<const SLOT: usize> DropGuard<SLOT> {
        fn touch(&self) {}
    }
    impl<const SLOT: usize> Drop for DropGuard<SLOT> {
        fn drop(&mut self) {
            DROPS[SLOT].fetch_add(1, Ordering::SeqCst);
        }
    }

    fn needs_drop_of<F>(_: &F) -> bool {
        std::mem::needs_drop::<F>()
    }

    fn probe(_: &Real, cx: &mut Cx<Real>) -> El {
        #[cfg(feature = "hot")]
        assert!(!crate::hot::originals_only());

        DROPS[0].store(0, Ordering::SeqCst);
        DROPS[1].store(0, Ordering::SeqCst);

        // Zero-sized closure capturing a Drop ZST: normal return drops exactly once.
        let guard = DropGuard::<0>;
        let normal_closure = move |_: &Card, _: &mut Cx<Card>| {
            guard.touch();
            el().key("zst-normal")
        };
        assert_eq!(std::mem::size_of_val(&normal_closure), 0);
        assert!(needs_drop_of(&normal_closure));
        let normal_view = crate::playground::stage::view(normal_closure);
        let mut card_cx = cx.retype::<Card>();
        assert_eq!(normal_view(&Card, &mut card_cx).key.as_deref(), Some("zst-normal"));
        assert_eq!(DROPS[0].load(Ordering::SeqCst), 0, "must not drop while View owns closure");
        drop(normal_view);
        assert_eq!(DROPS[0].load(Ordering::SeqCst), 1, "normal ZST closure must drop once");

        // Zero-sized closure capturing a Drop ZST: unwind drops exactly once.
        let guard = DropGuard::<1>;
        let unwind_closure = move |_: &Card, _: &mut Cx<Card>| -> El {
            guard.touch();
            panic!("intentional unwind in ZST hot_view closure");
        };
        assert_eq!(std::mem::size_of_val(&unwind_closure), 0);
        assert!(needs_drop_of(&unwind_closure));
        let unwind_view = crate::playground::stage::view(unwind_closure);
        let mut card_cx = cx.retype::<Card>();
        let res = catch_unwind(AssertUnwindSafe(|| unwind_view(&Card, &mut card_cx)));
        assert!(res.is_err(), "expected closure panic to unwind");
        assert_eq!(DROPS[1].load(Ordering::SeqCst), 0, "unwind must not drop a duplicate ZST closure");
        drop(unwind_view);
        assert_eq!(DROPS[1].load(Ordering::SeqCst), 1, "unwinding ZST closure must drop once");

        // Non-Drop zero-sized closure still runs through the hot path on return and unwind.
        let plain_closure = |_: &Card, _: &mut Cx<Card>| el().key("zst-plain");
        assert_eq!(std::mem::size_of_val(&plain_closure), 0);
        assert!(!needs_drop_of(&plain_closure));
        let plain_view = crate::playground::stage::view(plain_closure);
        let mut card_cx = cx.retype::<Card>();
        assert_eq!(plain_view(&Card, &mut card_cx).key.as_deref(), Some("zst-plain"));

        let plain_unwind = |_: &Card, _: &mut Cx<Card>| -> El {
            panic!("intentional unwind in plain ZST hot_view closure");
        };
        assert_eq!(std::mem::size_of_val(&plain_unwind), 0);
        assert!(!needs_drop_of(&plain_unwind));
        let plain_unwind_view = crate::playground::stage::view(plain_unwind);
        let mut card_cx = cx.retype::<Card>();
        assert!(catch_unwind(AssertUnwindSafe(|| plain_unwind_view(&Card, &mut card_cx))).is_err());

        PROBE_RUNS.fetch_add(1, Ordering::SeqCst);
        el()
    }

    PROBE_RUNS.store(0, Ordering::SeqCst);
    let mut rt = Runtime::new(Real, probe, (200.0, 100.0), Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    assert!(PROBE_RUNS.load(Ordering::SeqCst) >= 1, "probe view must execute");
    assert_eq!(DROPS[0].load(Ordering::SeqCst), 1);
    assert_eq!(DROPS[1].load(Ordering::SeqCst), 1);
}
