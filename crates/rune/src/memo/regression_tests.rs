use super::*;
use super::derived_tests::scope;
use crate::{Tracked, col, el, region};

fn source(mut el: El) -> Rc<crate::el::virtual_rows::RowSource> {
    el.expand_memo();
    el.cold.virtual_rows.as_ref().unwrap().clone()
}

#[test]
fn virtual_list_live_row_reads_are_bounded_and_drop_culled_layout_reads() {
    let inputs: Vec<_> = (0..2_000).map(|_| Tracked::new(1u32)).collect();
    let guard = scope(MemoCache::default());
    let rows = source(region("bounded", || col().virtual_rows(inputs.len(), 20.0,
        |_: &Vec<Tracked<u32>>, i| i.to_string().into(),
        |s: &Vec<Tracked<u32>>, i| {
            let _ = *s[i];
            super::layout(&format!("row-{i}"));
            el()
        })));
    let state = crate::states::StatesRef::one(&inputs);
    // Traverse upward as a bottom-pinned list does; only the live window remains.
    for end in (20..inputs.len()).rev() {
        let start = end - 20;
        rows.retain_rows(|i| (start..end).contains(&i));
        rows.build_row(state, start);
        assert!(rows.deps.as_ref().unwrap().len() <= 20);
    }
    let cache = guard.finish().0;
    Tracked::touch(&inputs[1_999]);
    assert!(cache.entries["bounded"].reads.hold(), "culled state cannot invalidate the region");
    let reads = &cache.entries["bounded"].reads;
    let mut replayed = Replayed::default();
    reads.replay_cx(&mut replayed);
    assert!(replayed.layout.iter().all(|r| r.key != "row-1998"), "culled Cx reads must disappear too");
    assert!(replayed.layout.len() <= 20);
    Tracked::touch(&inputs[0]);
    assert!(!reads.hold());
}

#[test]
fn virtual_list_plain_memo_and_cached_pause_raw_reads_but_keep_nested_regions_and_cx() {
    for cached in [false, true] {
        let raw = Tracked::new(1u32);
        let nested = Tracked::new(2u32);
        let guard = scope(MemoCache::default());
        let build = || col().virtual_rows(1, 20.0,
            |_: &(Tracked<u32>, Tracked<u32>), _| "row".into(),
            |s: &(Tracked<u32>, Tracked<u32>), _| {
                let _ = *s.0;
                super::layout("anchor");
                region("nested-row", || el().w(*s.1 as f32))
            });
        let rows = source(if cached { super::cached((1, 2), build) } else { memo("plain", 0, build) });
        let state = (raw, nested);
        rows.record(|| rows.build_row(crate::states::StatesRef::one(&state), 0));
        let cache = guard.finish().0;
        let entry = cache
            .entries
            .values()
            .chain(cache.digest_entries.values())
            .find(|e| e.virtual_row == 0 && !e.reads.deferred.is_empty())
            .unwrap();
        Tracked::touch(&state.0);
        assert!(entry.reads.hold(), "manual-version caches must ignore raw Tracked reads");
        let mut replayed = Replayed::default();
        entry.reads.replay_cx(&mut replayed);
        assert!(replayed.layout.iter().any(|r| r.key == "anchor"));
        Tracked::touch(&state.1);
        assert!(!entry.reads.hold(), "nested region reads remain reactive");
    }
}

#[cfg(debug_assertions)]
#[test]
fn region_verification_cannot_pollute_parent_paths_reads_or_late_handles() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    let raw = Tracked::new(1u32);
    let mut cache = MemoCache::default();
    for version in 0..4 {
        let guard = scope(cache);
        region_with("outer", version, || {
            col().child(region("inner", || {
                let _ = *raw;
                super::layout("anchor");
                col().children([
                    memo("leaf", 0, el),
                    super::cached((11, 12), el),
                    col().virtual_rows(1, 20.0, |_: &(), _| "row".into(), |_: &(), _| el()),
                ])
            }))
        });
        cache = guard.finish().0;
        assert_eq!(cache.len(), 4, "verification must not add sibling entries");
        assert_eq!(cache.entries.len(), 3);
        assert_eq!(cache.digest_entries.len(), 1);
        assert!(cache.entries.contains_key("outer/inner/leaf"));
        assert!(!cache.entries.contains_key("outer/leaf"));
        assert_eq!(cache.entries["outer"].reads.deferred.len(), 1, "only the real row source is retained");
        assert_eq!(cache.entries["outer"].reads.cx.len(), 1);
    }
    assert!(!region_warnings().iter().any(|s| s.contains("outer") || s.contains("inner")));
}

#[cfg(debug_assertions)]
#[test]
fn region_verification_panic_restores_cache_and_tracked_recording() {
    let mut cache = MemoCache::default();
    cache.set_verify_mode(MemoVerifyMode::WARN);
    let guard = scope(cache);
    region("checked", el);
    let cache = guard.finish().0;
    let guard = scope(cache);
    let value = Tracked::new(3);
    let (_, reads) = crate::tracked_reads(|| {
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            region("checked", || panic!("verification failed"))
        })).is_err());
        assert!(!SCOPES.with_borrow(|s| s.last().unwrap().verifying));
        let _ = *value;
        region("after", || el().w(*value as f32));
    });
    Tracked::touch(&value);
    assert!(reads.changed());
    assert!(guard.finish().0.entries.contains_key("after"));
}

fn count_real_region_build(counter: &std::cell::Cell<usize>) {
    if !SCOPES.with_borrow(|s| s.last().is_some_and(|scope| scope.verifying)) {
        counter.set(counter.get() + 1);
    }
}

fn commit_frame<S>(rt: &mut crate::Runtime<S>) {
    rt.invalidate();
    rt.frame(1.0 / 60.0);
}

fn element_text<S>(rt: &crate::Runtime<S>, key: &str) -> Option<String> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text)
}

struct Palette {
    name: &'static str,
}

#[derive(Clone, Copy)]
struct Density {
    gap: u32,
}

trait HasTheme {
    fn palette(&self) -> &Palette;
}

trait HasDensity {
    fn density(&self) -> Density;
}

struct ThemeRef<'a> {
    palette: &'a Palette,
    token: Option<crate::TrackedToken>,
}

impl HasTheme for ThemeRef<'_> {
    fn palette(&self) -> &Palette {
        if let Some(t) = self.token {
            t.record();
        }
        self.palette
    }
}

struct DensityRef<'a> {
    density: &'a Density,
    token: Option<crate::TrackedToken>,
}

impl HasDensity for DensityRef<'_> {
    fn density(&self) -> Density {
        if let Some(t) = self.token {
            t.record();
        }
        *self.density
    }
}

struct Composed<T, D> {
    theme: T,
    density: D,
}

impl<T: HasTheme, D> HasTheme for Composed<T, D> {
    fn palette(&self) -> &Palette {
        self.theme.palette()
    }
}

impl<T, D: HasDensity> HasDensity for Composed<T, D> {
    fn density(&self) -> Density {
        self.density.density()
    }
}

#[test]
fn tracked_token_reuses_region_and_rebuilds_on_mutate_and_touch() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    use std::cell::Cell;
    use crate::{Cx, Env, Runtime, text};

    struct State {
        theme: Tracked<Palette>,
        unrelated: u32,
        builds: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let theme_ref = ThemeRef {
            palette: Tracked::untracked(&s.theme),
            token: Some(Tracked::token(&s.theme)),
        };
        col().size(200.0, 200.0).children([
            region("tt-single-theme", || {
                count_real_region_build(&s.builds);
                text(theme_ref.palette().name)
            }),
            text(format!("tick {}", s.unrelated)).key("tick"),
        ])
    }

    let state = State {
        theme: Tracked::new(Palette { name: "light" }),
        unrelated: 0,
        builds: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 1);
    assert_eq!(element_text(&rt, "tt-single-theme").as_deref(), Some("light"));

    for _ in 0..3 {
        rt.state.unrelated += 1;
        commit_frame(&mut rt);
    }
    assert_eq!(rt.state.builds.get(), 1, "unrelated commits must reuse region");

    *rt.state.theme = Palette { name: "dark" };
    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 2, "mutating Tracked must rebuild token region");
    assert_eq!(element_text(&rt, "tt-single-theme").as_deref(), Some("dark"));

    Tracked::touch(&rt.state.theme);
    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 3, "Tracked::touch must rebuild token region");

    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 3, "subsequent steady commit reuses again");
    assert!(
        !region_warnings().iter().any(|w| w.contains("tt-single-theme")),
        "unexpected region warning: {:?}",
        region_warnings()
    );
}

#[test]
fn tracked_token_composed_context_invalidates_per_capability() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    use std::cell::Cell;
    use crate::{Cx, Env, Runtime, text};

    fn render_theme(ctx: &impl HasTheme, builds: &Cell<usize>) -> El {
        count_real_region_build(builds);
        text(ctx.palette().name)
    }

    fn render_density(ctx: &impl HasDensity, builds: &Cell<usize>) -> El {
        count_real_region_build(builds);
        text(format!("gap {}", ctx.density().gap))
    }

    // Pure unit usage without Tracked (`token: None`) works identically.
    let plain = ThemeRef { palette: &Palette { name: "plain" }, token: None };
    assert_eq!(plain.palette().name, "plain");

    struct State {
        theme: Tracked<Palette>,
        density: Tracked<Density>,
        unrelated: u32,
        theme_builds: Cell<usize>,
        density_builds: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ctx = Composed {
            theme: ThemeRef {
                palette: Tracked::untracked(&s.theme),
                token: Some(Tracked::token(&s.theme)),
            },
            density: DensityRef {
                density: Tracked::untracked(&s.density),
                token: Some(Tracked::token(&s.density)),
            },
        };
        // Outside any region, record() is a safe no-op.
        Tracked::token(&s.theme).record();
        col().size(200.0, 200.0).children([
            region("tt-ctx-theme", || render_theme(&ctx, &s.theme_builds)),
            region("tt-ctx-density", || render_density(&ctx, &s.density_builds)),
            text(format!("u {}", s.unrelated)).key("ctx-unrelated"),
        ])
    }

    let state = State {
        theme: Tracked::new(Palette { name: "sand" }),
        density: Tracked::new(Density { gap: 8 }),
        unrelated: 0,
        theme_builds: Cell::new(0),
        density_builds: Cell::new(0),
    };
    // Calling record() completely outside any Runtime / view build is a safe no-op.
    Tracked::token(&state.density).record();

    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!((rt.state.theme_builds.get(), rt.state.density_builds.get()), (1, 1));

    rt.state.unrelated += 1;
    commit_frame(&mut rt);
    assert_eq!((rt.state.theme_builds.get(), rt.state.density_builds.get()), (1, 1));

    *rt.state.density = Density { gap: 12 };
    commit_frame(&mut rt);
    assert_eq!(
        (rt.state.theme_builds.get(), rt.state.density_builds.get()),
        (1, 2),
        "mutating density must rebuild only the density region"
    );
    assert_eq!(element_text(&rt, "tt-ctx-density").as_deref(), Some("gap 12"));

    *rt.state.theme = Palette { name: "slate" };
    commit_frame(&mut rt);
    assert_eq!(
        (rt.state.theme_builds.get(), rt.state.density_builds.get()),
        (2, 2),
        "mutating theme must rebuild only the theme region"
    );
    assert_eq!(element_text(&rt, "tt-ctx-theme").as_deref(), Some("slate"));

    commit_frame(&mut rt);
    assert_eq!((rt.state.theme_builds.get(), rt.state.density_builds.get()), (2, 2));
    assert!(
        !region_warnings().iter().any(|w| w.contains("tt-ctx-theme") || w.contains("tt-ctx-density")),
        "unexpected region warning: {:?}",
        region_warnings()
    );
}

#[test]
fn tracked_token_drop_invalidates_region_and_post_drop_record_stays_dirty() {
    let _verify = crate::memo::verify::guard_region_verify(crate::memo::MemoVerifyMode::WARN);
    use std::cell::Cell;
    use crate::{Cx, Env, Runtime, TrackedToken, text};

    struct State {
        theme: Option<Tracked<Palette>>,
        token: TrackedToken,
        fallback: &'static str,
        builds: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let label = s.theme.as_ref().map_or(s.fallback, |t| Tracked::untracked(t).name);
        let token = s.token;
        region("tt-drop-theme", move || {
            count_real_region_build(&s.builds);
            token.record();
            text(label)
        })
    }

    let initial = Tracked::new(Palette { name: "alive" });
    let token = Tracked::token(&initial);
    let state = State {
        theme: Some(initial),
        token,
        fallback: "fallback-1",
        builds: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 1);
    assert_eq!(element_text(&rt, "tt-drop-theme").as_deref(), Some("alive"));

    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 1, "reused while owning Tracked is alive");

    // Dropping the owning Tracked invalidates the region that recorded its token.
    rt.state.theme = None;
    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 2, "dropping Tracked must invalidate region");
    assert_eq!(element_text(&rt, "tt-drop-theme").as_deref(), Some("fallback-1"));

    // Calling token.record() after drop does not panic and refuses to cache a stale snapshot.
    rt.state.fallback = "fallback-2";
    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 3, "lingering dropped token must keep region rebuilding");
    assert_eq!(element_text(&rt, "tt-drop-theme").as_deref(), Some("fallback-2"));

    // Replacing with a fresh Tracked and token restores caching.
    let replacement = Tracked::new(Palette { name: "reborn" });
    rt.state.token = Tracked::token(&replacement);
    rt.state.theme = Some(replacement);
    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 4);
    assert_eq!(element_text(&rt, "tt-drop-theme").as_deref(), Some("reborn"));

    commit_frame(&mut rt);
    assert_eq!(rt.state.builds.get(), 4, "fresh token restores region reuse");
    assert!(
        !region_warnings().iter().any(|w| w.contains("tt-drop-theme")),
        "unexpected region warning: {:?}",
        region_warnings()
    );
}

#[test]
fn virtual_list_plain_memo_row_reads_track_raw_without_invalidating_memo() {
    use std::cell::Cell;
    use crate::Selector;

    struct St {
        raw: [Tracked<u32>; 2],
        nested_src: Rc<Tracked<Cell<u32>>>,
        nested_sel: Selector<u32>,
        direct_nested_tracked: Cell<Option<bool>>,
        region_nested_tracked: Cell<Option<bool>>,
    }

    for cached in [false, true] {
        let nested_src = Rc::new(Tracked::new(Cell::new(10u32)));
        let sel_src = Rc::clone(&nested_src);
        let nested_sel = Selector::computed(move || sel_src.get());
        let state = St {
            raw: [Tracked::new(1), Tracked::new(2)],
            nested_src,
            nested_sel,
            direct_nested_tracked: Cell::new(None),
            region_nested_tracked: Cell::new(None),
        };
        let guard = scope(MemoCache::default());
        let build = || {
            col().virtual_rows(
                2,
                20.0,
                |_: &St, i| i.to_string().into(),
                |s: &St, i| {
                    let _ = *s.raw[i];
                    if i == 0 {
                        let direct = col().virtual_rows(1, 10.0, |_: &St, _| "d".into(), |_: &St, _| el());
                        s.direct_nested_tracked.set(direct.cold.virtual_rows.as_ref().map(|r| r.is_tracked()));
                        let r = region("nested-sel-row", || {
                            let _ = s.nested_sel.read();
                            let inner = col().virtual_rows(1, 10.0, |_: &St, _| "r".into(), |_: &St, _| el());
                            s.region_nested_tracked.set(inner.cold.virtual_rows.as_ref().map(|r| r.is_tracked()));
                            el()
                        });
                        return r;
                    }
                    el()
                },
            )
        };
        let rows = source(if cached { super::cached((9, 10), build) } else { memo("plain-raw", 0, build) });
        assert!(!rows.is_tracked());
        // Start with an empty record, then mount rows via `build_row` (like a scroll remount).
        let ((), row_reads) = rows.record(|| ());
        rows.build_row(crate::states::StatesRef::one(&state), 0);
        rows.build_row(crate::states::StatesRef::one(&state), 1);
        assert_eq!(state.direct_nested_tracked.get(), Some(false));
        assert_eq!(state.region_nested_tracked.get(), Some(true));

        let cache = guard.finish().0;
        let entry = cache
            .entries
            .values()
            .chain(cache.digest_entries.values())
            .find(|e| e.virtual_row == 0 && !e.reads.deferred.is_empty())
            .unwrap();

        // Evicting row 1 drops its raw read from `row_reads`.
        rows.retain_rows(|i| i == 0);
        Tracked::touch(&state.raw[1]);
        assert!(entry.reads.hold());
        assert!(row_reads.hold(), "culled row's raw Tracked read must be evicted");

        // Touching live row 0 invalidates `row_reads` while keeping the manual-version memo intact.
        Tracked::touch(&state.raw[0]);
        assert!(entry.reads.hold(), "manual-version memo must still ignore raw Tracked reads");
        assert!(!row_reads.hold(), "mounted row_reads must invalidate on raw Tracked change");

        // Nested region Selector read must still reach `entry.reads` (not stop in the raw sidecar).
        state.nested_src.set(11);
        Tracked::touch(&state.nested_src);
        assert!(!entry.reads.hold(), "nested region Selector read must invalidate enclosing memo");
    }
}

#[test]
fn region_with_plain_memo_virtual_rows_updates_on_tracked_change_and_skips_unrelated() {
    use std::borrow::Cow;
    use std::cell::Cell;
    use crate::{Cx, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, text};

    struct St {
        unrelated: Tracked<u32>,
        selected: Tracked<usize>,
        memo_builds: Rc<Cell<usize>>,
        row_builds: Rc<Cell<usize>>,
    }

    fn view(s: &St, _: &mut Cx<St>) -> El {
        col().w_full().h_full().children([
            region("hdr", || text(format!("u={}", *s.unrelated)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            region_with("pane", 1u64, || {
                let inner = memo_with_hash("surface", 1u64, || {
                    s.memo_builds.set(s.memo_builds.get() + 1);
                    col()
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col()
                                .key("rows")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_fill(crate::VirtualFill::Eager)
                                .virtual_rows(
                                    40,
                                    20.0,
                                    |_: &St, i| Cow::Owned(format!("r{i}")),
                                    |s: &St, i| {
                                        s.row_builds.set(s.row_builds.get() + 1);
                                        let mark = if *s.selected == i { "*" } else { " " };
                                        text(format!("{mark}row-{i}")).key(format!("t{i}")).h(20.0)
                                    },
                                ),
                        )
                });
                col().w_full().grow(1.0).min_h(0.0).child(inner)
            }),
        ])
    }

    let mut rt = Runtime::new(
        St {
            unrelated: Tracked::new(0),
            selected: Tracked::new(1),
            memo_builds: Rc::new(Cell::new(0)),
            row_builds: Rc::new(Cell::new(0)),
        },
        view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..20 {
        if !rt.frame(1.0 / 60.0) { break; }
    }
    let has = |rt: &Runtime<St>, want: &str| {
        rt.elements().into_iter().any(|e| !e.exiting && e.text.as_deref() == Some(want))
    };
    assert!(has(&rt, "*row-1"));

    // Warm the flattened region entry on an unrelated commit (matching `keeps_tests`).
    rt.update(|s, _| *s.unrelated += 1);
    rt.frame(1.0 / 60.0);

    rt.state.memo_builds.set(0);
    rt.state.row_builds.set(0);
    rt.update(|s, _| *s.unrelated += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.memo_builds.get(), 0);
    assert_eq!(rt.state.row_builds.get(), 0, "unrelated Tracked write must keep mounted rows");

    rt.update(|s, _| *s.selected = 3);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.memo_builds.get(), 0, "plain memo must stay cached");
    assert!(rt.state.row_builds.get() > 0, "row Tracked write must rebuild mounted rows");
    assert!(has(&rt, " row-1"));
    assert!(has(&rt, "*row-3"));
}
