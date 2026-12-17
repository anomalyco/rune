//! Compatibility shim re-exporting [`rune_devtools::rewind`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::rewind::*;
#[cfg(test)]
#[allow(unused_imports)]
use rune_el::rewind::bundle;
#[cfg(test)]
#[allow(unused_imports)]
use rune_el::rewind::clip;
#[cfg(test)]
#[allow(unused_imports)]
use rune_el::rewind::tape;
#[cfg(test)]
#[path = "budget_tests.rs"]
mod budget_tests;
#[cfg(test)]
#[path = "fast_tests.rs"]
mod fast_tests;
#[cfg(test)]
#[path = "ring_tests.rs"]
mod ring_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
#[doc(hidden)]
#[path = "."]
pub mod capture {
    #[allow(unused_imports, ambiguous_glob_reexports)]
    pub use rune_devtools::rewind::capture::*;
    #[allow(unused_imports)]
    use std::fmt;
    #[cfg(test)]
    #[path = "capture/encode_tests.rs"]
    mod encode_tests;
    #[cfg(test)]
    #[path = "capture/decode/scan_tests.rs"]
    mod scan_tests;
    #[cfg(test)]
    #[path = "capture/tests.rs"]
    mod tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "capture/viewer/index_tests.rs"]
        mod index_tests;
        #[cfg(test)]
        #[path = "capture/viewer/tests.rs"]
        mod tests;
    }
}
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "replay_tests.rs"]
    mod tests;
}
