use crate::{
    Color, Cx, Direction, El, ElementInfo, Env, FlexAlign, FlexDirection, FlexInfo, FlexJustify,
    FlexWrap, FrameDamage, GridTrack, Link, PresentedDamage, Runtime, TextHighlight, Transition,
    Tx, col, el, memo, row, text,
};
use crate::memo::{cached, digest, region, region_with};
use crate::runtime::types::Node;

fn by_key<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key:?} not found in {:?}", els.iter().map(|e| (&e.path, &e.key)).collect::<Vec<_>>()))
}

#[test]
fn size_budgets_preserved() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert_eq!(std::mem::size_of::<Node>(), 144);
    }
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx grew to {}", std::mem::size_of::<Tx>());
}

#[test]
fn element_info_margins_and_rtl_mirroring() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .size(200.0, 200.0)
                .child(el().key("plain").size(20.0, 20.0))
                .child(el().key("edges").size(20.0, 20.0).ml(4.0).mt(6.0).mr(8.0).mb(10.0))
                .child(el().key("axes").size(20.0, 20.0).mx(12.0).my(14.0))
                .child(
                    row()
                        .key("rtl-parent")
                        .dir(Direction::Rtl)
                        .size(100.0, 40.0)
                        .child(el().key("rtl-child").size(30.0, 20.0).ml(10.0).mr(2.0).mt(3.0).mb(5.0))
                        .child(
                            el().key("rtl-unmirrored")
                                .unmirrored()
                                .size(30.0, 20.0)
                                .ml(10.0)
                                .mr(2.0),
                        ),
                )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();

    assert_eq!(by_key(&els, "plain").margin, [0.0; 4]);
    assert_eq!(by_key(&els, "edges").margin, [4.0, 6.0, 8.0, 10.0]);
    assert_eq!(by_key(&els, "axes").margin, [12.0, 14.0, 12.0, 14.0]);

    // Flowing child inside an RTL parent mirrors horizontal margin edges to match physical layout.
    let rtl_child = by_key(&els, "rtl-child");
    assert_eq!(rtl_child.margin, [2.0, 3.0, 10.0, 5.0]);
    let rtl_parent = by_key(&els, "rtl-parent");
    assert!((rtl_child.rect[0] + rtl_child.rect[2] + rtl_child.margin[2] - (rtl_parent.rect[0] + rtl_parent.rect[2])).abs() < 0.1);

    // Unmirrored (`Pin::Physical`) child keeps its authored left/right margins unswapped.
    assert_eq!(by_key(&els, "rtl-unmirrored").margin, [10.0, 0.0, 2.0, 0.0]);
}

#[test]
fn element_info_flex_layout_grid_and_synthetics() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .key("root-col")
                .size(300.0, 200.0)
                .gaps(6.0, 14.0)
                .flex_wrap()
                .items_center()
                .justify_between()
                .child(el().key("plain"))
                .child(
                    row()
                        .key("item")
                        .gap(8.0)
                        .items_end()
                        .justify_evenly()
                        .self_start()
                        .grow(2.5)
                        .shrink_by(0.25),
                )
                .child(el().key("shrunk").shrink().self_stretch())
                .child(
                    col()
                        .key("grid")
                        .grid_columns(&[GridTrack::new(60.0, 1.0), GridTrack::new(60.0, 1.0)])
                        .child(el().key("cell").size(40.0, 20.0)),
                )
                .child(
                    memo("rich-box", 1u64, || {
                        text("hello world link")
                            .text_highlight(TextHighlight::new(0..5, Color::WHITE).key("hl"))
                            .link(Link::new(12..16, "https://example.com"))
                    }),
                )
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();

    assert_eq!(by_key(&els, "plain").layout, Some(FlexInfo::default()));
    assert_eq!(
        by_key(&els, "root-col").layout,
        Some(FlexInfo {
            direction: FlexDirection::Column,
            wrap: FlexWrap::Wrap,
            gap: [6.0, 14.0],
            align: FlexAlign::Center,
            align_self: None,
            justify: FlexJustify::SpaceBetween,
            grow: 0.0,
            shrink: 0.0,
        })
    );
    assert_eq!(
        by_key(&els, "item").layout,
        Some(FlexInfo {
            direction: FlexDirection::Row,
            wrap: FlexWrap::NoWrap,
            gap: [8.0, 8.0],
            align: FlexAlign::FlexEnd,
            align_self: Some(FlexAlign::FlexStart),
            justify: FlexJustify::SpaceEvenly,
            grow: 2.5,
            shrink: 0.25,
        })
    );
    let shrunk = by_key(&els, "shrunk").layout.unwrap();
    assert_eq!(shrunk.shrink, 1.0);
    assert_eq!(shrunk.align_self, Some(FlexAlign::Stretch));

    // Grid containers are not `Display::Flex`.
    assert_eq!(by_key(&els, "grid").layout, None);
    // Synthetic highlight and link entries report zero margin, no flex layout, and no memo.
    let hl = by_key(&els, "hl");
    assert_eq!(hl.margin, [0.0; 4]);
    assert_eq!(hl.layout, None);
    assert_eq!(hl.memo, None);
    let link = els.iter().find(|e| e.path.contains("#link-")).expect("synthetic link entry");
    assert_eq!(link.margin, [0.0; 4]);
    assert_eq!(link.layout, None);
    assert_eq!(link.memo, None);
}

#[test]
fn exiting_element_reports_zero_margin_and_no_layout_without_panicking() {
    let mut rt = Runtime::new(
        true,
        |show: &bool, _: &mut Cx<bool>| {
            let mut root = col().size(200.0, 100.0);
            if *show {
                root = root.child(
                    el().key("bye")
                        .size(40.0, 20.0)
                        .ml(12.0)
                        .fill(Color::WHITE)
                        .transition(Transition::opacity()),
                );
            }
            root
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(by_key(&rt.elements(), "bye").margin, [12.0, 0.0, 0.0, 0.0]);

    rt.update(|show, _| *show = false);
    rt.frame(1.0 / 60.0);
    let els = rt.elements();
    let bye = by_key(&els, "bye");
    assert!(bye.exiting);
    assert_eq!(bye.margin, [0.0; 4]);
    assert_eq!(bye.layout, None);
}

#[test]
fn memo_identity_nesting_versions_env_region_and_cached_omission() {
    #[derive(Clone, Copy)]
    struct State {
        outer_v: u64,
        inner_v: u64,
        region_v: u64,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 300.0)
            .child(el().key("free").size(10.0, 10.0))
            .child(cached(digest("top-cached"), || {
                col()
                    .key("cached-root")
                    .child(el().key("cached-leaf").size(10.0, 10.0))
                    .child(memo("inside-cached", 7u64, || el().child(el().key("ic-leaf"))))
            }))
            .child(memo("outer", s.outer_v, || {
                col()
                    .child(el().key("outer-leaf").size(10.0, 10.0))
                    .child(cached(digest("nested-cached"), || {
                        el().key("nc-leaf").size(10.0, 10.0)
                    }))
                    .child(memo("inner", s.inner_v, || {
                        col().child(el().key("inner-leaf").size(10.0, 10.0))
                    }))
            }))
            .child(region("reg", || col().child(el().key("reg-leaf").size(10.0, 10.0))))
            .child(region_with("regw", s.region_v, || col().child(el().key("regw-leaf"))))
            .child(
                col()
                    .size(200.0, 60.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(
                        memo("vlist", 1u64, || {
                            col().growth(crate::GrowthSpec::default()).virtual_rows(
                                2,
                                20.0,
                                |_: &State, i| format!("row-{i}").into(),
                                |_: &State, i| el().key(format!("row-{i}")).h(20.0),
                            )
                        })
                        .py(4.0),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State { outer_v: 1, inner_v: 10, region_v: 100 },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();

    assert_eq!(by_key(&els, "free").memo, None);
    // Internal `cached()` is omitted; a memo nested inside `cached()` strips the `\0` segment.
    assert_eq!(by_key(&els, "cached-root").memo, None);
    assert_eq!(by_key(&els, "cached-leaf").memo, None);
    let ic = by_key(&els, "ic-leaf").memo.clone().expect("memo inside cached");
    assert_eq!(ic.0, "inside-cached");
    assert!(!ic.0.contains('\0'));

    let outer_m = by_key(&els, "outer").memo.clone().expect("outer memo");
    assert_eq!(outer_m.0, "outer");
    assert_eq!(by_key(&els, "outer-leaf").memo.as_ref(), Some(&outer_m));
    // Nested internal `cached()` inside `outer` inherits `outer`'s public identity.
    assert_eq!(by_key(&els, "nc-leaf").memo.as_ref(), Some(&outer_m));

    let inner_m = by_key(&els, "inner").memo.clone().expect("inner memo");
    assert_eq!(inner_m.0, "outer/inner");
    assert_eq!(by_key(&els, "inner-leaf").memo.as_ref(), Some(&inner_m));

    let reg_m = by_key(&els, "reg-leaf").memo.clone().expect("region memo");
    assert_eq!(reg_m.0, "reg");
    let regw_m1 = by_key(&els, "regw-leaf").memo.clone().expect("region_with memo");
    assert_eq!(regw_m1.0, "regw");

    // Expanded memo with caller modifier (`.py(4.0)`) preserves its identity onto mounted rows.
    let vlist_m = by_key(&els, "vlist").memo.clone().expect("expanded virtual memo");
    assert_eq!(vlist_m.0, "vlist");
    assert_eq!(by_key(&els, "row-0").memo.as_ref(), Some(&vlist_m));

    // Reused commit preserves identical memo identity and version hash.
    rt.update(|s, _| s.region_v = 101);
    rt.frame(0.0);
    let els2 = rt.elements();
    assert_eq!(by_key(&els2, "outer-leaf").memo.as_ref(), Some(&outer_m));
    assert_eq!(by_key(&els2, "inner-leaf").memo.as_ref(), Some(&inner_m));
    let regw_m2 = by_key(&els2, "regw-leaf").memo.clone().unwrap();
    assert_eq!(regw_m2.0, "regw");
    assert_ne!(regw_m2.1, regw_m1.1);

    // Bumping outer version updates outer hash while inner hash stays when inner_v is unchanged.
    rt.update(|s, _| s.outer_v = 2);
    rt.frame(0.0);
    let els3 = rt.elements();
    let outer_m3 = by_key(&els3, "outer").memo.clone().unwrap();
    assert_ne!(outer_m3.1, outer_m.1);
    assert_eq!(by_key(&els3, "inner").memo.as_ref(), Some(&inner_m));

    // Flipping system dark mode changes env-mixed version hashes.
    rt.set_system_dark(false);
    rt.frame(0.0);
    let els4 = rt.elements();
    assert_ne!(by_key(&els4, "outer").memo.as_ref().unwrap().1, outer_m3.1);
    assert_ne!(by_key(&els4, "inner").memo.as_ref().unwrap().1, inner_m.1);
}

#[test]
fn frame_damage_tracks_rebuilt_repainted_and_relayout() {
    struct State {
        tick: u64,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(200.0, 200.0)
            .child(memo("stable", 1u64, || {
                col().child(el().key("stable-child").size(40.0, 20.0).fill(Color::WHITE))
            }))
            .child(el().key("unchanged-plain").size(40.0, 20.0).fill(Color::WHITE))
            .child(memo("dynamic", s.tick, || {
                col().child(text(format!("tick {}", s.tick)).key("dyn-text"))
            }))
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    // Before the first commit, commit is 0 and all lists are empty.
    let initial = rt.frame_damage();
    assert_eq!(initial, FrameDamage::default());

    // First commit rebuilds and repaints every element.
    rt.frame(0.0);
    let d1 = rt.frame_damage();
    assert_eq!(d1.commit, 1);
    assert!(d1.presented.is_none());
    assert!(d1.rebuilt.iter().any(|p| p.ends_with("stable-child")));
    assert!(d1.rebuilt.iter().any(|p| p.ends_with("unchanged-plain")));
    assert!(d1.rebuilt.iter().any(|p| p.ends_with("dyn-text")));
    assert_eq!(d1.rebuilt, d1.repainted);

    // Second commit changes only `dynamic`:
    // - `stable` is memo-reused (neither rebuilt nor repainted)
    // - `unchanged-plain` is flattened (rebuilt) but keeps its epoch (not repainted)
    // - `dyn-text` is both rebuilt and repainted
    rt.update(|s, _| s.tick = 1);
    rt.frame(0.0);
    let d2 = rt.frame_damage();
    assert_eq!(d2.commit, 2);
    assert!(!d2.rebuilt.iter().any(|p| p.ends_with("stable")));
    assert!(!d2.rebuilt.iter().any(|p| p.ends_with("stable-child")));
    assert!(d2.rebuilt.iter().any(|p| p.ends_with("unchanged-plain")));
    assert!(!d2.repainted.iter().any(|p| p.ends_with("unchanged-plain")));
    assert!(d2.rebuilt.iter().any(|p| p.ends_with("dyn-text")));
    assert!(d2.repainted.iter().any(|p| p.ends_with("dyn-text")));

    // Relayout-only commit (viewport resize without state change) rebuilds nothing.
    rt.set_viewport((260.0, 200.0), 1.0);
    rt.frame(0.0);
    let d3 = rt.frame_damage();
    assert_eq!(d3.commit, 3);
    assert!(d3.rebuilt.is_empty(), "expected no rebuilt nodes on relayout, got {:?}", d3.rebuilt);
    assert!(d3.repainted.is_empty(), "expected no repainted nodes on relayout, got {:?}", d3.repainted);
}

#[test]
fn presented_damage_scaling_and_tx_readers() {
    #[derive(Default)]
    struct State {
        typed_damage: Option<FrameDamage>,
        erased_commit: u64,
        read_margin: [f32; 4],
        read_flex_dir: Option<FlexDirection>,
        read_memo_id: Option<String>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 100.0).child(
            memo("btn-memo", 42u64, || {
                col()
                    .size(100.0, 40.0)
                    .ml(5.0)
                    .mt(7.0)
                    .on_press(|_: &mut State, tx: &mut Tx| {
                        tx.read_frame_damage(|s: &mut State, dmg, _| {
                            s.typed_damage = Some(dmg.clone());
                        });
                        tx.read_frame_damage_erased(|st, dmg, _| {
                            if let Some(s) = st.cast::<State>() {
                                s.erased_commit = dmg.commit;
                            }
                        });
                        tx.read_elements(|s: &mut State, els, _| {
                            if let Some(e) = els.iter().find(|e| e.key.as_deref() == Some("btn-memo")) {
                                s.read_margin = e.margin;
                                s.read_flex_dir = e.layout.map(|l| l.direction);
                                s.read_memo_id = e.memo.as_ref().map(|m| m.0.clone());
                            }
                        });
                    })
            }),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Physical i32 bounds scaled by 2.0x to logical window points; empty/inverted rects dropped.
    rt.core_mut().record_presented_damage_i32(&[[20, 40, 120, 90], [10, 10, 10, 20], [50, 50, 40, 60]]);
    assert_eq!(
        rt.frame_damage().presented,
        Some(PresentedDamage::Rects(vec![[10.0, 20.0, 50.0, 25.0]]))
    );

    // Trigger deferred `Tx::read_frame_damage`, `read_frame_damage_erased`, and `read_elements`.
    let (x, y) = rt.find("btn-memo").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);

    let captured = rt.state.typed_damage.as_ref().expect("tx.read_frame_damage ran");
    assert_eq!(captured.commit, 1);
    assert_eq!(rt.state.erased_commit, 1);
    assert_eq!(captured.presented, Some(PresentedDamage::Rects(vec![[10.0, 20.0, 50.0, 25.0]])));
    assert_eq!(rt.state.read_margin, [5.0, 7.0, 0.0, 0.0]);
    assert_eq!(rt.state.read_flex_dir, Some(FlexDirection::Column));
    assert_eq!(rt.state.read_memo_id.as_deref(), Some("btn-memo"));

    // Transitions between Whole, CPU u32 bounds, and empty partial frames.
    rt.core_mut().record_gpu_present_damage(None, Some("first"));
    assert_eq!(rt.frame_damage().presented, Some(PresentedDamage::Whole("first")));

    rt.core_mut().record_presented_damage_u32(&[[0, 0, 64, 32], [128, 128, 128, 160]]);
    assert_eq!(
        rt.frame_damage().presented,
        Some(PresentedDamage::Rects(vec![[0.0, 0.0, 32.0, 16.0]]))
    );

    rt.core_mut().record_presented_damage_u32(&[]);
    assert_eq!(rt.frame_damage().presented, Some(PresentedDamage::Rects(Vec::new())));

    rt.core_mut().record_gpu_present_damage(None, None);
    assert_eq!(rt.frame_damage().presented, Some(PresentedDamage::Whole("whole")));
}
