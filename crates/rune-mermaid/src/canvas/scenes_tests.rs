use super::*;

fn reset() {
    *scenes_slot().borrow_mut() = Cache::default();
    BUILDS.set(0);
}

fn kept(src: &str, style: &DiagramStyle) -> bool {
    scenes_slot().borrow().contains(&Lookup::new(src, style, None, true))
}

fn none() -> Built {
    (Err(MermaidError::InternalError), None)
}

/// The two lines a stream has finished, and the tokens of a third, longer than the cache.
const HEAD: &str = "flowchart LR\n  A[Start] --> B[Next]\n";
const TOKENS: usize = 40;

fn token(i: usize) -> String {
    format!(" --> N{i}")
}

#[test]
fn a_line_longer_than_the_cache_keeps_the_line_before_and_builds_once_per_token() {
    reset();
    let style = DiagramStyle::neutral(true);
    for end in 1..=HEAD.len() {
        drop(growing(&HEAD[..end], &style, None));
    }
    let checkpoint = HEAD.trim_end();
    assert!(kept(checkpoint, &style));
    let mut src = format!("{HEAD}  B");
    let mut counts = Vec::new();
    for i in 0..TOKENS {
        src.push_str(&token(i));
        let before = BUILDS.get();
        growing(&src, &style, None).unwrap();
        counts.push(BUILDS.get() - before);
        assert!(kept(checkpoint, &style), "token {i} pushed out the line before");
    }
    assert!(counts.iter().all(|&n| n == 1), "each token builds its own string once, held to the line before: {counts:?}");
    // The first line, the second, and the string asked for last: each shorter string of the
    // third line went as the next one replaced it.
    assert_eq!(scenes_slot().borrow().len(), 3);
    assert!(!kept(&src[..src.len() - token(TOKENS - 1).len()], &style), "an outgrown string is dropped");
}

#[test]
fn a_stream_first_seen_lines_in_keeps_the_line_before_for_its_next_token() {
    reset();
    let style = DiagramStyle::neutral(true);
    let mut src = format!("{HEAD}  B");
    growing(&src, &style, None).unwrap();
    assert_eq!(BUILDS.get(), 3, "each line held to the one before");
    for i in 0..TOKENS {
        src.push_str(&token(i));
        let before = BUILDS.get();
        growing(&src, &style, None).unwrap();
        assert_eq!(BUILDS.get() - before, 1, "token {i} rebuilt the lines before it");
    }
}

#[test]
fn a_finished_line_stays_for_the_next_one() {
    reset();
    let style = DiagramStyle::neutral(true);
    growing("flowchart LR\n  A --> B", &style, None).unwrap();
    let before = BUILDS.get();
    growing("flowchart LR\n  A --> B\n", &style, None).unwrap();
    assert_eq!(BUILDS.get(), before, "a newline alone builds nothing");
    growing("flowchart LR\n  A --> B\n  B --> C", &style, None).unwrap();
    assert!(kept("flowchart LR\n  A --> B", &style), "a string a line shorter is not outgrown");
}

#[test]
fn keys_that_hash_alike_keep_their_own_scenes() {
    let style = DiagramStyle::neutral(true);
    let wide = DiagramStyle { max_width: 320.0, ..style };
    let a = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &style, None, false) };
    let b = Lookup { hash: 7, ..Lookup::new("graph TD\n  C --> D", &style, None, false) };
    let a_wide = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &wide, None, false) };
    let a_hover = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &style, Some((Hover::default(), Color::WHITE)), false) };
    let a_growing = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &style, None, true) };
    let mut c = Cache::default();
    let scene_a = build(a.src, &style, None, None);
    c.insert(&a, scene_a.clone());
    for k in [b, a_wide, a_hover, a_growing] {
        assert!(c.get(&k).is_none(), "{:?} took {:?}'s scene", k.src, a.src);
    }
    let scene_b = build(b.src, &style, None, None);
    c.insert(&b, scene_b.clone());
    let same = |x: &Built, y: &Built| Rc::ptr_eq(x.0.as_ref().unwrap(), y.0.as_ref().unwrap());
    assert!(same(&c.get(&a).unwrap(), &scene_a));
    assert!(same(&c.get(&b).unwrap(), &scene_b));
    assert_eq!(c.len(), 2);
}

#[test]
fn only_the_same_growing_source_on_the_same_line_is_outgrown() {
    let style = DiagramStyle::neutral(true);
    let hover = Some((Hover::default(), Color::WHITE));
    let mut c = Cache::default();
    let short = Lookup::new("graph TD\n  A --> B", &style, None, true);
    let short_hover = Lookup::new("graph TD\n  A --> B", &style, hover, true);
    let short_still = Lookup::new("graph TD\n  A --> B", &style, None, false);
    let line_before = Lookup::new("graph TD", &style, None, true);
    for k in [short, short_hover, short_still, line_before] {
        c.insert(&k, none());
    }
    c.insert(&Lookup::new("graph TD\n  A --> B --> C", &style, None, true), none());
    assert!(!c.contains(&short), "outgrown on its line");
    assert!(c.contains(&short_hover), "another hover's stream");
    assert!(c.contains(&short_still), "a still build is not a stream");
    assert!(c.contains(&line_before), "the line before");
}

#[test]
fn entries_and_bytes_stay_within_their_caps_least_recently_used_first() {
    let style = DiagramStyle::neutral(true);
    let srcs: Vec<String> = (0..CACHE_LEN * 3).map(|i| format!("graph TD\n  N{i}")).collect();
    let epoch = rune::text::font_epoch();
    let key = |i: usize| Lookup::with_epoch(&srcs[i], &style, None, false, epoch);
    let mut c = Cache::default();
    for i in 0..srcs.len() {
        c.insert(&key(i), none());
        // Keep the first one in use.
        assert!(c.get(&key(0)).is_some());
        assert!(c.len() <= CACHE_LEN);
    }
    assert_eq!(c.len(), CACHE_LEN);
    assert!(c.contains(&key(0)), "the one in use stays");
    assert!(!c.contains(&key(1)), "the least recently used goes");
    assert!(c.contains(&key(srcs.len() - 1)));

    let mut c = Cache::default();
    let third = CACHE_BYTES / 3 + 1;
    for i in 0..10 {
        c.insert_sized(&key(i), none(), third);
        assert!(c.bytes() <= CACHE_BYTES, "{} bytes kept", c.bytes());
        assert!(c.len() <= 2);
    }
    // A scene larger than the whole budget is still kept, alone.
    c.insert_sized(&key(20), none(), CACHE_BYTES * 2);
    assert_eq!(c.len(), 1);
    assert_eq!(c.bytes(), CACHE_BYTES * 2);
    c.insert(&key(21), none());
    assert!(c.bytes() <= CACHE_BYTES && c.len() == 1);
}

#[test]
fn rest_keeps_only_what_the_last_commit_used() {
    let style = DiagramStyle::neutral(true);
    let mut c = Cache::default();
    c.insert(&Lookup::new("graph TD", &style, None, false), none());
    // No commit has run on this thread, so nothing was used by one.
    c.rest();
    assert_eq!(c.len(), 0);
    assert_eq!(c.bytes(), 0);
}

#[test]
fn a_cold_multiline_burst_caps_builds_and_caches_the_line_before() {
    reset();
    let style = DiagramStyle::neutral(true);
    let mut src = String::from("flowchart TD\n");
    for i in 0..30 {
        src.push_str(&format!("  N{i}[Node {i}] --> N{}[Node {}]\n", i + 1, i + 1));
    }
    src.push_str("  N30 --> Tail");
    growing(&src, &style, None).unwrap();
    assert_eq!(BUILDS.get(), 2, "cold 32-line burst must only build before + last, never replay all 32 lines");
    // Subsequent tokens arriving on the last line reuse the cached line before and cost 1 build.
    let before = BUILDS.get();
    src.push_str(" --> Extra");
    growing(&src, &style, None).unwrap();
    assert_eq!(BUILDS.get() - before, 1, "subsequent token on last line reuses cached prefix");
}

#[test]
fn newer_font_epoch_replaces_stale_same_source_and_growing_prefix_without_cross_epoch_hits() {
    let style = DiagramStyle::neutral(true);
    let mut c = Cache::default();
    let old_line = Lookup::with_epoch("flowchart LR", &style, None, true, 10);
    let old_prefix = Lookup::with_epoch("flowchart LR\n  A", &style, None, true, 10);
    let new_line = Lookup::with_epoch("flowchart LR", &style, None, true, 11);
    let new_full = Lookup::with_epoch("flowchart LR\n  A --> B", &style, None, true, 11);

    c.insert(&old_line, none());
    c.insert(&old_prefix, none());
    // Lookups stay strictly font_epoch-isolated.
    assert!(c.get(&new_line).is_none());
    // Inserting the newer-epoch entries supersedes both the same-source entry and the outgrown prefix.
    c.insert(&new_line, none());
    c.insert(&new_full, none());
    assert_eq!(c.len(), 2);
    assert!(c.contains(&new_line));
    assert!(c.contains(&new_full));
    assert!(!c.contains(&old_line));
    assert!(!c.contains(&old_prefix));
}

#[test]
fn settled_epoch_allows_unchanged_and_cold_init_only() {
    assert_eq!(settled_epoch(0, 0), Some(0));
    assert_eq!(settled_epoch(5, 5), Some(5));
    assert_eq!(settled_epoch(0, 1), Some(1));
    assert_eq!(settled_epoch(1, 2), None);
    assert_eq!(settled_epoch(0, 2), None);
    assert_eq!(settled_epoch(1 << 63, (1 << 63) + 1), None);
}

#[test]
fn stale_scenes_evict_by_commit_age_on_insert() {
    let _fonts = rune::text::with_families("Inter", "ui-monospace");
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    let style = DiagramStyle::neutral(true);
    let old_k = Lookup::new("graph TD\n  Old", &style, None, false);
    let warm_k = Lookup::new("graph TD\n  Warm", &style, None, false);
    let bump_k = Lookup::new("graph TD\n  Bump", &style, None, false);
    let fresh_k = Lookup::new("graph TD\n  Fresh", &style, None, false);

    commit();
    let mut c = Cache::default();
    // Stay at or below half budget: stale entries remain warm until pressure passes CACHE_BYTES / 2.
    c.insert_sized(&old_k, none(), CACHE_BYTES / 4);
    c.insert_sized(&warm_k, none(), CACHE_BYTES / 4);
    for step in 0..=STALE_COMMITS {
        commit();
        if step == STALE_COMMITS / 2 {
            assert!(c.get(&warm_k).is_some());
        }
    }
    c.insert_sized(&bump_k, none(), 64);
    assert!(c.contains(&old_k), "below half budget, stale scene is kept");
    assert!(c.bytes() > CACHE_BYTES / 2);

    // Once above half budget, the next insert sweeps entries older than STALE_COMMITS.
    c.insert_sized(&fresh_k, none(), 64);
    assert!(!c.contains(&old_k), "scene unused past STALE_COMMITS is evicted above half budget");
    assert!(c.contains(&warm_k), "recently used scene stays cached");
    assert!(c.contains(&bump_k));
    assert!(c.contains(&fresh_k));
}

#[test]
fn scenes_slot_isolates_rests_and_drops_per_runtime() {
    use std::cell::RefCell;
    use std::rc::{Rc, Weak};

    struct SceneApp {
        src: &'static str,
        draw: bool,
        style: DiagramStyle,
        out: Rc<RefCell<Option<Weak<RefCell<Cache>>>>>,
    }

    fn scene_view(s: &SceneApp, _: &mut rune::Cx<SceneApp>) -> rune::El {
        let slot = scenes_slot();
        *s.out.borrow_mut() = Some(Rc::downgrade(&slot));
        if s.draw {
            drop(growing(s.src, &s.style, None));
        }
        rune::el()
    }

    std::thread::spawn(|| {
        let style = DiagramStyle::neutral(true);
        let slot_a: Rc<RefCell<Option<Weak<RefCell<Cache>>>>> = Rc::new(RefCell::new(None));
        let slot_b: Rc<RefCell<Option<Weak<RefCell<Cache>>>>> = Rc::new(RefCell::new(None));

        let mut rt_a = rune::Runtime::new(
            SceneApp { src: "flowchart LR\n  A --> B", draw: true, style, out: Rc::clone(&slot_a) },
            scene_view,
            (100.0, 100.0),
            rune::Env::new(true, 1.0),
        );
        let mut rt_b = rune::Runtime::new(
            SceneApp { src: "flowchart LR\n  X --> Y", draw: true, style, out: Rc::clone(&slot_b) },
            scene_view,
            (100.0, 100.0),
            rune::Env::new(true, 1.0),
        );

        rt_a.frame(0.0);
        rt_b.frame(0.0);
        let wa = slot_a.borrow().clone().unwrap();
        let wb = slot_b.borrow().clone().unwrap();
        assert!(!Rc::ptr_eq(&wa.upgrade().unwrap(), &wb.upgrade().unwrap()));
        assert!(wa.upgrade().unwrap().borrow().len() > 0);
        assert!(wb.upgrade().unwrap().borrow().len() > 0);

        // Advance rt_b without drawing a diagram and rest it; rt_a's scene cache stays intact.
        rt_b.update(|s, _| s.draw = false);
        rt_b.frame(0.0);
        rt_b.rest();
        assert_eq!(wb.upgrade().unwrap().borrow().len(), 0);
        assert!(
            wa.upgrade().unwrap().borrow().len() > 0,
            "resting rt_b must not clear rt_a's Mermaid scenes"
        );

        // Dropping rt_a releases its scene cache immediately.
        drop(rt_a);
        assert!(wa.upgrade().is_none(), "rt_a's SCENES slot must drop with Runtime");
        drop(rt_b);
        assert!(wb.upgrade().is_none(), "rt_b's SCENES slot must drop with Runtime");
    })
    .join()
    .unwrap();
}

#[test]
fn scenes_trim_unused_at_sweeps_stale_commits_and_keeps_fresh_scenes() {
    let style = DiagramStyle::neutral(true);
    let mut cache = Cache::default();
    let stale_key = Lookup::with_epoch("flowchart LR\n  Old --> Scene", &style, None, false, 1);
    let fresh_key = Lookup::with_epoch("flowchart LR\n  New --> Scene", &style, None, false, 1);
    cache.insert_sized(&stale_key, none(), 4_096);
    cache.insert_sized(&fresh_key, none(), 4_096);
    // Stamp commits explicitly to test STALE_COMMITS boundary directly.
    for e in &mut cache.entries {
        if e.is(&stale_key) {
            e.commit = 10;
        } else if e.is(&fresh_key) {
            e.commit = 10 + STALE_COMMITS;
        }
    }
    cache.trim_unused_at(10 + STALE_COMMITS + 1);
    assert!(!cache.contains(&stale_key), "scene older than STALE_COMMITS must be evicted");
    assert!(cache.contains(&fresh_key), "fresh scene within STALE_COMMITS must stay warm");
    assert_eq!(cache.bytes(), 4_096);
}

#[test]
fn nearest_width_holds_closest_settled_scene_without_crossing_other_key_fields() {
    let base = DiagramStyle::neutral(true);
    let src = "flowchart LR\n  A[Start] --> B[End]";
    let at = |max_width: f32| DiagramStyle { max_width, ..base };
    let s_680 = at(680.0);
    let s_600 = at(600.0);
    let s_640 = at(640.0);
    let s_664 = at(664.0);
    let s_660 = at(660.0);
    let s_1200 = at(1200.0);
    let s_inf = at(f32::INFINITY);
    let s_nan = at(f32::NAN);

    let b_680 = build(src, &s_680, None, None);
    let b_600 = build(src, &s_600, None, None);
    let b_1200 = build(src, &s_1200, None, None);
    let b_inf = build(src, &s_inf, None, None);
    let same = |x: &Built, y: &Built| Rc::ptr_eq(x.0.as_ref().unwrap(), y.0.as_ref().unwrap());

    let mut c = Cache::default();
    c.insert(&Lookup::with_epoch(src, &s_680, None, false, 3), b_680.clone());
    c.insert(&Lookup::with_epoch(src, &s_600, None, false, 3), b_600.clone());
    c.insert(&Lookup::with_epoch(src, &s_1200, None, false, 3), b_1200.clone());
    c.insert(&Lookup::with_epoch(src, &s_inf, None, false, 3), b_inf.clone());
    // A closer error entry must never be returned as a held fallback.
    c.insert(&Lookup::with_epoch(src, &s_660, None, false, 3), none());

    let k_664 = Lookup::with_epoch(src, &s_664, None, false, 3);
    assert!(c.get(&k_664).is_none());
    assert!(same(&c.get_nearest_width(&k_664).unwrap(), &b_680));
    assert!(c.get(&k_664).is_none(), "fallback must not cache under the requested width");

    // Equal distance (640 is 40 from both 600 and 680) picks the most recently used entry (680).
    let k_640 = Lookup::with_epoch(src, &s_640, None, false, 3);
    assert!(same(&c.get_nearest_width(&k_640).unwrap(), &b_680));
    assert!(c.get(&Lookup::with_epoch(src, &s_600, None, false, 3)).is_some());
    assert!(same(&c.get_nearest_width(&k_640).unwrap(), &b_600));

    // Non-finite target widths still return a settled scene without panicking.
    let k_nan = Lookup::with_epoch(src, &s_nan, None, false, 3);
    assert!(same(&c.get_nearest_width(&k_nan).unwrap(), &b_600));

    // Other key fields remain strictly isolated.
    let other_scale = s_664.min_scale(0.5);
    let other_color = DiagramStyle { text: Color::BLACK, ..s_664 };
    let mut other_web_gen = k_664;
    other_web_gen.web_gen = k_664.web_gen + 1;
    for k in [
        Lookup::with_epoch("flowchart LR\n  X --> Y", &s_664, None, false, 3),
        Lookup::with_epoch(src, &s_664, Some((Hover::Edges, Color::WHITE)), false, 3),
        Lookup::with_epoch(src, &s_664, None, true, 3),
        Lookup::with_epoch(src, &s_664, None, false, 4),
        Lookup::with_epoch(src, &other_scale, None, false, 3),
        Lookup::with_epoch(src, &other_color, None, false, 3),
        other_web_gen,
    ] {
        assert!(c.get_nearest_width(&k).is_none());
    }
}

#[test]
fn widthless_hash_coalesces_resize_jobs_to_latest_width() {
    use crate::web_state::{JobKey, LatestCoalescer, SubmitOutcome};

    let base = DiagramStyle::neutral(true);
    let src = "flowchart LR\n  A --> B";
    let s_664 = DiagramStyle { max_width: 664.0, ..base };
    let s_648 = DiagramStyle { max_width: 648.0, ..base };
    let s_632 = DiagramStyle { max_width: 632.0, ..base };
    let s_inf = DiagramStyle { max_width: f32::INFINITY, ..base };
    let s_other = s_664.min_scale(0.5);

    let k_664 = Lookup::with_epoch(src, &s_664, None, false, 1);
    let k_648 = Lookup::with_epoch(src, &s_648, None, false, 1);
    let k_632 = Lookup::with_epoch(src, &s_632, None, false, 1);
    let k_inf = Lookup::with_epoch(src, &s_inf, None, false, 1);
    let k_other = Lookup::with_epoch(src, &s_other, None, false, 1);

    assert_eq!(k_664.widthless_hash(), k_648.widthless_hash());
    assert_eq!(k_664.widthless_hash(), k_632.widthless_hash());
    assert_eq!(k_664.widthless_hash(), k_inf.widthless_hash());
    assert_ne!(k_664.hash, k_648.hash);
    assert_ne!(k_664.widthless_hash(), k_other.widthless_hash());

    let mut coalescer = LatestCoalescer::default();
    let first = coalescer.submit(JobKey::Scene(k_664.widthless_hash()), k_664.hash, 664u32);
    let SubmitOutcome::DispatchNow { req_id } = first else {
        panic!("expected initial width to dispatch immediately: {first:?}");
    };
    assert_eq!(
        coalescer.submit(JobKey::Scene(k_648.widthless_hash()), k_648.hash, 648u32),
        SubmitOutcome::CoalescedLatest
    );
    assert_eq!(
        coalescer.submit(JobKey::Scene(k_632.widthless_hash()), k_632.hash, 632u32),
        SubmitOutcome::CoalescedLatest
    );
    assert_eq!(coalescer.len(), 1);

    let done = coalescer.complete(req_id).expect("first job completes");
    assert_eq!(done.finished, 664);
    let next_id = done.next_dispatch.expect("latest width is dispatched next");
    let done_next = coalescer.complete(next_id).expect("latest job completes");
    assert_eq!(done_next.finished, 632, "intermediate width 648 must be skipped");
    assert_eq!(done_next.next_dispatch, None);
}
