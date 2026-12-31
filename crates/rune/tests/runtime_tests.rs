//! Split runtime integration test harness: `runtime::tests` and `runtime::motion`.

include!("runtime_shim/root.rs");

#[doc(hidden)]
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
#[path = "../src/runtime"]
pub mod runtime {
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_paint::runtime::paint;
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_paint::runtime::text_fill;
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use rune_runtime_a11y::runtime::web;
    include!("runtime_shim/runtime_uses.rs");

    mod tests;
    #[doc(hidden)]
    #[path = "."]
    pub mod motion {
        #[allow(unused_imports)]
        use super::*;
        #[allow(unused_imports)]
        pub use rune_runtime::runtime::motion::*;
        #[path = "motion/completion_tests.rs"]
        mod completion_tests;
        #[path = "motion/sequence_end_tests.rs"]
        mod sequence_end_tests;
        #[path = "motion/rest_within_tests.rs"]
        mod rest_within_tests;
        #[path = "motion/shape_links_tests.rs"]
        mod shape_links_tests;
        #[path = "motion/tabular_live_text_tests.rs"]
        mod tabular_live_text_tests;
        #[path = "motion/transition_opacity_motion_tests.rs"]
        mod transition_opacity_motion_tests;
        #[doc(hidden)]
        #[path = "."]
        pub mod content_slide {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::content_slide::*;
            #[path = "motion/content_slide_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod flight_clip {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::runtime::paint::soft_edges::fade_extent;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::flight_clip::*;
            #[path = "motion/flight_clip_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod flights {
            #[allow(unused_imports)]
            use super::launches::{Airborne, LaunchEffect, LaunchPhase, Launched};
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::flights::*;
            #[path = "motion/flights_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod fold_hold {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::fold_hold::*;
            #[path = "motion/fold_hold_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod growth_runs {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::growth::{FoldGlide, GrowTrack};
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::growth_runs::*;
            #[path = "motion/growth_runs_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod landed {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::motion::MotionIntent;
            #[allow(unused_imports)]
            use rune_motion::Intent;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::landed::*;
            #[path = "motion/landed_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod live_latch {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::live_latch::*;
            #[allow(unused_imports)]
            use std::sync::atomic::Ordering;
            #[path = "motion/live_latch_tests.rs"]
            mod tests;
            #[doc(hidden)]
            #[path = "."]
            pub mod latch {
                #[allow(unused_imports)]
                use super::*;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::motion::live_latch::latch::*;
                #[path = "motion/live_latch/latch_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod reorder {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::reorder::*;
            #[path = "row_reorder_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod reveal_phase {
            #[allow(unused_imports)]
            use crate::machine::Effects;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::reveal_phase::*;
            #[path = "motion/reveal_phase_tests.rs"]
            mod unit_tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod rewind {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::rewind::*;
            #[allow(unused_imports)]
            use std::mem::size_of;
            #[path = "motion/rewind_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod timer_wake {
            #[allow(unused_imports)]
            use self::deadlines::KeyedWakeDeadline;
            #[allow(unused_imports)]
            use self::wall::WallWakeState;
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::timer_wake::PreparedUiConsume;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::timer_wake::*;
            #[doc(hidden)]
            #[path = "."]
            pub mod wall {
                #[allow(unused_imports)]
                use crate::clock::{NS_PER_SEC, system_time_to_unix_ns, unix_ns_to_system_time};
                #[allow(unused_imports)]
                use crate::time::SystemTime;
                #[allow(unused_imports)]
                pub use rune_runtime::runtime::motion::timer_wake::wall::*;
                #[allow(unused_imports)]
                use std::time::Duration;
                #[path = "motion/timer_wake/wall_tests.rs"]
                mod tests;
            }
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod tracks {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::tracks::*;
            #[path = "motion/tracks_tests.rs"]
            mod tests;
        }
        #[doc(hidden)]
        #[path = "."]
        pub mod unseen_presence {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use crate::el::Flow;
            #[allow(unused_imports)]
            pub use rune_runtime::runtime::motion::unseen_presence::*;
            #[path = "motion/unseen_presence_tests.rs"]
            mod tests;
        }
    }
}
