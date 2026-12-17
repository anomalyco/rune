//! Compatibility shim re-exporting [`rune_devtools::motion_gate`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::motion_gate::*;
#[cfg(test)]
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::PaintProbeCoreExt as _;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[allow(unused_imports)]
use crate::{ElementInfo, Runtime};
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
#[path = "loop_tests.rs"]
mod loop_tests;
#[cfg(test)]
#[path = "paint_tests.rs"]
mod paint_tests;
#[cfg(test)]
#[path = "spring_none_tests.rs"]
mod spring_none_tests;
#[cfg(test)]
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
    #[cfg(test)]
    #[path = "check/detectors_tests.rs"]
    mod detectors_tests;
    #[cfg(test)]
    #[path = "check_tests.rs"]
    mod tests;
    #[cfg(test)]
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
        #[cfg(test)]
        #[path = "check/jitter_tests.rs"]
        mod tests;
    }
}
