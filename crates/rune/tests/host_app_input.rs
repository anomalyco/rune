//! Split facade integration test harness: `app`, `frame`, `input`, `el`, `memo`, `text`, and `quit`.

include!("facade_shim/root.rs");

#[cfg(target_os = "macos")]
#[allow(dead_code, unused_macros, unused_imports)]
#[path = "../src/testing.rs"]
pub(crate) mod testing;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/tooling"]
pub mod tooling {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::tooling::*;
    #[allow(dead_code)]
    #[path = "test_alloc.rs"]
    pub(crate) mod test_alloc;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(dead_code)]
    #[path = "test_png.rs"]
    pub(crate) mod test_png;
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
pub mod runtime {
    include!("facade_shim/runtime_reexports.rs");
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/app.rs"]
pub mod app;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/frame.rs"]
pub mod frame;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "facade_shim/input.rs"]
pub mod input;

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/el"]
pub mod el {
    pub use rune_el::el::*;
    mod chain_tests;
    mod focus_tests;
    mod key_tests;
    mod noop_cold_tests;
    mod pool_tests;
    #[path = "."]
    mod t_el_effect {
        #[allow(unused_imports)]
        use rune_el::el::effect::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "effect_tests.rs"]
        mod tests;
    }
    #[path = "."]
    mod t_el_element_info {
        #[allow(unused_imports)]
        use rune_el::el::element_info::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "element_info_tests.rs"]
        mod element_info_inline;
    }
    #[path = "handlers"]
    mod t_el_handlers {
        #[allow(unused_imports)]
        use rune_el::el::handlers::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod erased_extra_tests;
        mod erased_setters_tests;
        mod erased_tests;
        mod handles_tests;
    }
    #[path = "handlers"]
    mod t_el_handlers_drag_drop {
        #[allow(unused_imports)]
        use rune_el::el::handlers::drag_drop::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod erased_drag_tests;
    }
    #[path = "handlers"]
    mod t_el_handlers_observers {
        #[allow(unused_imports)]
        use rune_el::el::handlers::observers::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod erased_observers_tests;
    }
    #[path = "handlers"]
    mod t_el_handlers_text {
        #[allow(unused_imports)]
        use rune_el::el::handlers::text::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod erased_field_tests;
    }
    #[path = "input"]
    mod t_el_input {
        #[allow(unused_imports)]
        use rune_el::el::input::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod pool_tests;
        mod share_tests;
    }
    #[path = "layout"]
    mod t_el_layout {
        #[allow(unused_imports)]
        use rune_el::el::layout::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod reverse_tests;
    }
    #[path = "pills"]
    mod t_el_pills {
        #[allow(unused_imports)]
        use rune_el::el::pills::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod chip_hit_tests;
        mod inline_image_tests;
        mod tests;
    }
    #[path = "pool"]
    mod t_el_pool_recycle {
        #[allow(unused_imports)]
        use rune_el::el::pool::recycle::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod recycle_tests;
    }
    #[path = "."]
    mod t_el_scroll {
        #[allow(unused_imports)]
        use rune_el::el::scroll::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "scroll_tests.rs"]
        mod tests;
    }
    #[path = "."]
    mod t_el_text {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "text_tests.rs"]
        mod tests;
    }
    #[path = "text"]
    mod t_el_text_1 {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod secret_tests;
    }
    #[path = "."]
    mod t_el_text_spec {
        #[allow(unused_imports)]
        use rune_el::el::text_spec::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "text_spec_tests.rs"]
        mod tests;
    }
    #[path = "text_spec"]
    mod t_el_text_spec_style_ref {
        #[allow(unused_imports)]
        use rune_el::el::text_spec::style_ref::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "style_ref_tests.rs"]
        mod style_ref_inline;
    }
    #[path = "text_spec"]
    mod t_el_text_spec_text_str {
        #[allow(unused_imports)]
        use rune_el::el::text_spec::text_str::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "text_str_tests.rs"]
        mod text_str_inline;
    }
    #[path = "tx"]
    mod t_el_tx {
        #[allow(unused_imports)]
        use rune_el::el::tx::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod cold_tests;
        mod test_support_tests;
        mod read_anchors_tests;
        mod tests;
    }
    #[path = "tx"]
    mod t_el_tx_hover {
        #[allow(unused_imports)]
        use rune_el::el::tx::hover::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "hover_tests.rs"]
        mod tests;
    }
    #[path = "tx"]
    mod t_el_tx_pick {
        #[allow(unused_imports)]
        use rune_el::el::tx::pick::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "pick_tests.rs"]
        mod tests;
        #[path = "pick_live_only_tests.rs"]
        mod live_only_tests;
    }
    #[path = "tx"]
    mod t_el_tx_rects {
        #[allow(unused_imports)]
        use rune_el::el::tx::rects::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "rects_tests.rs"]
        mod rects_inline;
    }
    #[path = "virtual_list"]
    mod t_el_virtual_list {
        #[allow(unused_imports)]
        use rune_el::el::virtual_list::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod anchor_tests;
        mod axis_tests;
        mod lazy_resize_edge_tests;
        mod lazy_resize_tests;
        mod packing_tests;
        mod prepend_splice_tests;
        mod rebase_tests;
        mod rekey_tests;
        mod mounted_tests;
        mod sections_tests;
        mod sticky_tests;
    }
    #[path = "."]
    mod t_el_virtual_rows {
        #[allow(unused_imports)]
        use rune_el::el::virtual_rows::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[path = "virtual_rows_tests.rs"]
        mod tests;
        #[path = "virtual_rows_append_tests.rs"]
        mod append_tests;
        #[path = "virtual_rows_heights_tests.rs"]
        mod heights_tests;
        mod erased_virtual_tests;
        #[path = "virtual_rows_key_with_tests.rs"]
        mod key_with_tests;
    }
    #[path = "virtual_rows"]
    mod t_el_virtual_rows_1 {
        #[allow(unused_imports)]
        use rune_el::el::virtual_rows::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        mod row_source_tests;
    }
    #[path = "visuals"]
    mod t_el_visuals {
        #[allow(unused_imports)]
        use rune_el::el::visuals::*;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use rune_core::HashSet;
        #[cfg(all(test, feature = "media"))]
        mod hooks_tests;
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/memo"]
pub mod memo {
    #[allow(unused_imports)]
    use rune_el::memo::key::EntryKey;
    #[allow(unused_imports)]
    use rune_el::el::ElFlags;
    #[allow(unused_imports)]
    use crate::{El, el, col, row, text};
    #[allow(unused_imports)]
    use std::rc::Rc;
    #[allow(unused_imports)]
    use std::hash::{Hash, Hasher};
    #[allow(unused_imports)]
    use crate::runtime::layout_read::LayoutRects;
    pub use rune_el::memo::*;
    #[cfg(all(test, not(target_arch = "wasm32")))]
    mod cold_age_tests;
    mod deferred_tests;
    mod regression_tests;
    mod key_digest_tests;
    mod retained_erased_tests;
    mod retained_move_tests;
    mod retained_regression_tests;
    mod retained_tests;
    mod retention_tests;
    mod tests;
    mod verify_tests;
    mod verify_regression_tests;
    mod built_tests;
    mod vrow_budget_tests;
    #[path = "."]
    mod t_memo_retention {
        #[allow(unused_imports)]
        use rune_el::memo::retention::*;
        #[allow(unused_imports)]
        use rune_el::memo::{Entry, EntryCold};
        #[allow(unused_imports)]
        use rune_el::memo::key::EntryKey;
        #[allow(unused_imports)]
        use crate::*;
        #[allow(unused_imports)]
        use std::rc::Rc;
        #[path = "retention_cascade_tests.rs"]
        mod cascade_tests;
    }
    mod derived_tests {
        use super::*;
        pub(super) fn scope(cache: MemoCache) -> Guard {
            enter(cache, crate::Env::default(), crate::SystemAccent::DEFAULT, false, false, false, 0, true,
                [0; 6], (200.0, 200.0), crate::runtime::ViewportMetrics::from_window_size((200.0, 200.0)), false, false, None, crate::runtime::layout_read::LayoutRects::default())
        }
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/text"]
pub mod text {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::text::*;
    #[path = "measurer_tests.rs"]
    mod measurer_tests;
    #[path = "runtime_tests.rs"]
    mod runtime_tests;
    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "text-compare")))]
    #[doc(hidden)]
    #[path = "."]
    pub mod pixel_compare {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::text::pixel_compare::*;
        #[allow(unused_imports)]
        use std::fmt::Write as _;
        #[allow(unused_imports)]
        use std::path::{Path, PathBuf};
        #[allow(unused_imports)]
        use crate::text::PositionedItem;
        #[allow(unused_imports)]
        use crate::color::{hex, srgb_encode};
        #[allow(unused_imports)]
        use crate::render::{Gpu, NO_CLIP, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
        #[allow(unused_imports)]
        use crate::text::{FontSmoothing, GlyphQuad, TextSystem};
        #[allow(unused_imports)]
        use crate::tok::{Family, TextStyle};
        #[cfg(all(test, target_os = "macos"))]
        #[path = "pixel_compare_tests.rs"]
        mod tests;
    }
}

#[doc(hidden)]
#[allow(hidden_glob_reexports)]
#[path = "../src/quit"]
pub mod quit {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_host::quit::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(unused_imports)]
    use std::sync::{Arc, Mutex};
    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[allow(unsafe_code)]
    #[path = "tests.rs"]
    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod cleanup {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::quit::cleanup::*;
        #[allow(unused_imports)]
        use std::fmt;
        #[allow(unused_imports)]
        use std::sync::Arc;
        #[allow(unused_imports)]
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        #[cfg(all(test, not(target_arch = "wasm32")))]
        #[path = "cleanup_tests.rs"]
        mod tests;
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[path = "."]
    pub mod relaunch {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::quit::relaunch::*;
        #[path = "relaunch_tests.rs"]
        mod tests;
    }
    #[doc(hidden)]
    #[path = "."]
    pub mod request {
        #[allow(unused_imports, ambiguous_glob_reexports)]
        pub use rune_host::quit::request::*;
        #[allow(unused_imports)]
        use super::{After, Loop, QuitReason};
        #[path = "request_tests.rs"]
        mod tests;
    }
}
