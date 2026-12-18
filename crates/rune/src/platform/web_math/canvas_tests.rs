use std::collections::VecDeque;

use super::{
    CanvasLookupError, ResolvedCanvasKind, already_mounted_message, find_in_open_shadow_roots,
    registry_key_for_canvas, validate_canvas_id, validate_direct_canvas, validate_found_element,
};

struct FakeRoot {
    ids: Vec<(&'static str, &'static str)>,
    elements: Vec<Option<usize>>,
}

#[test]
fn validate_canvas_id_rejects_empty_and_whitespace() {
    assert_eq!(validate_canvas_id(""), Err(CanvasLookupError::EmptyId));
    assert_eq!(
        validate_canvas_id("   \t\n "),
        Err(CanvasLookupError::EmptyId)
    );
    assert_eq!(validate_canvas_id("island"), Ok(()));
    assert!(
        CanvasLookupError::EmptyId
            .message("")
            .contains("must not be empty")
    );
}

#[test]
fn validate_direct_and_found_element_cover_all_error_variants() {
    assert_eq!(validate_direct_canvas(true), Ok(()));
    assert_eq!(
        validate_direct_canvas(false),
        Err(CanvasLookupError::Disconnected)
    );
    assert!(
        CanvasLookupError::Disconnected
            .message("")
            .contains("not connected")
    );
    assert!(
        CanvasLookupError::Disconnected
            .message("chart")
            .contains("#chart")
    );

    assert_eq!(
        validate_found_element(Some(ResolvedCanvasKind::Canvas { connected: true }), false),
        Ok(())
    );
    assert_eq!(
        validate_found_element(Some(ResolvedCanvasKind::Canvas { connected: false }), false),
        Err(CanvasLookupError::Disconnected)
    );
    assert_eq!(
        validate_found_element(Some(ResolvedCanvasKind::OtherElement), false),
        Err(CanvasLookupError::NotCanvas)
    );
    assert!(
        CanvasLookupError::NotCanvas
            .message("box")
            .contains("not a <canvas>")
    );
    assert_eq!(
        validate_found_element(None, false),
        Err(CanvasLookupError::NotFound { truncated: false })
    );
    assert!(
        CanvasLookupError::NotFound { truncated: false }
            .message("x")
            .contains("open shadow roots")
    );
    assert!(
        CanvasLookupError::NotFound { truncated: true }
            .message("x")
            .contains("limit reached")
    );
    assert_eq!(
        CanvasLookupError::NoDocument.message("x"),
        "document is unavailable"
    );
}

#[test]
fn registry_key_and_already_mounted_handle_direct_and_anonymous_canvases() {
    assert_eq!(registry_key_for_canvas("board", false, 7), "board");
    assert_eq!(registry_key_for_canvas("board", true, 7), "__rune-canvas-7");
    assert_eq!(registry_key_for_canvas("", false, 3), "__rune-canvas-3");
    assert_eq!(registry_key_for_canvas("   ", true, 4), "__rune-canvas-4");
    assert_ne!(
        registry_key_for_canvas("dup", true, 1),
        registry_key_for_canvas("dup", true, 2),
        "distinct shadow-root canvases mounted directly must not collide on identical HTML ids"
    );
    assert!(already_mounted_message("board").contains("#board"));
    assert!(already_mounted_message("").contains("target <canvas>"));
}

#[test]
fn find_in_open_shadow_roots_traverses_nested_roots_bfs() {
    let tree = vec![
        // 0: document root (holds two hosts -> shadow roots 1 and 2)
        FakeRoot {
            ids: vec![],
            elements: vec![None, Some(1), Some(2)],
        },
        // 1: outer shadow root A (holds nested host -> shadow root 3)
        FakeRoot {
            ids: vec![],
            elements: vec![Some(3)],
        },
        // 2: outer shadow root B (holds "island")
        FakeRoot {
            ids: vec![("island", "root-2")],
            elements: vec![],
        },
        // 3: nested shadow root inside A (also holds "island", plus "deep")
        FakeRoot {
            ids: vec![("island", "root-3"), ("deep", "root-3-deep")],
            elements: vec![],
        },
    ];
    let search = |target: &str, max_roots: usize, max_nodes: usize| {
        let mut q = VecDeque::new();
        q.push_back(0usize);
        find_in_open_shadow_roots(
            q,
            max_roots,
            max_nodes,
            |&idx| {
                tree[idx]
                    .ids
                    .iter()
                    .find(|(id, _)| *id == target)
                    .map(|(_, v)| *v)
            },
            |&idx, budget, out| {
                for &child in &tree[idx].elements {
                    if !budget.visit_node() {
                        break;
                    }
                    if let Some(next) = child {
                        out.push_back(next);
                    }
                }
            },
        )
    };
    assert_eq!(search("island", 16, 64), (Some("root-2"), false));
    assert_eq!(search("deep", 16, 64), (Some("root-3-deep"), false));
    assert_eq!(search("missing", 16, 64), (None, false));
}

#[test]
fn find_in_open_shadow_roots_respects_root_and_node_caps() {
    let tree = vec![
        FakeRoot {
            ids: vec![],
            elements: vec![None, None, Some(1)],
        },
        FakeRoot {
            ids: vec![],
            elements: vec![Some(2)],
        },
        FakeRoot {
            ids: vec![("target", "found")],
            elements: vec![],
        },
    ];
    let search = |max_roots: usize, max_nodes: usize| {
        let mut q = VecDeque::new();
        q.push_back(0usize);
        find_in_open_shadow_roots(
            q,
            max_roots,
            max_nodes,
            |&idx| {
                tree[idx]
                    .ids
                    .iter()
                    .find(|(id, _)| *id == "target")
                    .map(|(_, v)| *v)
            },
            |&idx, budget, out| {
                for &child in &tree[idx].elements {
                    if !budget.visit_node() {
                        break;
                    }
                    if let Some(next) = child {
                        out.push_back(next);
                    }
                }
            },
        )
    };
    // Root cap prevents reaching root 2.
    assert_eq!(search(2, 64), (None, true));
    // Node cap prevents reaching the third child (host of root 1).
    assert_eq!(search(16, 2), (None, true));
    // Just enough budget finds target cleanly.
    assert_eq!(search(3, 4), (Some("found"), false));
}
#[test]
fn pending_targets_conflict_checks_queued_shared_targets_and_nested_extra_windows() {
    use super::{pending_targets_conflict, targets_conflict};

    struct FakePending {
        key: &'static str,
        canvas: Option<u32>,
        // `(registry_key, resolved_dom_node_id)`: `registry_key == None` models a direct-canvas
        // token (so distinct shadow-root canvases sharing an HTML `id` do not collide by key).
        shared: Vec<(Option<&'static str>, Option<u32>)>,
        extras: Vec<FakePending>,
    }

    let queued = FakePending {
        key: "root",
        canvas: Some(1),
        shared: vec![
            (Some("sidebar"), Some(2)),
            (None, Some(3)), // direct canvas in closed shadow root (e.g. id="dup")
        ],
        extras: vec![FakePending {
            key: "extra",
            canvas: Some(4),
            shared: vec![(Some("nested-shared"), Some(5))],
            extras: Vec::new(),
        }],
    };

    let key_of = |p: &FakePending| Some(p.key);
    let canvas_of = |p: &FakePending| p.canvas.as_ref();
    let extras_of = |p: &FakePending| p.extras.as_slice();
    let conflicts = |in_key: Option<&str>, in_canvas: Option<u32>| {
        pending_targets_conflict(
            &queued,
            in_key,
            in_canvas.as_ref(),
            &key_of,
            &canvas_of,
            &|p: &FakePending| {
                p.shared
                    .iter()
                    .any(|(sk, sc)| targets_conflict(*sk, sc.as_ref(), in_key, in_canvas.as_ref()))
            },
            &extras_of,
        )
    };

    // Queued ID-based shared target blocks both ID mount and direct mount of the same DOM node.
    assert!(conflicts(Some("sidebar"), Some(2)));
    assert!(conflicts(Some("sidebar"), None));
    assert!(conflicts(Some("__rune-canvas-99"), Some(2)));

    // Queued direct shared target blocks same DOM node (whether direct or ID-resolved), while
    // allowing a distinct document canvas that happens to share the same HTML `id`.
    assert!(conflicts(Some("__rune-canvas-100"), Some(3)));
    assert!(conflicts(Some("dup"), Some(3)));
    assert!(!conflicts(Some("dup"), Some(77)));

    // Nested `extra_windows` shared targets are also checked recursively.
    assert!(conflicts(Some("nested-shared"), Some(5)));
    assert!(conflicts(Some("__rune-canvas-101"), Some(5)));

    // Unrelated ID and DOM node do not conflict.
    assert!(!conflicts(Some("other"), Some(88)));
}

#[test]
fn web_island_allows_partial_move_destructuring() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el()
    }
    let island = crate::WebIsland::new("panel", view).size((120.0, 40.0));
    let crate::WebIsland {
        canvas_id,
        view: moved_view,
        size,
        ..
    } = island;
    assert_eq!(canvas_id, "panel");
    assert_eq!(size, (120.0, 40.0));
    let _fn_ptr: fn(&(), &mut crate::Cx<()>) -> crate::El = moved_view;
}
