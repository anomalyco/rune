//! Platform-free accessibility tree builder, audit rules, semantic action handlers, browser DOM
//! accessibility mirror, and static HTML/CSS exporter extracted from `rune-runtime` (`W0-6c PR B2`).
//!
//! Compiles in parallel with `rune-runtime-paint` and host crates strictly on top of `rune-runtime`
//! core, populating `A11Y_HOOK`, `WEB_HOOK`, `EDIT_A11Y_HOOK`, and `GRID_A11Y_HOOK` via lazy
//! `fn()` bootstraps installed by [`register_a11y_hooks`] and [`register_web_hooks`].

#![deny(unsafe_code)]
#![allow(private_interfaces, private_bounds)]

#[doc(hidden)]
#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime::*;

#[cfg(any(feature = "a11y-tree", test))]
pub mod a11y;
#[cfg(not(any(feature = "a11y-tree", test)))]
#[path = "a11y_stub.rs"]
pub mod a11y;
pub mod runtime;

#[doc(hidden)]
#[allow(unused_imports)]
pub use a11y::{A11yAuditOptions, A11yAuditRule, A11yIssue, AccessibilityLink};

/// Extension traits exposing typed `A11yTree` downcasts over `rune-runtime`'s type-erased
/// [`A11yTreeSlot`](rune_runtime::runtime::semantic::A11yTreeSlot) without introducing `E0116`
/// inherent `impl` blocks on foreign types.
#[doc(hidden)]
pub mod a11y_ext {
    use rune_runtime::runtime::memo_reuse::A11yReusedSpan;
    use rune_runtime::runtime::semantic::{A11yTreeSlot, SemanticHost, SemanticView};
    use rune_runtime::runtime::{HostState, Node};

    use crate::a11y::tree::A11yTree;

    #[doc(hidden)]
    pub trait HostStateA11yExt {
        #[doc(hidden)]
        fn a11y(&self) -> Option<&A11yTree>;
        #[doc(hidden)]
        fn a11y_mut(&mut self) -> Option<&mut A11yTree>;
        #[doc(hidden)]
        fn a11y_or_insert(&mut self) -> &mut A11yTree;
    }

    impl HostStateA11yExt for HostState {
        #[inline]
        fn a11y(&self) -> Option<&A11yTree> {
            self.a11y_slot()
                .and_then(|slot| slot.as_any().downcast_ref::<A11yTree>())
        }

        #[inline]
        fn a11y_mut(&mut self) -> Option<&mut A11yTree> {
            self.a11y_slot_mut()
                .and_then(|slot| slot.as_any_mut().downcast_mut::<A11yTree>())
        }

        #[inline]
        fn a11y_or_insert(&mut self) -> &mut A11yTree {
            self.a11y_slot_or_insert_with(|| Box::<A11yTree>::default() as Box<dyn A11yTreeSlot>)
                .as_any_mut()
                .downcast_mut::<A11yTree>()
                .expect("HostState::a11y slot must hold A11yTree")
        }
    }

    #[doc(hidden)]
    pub trait SemanticHostA11yExt {
        #[doc(hidden)]
        fn a11y(&self) -> Option<&A11yTree>;
        #[doc(hidden)]
        fn a11y_mut(&mut self) -> Option<&mut A11yTree>;
        #[doc(hidden)]
        fn a11y_or_insert(&mut self) -> &mut A11yTree;
        #[doc(hidden)]
        fn with_stamp_slices<R>(
            &mut self,
            f: impl FnOnce(&[Node], &[[f32; 4]], &[f32], &[A11yReusedSpan], &mut A11yTree) -> R,
        ) -> Option<R>;
    }

    impl SemanticHostA11yExt for SemanticHost<'_> {
        #[inline(always)]
        fn a11y(&self) -> Option<&A11yTree> {
            self.a11y_slot()
                .and_then(|slot| slot.as_any().downcast_ref::<A11yTree>())
        }

        #[inline(always)]
        fn a11y_mut(&mut self) -> Option<&mut A11yTree> {
            self.a11y_slot_mut()
                .and_then(|slot| slot.as_any_mut().downcast_mut::<A11yTree>())
        }

        #[inline(always)]
        fn a11y_or_insert(&mut self) -> &mut A11yTree {
            self.a11y_slot_or_insert_with(|| Box::<A11yTree>::default() as Box<dyn A11yTreeSlot>)
                .as_any_mut()
                .downcast_mut::<A11yTree>()
                .expect("HostState::a11y slot must hold A11yTree")
        }

        #[inline(always)]
        fn with_stamp_slices<R>(
            &mut self,
            f: impl FnOnce(&[Node], &[[f32; 4]], &[f32], &[A11yReusedSpan], &mut A11yTree) -> R,
        ) -> Option<R> {
            self.with_stamp_slot_slices(
                |nodes, drawn, drawn_scale, a11y_reused, nodes_gen, slot| {
                    let tree = slot
                        .as_any_mut()
                        .downcast_mut::<A11yTree>()
                        .expect("HostState::a11y slot must hold A11yTree");
                    let reused = a11y_reused.spans_for(tree.prev_walk_nodes_gen(), nodes_gen);
                    f(nodes, drawn, drawn_scale, reused, tree)
                },
            )
        }
    }

    #[doc(hidden)]
    pub trait SemanticViewA11yExt<'a> {
        #[doc(hidden)]
        fn a11y(self) -> Option<&'a A11yTree>;
    }

    impl<'a> SemanticViewA11yExt<'a> for SemanticView<'a> {
        #[inline(always)]
        fn a11y(self) -> Option<&'a A11yTree> {
            self.a11y_slot()
                .and_then(|slot| slot.as_any().downcast_ref::<A11yTree>())
        }
    }
}

/// Extension traits exposing web accessibility mirror, static HTML export, and browser input
/// methods on `RuntimeCore` and `Runtime<S>`.
#[doc(hidden)]
#[allow(unused_imports)]
pub use runtime::web::ext as web_ext;

#[cfg(any(feature = "a11y-tree", test))]
mod a11y_bootstrap {
    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    use rune_motion::NodeId;
    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    use rune_runtime::runtime::hooks::grid::{
        GridA11yHooks, register_grid_a11y, register_grid_a11y_bootstrap,
    };
    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    use rune_runtime::runtime::semantic::SemanticView;
    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    use rune_runtime::runtime::semantic::hooks::{
        A11yNodeId, ANNOUNCER, ROOT, TOOLTIP, covered, split_id,
    };
    use rune_runtime::runtime::semantic::hooks::{
        A11yHooks, DEFAULT_A11Y, register_a11y, register_a11y_bootstrap,
    };

    #[cfg(all(
        feature = "text-edit",
        any(
            not(target_arch = "wasm32"),
            feature = "headless",
            feature = "devtools",
            test,
            feature = "test-helpers",
        ),
    ))]
    #[cold]
    #[inline(never)]
    fn install_edit_a11y_hooks() {
        use rune_runtime::runtime::hooks::edit::{EditA11yHooks, register_edit_a11y};

        register_edit_a11y(EditA11yHooks {
            a11y_edit_set_value: crate::a11y::actions::edit_set_value,
            a11y_edit_replace: crate::a11y::actions::edit_replace,
            a11y_edit_select: crate::a11y::actions::edit_select,
            a11y_field_display_misspelled: crate::a11y::text::field_display_misspelled,
            a11y_field_display_misspelled_in_bands:
                crate::a11y::text::field_display_misspelled_in_bands,
            a11y_split_lines_for_spelling: crate::a11y::text::split_lines_for_spelling,
            a11y_split_lines_for_spelling_with: crate::a11y::text::split_lines_for_spelling_with,
            a11y_field_select_bytes: crate::a11y::actions::field_select_bytes_impl,
            a11y_hash_input_node_print: crate::a11y::node::hash_input_node_print_impl,
            a11y_hash_input_text: crate::a11y::node::hash_input_text_impl,
            a11y_field_selection: crate::a11y::text::field_selection_impl,
            a11y_field_display_selection: crate::a11y::text::field_display_selection_impl,
            a11y_input_drawn_text: crate::a11y::text::input_drawn_text_impl,
            a11y_input_drawn_len: crate::a11y::text::input_drawn_len_impl,
            a11y_input_props: crate::a11y::text::input_props_impl,
            a11y_uses_long_field: crate::a11y::text::uses_long_field_impl,
            a11y_long_field_lines_box_print: crate::a11y::text::lines_box_print_impl,
            a11y_long_field_build_lines_box: crate::a11y::text::build_lines_box_impl,
            a11y_hash_input_line_cache: crate::a11y::text::hash_input_line_cache_impl,
            a11y_focused_input_hash: crate::a11y::tree::focused_input_hash_impl,
            a11y_input_focus_hash: crate::a11y::tree::input_focus_hash_impl,
        });
    }

    #[cfg(all(
        feature = "text-edit",
        target_arch = "wasm32",
        not(any(feature = "headless", feature = "devtools", test, feature = "test-helpers")),
    ))]
    #[cold]
    #[inline(never)]
    fn install_edit_a11y_hooks() {
        use std::borrow::Cow;

        use rune_runtime::runtime::hooks::edit::{EditA11yHooks, register_edit_a11y};

        fn noop_input_drawn_text(_: &crate::el::InputSpec) -> Cow<'_, str> {
            Cow::Borrowed("")
        }

        // Lean browser builds only execute `A11yAct::SetValue` from the DOM mirror (`a11y_value`);
        // leave native AccessKit line-box, spelling, and fingerprint slots at no-ops so LTO can
        // dead-strip `a11y::text` and `a11y::text::long_field`.
        register_edit_a11y(EditA11yHooks {
            a11y_edit_set_value: crate::a11y::actions::edit_set_value,
            a11y_edit_replace: |_, _, _, _, _| false,
            a11y_edit_select: |_, _, _, _, _, _| false,
            a11y_field_display_misspelled: |_, _, _| Vec::new(),
            a11y_field_display_misspelled_in_bands: |_, _, _, _| Vec::new(),
            a11y_split_lines_for_spelling: |_, _, _, _| Vec::new(),
            a11y_split_lines_for_spelling_with: |_, _, _, _, _| Vec::new(),
            a11y_field_select_bytes: |_, _, _| (0, 0),
            a11y_hash_input_node_print: |_, _, _, _, _, _, _, _| {},
            a11y_hash_input_text: |_, _| {},
            a11y_field_selection: |_, _, _, _| None,
            a11y_field_display_selection: |_, _| None,
            a11y_input_drawn_text: noop_input_drawn_text,
            a11y_input_drawn_len: |_, _| None,
            a11y_input_props: |_, _, _, _| {},
            a11y_uses_long_field: |_, _| false,
            a11y_long_field_lines_box_print: |_, _, _| 0,
            a11y_long_field_build_lines_box: |_, _, _| Vec::new(),
            a11y_hash_input_line_cache: |_, _, _, _| {},
            a11y_focused_input_hash: |_| 0,
            a11y_input_focus_hash: |_, _| 0,
        });
    }

    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    #[cold]
    #[inline(never)]
    fn install_grid_a11y_hooks() {
        register_grid_a11y(GridA11yHooks {
            a11y_grid_rows: crate::a11y::text::grid_rows,
            a11y_hash_grid_node: crate::a11y::node::hash_grid_node,
            a11y_grid_sub_print: crate::a11y::text::grid_sub_print,
        });
    }

    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    fn with_accessible_name_lookup_impl(
        view: SemanticView<'_>,
        f: &mut dyn FnMut(&dyn Fn(usize) -> Option<String>),
    ) {
        let rels = crate::a11y::key_index::Relations::lazy();
        let lookup = |i: usize| crate::a11y::node::accessible_name(view, i, &rels);
        f(&lookup);
    }

    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    fn resolve_target_node_id_impl(ak_id: A11yNodeId) -> Option<NodeId> {
        if ak_id == ROOT || ak_id == TOOLTIP || ak_id == ANNOUNCER {
            return None;
        }
        Some(split_id(ak_id).0)
    }

    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "headless",
        feature = "devtools",
        test,
        feature = "test-helpers",
    ))]
    #[cold]
    #[inline(never)]
    fn install_a11y_hooks() {
        // Ensure companion sub-table bootstraps are published before `A11Y_HOOK`.
        #[cfg(feature = "text-edit")]
        rune_runtime::runtime::hooks::edit::register_edit_a11y_bootstrap(install_edit_a11y_hooks);
        register_grid_a11y_bootstrap(install_grid_a11y_hooks);
        #[allow(clippy::needless_update)]
        #[cfg_attr(not(any(test, feature = "test-helpers")), allow(unused_mut))]
        let mut hooks = A11yHooks {
            activate: crate::a11y::tree::activate,
            activation_build_pending: crate::a11y::tree::activation_build_pending,
            clear_activation_build: crate::a11y::tree::clear_activation_build,
            deactivate: crate::a11y::tree::deactivate,
            view_changed: crate::a11y::tree::view_changed,
            active: crate::a11y::tree::active,
            urgent: crate::a11y::tree::urgent,
            changes: crate::a11y::tree::changes,
            update_with_revision: crate::a11y::tree::update_with_revision,
            sync_in_place: crate::a11y::tree::sync_in_place,
            paced_bounds_mode: crate::a11y::paced_bounds_mode,
            log_enabled: crate::a11y::config::log,
            accessibility_tree: crate::a11y::tree::accessibility_tree,
            #[cfg(any(
                feature = "json",
                all(target_arch = "wasm32", feature = "headless"),
                test,
                feature = "test-helpers",
            ))]
            accessibility_json: crate::a11y::tree::accessibility_json,
            audit: crate::a11y::audit::audit,
            audit_redacted: crate::a11y::audit::audit_redacted,
            action: crate::a11y::actions::action,
            action_fenced: crate::a11y::actions::action_fenced,
            set_scroll_offset_fenced: crate::a11y::actions::set_scroll_offset_fenced,
            verify_queued_fence: crate::a11y::actions::verify_queued_fence,
            action_ancestor: crate::a11y::actions::action_ancestor,
            queue_delegate: crate::a11y::actions::queue_delegate,
            accessibility_action: crate::a11y::actions::accessibility_action,
            run_action: crate::a11y::actions::run,
            role: crate::a11y::node::role,
            #[cfg(any(
                target_arch = "wasm32",
                feature = "headless",
                any(test, feature = "test-helpers")
            ))]
            role_description: crate::a11y::node::role_description,
            active_descendant: crate::a11y::node::active_descendant,
            related_target: crate::a11y::node::related_target,
            portal_owned: crate::a11y::node::portal_owned,
            modal_mask: crate::a11y::node::modal_mask,
            in_tree_visible: crate::a11y::node::in_tree_visible,
            #[cfg(debug_assertions)]
            warn_nameless: crate::a11y::node::warn_nameless,
            keyed: crate::a11y::node::keyed,
            words: crate::a11y::node::words,
            #[cfg(any(
                target_arch = "wasm32",
                feature = "headless",
                any(test, feature = "test-helpers")
            ))]
            help_name: crate::a11y::node::help_name,
            help_description: crate::a11y::node::help_description,
            virtual_set_pos: crate::a11y::tree::virtual_set_pos,
            caret_active_descendant: crate::a11y::text::caret_active_descendant,
            with_accessible_name_lookup: with_accessible_name_lookup_impl,
            inline_link_accessible_name: crate::a11y::node::inline_link_accessible_name,
            text_lines: crate::a11y::text::runs::lines,
            text_geometry_lines: crate::a11y::text::runs::geometry_lines,
            resolve_target_node_id: resolve_target_node_id_impl,
            covered_step: covered::step,
            ..DEFAULT_A11Y
        };
        #[cfg(any(test, feature = "test-helpers"))]
        {
            hooks.streaming_active = crate::a11y::tree::streaming_active;
            hooks.current_revision = crate::a11y::tree::current_revision;
            hooks.update = crate::a11y::tree::update;
            hooks.stamp_nodes_len = crate::a11y::tree::stamp_nodes_len;
            hooks.walk_builds_key_index = crate::a11y::tree::walk_builds_key_index;
            hooks.last_walk_stats = crate::a11y::tree::last_walk_stats;
            hooks.node_lines = crate::a11y::text::node_lines;
            hooks.uses_long_field = crate::a11y::text::uses_long_field;
            hooks.lines_box_print = crate::a11y::text::lines_box_print;
        }
        register_a11y(hooks);
    }

    #[cfg(all(
        target_arch = "wasm32",
        not(any(feature = "headless", feature = "devtools", test, feature = "test-helpers")),
    ))]
    #[cold]
    #[inline(never)]
    fn install_a11y_hooks() {
        // Ensure the companion edit-a11y bootstrap is published before `A11Y_HOOK`.
        #[cfg(feature = "text-edit")]
        rune_runtime::runtime::hooks::edit::register_edit_a11y_bootstrap(install_edit_a11y_hooks);
        // Lean browser builds drive the DOM mirror (`runtime::web::a11y`) rather than native
        // AccessKit trees, so leave tree-sync, JSON dump, audit, and native-only action slots at
        // `DEFAULT_A11Y` instead of pinning them into the wasm indirect call table.
        register_a11y(A11yHooks {
            verify_queued_fence: crate::a11y::actions::verify_queued_fence,
            action_ancestor: crate::a11y::actions::action_ancestor,
            queue_delegate: crate::a11y::actions::queue_delegate,
            run_action: crate::a11y::actions::run,
            role: crate::a11y::node::role,
            role_description: crate::a11y::node::role_description,
            active_descendant: crate::a11y::node::active_descendant,
            related_target: crate::a11y::node::related_target,
            portal_owned: crate::a11y::node::portal_owned,
            modal_mask: crate::a11y::node::modal_mask,
            in_tree_visible: crate::a11y::node::in_tree_visible,
            keyed: crate::a11y::node::keyed,
            words: crate::a11y::node::words,
            help_description: crate::a11y::node::help_description,
            virtual_set_pos: crate::a11y::tree::virtual_set_pos,
            caret_active_descendant: crate::a11y::text::caret_active_descendant,
            ..DEFAULT_A11Y
        });
    }

    pub(crate) fn register() {
        // Publish companion sub-table bootstraps strictly before the primary `A11Y_HOOK` bootstrap.
        #[cfg(feature = "text-edit")]
        rune_runtime::runtime::hooks::edit::register_edit_a11y_bootstrap(install_edit_a11y_hooks);
        #[cfg(any(
            not(target_arch = "wasm32"),
            feature = "headless",
            feature = "devtools",
            test,
            feature = "test-helpers",
        ))]
        register_grid_a11y_bootstrap(install_grid_a11y_hooks);
        register_a11y_bootstrap(install_a11y_hooks);
    }
}

/// Registers lazy accessibility hook bootstraps (`EDIT_A11Y_HOOK`, `GRID_A11Y_HOOK`, and
/// `A11Y_HOOK`, with companion sub-tables published strictly before the primary hook) in
/// `rune-runtime`. Idempotent; stores only static `fn()` pointers into `OnceLock` slots so it is
/// safe to invoke from pre-main native constructors.
#[doc(hidden)]
pub fn register_a11y_hooks() {
    #[cfg(any(feature = "a11y-tree", test))]
    a11y_bootstrap::register();
}

/// Registers lazy web runtime hook bootstraps (`STATIC_HTML_SNAPSHOT_HOOK` and `WEB_HOOK`, with
/// the companion static-HTML snapshot sub-table published strictly before the primary hook) in
/// `rune-runtime`. Idempotent; stores only static `fn()` pointers into `OnceLock` slots so it is
/// safe to invoke from pre-main native constructors.
#[doc(hidden)]
pub fn register_web_hooks() {
    #[cfg(any(
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers")
    ))]
    rune_runtime::runtime::web::hooks::register_static_html_snapshot_bootstrap(
        runtime::web::export::snapshot::register_static_html_snapshot_hook,
    );
    rune_runtime::runtime::web::hooks::register_bootstrap(runtime::web::install_web_hooks);
}
