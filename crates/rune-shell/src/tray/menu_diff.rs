//! Pure-Rust snapshot and in-place reconciliation planner for live native tray menus.
//!
//! Kept free of platform handles so diffing, effective-enabled propagation, depth bounding, and
//! tag renumbering compile and run under unit tests on every target.

use super::{MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem};
use crate::Shortcut;

/// Normalized, depth-bounded snapshot of a [`TrayItem`] with effective (ancestor-ANDed) `enabled`
/// state, unwrapped `KeyEquivalent` shortcut, and pre-order leaf tag.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MenuNode {
    Action {
        id: String,
        label: String,
        enabled: bool,
        shortcut: Option<Shortcut>,
        tag: usize,
    },
    Check {
        id: String,
        label: String,
        enabled: bool,
        checked: bool,
        shortcut: Option<Shortcut>,
        tag: usize,
    },
    Submenu {
        label: String,
        enabled: bool,
        children: Vec<MenuNode>,
    },
    Separator,
}

/// Field-level changes to apply to an existing leaf menu item in place.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
#[doc(hidden)]
pub struct LeafPatch {
    pub label: Option<String>,
    pub enabled: Option<bool>,
    pub checked: Option<bool>,
    /// `Some(next)` when the shortcut changed (`Some(None)` clears an existing shortcut).
    pub shortcut: Option<Option<Shortcut>>,
    pub tag: Option<usize>,
}

impl LeafPatch {
    /// Returns `true` when no field on the leaf menu item needs updating.
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.label.is_none()
            && self.enabled.is_none()
            && self.checked.is_none()
            && self.shortcut.is_none()
            && self.tag.is_none()
    }

    /// Returns `true` when at least one visible attribute changed (excluding tag-only shifts).
    #[doc(hidden)]
    pub fn is_visual(&self) -> bool {
        self.label.is_some()
            || self.enabled.is_some()
            || self.checked.is_some()
            || self.shortcut.is_some()
    }
}

/// Field-level changes to apply to an existing submenu item and its child list in place.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
#[doc(hidden)]
pub struct SubmenuPatch {
    pub label: Option<String>,
    pub enabled: Option<bool>,
    pub children: Vec<MenuOp>,
}

impl SubmenuPatch {
    /// Returns `true` when neither the submenu item nor any descendant needs updating.
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.label.is_none() && self.enabled.is_none() && self.children.is_empty()
    }
}

/// In-place patch payload for a same-kind item at the same index.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ItemPatch {
    Leaf(LeafPatch),
    Submenu(SubmenuPatch),
}

/// One ordered mutation transforming an `old` menu snapshot into `new` in place.
///
/// Operations are emitted in execution order:
/// 1. Same-index updates or kind-change replacements across `0..old.len().min(new.len())`.
/// 2. Trailing removals across `new.len()..old.len()` in reverse index order, or trailing
///    insertions across `old.len()..new.len()` in ascending index order.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MenuOp {
    UpdateInPlace { index: usize, patch: ItemPatch },
    Replace { index: usize },
    Insert { index: usize },
    Remove { index: usize },
}

fn snapshot_into(
    items: &[TrayItem],
    depth: usize,
    ancestors_enabled: bool,
    next_tag: &mut usize,
    out: &mut Vec<MenuNode>,
) {
    for item in items {
        match item.resolve() {
            ResolvedTrayItem::Action { id, label, enabled, shortcut } => {
                let tag = *next_tag;
                *next_tag += 1;
                out.push(MenuNode::Action {
                    id: id.to_owned(),
                    label: label.to_owned(),
                    enabled: ancestors_enabled && enabled,
                    shortcut: shortcut.cloned(),
                    tag,
                });
            }
            ResolvedTrayItem::Check { id, label, enabled, checked, shortcut } => {
                let tag = *next_tag;
                *next_tag += 1;
                out.push(MenuNode::Check {
                    id: id.to_owned(),
                    label: label.to_owned(),
                    enabled: ancestors_enabled && enabled,
                    checked,
                    shortcut: shortcut.cloned(),
                    tag,
                });
            }
            ResolvedTrayItem::Submenu { label, enabled, items: children } => {
                let effective = ancestors_enabled && enabled;
                let mut child_nodes = Vec::new();
                if depth < MAX_SUBMENU_DEPTH {
                    child_nodes.reserve(children.len());
                    snapshot_into(children, depth + 1, effective, next_tag, &mut child_nodes);
                }
                out.push(MenuNode::Submenu {
                    label: label.to_owned(),
                    enabled: effective,
                    children: child_nodes,
                });
            }
            ResolvedTrayItem::Separator => out.push(MenuNode::Separator),
        }
    }
}

/// Builds a normalized [`MenuNode`] snapshot matching the macOS menu builder's traversal order,
/// effective `enabled` propagation, and `MAX_SUBMENU_DEPTH` bound.
#[doc(hidden)]
pub fn snapshot_menu(items: &[TrayItem]) -> Vec<MenuNode> {
    let mut out = Vec::with_capacity(items.len());
    let mut next_tag = 0usize;
    snapshot_into(items, 0, true, &mut next_tag, &mut out);
    out
}

/// Plans the minimal in-place index-aligned operations to update `old` into `new`.
#[doc(hidden)]
pub fn plan_menu_diff(old: &[MenuNode], new: &[MenuNode]) -> Vec<MenuOp> {
    let mut ops = Vec::new();
    let common = old.len().min(new.len());
    for i in 0..common {
        match (&old[i], &new[i]) {
            (
                MenuNode::Action {
                    label: old_label,
                    enabled: old_enabled,
                    shortcut: old_shortcut,
                    tag: old_tag,
                    ..
                },
                MenuNode::Action {
                    label: new_label,
                    enabled: new_enabled,
                    shortcut: new_shortcut,
                    tag: new_tag,
                    ..
                },
            ) => {
                let patch = LeafPatch {
                    label: (old_label != new_label).then(|| new_label.clone()),
                    enabled: (old_enabled != new_enabled).then_some(*new_enabled),
                    checked: None,
                    shortcut: (old_shortcut != new_shortcut).then(|| new_shortcut.clone()),
                    tag: (old_tag != new_tag).then_some(*new_tag),
                };
                if !patch.is_empty() {
                    ops.push(MenuOp::UpdateInPlace { index: i, patch: ItemPatch::Leaf(patch) });
                }
            }
            (
                MenuNode::Check {
                    label: old_label,
                    enabled: old_enabled,
                    checked: old_checked,
                    shortcut: old_shortcut,
                    tag: old_tag,
                    ..
                },
                MenuNode::Check {
                    label: new_label,
                    enabled: new_enabled,
                    checked: new_checked,
                    shortcut: new_shortcut,
                    tag: new_tag,
                    ..
                },
            ) => {
                let patch = LeafPatch {
                    label: (old_label != new_label).then(|| new_label.clone()),
                    enabled: (old_enabled != new_enabled).then_some(*new_enabled),
                    checked: (old_checked != new_checked).then_some(*new_checked),
                    shortcut: (old_shortcut != new_shortcut).then(|| new_shortcut.clone()),
                    tag: (old_tag != new_tag).then_some(*new_tag),
                };
                if !patch.is_empty() {
                    ops.push(MenuOp::UpdateInPlace { index: i, patch: ItemPatch::Leaf(patch) });
                }
            }
            (
                MenuNode::Submenu {
                    label: old_label,
                    enabled: old_enabled,
                    children: old_children,
                },
                MenuNode::Submenu {
                    label: new_label,
                    enabled: new_enabled,
                    children: new_children,
                },
            ) => {
                let patch = SubmenuPatch {
                    label: (old_label != new_label).then(|| new_label.clone()),
                    enabled: (old_enabled != new_enabled).then_some(*new_enabled),
                    children: plan_menu_diff(old_children, new_children),
                };
                if !patch.is_empty() {
                    ops.push(MenuOp::UpdateInPlace { index: i, patch: ItemPatch::Submenu(patch) });
                }
            }
            (MenuNode::Separator, MenuNode::Separator) => {}
            _ => ops.push(MenuOp::Replace { index: i }),
        }
    }
    if old.len() > new.len() {
        for index in (new.len()..old.len()).rev() {
            ops.push(MenuOp::Remove { index });
        }
    } else if new.len() > old.len() {
        for index in old.len()..new.len() {
            ops.push(MenuOp::Insert { index });
        }
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeyPlatform;

    fn sc(accel: &str) -> Shortcut {
        Shortcut::parse_on(accel, KeyPlatform::Mac).unwrap()
    }

    #[test]
    fn identical_menu_is_noop() {
        let items = vec![
            TrayItem::action("prog", "Progress 10%").key_equivalent(sc("mod+p")),
            TrayItem::check("mute", "Mute", true),
            TrayItem::Separator,
            TrayItem::submenu("Recent", [TrayItem::action("doc", "Notes.md")]),
        ];
        let snap = snapshot_menu(&items);
        assert!(plan_menu_diff(&snap, &snap).is_empty());
    }

    #[test]
    fn same_structure_updates_title_enabled_checked_and_shortcut_in_place() {
        let old = snapshot_menu(&[
            TrayItem::action("prog", "Progress 10%").key_equivalent(sc("mod+p")),
            TrayItem::check("mute", "Mute", false),
            TrayItem::action("quit", "Quit"),
        ]);
        let new = snapshot_menu(&[
            TrayItem::action("prog", "Progress 25%").enabled(false),
            TrayItem::check("mute", "Mute", true),
            TrayItem::action("quit", "Quit").key_equivalent(sc("mod+q")),
        ]);
        let ops = plan_menu_diff(&old, &new);
        assert_eq!(
            ops,
            vec![
                MenuOp::UpdateInPlace {
                    index: 0,
                    patch: ItemPatch::Leaf(LeafPatch {
                        label: Some("Progress 25%".into()),
                        enabled: Some(false),
                        checked: None,
                        shortcut: Some(None),
                        tag: None,
                    }),
                },
                MenuOp::UpdateInPlace {
                    index: 1,
                    patch: ItemPatch::Leaf(LeafPatch {
                        label: None,
                        enabled: None,
                        checked: Some(true),
                        shortcut: None,
                        tag: None,
                    }),
                },
                MenuOp::UpdateInPlace {
                    index: 2,
                    patch: ItemPatch::Leaf(LeafPatch {
                        label: None,
                        enabled: None,
                        checked: None,
                        shortcut: Some(Some(sc("mod+q"))),
                        tag: None,
                    }),
                },
            ]
        );
        for op in &ops {
            let MenuOp::UpdateInPlace { patch: ItemPatch::Leaf(p), .. } = op else {
                panic!("expected leaf update");
            };
            assert!(p.is_visual());
        }
    }

    #[test]
    fn id_only_change_emits_no_op_but_differs_in_snapshot() {
        let old = snapshot_menu(&[TrayItem::action("a", "Run")]);
        let new = snapshot_menu(&[TrayItem::action("b", "Run")]);
        assert_ne!(old, new);
        assert!(plan_menu_diff(&old, &new).is_empty());
    }

    #[test]
    fn kind_swap_emits_replace_and_retags_trailing_leaves() {
        let old = snapshot_menu(&[
            TrayItem::Separator,
            TrayItem::action("a", "A"),
            TrayItem::check("c", "C", true),
            TrayItem::action("keep", "Keep"),
        ]);
        let new = snapshot_menu(&[
            TrayItem::action("head", "Head"),
            TrayItem::check("a", "A", false),
            TrayItem::submenu("Sub", []),
            TrayItem::action("keep", "Keep"),
        ]);
        let ops = plan_menu_diff(&old, &new);
        assert_eq!(
            ops,
            vec![
                MenuOp::Replace { index: 0 },
                MenuOp::Replace { index: 1 },
                MenuOp::Replace { index: 2 },
            ]
        );
        // Replacing a separator with an action without dropping a later leaf shifts trailing tags.
        let shift_old = snapshot_menu(&[TrayItem::Separator, TrayItem::action("keep", "Keep")]);
        let shift_new =
            snapshot_menu(&[TrayItem::action("head", "Head"), TrayItem::action("keep", "Keep")]);
        let shift_ops = plan_menu_diff(&shift_old, &shift_new);
        assert_eq!(
            shift_ops,
            vec![
                MenuOp::Replace { index: 0 },
                MenuOp::UpdateInPlace {
                    index: 1,
                    patch: ItemPatch::Leaf(LeafPatch {
                        label: None,
                        enabled: None,
                        checked: None,
                        shortcut: None,
                        tag: Some(1),
                    }),
                },
            ]
        );
        let MenuOp::UpdateInPlace { patch: ItemPatch::Leaf(ref patch), .. } = shift_ops[1] else {
            panic!("expected tag-only leaf update");
        };
        assert!(!patch.is_visual());
    }

    #[test]
    fn grow_inserts_ascending_and_shrink_removes_in_reverse() {
        let one = snapshot_menu(&[TrayItem::action("a", "A")]);
        let four = snapshot_menu(&[
            TrayItem::action("a", "A"),
            TrayItem::action("b", "B"),
            TrayItem::Separator,
            TrayItem::action("c", "C"),
        ]);
        assert_eq!(
            plan_menu_diff(&one, &four),
            vec![MenuOp::Insert { index: 1 }, MenuOp::Insert { index: 2 }, MenuOp::Insert { index: 3 }]
        );
        assert_eq!(
            plan_menu_diff(&four, &one),
            vec![MenuOp::Remove { index: 3 }, MenuOp::Remove { index: 2 }, MenuOp::Remove { index: 1 }]
        );
    }

    #[test]
    fn empty_menu_transitions() {
        let empty = snapshot_menu(&[]);
        let two = snapshot_menu(&[TrayItem::action("a", "A"), TrayItem::action("b", "B")]);
        assert!(plan_menu_diff(&empty, &empty).is_empty());
        assert_eq!(
            plan_menu_diff(&empty, &two),
            vec![MenuOp::Insert { index: 0 }, MenuOp::Insert { index: 1 }]
        );
        assert_eq!(
            plan_menu_diff(&two, &empty),
            vec![MenuOp::Remove { index: 1 }, MenuOp::Remove { index: 0 }]
        );
    }

    #[test]
    fn recursive_submenu_update_and_ancestor_enabled_propagation() {
        let old = snapshot_menu(&[TrayItem::submenu(
            "Tasks",
            [TrayItem::action("t1", "Build 10%"), TrayItem::action("t2", "Lint").enabled(false)],
        )]);
        let new = snapshot_menu(&[TrayItem::submenu(
            "Jobs",
            [TrayItem::action("t1", "Build 90%"), TrayItem::action("t2", "Lint").enabled(false)],
        )
        .enabled(false)]);
        assert_eq!(
            plan_menu_diff(&old, &new),
            vec![MenuOp::UpdateInPlace {
                index: 0,
                patch: ItemPatch::Submenu(SubmenuPatch {
                    label: Some("Jobs".into()),
                    enabled: Some(false),
                    children: vec![MenuOp::UpdateInPlace {
                        index: 0,
                        patch: ItemPatch::Leaf(LeafPatch {
                            label: Some("Build 90%".into()),
                            enabled: Some(false),
                            checked: None,
                            shortcut: None,
                            tag: None,
                        }),
                    }],
                }),
            }]
        );
    }

    #[test]
    fn submenu_depth_bound_omits_deep_descendants() {
        let make = |leaf_label: &str| {
            let mut cur = TrayItem::action("deep", leaf_label);
            for level in (0..=MAX_SUBMENU_DEPTH).rev() {
                cur = TrayItem::submenu(format!("L{level}"), [cur]);
            }
            vec![cur, TrayItem::action("tail", "Tail")]
        };
        let old = snapshot_menu(&make("Old"));
        let new = snapshot_menu(&make("New"));
        assert_eq!(old, new);
        assert!(plan_menu_diff(&old, &new).is_empty());
        assert!(matches!(new[1], MenuNode::Action { tag: 0, .. }));
    }

    #[test]
    fn nested_key_equivalent_unwraps_outer_shortcut() {
        let wrapped =
            TrayItem::key_equivalent_raw(TrayItem::action("x", "X").key_equivalent(sc("mod+a")), sc("mod+b"));
        let plain = TrayItem::action("x", "X").key_equivalent(sc("mod+b"));
        assert_eq!(snapshot_menu(&[wrapped]), snapshot_menu(&[plain]));
    }
}
