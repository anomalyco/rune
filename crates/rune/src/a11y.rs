//! Compatibility shim re-exporting [`rune_runtime_a11y::a11y`] and mounting retained
//! host-integrated unit tests.
//!
//! # Screen-reader presentation
//!
//! Read [`Cx::system_screen_reader`](crate::Cx::system_screen_reader) inside views (and
//! [`Tx::system_screen_reader`](crate::Tx::system_screen_reader) inside handlers) to structure
//! app-level reader-mode transcripts without reacting to non-screen-reader accessibility clients:
//!
//! ```
//! use rune::{Cx, El, Env, Runtime, col, el, text};
//!
//! fn view(_: &(), cx: &mut Cx<()>) -> El {
//!     let reader = cx.system_screen_reader();
//!     cx.reduced_motion(reader || cx.system_reduced_motion());
//!     col()
//!         .role("log")
//!         .child(text("Session").role("heading").level(1))
//!         .child(el().role("article").child(text(if reader { "Plain" } else { "Rich" })))
//! }
//!
//! let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
//! rt.frame(0.0);
//! assert!(!rt.system_screen_reader());
//! rt.set_system_screen_reader(true);
//! assert!(rt.system_screen_reader());
//! ```

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_runtime_a11y::a11y::*;
#[doc(hidden)]
#[allow(unused_imports)]
pub use rune_runtime_a11y::a11y_ext;

#[cfg(test)]
#[allow(unused_imports)]
use self::announcement::MAX_QUEUED_PER_LANE;
#[cfg(test)]
#[allow(unused_imports)]
use self::config::log;
#[cfg(test)]
#[allow(unused_imports)]
use crate::a11y_host::macos;
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::Runtime;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{Arc, Mutex};

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod announce_tests;
#[cfg(test)]
mod aria_tests;
#[cfg(test)]
mod auto_complete_tests;
#[cfg(test)]
mod checked_tests;
#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod covered_tests;
#[cfg(test)]
mod current_tests;
#[cfg(test)]
mod custom_actions_tests;
#[cfg(test)]
mod dump_tests;
#[cfg(test)]
mod help_name_tests;
#[cfg(test)]
mod ios_tests;
#[cfg(test)]
mod lang_tests;
#[cfg(test)]
mod macos_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod proxy_tests;
#[cfg(test)]
mod role_description_tests;
#[cfg(test)]
mod screen_reader_tests;
#[cfg(test)]
mod semantic_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod tests_support;
#[cfg(test)]
mod text_actions_tests;
#[cfg(test)]
mod tree_tests;
#[cfg(test)]
mod virtual_set_pos_tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod actions {
    #[allow(unused_imports)]
    use super::node;
    #[allow(unused_imports)]
    use super::semantic::{QueuedActionFence, SemanticActionFence, SemanticActionRejection};
    #[allow(unused_imports)]
    use super::text;
    #[allow(unused_imports)]
    use super::tree::{self, ROOT, element_id, split_id, sub_link};
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[allow(unused_imports)]
    use crate::runtime::AppDriver;
    #[allow(unused_imports)]
    use crate::runtime::semantic::{SemanticHost, SemanticView};
    #[allow(unused_imports)]
    use rune_a11y::{Action as Ak, ActionData, ActionRequest, NodeId as AkId, ScrollUnit};
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::actions::*;
    #[path = "scroll_actions_snap_tests.rs"]
    mod scroll_snap_tests;
    #[path = "scroll_actions_tests.rs"]
    mod scroll_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod android {
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::android::*;
    #[path = "android/focusable_tests.rs"]
    mod focusable_tests;
    #[path = "android/semantics_tests.rs"]
    mod semantics_tests;
    #[path = "android/throttle_tests.rs"]
    mod throttle_tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod audit {
    #[allow(unused_imports)]
    use super::dump::{computed_name, visible_descendant_text};
    #[allow(unused_imports)]
    use super::node::{in_tree_visible, role as node_role};
    #[allow(unused_imports)]
    use super::roles;
    #[allow(unused_imports)]
    use super::text;
    #[allow(unused_imports)]
    use super::tree::{
        ANNOUNCER, LINE_CLASS, LINES_BOX_CLASS, ROOT, TOOLTIP, accessibility_tree, split_id,
        sub_link,
    };
    #[allow(unused_imports)]
    use crate::runtime::semantic::SemanticView;
    #[allow(unused_imports)]
    use crate::runtime::{HashMap, HashSet};
    #[allow(unused_imports)]
    use rune_a11y::{Action as Ak, Node as AkNode, NodeId as AkId, Role};
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::audit::*;
    #[allow(unused_imports)]
    use std::fmt;
    #[path = "audit/tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod ios {
    #[allow(unused_imports)]
    use crate::a11y::AccessibilityLink;
    #[allow(unused_imports)]
    use crate::a11y::android::throttle::{self, Effect, Event, State};
    #[allow(unused_imports)]
    use crate::a11y::roles;
    #[allow(unused_imports)]
    use crate::a11y::tree::{LINE_CLASS, LINES_BOX_CLASS};
    #[allow(unused_imports)]
    use crate::machine::{Attempt, Seq};
    #[allow(unused_imports)]
    use crate::runtime::RuntimeCore;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    use rune_a11y::{
        Action, ActionRequest, Affine, AriaCurrent, Node, NodeId, Rect, Role, Toggled,
    };
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::ios::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[doc(hidden)]
    #[path = "."]
    pub mod tree {
        #[allow(unused_imports)]
        use super::{
            IosElement, IosFrame, IosNotification, IosUpdateOutcome, scroll_direction_to_action,
        };
        #[allow(unused_imports)]
        use crate::a11y::roles;
        #[allow(unused_imports)]
        use crate::a11y::tree::ANNOUNCER;
        #[allow(unused_imports)]
        use crate::runtime::HashMap;
        #[allow(unused_imports)]
        use rune_a11y::{
            A11yTree, Action, ActionData, ActionRequest, Affine, Node, NodeId, Role, ScrollUnit,
            SharedA11yTree, TreeId,
        };
        #[allow(unused_imports)]
        use rune_a11y::{NoopChangeHandler, TreeUpdate};
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::a11y::ios::tree::*;
        #[path = "ios/tree_tests.rs"]
        mod tree_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod walk {
            #[allow(unused_imports)]
            use super::IosWalker;
            #[allow(unused_imports)]
            use crate::a11y::ios::{
                IosCustomAction, IosElement, IosFrame, IosTraits, traits_for_node,
            };
            #[allow(unused_imports)]
            use crate::a11y::tree::ANNOUNCER;
            #[allow(unused_imports)]
            use rune_a11y::{Action, Live, Node, NodeId, Role};
            #[allow(unused_imports)]
            use rune_core::fx::FxHashSet;
            #[allow(unused_imports)]
            pub use rune_runtime_a11y::a11y::ios::tree::walk::*;
            #[path = "ios/tree/walk_tests.rs"]
            mod walk_tests;
        }
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod roles {
    #[allow(unused_imports)]
    use super::Role;
    #[allow(unused_imports)]
    use crate::*;
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::roles::*;
    #[path = "roles_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod text {
    #[allow(unused_imports)]
    use self::lang::for_each_run;
    #[allow(unused_imports)]
    use super::node;
    #[allow(unused_imports)]
    use super::tree::{
        LINK_BASE, Walk, block_id, element_id, icon_id, line_id, lines_box_id, link_id, round,
    };
    #[allow(unused_imports)]
    use crate::el::{Extract, TextSpec};
    #[allow(unused_imports)]
    use crate::runtime::semantic::SemanticView;
    #[allow(unused_imports)]
    use crate::runtime::{caret_index, text_origin};
    #[allow(unused_imports)]
    use crate::text::TextFlow;
    #[allow(unused_imports)]
    use rune_a11y::{
        Action as Ak, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TextDirection,
        TextPosition, TextSelection,
    };
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::text::*;
    #[allow(unused_imports)]
    use std::borrow::Cow;
    #[path = "text/custom_tests.rs"]
    mod custom_tests;
    #[path = "text/link_runs_tests.rs"]
    mod link_runs_tests;
    #[path = "text/long_field_tests.rs"]
    mod long_field_tests;
    #[path = "text/runs_alloc_tests.rs"]
    mod runs_alloc_tests;
    #[path = "text/spelling_tests.rs"]
    mod spelling_tests;
    #[path = "text/static_runs_tests.rs"]
    mod static_runs_tests;
    #[path = "text/tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod positioned {
        #[allow(unused_imports)]
        use super::runs::Line;
        #[allow(unused_imports)]
        use super::{LINK_BASE, RUN_MAX_BYTES};
        #[allow(unused_imports)]
        use crate::runtime::HashMap;
        #[allow(unused_imports)]
        use crate::runtime::selection::positioned::PositionedTransform;
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::a11y::text::positioned::*;
        #[allow(unused_imports)]
        use rune_text::{PositionedA11yChunk, PositionedText};
        #[allow(unused_imports)]
        use std::cell::RefCell;
        #[allow(unused_imports)]
        use std::collections::VecDeque;
        #[allow(unused_imports)]
        use std::mem::size_of;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[path = "text/positioned_tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod throttle {
    #[allow(unused_imports)]
    use crate::machine::Effects;
    #[allow(unused_imports)]
    use crate::time::Instant;
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::throttle::*;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[path = "throttle_pacing_tests.rs"]
    mod pacing_tests;
    #[path = "throttle_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[doc(hidden)]
#[path = "a11y"]
pub mod tree {
    #[allow(unused_imports)]
    use self::stamp::{Stamp, StampKey};
    #[allow(unused_imports)]
    use super::key_index::{Relations, ResolvedRels};
    #[allow(unused_imports)]
    use super::node;
    #[allow(unused_imports)]
    use super::semantic::SemanticRevision;
    #[allow(unused_imports)]
    use super::text;
    #[allow(unused_imports)]
    use crate::runtime::semantic::{SemanticHost, SemanticView};
    #[allow(unused_imports)]
    use crate::runtime::{AnimSource, CommitWhy, HashMap};
    #[allow(unused_imports)]
    use rune_a11y::{
        Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TreeId, TreeInfo, TreeUpdate,
        UpdateKind,
    };
    #[allow(unused_imports)]
    use rune_motion::NodeId;
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y::tree::*;
    #[path = "tree/cache_tests.rs"]
    mod cache_tests;
    #[path = "tree/shared_tests.rs"]
    mod shared_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod stamp {
        #[allow(unused_imports)]
        use super::super::text;
        #[allow(unused_imports)]
        use super::{A11yTree, hash_str, mix, scroll};
        #[allow(unused_imports)]
        use crate::runtime::Node;
        #[allow(unused_imports)]
        use crate::runtime::semantic::{SemanticHost, SemanticView};
        #[allow(unused_imports)]
        pub use rune_runtime_a11y::a11y::tree::stamp::*;
        #[allow(unused_imports)]
        use std::ops::Range;
        #[path = "tree/stamp_tests.rs"]
        mod tests;
    }
}
