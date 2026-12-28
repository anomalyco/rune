//! Split facade integration test harness: `render::test_suites`, `a11y`, and `a11y_host`.

include!("facade_shim/root.rs");

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[allow(dead_code)]
    #[path = "test_alloc.rs"]
    pub(crate) mod test_alloc;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/render"]
pub mod render {
    include!("facade_shim/render_locks.rs");
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::render::*;
    #[path = "test_suites.rs"]
    pub(crate) mod test_suites;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/a11y"]
pub mod a11y {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_runtime_a11y::a11y::*;
    #[doc(hidden)]
    #[allow(unused_imports)]
    pub use rune_runtime_a11y::a11y_ext;
    #[allow(unused_imports)]
    use self::announcement::MAX_QUEUED_PER_LANE;
    #[allow(unused_imports)]
    use self::config::log;
    #[allow(unused_imports)]
    use crate::a11y_host::macos;
    #[allow(unused_imports)]
    use crate::runtime::Runtime;
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    mod actions_tests;
    mod announce_tests;
    mod aria_tests;
    mod auto_complete_tests;
    mod checked_tests;
    mod config_tests;
    mod covered_tests;
    mod current_tests;
    mod custom_actions_tests;
    mod dump_tests;
    mod help_name_tests;
    mod ios_tests;
    mod labelled_button_tests;
    mod lang_tests;
    mod macos_tests;
    mod perf_tests;
    mod proxy_tests;
    mod role_description_tests;
    mod screen_reader_tests;
    mod semantic_tests;
    mod tests;
    pub(crate) mod tests_support;
    mod text_actions_tests;
    mod tree_tests;
    mod virtual_set_pos_tests;
    #[doc(hidden)]
    #[path = "."]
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
    #[doc(hidden)]
    #[path = "."]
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
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "audit/location_tests.rs"]
        mod location_tests;
    }
    #[doc(hidden)]
    #[path = "."]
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
            #[path = "ios/hit_test_tests.rs"]
            mod hit_test_tests;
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
    #[doc(hidden)]
    #[path = "."]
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
    #[doc(hidden)]
    #[path = "."]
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
        #[path = "text/elided_runs_tests.rs"]
        mod elided_runs_tests;
        #[path = "text/grid_caret_tests.rs"]
        mod grid_caret_tests;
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
    #[doc(hidden)]
    #[path = "."]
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
    #[doc(hidden)]
    #[path = "."]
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
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/a11y_host"]
pub mod a11y_host {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::a11y_host::*;
    #[path = "unix_tests.rs"]
    mod unix_tests;
    #[cfg(all(test, not(target_arch = "wasm32"), feature = "a11y-tree"))]
    #[path = "worker_tests.rs"]
    mod worker_tests;
    #[cfg(any(all(feature = "accessibility", target_os = "macos"), test))]
    #[doc(hidden)]
    #[path = "."]
    pub mod macos {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::a11y_host::macos::*;
        #[doc(hidden)]
        #[path = "."]
        pub mod state {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::a11y_host::macos::state::*;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, Ordering};
            #[allow(unused_imports)]
            use std::sync::{Arc, Mutex, Weak};
            #[allow(unused_imports)]
            use std::time::Duration;
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            use crate::time::Instant;
            #[allow(unused_imports)]
            use crate::a11y::{Inbox, Shared};
            #[path = "macos/state_tests.rs"]
            mod tests;
        }
        #[cfg(all(feature = "accessibility", target_os = "macos"))]
        #[doc(hidden)]
        #[path = "."]
        pub mod app {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_host::a11y_host::macos::app::*;
            #[allow(unused_imports)]
            use std::collections::HashSet;
            #[allow(unused_imports)]
            use std::ffi::{CStr, c_char, c_void};
            #[allow(unused_imports)]
            use std::ptr;
            #[allow(unused_imports)]
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
            #[allow(unused_imports)]
            use std::sync::{Arc, Mutex, OnceLock};
            #[allow(unused_imports)]
            use rune_objc::app_kit::NSApplication;
            #[allow(unused_imports)]
            use rune_objc::foundation::{NSArray, NSNumber, NSThread};
            #[allow(unused_imports)]
            use rune_objc::runtime::{class_addMethod, class_getName, class_getSuperclass, object_getClass};
            #[allow(unused_imports)]
            use rune_objc::{
                AnyObject, BOOL, Class, Imp, NO, NSString, RcBlock, Sel, YES, autoreleasepool, class,
                from_objc_bool, lookup_class, msg_send, msg_send_super, sel,
            };
            #[allow(unused_imports)]
            use crate::a11y::Shared;
            #[allow(unused_imports)]
            use super::state::{AppAxAttr, AppAxRegistry, WindowRegistration};
            #[path = "macos/app_tests.rs"]
            mod tests;
        }
    }
    #[cfg(all(feature = "accessibility", target_os = "windows"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod windows {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::a11y_host::windows::*;
        #[allow(unused_imports)]
        use std::cell::{Cell, RefCell};
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::time::Duration;
        #[allow(unused_imports)]
        use rune_a11y::windows::{HWND, LRESULT};
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        #[allow(unused_imports)]
        use rune_win32::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, IsIconic, WA_INACTIVE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_GETOBJECT,
            WM_KILLFOCUS, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
        };
        #[allow(unused_imports)]
        use winit::platform::windows::{
            Win32A11yHook, Win32HookOutcome, WindowExtWindows, set_hwnd_a11y_hook,
        };
        #[allow(unused_imports)]
        use crate::machine::Effects;
        #[allow(unused_imports)]
        use crate::a11y::{Actions, Activation, Inbox};
        #[path = "windows_tests.rs"]
        mod tests;
        #[path = "windows_pacing_tests.rs"]
        mod pacing_tests;
    }
}
