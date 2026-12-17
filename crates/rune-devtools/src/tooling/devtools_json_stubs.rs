//! Minimal stub modules used in debug `--features json` builds when `devtools` is disabled.

#[doc(hidden)]
pub mod motion_gate {
    #[doc(hidden)]
    pub use rune_el::runtime_pods::motion_gate::VerticalThumbMetrics;

    #[allow(unused_imports)]
    #[doc(hidden)] pub mod check {
        #[doc(hidden)] pub mod paint {
            #[doc(hidden)] pub use rune_el::runtime_pods::motion_gate::{
                C_BORDER, C_FILL, C_GRADIENT, C_OUTLINE, C_SHADOW, C_TEXT, COLORS, GlyphProbe,
                Paint, S_BACKDROP, S_BLUR, S_BORDER, S_RADIUS, S_SHADOW, SIZES, at_once,
            };
        }

        #[doc(hidden)] pub use rune_el::runtime_pods::motion_gate::{
            FrameMeta, NodeMotionProbe, ScrollSample,
        };
    }
}

#[doc(hidden)] pub mod playground {
    use std::convert::Infallible;
    use std::marker::PhantomData;

    #[doc(hidden)] pub const FILTER: &str = "playground-filter";

    #[doc(hidden)]
    pub struct Playground<S: 'static>(crate::app::tooling_hooks::ErasedPlayground<S>);

    impl<S: 'static> From<Playground<S>> for crate::app::tooling_hooks::ErasedPlayground<S> {
        #[inline(always)]
        fn from(playground: Playground<S>) -> Self {
            playground.0
        }
    }

    #[doc(hidden)] pub struct Live<S> {
        never: Infallible,
        #[doc(hidden)] pub played: u64,
        _s: PhantomData<fn(S)>,
    }

    impl<S: 'static> Live<S> {
        #[inline(always)]
        #[doc(hidden)] pub fn states_ref<'a>(&'a self, _: &'a S) -> crate::states::StatesRef<'a> { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn view(&self, _: &S, _: fn(&S, &mut crate::Cx<S>) -> crate::El, _: &mut crate::Cx<S>, _: (f32, f32)) -> crate::El { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn states<'a>(&'a mut self, _: &'a mut S) -> crate::states::States<'a> { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn key_state<'a>(&'a mut self, _: &'a mut S) -> Option<&'a mut S> { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn stage_hears(&self, _: &S) -> bool { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn driver(&self) -> &dyn crate::runtime::driver::PlaygroundDriver { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn driver_mut(&mut self) -> &mut dyn crate::runtime::driver::PlaygroundDriver { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn apply(&mut self, _: f64, _: &mut S) -> bool { match self.never {} }
        #[inline(always)]
        #[doc(hidden)] pub fn typing(&self, _: &S) -> bool { match self.never {} }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)] pub enum Region { List, Stage, Side }

    #[doc(hidden)] pub use rune_el::playground::Request;

    #[doc(hidden)] pub enum Nav {
        Pass,
        Stay,
        Request(Request),
        IntoSide,
        IntoStage,
        Filter,
        OutOfSide,
        SideStep(isize),
    }

    #[doc(hidden)] pub enum Moved {
        Give { region: Region, seen: Option<String> },
        Focus { focus: Option<String>, region: Option<Region> },
        Hold(Region),
        Resume { region: Region, back: Option<String> },
        Slot(bool),
    }

    #[doc(hidden)] pub type Attach<S> = fn(&mut crate::Runtime<S>, Option<Playground<S>>, &crate::AppSpec<S>, Option<Option<String>>, Option<String>, bool) -> Result<(), String>;

    #[inline(always)]
    #[doc(hidden)] pub fn call<X: 'static>(view: fn(&X, &mut crate::Cx<X>) -> crate::El, state: &X, cx: &mut crate::Cx<X>) -> crate::El { view(state, cx) }
    #[inline(always)]
    #[doc(hidden)] pub fn is_stage(_key: &str) -> bool { false }
    #[inline(always)]
    #[doc(hidden)] pub fn window_size_for_stage<S: 'static>(_: &crate::Runtime<S>, _: (f32, f32)) -> Option<(f32, f32)> { None }
    #[inline(always)]
    #[doc(hidden)] pub fn stage_element(_: &[crate::ElementInfo], _: &str) -> Option<usize> { None }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn arg(argv: &[String], i: &mut usize) -> Option<String> {
        let name = argv.get(*i + 1).filter(|v| !v.starts_with("--")).cloned();
        if name.is_some() { *i += 1; }
        name
    }

}
