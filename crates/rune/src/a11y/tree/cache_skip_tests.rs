//! Deterministic unit tests for commit-frame accessibility optimizations (Part of #6839):
//! - Part A: O(unmounted) direct top-level and owned sub-node pruning (`TextRun`, 2-level
//!   `Heading` `block_id -> line_id`, `link_id`, `icon_id`, and 2-level `long_field`
//!   `lines_box_id -> drawn_line_id`) beside a 200-paragraph preview, keeping `kept_boxes` intact.
//! - Part B.1: Top-down `step1_flags` `can_focus` / `role_without_text_s1` and `scroll::enter_with_exiting`
//!   parity across deeply nested `disabled`, `aria_disabled`, `inert`, `opacity(0.0)`, `web_focus`,
//!   and exiting transitions.
//! - Part B.2: Clean `memo` / `RetainedRegion` subtree skipping, `by_id`-free matching across
//!   side-panel toggles (`geom_hashed <= 35`, `by_id.capacity() == 0`), multi-commit + `prune_exited`
//!   span composition, and negative flex-resize invalidation (`1200 -> 600` width).

#[allow(unused_imports)]
use crate::a11y::a11y_ext::*;
use super::*;
use crate::a11y::node;
use crate::{Color, Icon, InlineIcon, RetainedRegion, RichStyle, TextStyle};

const INLINE_GLOBE: Icon = Icon {
    name: "globe",
    view: 16.0,
    body: "",
};

#[test]
fn part_a_direct_unmount_prunes_all_sub_node_kinds_and_keeps_kept_boxes() {
    struct S {
        show_panel: bool,
        rich_edit: TextEdit,
        panel_long: TextEdit,
        kept_long: TextEdit,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let body = TextStyle::new(14.0, 400.0);
        let preview = memo("preview-200", 1u64, || {
            let mut c = col()
                .key("preview-200")
                .role("region")
                .label("Document preview")
                .size(500.0, 3600.0);
            for i in 0..200 {
                c = c.child(
                    text(format!("Paragraph {i}: unchanged markdown preview line"))
                        .key(format!("para-{i}"))
                        .size(480.0, 16.0),
                );
            }
            c
        });

        let mut root = col().key("root").size(900.0, 800.0);
        if s.show_panel {
            let panel = col()
                .key("panel")
                .role("region")
                .label("Inspector panel")
                .size(340.0, 420.0)
                .child(
                    text("Plain selectable panel row")
                        .key("panel-plain")
                        .selectable(true)
                        .size(300.0, 20.0),
                )
                .child(
                    text_input(&s.rich_edit, body)
                        .key("panel-heading")
                        .label("Rich Heading")
                        .size(300.0, 90.0)
                        .color(Color::WHITE)
                        .rich_style(RichStyle::default())
                        .on_edit(|s: &mut S| &mut s.rich_edit),
                )
                .child(
                    text("Read docs here")
                        .key("panel-link")
                        .link(Link::new(5..9, "docs"))
                        .size(300.0, 20.0),
                )
                .child(
                    text("Status ok")
                        .key("panel-icon")
                        .font(body)
                        .inline_icon(0, InlineIcon::glyph(&INLINE_GLOBE).label("Online"))
                        .size(300.0, 20.0),
                )
                .child(
                    text_input(&s.panel_long, body)
                        .key("panel-long")
                        .label("Panel Long Field")
                        .size(300.0, 100.0)
                        .on_edit(|s: &mut S| &mut s.panel_long),
                );
            root = root.child(panel);
        }

        root.child(
            text_input(&s.kept_long, body)
                .key("kept-long")
                .label("Kept Long Field")
                .size(300.0, 100.0)
                .on_edit(|s: &mut S| &mut s.kept_long),
        )
        .child(preview)
    }

    let big_panel = "panel long line for direct pruning\n".repeat(2500);
    let big_kept = "kept long line staying mounted\n".repeat(2500);
    let mut rt = Runtime::new(
        S {
            show_panel: true,
            rich_edit: TextEdit::from_html("<h1>Panel Heading</h1><p>Body text</p>"),
            panel_long: TextEdit::new(big_panel),
            kept_long: TextEdit::new(big_kept),
        },
        view,
        (900.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Confirm all 5 panel sub-node kinds and the kept long_field lines_box exist in `tree.shared`.
    let has_sub_nodes = |shared: &rune_a11y::A11yTree, id: rune_a11y::NodeId| {
        shared.entry(id).is_some_and(|e| {
            e.node
                .children()
                .iter()
                .any(|&c| super::super::split_id(c).1 != 0)
        })
    };
    let (panel_ids, kept_lbox_id) = {
        let view = rt.core().semantic_view();
        let tree = view.a11y().expect("active tree");
        let shared = tree.shared.read();
        let find_nid = |k: &str| {
            view.iter_slot_nodes()
                .find_map(|(_, n)| (n.key.as_deref() == Some(k)).then_some(n.id))
                .unwrap_or_else(|| panic!("missing node {k}"))
        };
        let plain_nid = find_nid("panel-plain");
        let heading_nid = find_nid("panel-heading");
        let link_nid = find_nid("panel-link");
        let icon_nid = find_nid("panel-icon");
        let panel_long_nid = find_nid("panel-long");
        let kept_long_nid = find_nid("kept-long");

        let plain_el = super::super::element_id(plain_nid);
        let heading_el = super::super::element_id(heading_nid);
        let panel_lbox = super::super::lines_box_id(panel_long_nid);
        let kept_lbox = super::super::lines_box_id(kept_long_nid);

        assert!(has_sub_nodes(&shared, plain_el), "plain selectable row owns TextRun");
        assert!(has_sub_nodes(&shared, heading_el), "rich heading owns block_id -> line_id");
        assert!(
            shared.contains_node(super::super::block_id(heading_nid, 0)),
            "expected block_id(0) for rich heading"
        );
        assert!(
            shared.contains_node(super::super::link_id(link_nid, 0)),
            "expected link_id(0)"
        );
        assert!(
            shared.contains_node(super::super::icon_id(icon_nid, 0)),
            "expected icon_id(0)"
        );
        assert!(
            shared.contains_node(panel_lbox) && has_sub_nodes(&shared, panel_lbox),
            "expected panel lines_box_id -> drawn_line_id"
        );
        assert!(
            shared.contains_node(kept_lbox) && has_sub_nodes(&shared, kept_lbox),
            "expected kept lines_box_id -> drawn_line_id"
        );
        (
            vec![
                plain_el,
                heading_el,
                super::super::block_id(heading_nid, 0),
                super::super::link_id(link_nid, 0),
                super::super::icon_id(icon_nid, 0),
                panel_lbox,
            ],
            kept_lbox,
        )
    };

    // Unmount panel beside the 200-paragraph preview and kept long_field: direct pruning removes
    // every top-level panel slot and all 1- and 2-level owned sub-nodes while preserving kept_boxes.
    rt.update(|s, tx| {
        s.show_panel = false;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "unmount rich panel");
    {
        let view = rt.core().semantic_view();
        let tree = view.a11y().expect("active tree");
        let shared = tree.shared.read();
        for id in &panel_ids {
            assert!(
                !shared.contains_node(*id),
                "unmounted panel node/sub-node {id:?} leaked in tree.shared"
            );
        }
        assert!(
            shared.contains_node(kept_lbox_id) && has_sub_nodes(&shared, kept_lbox_id),
            "kept_long lines_box_id and drawn lines must stay intact after sibling unmount"
        );
    }

    // Re-mount and unmount again to verify idempotent direct removal.
    rt.update(|s, tx| {
        s.show_panel = true;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "remount rich panel");

    rt.update(|s, tx| {
        s.show_panel = false;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "second unmount rich panel");
}

#[test]
fn part_b1_step1_flags_can_focus_and_scroll_enter_parity() {
    struct S {
        disabled: bool,
        aria_disabled: bool,
        inert: bool,
        opacity: f32,
        web_focus: bool,
        show_exiting: bool,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if s.web_focus {
            cx.web_focus();
        }
        let mut lvl1 = col()
            .key("lvl1")
            .size(360.0, 260.0)
            .on_a11y_action(|_: &mut S, _, _, _| true);
        if s.disabled {
            lvl1 = lvl1.disabled(true);
        }
        let mut lvl2 = col().key("lvl2").size(340.0, 220.0);
        if s.aria_disabled {
            lvl2 = lvl2.aria_disabled(true);
        }
        let mut lvl3 = col().key("lvl3").size(320.0, 180.0);
        if s.inert {
            lvl3 = lvl3.inert();
        }
        let lvl4 = col().key("lvl4").size(300.0, 140.0).opacity(s.opacity);
        let mut lvl5 = col().key("lvl5").size(280.0, 100.0);
        if s.show_exiting {
            lvl5 = lvl5.child(
                col()
                    .key("exit-branch")
                    .transition(Transition::opacity())
                    .size(260.0, 80.0)
                    .child(
                        col()
                            .key("deep-focus-target")
                            .focusable(true)
                            .size(180.0, 32.0)
                            .child(text("Deep Target").size(160.0, 18.0)),
                    )
                    .child(
                        row()
                            .key("deep-press-btn")
                            .role("button")
                            .on_press(|_: &mut S| {})
                            .size(120.0, 24.0)
                            .child(text("Press").size(80.0, 16.0)),
                    ),
            );
        }
        // Also keep a non-exiting sibling deep target to test ancestor flags independent of exits.
        lvl5 = lvl5.child(
            col()
                .key("stay-focus-target")
                .focusable(true)
                .size(180.0, 32.0)
                .child(text("Stay Target").size(160.0, 18.0)),
        );
        col()
            .key("root")
            .size(400.0, 300.0)
            .child(lvl1.child(lvl2.child(lvl3.child(lvl4.child(lvl5)))))
    }

    let mut rt = Runtime::new(
        S {
            disabled: false,
            aria_disabled: false,
            inert: false,
            opacity: 1.0,
            web_focus: false,
            show_exiting: true,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    let assert_s1_parity = |rt: &Runtime<S>, label: &str| {
        let view = rt.core().semantic_view();
        let has_exiting = view.has_exiting();
        let cap = view.slot_cap();
        let mut anc_disabled = vec![false; cap];
        let mut anc_invisible = vec![false; cap];
        let mut anc_exiting = vec![false; cap];
        for (i, n) in view.walk_nodes() {
            let p = n.parent();
            let a_dis = p.is_some_and(|p| anc_disabled[p]);
            let a_inv = p.is_some_and(|p| anc_invisible[p]);
            let a_ext = p.is_some_and(|p| anc_exiting[p]);
            let is_ex = has_exiting && view.is_exiting(n.id);
            let can_focus_s1 = !a_dis
                && !a_inv
                && !a_ext
                && !is_ex
                && !n.inert()
                && n.vis.opacity > 0.0
                && rt.geom().w(n) > 0.0
                && rt.geom().h(n) > 0.0
                && view.allowed(i)
                && view.locally_focusable(n);
            assert_eq!(
                can_focus_s1,
                view.can_focus(i),
                "{label}: top-down can_focus diverged at node {i} ({:?})",
                n.key
            );
            assert_eq!(
                node::role_without_text_s1(view, i, can_focus_s1),
                node::role_without_text(view, i),
                "{label}: role_without_text_s1 diverged at node {i} ({:?})",
                n.key
            );
            anc_disabled[i] = a_dis || n.focus.disabled;
            anc_invisible[i] = a_inv || n.inert() || !matches!(n.vis.opacity.partial_cmp(&0.0), Some(std::cmp::Ordering::Greater));
            anc_exiting[i] = a_ext || is_ex;
        }
    };

    assert_s1_parity(&rt, "initial");

    let steps: Vec<(&str, Box<dyn FnOnce(&mut S)>)> = vec![
        ("disabled on", Box::new(|s| s.disabled = true)),
        ("disabled off + aria_disabled on", Box::new(|s| { s.disabled = false; s.aria_disabled = true; })),
        ("aria_disabled off + inert on", Box::new(|s| { s.aria_disabled = false; s.inert = true; })),
        ("inert off + opacity 0.0", Box::new(|s| { s.inert = false; s.opacity = 0.0; })),
        ("opacity 1.0 + web_focus on", Box::new(|s| { s.opacity = 1.0; s.web_focus = true; })),
        ("start exiting branch", Box::new(|s| s.show_exiting = false)),
        ("web_focus off", Box::new(|s| s.web_focus = false)),
    ];

    for (label, mutate) in steps {
        rt.update(|s, _| mutate(s));
        let _ = step_and_assert(&mut rt, &mut link, &mut mirror, label);
        assert_s1_parity(&rt, label);
    }
}

#[test]
fn part_b2_side_panel_toggle_skips_memo_and_retained_region_and_invalidates_on_resize() {
    struct S {
        show_panel: bool,
        show_toast: bool,
        badge: u32,
        header: RetainedRegion,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let header = s
            .header
            .view("hdr", |s: &S, _| {
                row()
                    .key("hdr-body")
                    .w_full()
                    .h_full()
                    .child(
                        text(format!("Badge {}", s.badge))
                            .key("hdr-badge")
                            .size(120.0, 20.0),
                    )
            })
            .size(940.0, 32.0);

        let preview = memo("md-preview", 1u64, || {
            let mut c = col()
                .key("md-preview")
                .role("region")
                .label("Markdown preview")
                .size(700.0, 2400.0);
            for i in 0..120 {
                c = c.child(
                    text(format!("Preview paragraph {i}: body copy for memo skip test"))
                        .key(format!("md-p-{i}"))
                        .size(680.0, 18.0),
                );
            }
            c
        });

        let mut body_row = row().key("body-row").size(940.0, 2400.0);
        if s.show_panel {
            let mut panel = col()
                .key("side-panel")
                .role("navigation")
                .label("Sidebar")
                .size(240.0, 400.0);
            for i in 0..6 {
                panel = panel.child(
                    row()
                        .key(format!("nav-{i}"))
                        .role("button")
                        .label(format!("Item {i}"))
                        .focusable(true)
                        .size(200.0, 24.0),
                );
            }
            body_row = body_row.child(panel);
        }
        body_row = body_row.child(preview);

        let mut root = col()
            .key("root")
            .size(1000.0, 2500.0)
            .child(header)
            .child(body_row);
        if s.show_toast {
            root = root.child(
                text("Toast exiting")
                    .key("toast")
                    .transition(Transition::opacity())
                    .size(180.0, 24.0),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            show_panel: false,
            show_toast: false,
            badge: 0,
            header: RetainedRegion::new(),
        },
        view,
        (1000.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // 1. Toggle side panel ON next to 120-paragraph `memo("md-preview")`: skips all 120 paragraphs
    //    without building `cache.by_id`.
    rt.update(|s, tx| {
        s.show_panel = true;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "side panel ON");
    let stats_on = rt.core().a11y_last_walk_stats();
    assert!(
        stats_on.geom_hashed <= 35,
        "side panel ON must skip 120-paragraph memo interior: {stats_on:?}"
    );
    assert_eq!(
        super::super::cache_by_id_capacity(rt.core().semantic_view()),
        0,
        "side panel ON must not materialize WalkCache::by_id"
    );

    // 2. Toggle side panel OFF: still skips all 120 paragraphs with `by_id.capacity() == 0`.
    rt.update(|s, tx| {
        s.show_panel = false;
        tx.instant();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "side panel OFF");
    let stats_off = rt.core().a11y_last_walk_stats();
    assert!(
        stats_off.geom_hashed <= 35,
        "side panel OFF must skip 120-paragraph memo interior: {stats_off:?}"
    );
    assert_eq!(
        super::super::cache_by_id_capacity(rt.core().semantic_view()),
        0,
        "side panel OFF must not materialize WalkCache::by_id"
    );

    // 3. RetainedRegion splice alongside the 120-paragraph memo skips the preview interior too.
    rt.update_retained(|s, tx| {
        s.badge += 1;
        tx.instant();
        s.header.invalidate();
    });
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "RetainedRegion splice");
    let stats_ret = rt.core().a11y_last_walk_stats();
    assert!(
        stats_ret.geom_hashed <= 35,
        "RetainedRegion splice must skip 120-paragraph memo interior: {stats_ret:?}"
    );
    assert_eq!(
        super::super::cache_by_id_capacity(rt.core().semantic_view()),
        0,
        "RetainedRegion splice must not materialize WalkCache::by_id"
    );

    // 4. Multi-commit + `prune_exited` span composition before the next a11y walk:
    //    Commit 1 mounts toast, Commit 2 unmounts toast into exiting tail, frames prune it out,
    //    then one a11y walk still reuses the composed span across all 3 nodes_gen steps.
    rt.update(|s, _| s.show_toast = true);
    rt.frame(0.0);
    rt.update(|s, _| {
        s.show_toast = false;
        s.show_panel = true;
    });
    rt.frame(0.0);
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
        let sv = rt.core().semantic_view();
        if sv.present_count() == sv.live_len() && !sv.has_exiting() {
            break;
        }
    }
    let sv = rt.core().semantic_view();
    assert_eq!(
        sv.present_count(),
        sv.live_len(),
        "exiting toast should have been compacted by prune_exited"
    );
    let _ = step_and_assert(
        &mut rt,
        &mut link,
        &mut mirror,
        "multi-commit + prune_exited composed span",
    );
    let stats_comp = rt.core().a11y_last_walk_stats();
    assert!(
        stats_comp.geom_hashed <= 35,
        "multi-commit + prune_exited must preserve composed A11yDeltaTracker skip: {stats_comp:?}"
    );
}

#[test]
fn part_b2_flex_resize_invalidates_box_clean_and_rehashes_memo_paragraphs() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let preview = memo("flex-preview", 1u64, || {
            let mut c = col()
                .key("flex-preview")
                .role("region")
                .label("Flex preview")
                .w_full();
            for i in 0..60 {
                c = c.child(
                    text(format!("Flexible paragraph {i} that resizes with the window width"))
                        .key(format!("fp-{i}"))
                        .w_full()
                        .h(20.0),
                );
            }
            c
        });
        col().key("root").w_full().h_full().child(preview)
    }

    let mut rt = Runtime::new((), view, (1200.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    // Resize 1200 -> 600: Taffy rewrites every full-width paragraph box, invalidating `box_clean`.
    rt.set_viewport((600.0, 800.0), 1.0);
    let _ = step_and_assert(&mut rt, &mut link, &mut mirror, "flex resize 1200 -> 600");
    let stats = rt.core().a11y_last_walk_stats();
    assert!(
        stats.geom_hashed >= 60,
        "flex resize 1200 -> 600 must invalidate box_clean and re-hash all 60 paragraphs: {stats:?}"
    );
}

#[test]
fn transform_container_roles_establish_local_frames_and_skip_descendants_across_translation() {
    struct S {
        lead_w: f32,
    }

    const ROLES: &[(&str, &str)] = &[
        ("tablist", "tab"),
        ("menu", "menuitem"),
        ("menubar", "menuitem"),
        ("radiogroup", "radio"),
        ("table", "row"),
        ("grid", "row"),
        ("treegrid", "row"),
    ];

    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Leave the wrapper unkeyed so it does not emit a `Role::Group` transform frame that
        // absorbs `tablist`'s `(20, 0)` origin into `(0, 0)` (where identity is omitted) and
        // swallows the subsequent +80 pt translation on behalf of the 7 tested roles.
        let mut containers = col().size(500.0, 500.0);
        for &(container_role, child_role) in ROLES {
            let mut c = col()
                .key(format!("c-{container_role}"))
                .role(container_role)
                .label(container_role)
                .size(400.0, 60.0);
            for i in 0..8 {
                c = c.child(
                    el().key(format!("{container_role}-item-{i}"))
                        .role(child_role)
                        .label(format!("{container_role} {i}"))
                        .size(120.0, 16.0),
                );
            }
            containers = containers.child(c);
        }
        row()
            .key("root")
            .size(900.0, 600.0)
            .child(el().key("lead").size(s.lead_w, 600.0))
            .child(containers)
    }

    let mut rt = Runtime::new(S { lead_w: 20.0 }, view, (900.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut mirror) = activate_mirror(&mut rt);

    for &(container_role, _) in ROLES {
        let key = format!("c-{container_role}");
        let (_, node) = mirror.by_key(&key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(
            node.transform().is_some(),
            "role {container_role} must establish a local AccessKit transform frame"
        );
    }

    // Translate all 7 containers rigidly by +80pt: their 56 children must keep local bounds and skip.
    rt.update(|s, tx| {
        tx.instant();
        s.lead_w = 100.0;
    });
    let update = step_and_assert(&mut rt, &mut link, &mut mirror, "rigid translate container roles");
    for &(container_role, _) in ROLES {
        for i in 0..8 {
            let item_key = format!("{container_role}-item-{i}");
            let (id, _) = mirror.by_key(&item_key).unwrap();
            assert!(
                !update.nodes.iter().any(|(nid, _)| *nid == id),
                "descendant {item_key} must stay local and not re-emit on rigid {container_role} translation"
            );
        }
    }
}

#[test]
fn mid_motion_suppresses_bounds_only_churn_and_flushes_settled_bounds_on_rest() {
    use std::time::Duration;

    use crate::Spring;
    use crate::a11y::throttle::State as ThrottleState;

    struct S {
        sidebar_w: f32,
        clicks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Leave layout wrappers unkeyed so they do not emit `Role::Group` transform frames that
        // keep `btn-*` bounds at a fixed local `(0, y)` instead of shifting with `sidebar`.
        let mut items = col().size(400.0, 400.0);
        for i in 0..24 {
            items = items.child(
                el().key(format!("btn-{i}"))
                    .role("button")
                    .label(format!("Item {i}"))
                    .size(160.0, 16.0),
            );
        }
        row()
            .key("root")
            .size(800.0, 500.0)
            .child(el().key("sidebar").size(s.sidebar_w, 500.0))
            .child(
                col()
                    .size(500.0, 500.0)
                    .child(
                        el().key("action")
                            .role("button")
                            .label(format!("Clicks {}", s.clicks))
                            .size(120.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut S| s.clicks += 1),
                    )
                    .child(items),
            )
    }

    let mut rt = Runtime::new(S { sidebar_w: 80.0, clicks: 0 }, view, (800.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = ThrottleState::default();
    let mut mirror = TreeMirror::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Window");
    let init = link.update_paced(rt.core_mut(), &mut throttle, t0).expect("initial tree");
    mirror.apply(init);
    mirror.assert_matches_full(&rt, "initial activation");
    let initial_x0 = mirror.by_key("btn-0").unwrap().1.bounds().unwrap().x0;

    // Kick off a spring layout animation (non_streaming_motion_active() == true) and trigger an
    // urgent CommitWhy::INPUT label update mid-flight on the paced desktop path.
    rt.update(|s, tx| {
        s.sidebar_w = 240.0;
        tx.motion(Spring::new(0.35, 0.0));
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_non_streaming_motion_active());

    let (ax, ay) = rt.find("action").expect("action center");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(rt.core().a11y_non_streaming_motion_active());

    let t_urg = t0 + Duration::from_millis(50);
    let mid = link
        .update_paced(rt.core_mut(), &mut throttle, t_urg)
        .expect("urgent label change emits mid-motion");
    let action_id = mirror.by_key("action").unwrap().0;
    assert!(
        mid.nodes.iter().any(|(id, n)| *id == action_id && n.label() == Some("Clicks 1")),
        "semantic label change must flush immediately mid-motion"
    );
    let btn0_id = mirror.by_key("btn-0").unwrap().0;
    assert!(
        !mid.nodes.iter().any(|(id, _)| *id == btn0_id),
        "bounds-only sibling btn-0 must be suppressed mid-motion: emitted {} nodes",
        mid.nodes.len()
    );
    mirror.apply(mid);
    assert_eq!(
        mirror.by_key("btn-0").unwrap().1.bounds().unwrap().x0,
        initial_x0,
        "suppressed sibling keeps prior bounds mid-motion"
    );

    // Once the spring settles, the next paced update flushes all final settled bounds with full
    // parity well before `MOTION_MAX_DEFER`.
    for _ in 0..180 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.core().a11y_non_streaming_motion_active());
    let settled = link
        .update_paced(rt.core_mut(), &mut throttle, t_urg + crate::a11y::throttle::GEOMETRY_SETTLE_DEBOUNCE)
        .expect("post-motion settle flush");
    mirror.apply(settled.clone());
    mirror.assert_matches_full(&rt, "post-motion settle flush");
    assert!(
        settled.nodes.iter().any(|(id, _)| *id == btn0_id),
        "settle flush must emit final bounds for previously suppressed btn-0"
    );
    let final_x0 = mirror.by_key("btn-0").unwrap().1.bounds().unwrap().x0;
    assert!(
        (final_x0 - (initial_x0 + 160.0)).abs() < 0.5,
        "settled btn-0 bounds should reflect full +160pt shift: initial={initial_x0}, final={final_x0}"
    );
}

#[test]
fn deadline_flush_emits_updated_bounds_during_perpetual_motion() {
    use std::time::Duration;

    use crate::Spring;
    use crate::a11y::throttle::{MOTION_MAX_DEFER, State as ThrottleState};

    struct S {
        sidebar_w: f32,
        clicks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        row()
            .key("root")
            .size(800.0, 200.0)
            .child(el().key("sidebar").size(s.sidebar_w, 200.0))
            .child(
                // Leave the wrapper unkeyed so it does not emit a `Role::Group` transform frame
                // that keeps `moved-btn` at a fixed local `x = 0` instead of shifting with `sidebar`.
                col()
                    .size(500.0, 200.0)
                    .child(
                        el().key("action")
                            .role("button")
                            .label(format!("Clicks {}", s.clicks))
                            .size(120.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut S| s.clicks += 1),
                    )
                    .child(
                        el().key("moved-btn")
                            .role("button")
                            .label("Moved")
                            .size(160.0, 24.0),
                    ),
            )
    }

    let mut rt = Runtime::new(S { sidebar_w: 80.0, clicks: 0 }, view, (800.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    let mut throttle = ThrottleState::default();
    let mut mirror = TreeMirror::default();
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Deadline");
    let init = link.update_paced(rt.core_mut(), &mut throttle, t0).expect("initial tree");
    mirror.apply(init);
    let (action_id, _) = mirror.by_key("action").expect("action");
    let (moved_id, moved_init) = mirror.by_key("moved-btn").expect("moved-btn");
    let x0_init = moved_init.bounds().expect("initial bounds").x0;

    // Start a layout spring and fire a genuine CommitWhy::INPUT click mid-motion so the paced
    // urgent update flushes the clicked label while suppressing the bounds-only sibling.
    rt.update(|s, tx| {
        s.sidebar_w = 240.0;
        tx.motion(Spring::new(0.45, 0.0));
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let (ax, ay) = rt.find("action").expect("action center");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(rt.core().a11y_non_streaming_motion_active());

    let t_urg = t0 + Duration::from_millis(50);
    let mid = link.update_paced(rt.core_mut(), &mut throttle, t_urg).expect("urgent mid-motion sync");
    assert!(
        mid.nodes.iter().any(|(id, n)| *id == action_id && n.label() == Some("Clicks 1")),
        "urgent CommitWhy::INPUT label edit must flush immediately mid-motion"
    );
    assert!(
        !mid.nodes.iter().any(|(id, _)| *id == moved_id),
        "urgent mid-motion sync must suppress bounds-only sibling"
    );
    mirror.apply(mid);
    assert_eq!(mirror.by_key("moved-btn").unwrap().1.bounds().unwrap().x0, x0_init);

    // Advance while motion stays perpetually active until the 1,000 ms safety deadline expires.
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_non_streaming_motion_active());
    let t_cap = t_urg + MOTION_MAX_DEFER;
    let deadline_upd = link
        .update_paced(rt.core_mut(), &mut throttle, t_cap)
        .expect("1000 ms safety deadline must force a bounds flush during active motion");
    assert!(
        deadline_upd.nodes.iter().any(|(id, _)| *id == moved_id),
        "deadline flush must emit updated bounds for moved-btn even while motion stays active"
    );
    mirror.apply(deadline_upd);
    let x0_after = mirror.by_key("moved-btn").unwrap().1.bounds().unwrap().x0;
    assert!(
        x0_after > x0_init + 1.0,
        "deadline flush must advance moved-btn bounds: init={x0_init}, after={x0_after}"
    );
}

#[test]
fn repeated_urgent_updates_do_not_starve_motion_deadline_bounds_flush() {
    use std::cell::Cell;
    use std::time::Duration;

    use crate::Spring;
    use crate::a11y::throttle::{MOTION_MAX_DEFER, State as ThrottleState};

    struct S { sidebar_w: f32, clicks: usize }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        row().key("root").size(800.0, 200.0)
            .child(el().key("sidebar").size(s.sidebar_w, 200.0))
            .child(
                col().size(500.0, 200.0)
                    .child(
                        el().key("action").role("button")
                            .label(format!("Clicks {}", s.clicks))
                            .size(120.0, 24.0).focusable(true)
                            .on_press(|s: &mut S| s.clicks += 1),
                    )
                    .child(el().key("moved-btn").role("button").label("Moved").size(160.0, 24.0)),
            )
    }

    let mut rt = Runtime::new(S { sidebar_w: 80.0, clicks: 0 }, view, (800.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (mut link, mut throttle, mut mirror) = (AccessibilityLink::new(), ThrottleState::default(), TreeMirror::default());
    let mut last_sync_dur = Duration::ZERO;
    let t0 = crate::time::now();
    link.activate();
    let _ = link.receive_core(rt.core_mut(), "Deadline");
    let init = link.update_paced(rt.core_mut(), &mut throttle, t0).expect("initial tree");
    mirror.apply(init);
    mirror.assert_matches_full(&rt, "initial activation");
    let action_id = mirror.by_key("action").expect("action").0;
    let (moved_id, moved_init) = mirror.by_key("moved-btn").expect("moved-btn");
    let x0_init = moved_init.bounds().expect("initial bounds").x0;

    // Enter State::Defer via a non-urgent spring tick, pinning the 1,000 ms bounds deadline.
    rt.update(|s, tx| { s.sidebar_w = 240.0; tx.motion(Spring::new(0.45, 0.0)); });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().a11y_non_streaming_motion_active());
    let t_defer = t0 + Duration::from_millis(16);
    let cap = t_defer + MOTION_MAX_DEFER;
    let settle = crate::a11y::throttle::GEOMETRY_SETTLE_DEBOUNCE;
    assert!(link.update_paced(rt.core_mut(), &mut throttle, t_defer).is_none());
    assert_eq!(throttle.deadline(), Some(t_defer + settle));

    let click_action = |rt: &mut Runtime<S>, expected: usize| {
        let (ax, ay) = rt.find("action").expect("action center");
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.pointer_up(ax, ay);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.clicks, expected);
        assert!(rt.core().a11y_non_streaming_motion_active());
    };
    let mut sync_at = |link: &mut AccessibilityLink, rt: &mut Runtime<S>, throttle: &mut ThrottleState, start: crate::time::Instant, dur: Duration| {
        let call = Cell::new(0u8);
        let mut out = None;
        assert!(link.sync_paced_with(
            rt.core_mut(), throttle, &mut last_sync_dur,
            || { let n = call.get(); call.set(n + 1); if n == 0 { start } else { start + dur } },
            |_, upd| out = Some(upd),
        ));
        out.expect("dispatched TreeUpdate")
    };

    // Repeated urgent updates (with non-zero dispatch time) during ongoing motion ticks must not
    // extend `cap` while suppressing bounds-only sibling geometry.
    for (step, offset_ms, ticks) in [(1, 300u64, &[100u64, 200][..]), (2, 650, &[400, 500, 600][..])] {
        for &tick_ms in ticks {
            assert!(link.update_paced(rt.core_mut(), &mut throttle, t_defer + Duration::from_millis(tick_ms)).is_none());
        }
        click_action(&mut rt, step);
        let upd = sync_at(&mut link, &mut rt, &mut throttle, t_defer + Duration::from_millis(offset_ms), Duration::from_millis(15));
        let label = format!("Clicks {step}");
        assert!(upd.nodes.iter().any(|(id, n)| *id == action_id && n.label() == Some(label.as_str())));
        assert!(!upd.nodes.iter().any(|(id, _)| *id == moved_id));
        assert_eq!(throttle.deadline(), Some((t_defer + Duration::from_millis(offset_ms) + settle).min(cap)));
        mirror.apply(upd);
        assert_eq!(mirror.by_key("moved-btn").unwrap().1.bounds().unwrap().x0, x0_init);
    }

    // An urgent update at `cap` flushes both the urgent label and deferred sibling bounds,
    // then advances the next cap past sync completion.
    for tick_ms in [750u64, 850, 950] {
        assert!(link.update_paced(rt.core_mut(), &mut throttle, t_defer + Duration::from_millis(tick_ms)).is_none());
    }
    click_action(&mut rt, 3);
    let dispatch_dur = Duration::from_millis(10);
    let due_upd = sync_at(&mut link, &mut rt, &mut throttle, cap, dispatch_dur);
    assert!(due_upd.nodes.iter().any(|(id, n)| *id == action_id && n.label() == Some("Clicks 3")));
    assert!(due_upd.nodes.iter().any(|(id, _)| *id == moved_id));
    assert_eq!(throttle, ThrottleState::SettleCooldown { last_sync: cap + dispatch_dur });
    assert_eq!(throttle.deadline(), None);
    mirror.apply(due_upd);
    mirror.assert_matches_full(&rt, "urgent deadline flush");
    assert!(mirror.by_key("moved-btn").unwrap().1.bounds().unwrap().x0 > x0_init + 1.0);
}
