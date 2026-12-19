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
        feature = "accessibility",
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers"),
    ))]
    use rune_motion::NodeId;
    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "accessibility",
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers"),
    ))]
    use rune_runtime::runtime::hooks::grid::{
        GridA11yHooks, register_grid_a11y, register_grid_a11y_bootstrap,
    };
    use rune_runtime::runtime::semantic::SemanticView;
    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "accessibility",
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers"),
    ))]
    use rune_runtime::runtime::semantic::hooks::{
        A11yNodeId, ANNOUNCER, ROOT, TOOLTIP, covered, split_id,
    };
    use rune_runtime::runtime::semantic::hooks::{
        A11yHooks, DEFAULT_A11Y, register_a11y, register_a11y_bootstrap,
    };

    #[cfg(feature = "text-edit")]
    #[cold]
    #[inline(never)]
    fn install_edit_a11y_hooks() {
        use rune_runtime::runtime::hooks::edit::{
            DEFAULT_EDIT_A11Y, EditA11yHooks, register_edit_a11y,
        };

        // Keep `a11y_edit_set_value` on lean `wasm32` so browser-mirror `a11y_value` actions
        // (`A11yAct::SetValue`) still edit focused fields; the remaining slots serve only
        // native AccessKit-style tree walks, spelling, hashing, and fenced actions.
        #[cfg_attr(
            all(
                target_arch = "wasm32",
                not(any(
                    feature = "accessibility",
                    feature = "headless",
                    feature = "devtools",
                    feature = "tooling",
                    test,
                    feature = "test-helpers",
                )),
            ),
            allow(unused_mut)
        )]
        let mut hooks = EditA11yHooks {
            a11y_edit_set_value: crate::a11y::actions::edit_set_value,
            ..DEFAULT_EDIT_A11Y
        };
        #[cfg(any(
            not(target_arch = "wasm32"),
            feature = "accessibility",
            feature = "headless",
            feature = "devtools",
            feature = "tooling",
            any(test, feature = "test-helpers"),
        ))]
        {
            hooks.a11y_edit_replace = crate::a11y::actions::edit_replace;
            hooks.a11y_edit_select = crate::a11y::actions::edit_select;
            hooks.a11y_field_display_misspelled = crate::a11y::text::field_display_misspelled;
            hooks.a11y_field_display_misspelled_in_bands =
                crate::a11y::text::field_display_misspelled_in_bands;
            hooks.a11y_split_lines_for_spelling = crate::a11y::text::split_lines_for_spelling;
            hooks.a11y_split_lines_for_spelling_with =
                crate::a11y::text::split_lines_for_spelling_with;
            hooks.a11y_field_select_bytes = crate::a11y::actions::field_select_bytes_impl;
            hooks.a11y_hash_input_node_print = crate::a11y::node::hash_input_node_print_impl;
            hooks.a11y_hash_input_text = crate::a11y::node::hash_input_text_impl;
            hooks.a11y_field_selection = crate::a11y::text::field_selection_impl;
            hooks.a11y_field_display_selection = crate::a11y::text::field_display_selection_impl;
            hooks.a11y_input_drawn_text = crate::a11y::text::input_drawn_text_impl;
            hooks.a11y_input_drawn_len = crate::a11y::text::input_drawn_len_impl;
            hooks.a11y_input_props = crate::a11y::text::input_props_impl;
            hooks.a11y_uses_long_field = crate::a11y::text::uses_long_field_impl;
            hooks.a11y_long_field_lines_box_print = crate::a11y::text::lines_box_print_impl;
            hooks.a11y_long_field_build_lines_box = crate::a11y::text::build_lines_box_impl;
            hooks.a11y_hash_input_line_cache = crate::a11y::text::hash_input_line_cache_impl;
            hooks.a11y_focused_input_hash = crate::a11y::tree::focused_input_hash_impl;
            hooks.a11y_input_focus_hash = crate::a11y::tree::input_focus_hash_impl;
        }
        register_edit_a11y(hooks);
    }

    #[cfg(any(
        not(target_arch = "wasm32"),
        feature = "accessibility",
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers"),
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
        feature = "accessibility",
        feature = "headless",
        feature = "devtools",
        feature = "tooling",
        any(test, feature = "test-helpers"),
    ))]
    fn resolve_target_node_id_impl(ak_id: A11yNodeId) -> Option<NodeId> {
        if ak_id == ROOT || ak_id == TOOLTIP || ak_id == ANNOUNCER {
            return None;
        }
        Some(split_id(ak_id).0)
    }

    #[cold]
    #[inline(never)]
    fn install_a11y_hooks() {
        // Ensure companion sub-table bootstraps are published before `A11Y_HOOK`.
        #[cfg(feature = "text-edit")]
        rune_runtime::runtime::hooks::edit::register_edit_a11y_bootstrap(install_edit_a11y_hooks);
        #[cfg(any(
            not(target_arch = "wasm32"),
            feature = "accessibility",
            feature = "headless",
            feature = "devtools",
            feature = "tooling",
            any(test, feature = "test-helpers"),
        ))]
        register_grid_a11y_bootstrap(install_grid_a11y_hooks);
        // Lean browser `wasm32` builds populate only the slots read by the web DOM mirror
        // (`runtime::web::a11y`), live commit/input paths, and accessible-name/role queries,
        // leaving native AccessKit-style tree sync/dump/audit/action and iOS text-line slots at
        // `DEFAULT_A11Y` so LTO can dead-strip them.
        #[cfg_attr(
            all(
                target_arch = "wasm32",
                not(any(
                    feature = "accessibility",
                    feature = "headless",
                    feature = "devtools",
                    feature = "tooling",
                    test,
                    feature = "test-helpers",
                )),
            ),
            allow(unused_mut)
        )]
        let mut hooks = A11yHooks {
            verify_queued_fence: crate::a11y::actions::verify_queued_fence,
            action_ancestor: crate::a11y::actions::action_ancestor,
            queue_delegate: crate::a11y::actions::queue_delegate,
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
            help_description: crate::a11y::node::help_description,
            virtual_set_pos: crate::a11y::tree::virtual_set_pos,
            caret_active_descendant: crate::a11y::text::caret_active_descendant,
            with_accessible_name_lookup: with_accessible_name_lookup_impl,
            inline_link_accessible_name: crate::a11y::node::inline_link_accessible_name,
            ..DEFAULT_A11Y
        };
        #[cfg(any(
            not(target_arch = "wasm32"),
            feature = "accessibility",
            feature = "headless",
            feature = "devtools",
            feature = "tooling",
            any(test, feature = "test-helpers"),
        ))]
        {
            hooks.activate = crate::a11y::tree::activate;
            hooks.activation_build_pending = crate::a11y::tree::activation_build_pending;
            hooks.clear_activation_build = crate::a11y::tree::clear_activation_build;
            hooks.deactivate = crate::a11y::tree::deactivate;
            hooks.view_changed = crate::a11y::tree::view_changed;
            hooks.active = crate::a11y::tree::active;
            hooks.urgent = crate::a11y::tree::urgent;
            hooks.changes = crate::a11y::tree::changes;
            hooks.update_with_revision = crate::a11y::tree::update_with_revision;
            hooks.sync_in_place = crate::a11y::tree::sync_in_place;
            hooks.prepare_batch = crate::a11y::tree::prepare_batch;
            hooks.paced_bounds_mode = crate::a11y::paced_bounds_mode;
            hooks.log_enabled = crate::a11y::config::log;
            hooks.accessibility_tree = crate::a11y::tree::accessibility_tree;
            #[cfg(any(feature = "json", any(test, feature = "test-helpers")))]
            {
                hooks.accessibility_json = crate::a11y::tree::accessibility_json;
            }
            hooks.audit = crate::a11y::audit::audit;
            hooks.audit_redacted = crate::a11y::audit::audit_redacted;
            hooks.action = crate::a11y::actions::action;
            hooks.action_fenced = crate::a11y::actions::action_fenced;
            hooks.set_scroll_offset_fenced = crate::a11y::actions::set_scroll_offset_fenced;
            hooks.accessibility_action = crate::a11y::actions::accessibility_action;
            #[cfg(any(
                target_arch = "wasm32",
                feature = "headless",
                any(test, feature = "test-helpers")
            ))]
            {
                hooks.help_name = crate::a11y::node::help_name;
            }
            hooks.text_lines = crate::a11y::text::runs::lines;
            hooks.text_piece_lines = crate::a11y::text::runs::slice::plain_piece_lines;
            hooks.has_text_piece_lines = crate::a11y::text::runs::slice::HAS_TEXT_PIECE_LINES;
            hooks.text_geometry_lines = crate::a11y::text::runs::geometry_lines;
            hooks.resolve_target_node_id = resolve_target_node_id_impl;
            hooks.covered_step = covered::step;
        }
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

    pub(crate) fn register() {
        // Publish companion sub-table bootstraps strictly before the primary `A11Y_HOOK` bootstrap.
        #[cfg(feature = "text-edit")]
        rune_runtime::runtime::hooks::edit::register_edit_a11y_bootstrap(install_edit_a11y_hooks);
        #[cfg(any(
            not(target_arch = "wasm32"),
            feature = "accessibility",
            feature = "headless",
            feature = "devtools",
            feature = "tooling",
            any(test, feature = "test-helpers"),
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
