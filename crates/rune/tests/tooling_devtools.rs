//! Split facade integration test harness: `tooling`, `motion_gate`, `playground`, `rewind`, and `hot`.

include!("facade_shim/root.rs");

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[cfg(any(
        not(all(target_arch = "wasm32", not(feature = "tooling"))),
        feature = "devtools",
        all(debug_assertions, feature = "json"),
        test,
        ))]
    #[allow(unused_imports)]
    use std::path::PathBuf;
    #[cfg(any(feature = "json", target_arch = "wasm32", test))]
    #[allow(unused_imports)]
    use rune_json::Value;
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[allow(unused_imports)]
    use crate::edit::KeyEvent;
    #[allow(unused_imports)]
    use crate::el::El;
    #[cfg(all(test, not(all(target_arch = "wasm32", not(feature = "tooling")))))]
    #[allow(unused_imports)]
    use crate::el::Tx;
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[allow(unused_imports)]
    use crate::runtime::Env;
    #[allow(unused_imports)]
    use crate::runtime::{Cx, Runtime};
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[allow(unused_imports)]
    use {crate::edit::{Key, Mods}, crate::render::write_png, crate::runtime::RuntimeCore, rune_json::json};
    #[allow(unused_imports)]
    use crate::app::flags;
    #[allow(unused_imports)]
    use script::parse_script;
    #[cfg(any(feature = "tooling", feature = "devtools", test))]
    #[allow(unused_imports)]
    use trace::r2;
    include!("../src/tooling/parser_tests.rs");
    include!("facade_shim/tooling_devtools_1.rs");
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/motion_gate"]
pub mod motion_gate {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::motion_gate::*;
    #[allow(unused_imports)]
    use rune_runtime_paint::paint_ext::PaintProbeCoreExt as _;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use crate::{ElementInfo, Runtime};
    #[path = "tests.rs"]
    mod tests;
    #[path = "loop_tests.rs"]
    mod loop_tests;
    #[path = "paint_tests.rs"]
    mod paint_tests;
    #[path = "spring_none_tests.rs"]
    mod spring_none_tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod check {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::motion_gate::check::*;
        #[allow(unused_imports)]
        use std::collections::{HashMap, HashSet};
        #[allow(unused_imports)]
        use std::fmt::{self, Write as _};
        #[allow(unused_imports)]
        use paint::Paint;
        #[path = "check/detectors_tests.rs"]
        mod detectors_tests;
        #[path = "check_tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod jitter {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_devtools::motion_gate::check::jitter::*;
            #[allow(unused_imports)]
            use std::collections::HashSet;
            #[allow(unused_imports)]
            use std::sync::Arc;
            #[allow(unused_imports)]
            use super::paint::{GlyphProbe, Paint};
            #[allow(unused_imports)]
            use super::{
                EXITING, Finding, LIVE, Recording, SCROLLING, Snap, TEXT, Track, VIRTUAL, paint, painted, rule,
                seen, short, user_input_between,
            };
            #[path = "check/jitter_tests.rs"]
            mod tests;
        }
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/playground"]
pub mod playground {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::playground::*;
    #[allow(unused_imports)]
    use std::any::Any;
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[allow(unused_imports)]
    use std::time::Duration;
    #[allow(unused_imports)]
    use crate::app::tooling_hooks::ErasedPlayground;
    #[allow(unused_imports)]
    use crate::states::{States, StatesRef};
    #[allow(unused_imports)]
    use crate::tok::{self, Theme, radius, type_};
    #[allow(unused_imports)]
    use crate::{Color, Cx, El, Icon, Key, KeyEvent, OverlaySpec, ScrollSpec, Shortcut, Tx, col, el, icon, row, spacer, text, text_input};
    #[allow(unused_imports)]
    use live::{SceneOps, TypedStage};
    #[allow(unused_imports)]
    use folds::Folds;
    #[allow(unused_imports)]
    use widths::Widths;
    #[allow(unused_imports)]
    use stage::{SCROLL_MARGIN, Staged, Trigger, View, trigger, trigger_tx};
    #[allow(unused_imports)]
    use story::OwnStory;
    #[allow(unused_imports)]
    use time::StageTime;
    #[allow(unused_imports)]
    use tree::Row;
    #[path = "tests.rs"]
    mod tests;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/rewind"]
pub mod rewind {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::rewind::*;
    #[allow(unused_imports)]
    use rune_el::rewind::bundle;
    #[allow(unused_imports)]
    use rune_el::rewind::clip;
    #[allow(unused_imports)]
    use rune_el::rewind::tape;
    #[path = "budget_tests.rs"]
    mod budget_tests;
    #[path = "fast_tests.rs"]
    mod fast_tests;
    #[path = "ring_tests.rs"]
    mod ring_tests;
    #[path = "tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod capture {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::rewind::capture::*;
        #[allow(unused_imports)]
        use std::fmt;
        #[path = "capture/encode_tests.rs"]
        mod encode_tests;
        #[path = "capture/decode/scan_tests.rs"]
        mod scan_tests;
        #[path = "capture/tests.rs"]
        mod tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod viewer {
            #[allow(unused_imports, ambiguous_glob_reexports)]
            pub use rune_devtools::rewind::capture::viewer::*;
            #[allow(unused_imports)]
            use crate::edit::{Key, KeyEvent};
            #[allow(unused_imports)]
            use crate::el::Phase;
            #[allow(unused_imports)]
            use crate::machine::{Effects, Seq};
            #[allow(unused_imports)]
            use crate::tok::{self, radius, type_};
            #[allow(unused_imports)]
            use crate::{Color, El, Tx, col, row, spacer, text};
            #[allow(unused_imports)]
            use super::Runecap;
            #[allow(unused_imports)]
            use stage_view::{jump_color, moved_color, selected_color};
            #[allow(unused_imports)]
            use timeline_view::small_btn;
            #[path = "capture/viewer/index_tests.rs"]
            mod index_tests;
            #[path = "capture/viewer/tests.rs"]
            mod tests;
        }
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod replay {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_devtools::rewind::replay::*;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_json::{Value, json};
        #[allow(unused_imports)]
        use crate::el::{El, Tx};
        #[allow(unused_imports)]
        use crate::rewind::capture::{
            CaptureIdTable, PrivacyPolicy, SemanticDivergence, SemanticSnapshot, first_semantic_divergence,
            snapshot_semantic_core,
        };
        #[allow(unused_imports)]
        use crate::runtime::{Cx, Env, Runtime};
        #[path = "replay_tests.rs"]
        mod tests;
    }
}

#[cfg(feature = "hot")]
#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src"]
pub mod hot {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::hot::*;
    #[allow(unused_imports)]
    use std::any::Any;
    #[allow(unused_imports)]
    use std::path::Path;
    #[allow(unused_imports)]
    use std::sync::Arc;
    #[allow(unused_imports)]
    use std::sync::atomic::{AtomicU64, Ordering};
    #[allow(unused_imports)]
    use std::time::{Duration, UNIX_EPOCH};
    #[allow(unused_imports)]
    use rune_json::{Value, json};
    #[allow(unused_imports)]
    use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
    #[allow(unused_imports)]
    use crate::runtime::Waker;
    #[allow(unused_imports)]
    use crate::runtime::hot::ENABLED;
    #[allow(unused_imports)]
    use crate::runtime::hot::atomic_write;
    #[allow(unused_imports)]
    use crate::runtime::{AppDriver, Env, RuntimeCore};
    #[allow(unused_imports)]
    use crate::tooling::{AppSpec, Args, path_error, runtime_for_configured, tree_json_core};
    #[path = "hot_tests.rs"]
    mod tests;
}
