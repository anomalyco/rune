//! Minimal stub modules used in debug `--features json` builds when `devtools` is disabled.

#[doc(hidden)]
pub mod motion_gate {
    /// Vertical thumb geometry attached via `El::data` for observer-driven scrollbars.
    #[doc(hidden)]
    pub struct VerticalThumbMetrics {
        pub min_thumb: f32,
        pub device_pixels: f32,
        pub clear_border: f32,
    }

    pub(crate) mod check {
        pub(crate) mod paint {
            use std::sync::Arc;
            use crate::color::Color;

            #[derive(Clone, Debug, PartialEq)]
            pub(crate) struct GlyphProbe {
                pub bounds: [f32; 4],
                pub origins: Arc<[[f32; 2]]>,
            }

            pub(crate) const COLORS: usize = 6;
            pub(crate) const C_FILL: usize = 0;
            pub(crate) const C_BORDER: usize = 1;
            pub(crate) const C_TEXT: usize = 2;
            pub(crate) const C_SHADOW: usize = 3;
            pub(crate) const C_GRADIENT: usize = 4;
            pub(crate) const C_OUTLINE: usize = 5;

            pub(crate) const SIZES: usize = 5;
            pub(crate) const S_RADIUS: usize = 0;
            pub(crate) const S_BORDER: usize = 1;
            pub(crate) const S_BLUR: usize = 2;
            pub(crate) const S_BACKDROP: usize = 3;
            pub(crate) const S_SHADOW: usize = 4;

            #[derive(Clone, Debug, PartialEq)]
            pub(crate) struct Paint {
                pub colors: [Color; COLORS],
                pub sizes: [f32; SIZES],
                pub corners: [f32; 4],
                pub gradient_end: Color,
                pub effect: Option<[f32; 4]>,
                pub image: Option<(u64, u64)>,
                pub rank: u32,
                pub intent: u16,
                pub own_intent: u16,
                pub instant: bool,
                pub at_once: u16,
                pub pointer: [f32; 2],
                pub exact_px: Option<[f32; 4]>,
                pub box_px: Option<[f32; 4]>,
                pub glyph_px: Option<GlyphProbe>,
            }

            pub(crate) fn at_once(_motion: bool, _blur: Option<bool>) -> u16 { 0 }
        }

        #[derive(Clone, Debug, PartialEq)]
        pub(crate) struct FrameMeta {
            pub timestamp_s: f64,
            pub scale: f32,
            pub script_step: Option<String>,
            pub wake_sources: u16,
            pub wake_reason: Option<String>,
            pub wake_deadline_s: Option<f64>,
            pub has_pending_wakes: bool,
            pub animating: bool,
            pub commit_why: u16,
        }

        #[derive(Clone, Copy, Debug)]
        pub(crate) struct NodeMotionProbe {
            pub ancestor_clip: [f32; 4],
            pub eff_opacity: f32,
            pub velocity: [f32; 4],
            pub target_op: f32,
            pub vel_op: f32,
            pub spring_id: u32,
        }

        #[derive(Clone, Debug, PartialEq)]
        pub(crate) struct ScrollSample {
            pub path: String,
            pub offset_y: f32,
            pub max_y: f32,
            pub pinned: bool,
            pub raw_offset_y: f32,
            pub slack_y: f32,
            pub viewport_h: f32,
            pub viewport_rect: [f32; 4],
            pub input_delta_y: f32,
            pub committed_keep_y: f32,
            pub user_scrolling: bool,
            pub painted_thumb: Option<[f32; 4]>,
            pub painted_track: Option<[f32; 4]>,
            pub thumb_spec: Option<(f32, f32, f32)>,
        }
    }
}

pub(crate) mod playground {
    use std::convert::Infallible;
    use std::marker::PhantomData;

    pub(crate) const FILTER: &str = "playground-filter";

    #[doc(hidden)]
    pub struct Playground<S>(Infallible, PhantomData<fn(S)>);

    impl<S> Playground<S> {
        #[inline(always)]
        pub(crate) fn is_enabled(&self) -> bool { match self.0 {} }
        #[inline(always)]
        pub(crate) fn into_never<T>(self) -> T { match self.0 {} }
    }

    pub(crate) struct Live<S> {
        never: Infallible,
        pub(crate) played: u64,
        _s: PhantomData<fn(S)>,
    }

    impl<S: 'static> Live<S> {
        #[inline(always)]
        pub(crate) fn states_ref<'a>(&'a self, _: &'a S) -> crate::states::StatesRef<'a> { match self.never {} }
        #[inline(always)]
        pub(crate) fn view(&self, _: &S, _: fn(&S, &mut crate::Cx<S>) -> crate::El, _: &mut crate::Cx<S>, _: (f32, f32)) -> crate::El { match self.never {} }
        #[inline(always)]
        pub(crate) fn states<'a>(&'a mut self, _: &'a mut S) -> crate::states::States<'a> { match self.never {} }
        #[inline(always)]
        pub(crate) fn key_state<'a>(&'a mut self, _: &'a mut S) -> Option<&'a mut S> { match self.never {} }
        #[inline(always)]
        pub(crate) fn stage_hears(&self, _: &S) -> bool { match self.never {} }
        #[inline(always)]
        pub(crate) fn driver(&self) -> &dyn crate::runtime::driver::PlaygroundDriver { match self.never {} }
        #[inline(always)]
        pub(crate) fn driver_mut(&mut self) -> &mut dyn crate::runtime::driver::PlaygroundDriver { match self.never {} }
        #[inline(always)]
        pub(crate) fn apply(&mut self, _: f64, _: &mut S) -> bool { match self.never {} }
        #[inline(always)]
        pub(crate) fn typing(&self, _: &S) -> bool { match self.never {} }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Region { List, Stage, Side }

    #[derive(Clone, Debug)]
    pub(crate) enum Request { Trigger(char), Replay, Select(usize) }

    pub(crate) enum Nav {
        Pass,
        Stay,
        Request(Request),
        IntoSide,
        IntoStage,
        Filter,
        OutOfSide,
        SideStep(isize),
    }

    pub(crate) enum Moved {
        Give { region: Region, seen: Option<String> },
        Focus { focus: Option<String>, region: Option<Region> },
        Hold(Region),
        Resume { region: Region, back: Option<String> },
        Slot(bool),
    }

    pub(crate) type Attach<S> = fn(&mut crate::Runtime<S>, Option<Playground<S>>, &crate::AppSpec<S>, Option<Option<String>>, Option<String>, bool) -> Result<(), String>;

    #[inline(always)]
    pub(crate) fn call<X: 'static>(view: fn(&X, &mut crate::Cx<X>) -> crate::El, state: &X, cx: &mut crate::Cx<X>) -> crate::El { view(state, cx) }
    #[inline(always)]
    pub(crate) fn is_stage(_key: &str) -> bool { false }
    #[inline(always)]
    pub(crate) fn window_size_for_stage<S: 'static>(_: &crate::Runtime<S>, _: (f32, f32)) -> Option<(f32, f32)> { None }
    #[inline(always)]
    pub(crate) fn stage_element(_: &[crate::ElementInfo], _: &str) -> Option<usize> { None }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn arg(argv: &[String], i: &mut usize) -> Option<String> {
        let name = argv.get(*i + 1).filter(|v| !v.starts_with("--")).cloned();
        if name.is_some() { *i += 1; }
        name
    }

    impl crate::Tx {
        pub(crate) fn close_playground(&mut self) {}
        pub(crate) fn toggle_playground(&mut self) {}
    }
}
