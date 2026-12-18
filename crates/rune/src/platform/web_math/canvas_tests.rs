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
