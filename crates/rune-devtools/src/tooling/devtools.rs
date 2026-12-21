//! Zero-sized compile-time stubs for `playground`, `rewind`, `motion_gate`, and
//! `tooling::inspect_socket` in builds compiled without `devtools` (or `wasm32` `devtools` builds
//! without `tooling`/`hot`, where `motion_gate` and `tooling::inspect_socket` stay stubbed).
//!
//! Keeps internal `RuntimeCore` / `AppDriver` / `TxCold` wiring zero-cost and uninhabited without
//! linking `playground` (and its embedded stage `Runtime`), `rewind` (and its embedded capture
//! viewer `Runtime`), or `motion_gate` into lean release binaries.

#![forbid(unsafe_code)]

#[doc(hidden)]
pub mod motion_gate {
    #[doc(hidden)]
    pub use rune_el::runtime_pods::motion_gate::VerticalThumbMetrics;
}

#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
#[doc(hidden)] pub mod rewind {
    /// Uninhabited zero-sized placeholder for `TxCold::rewind` when `devtools` is off.
    #[doc(hidden)] pub use rune_el::rewind::Rewind;
}

#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
#[allow(dead_code)]
#[doc(hidden)] pub mod playground {
    use std::convert::Infallible;
    use std::marker::PhantomData;

    /// Uninhabited zero-sized placeholder for `App::playground` when `devtools` is off.
    #[doc(hidden)] pub struct Playground<S: 'static>(crate::app::tooling_hooks::ErasedPlayground<S>);

    impl<S: 'static> From<Playground<S>> for crate::app::tooling_hooks::ErasedPlayground<S> {
        #[inline(always)]
        fn from(playground: Playground<S>) -> Self {
            playground.0
        }
    }

    // Keep `lib.rs`'s `crate::Playground` and `crate::playground` re-exports consumed in lean
    // builds without touching `lib.rs` ahead of the `rune-devtools` extraction.
    const _: () = {
        assert!(std::mem::size_of::<crate::Playground<()>>() == 0);
        assert!(std::mem::size_of::<crate::playground::Playground<()>>() == 0);
    };

    /// Uninhabited placeholder for `RuntimeHooks::playground` when `devtools` is off.
    /// `Option<Box<Live<S>>>` stays pointer-sized (8 B on 64-bit) and always `None` (never
    /// allocated), while `TxCold::playground` retains an empty `Vec<Request>` of zero-sized
    /// uninhabited elements (zero heap allocation); every `Some` arm in `AppDriver` optimizes
    /// away without instantiating any playground vtable or UI code.
    #[doc(hidden)] pub struct Live<S> {
        never: Infallible,
        _s: PhantomData<fn(S)>,
    }

    impl<S: 'static> Live<S> {
        #[inline(always)]
        #[doc(hidden)] pub fn states_ref<'a>(&'a self, _: &'a S) -> crate::states::StatesRef<'a> {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn view(
            &self,
            _: &S,
            _: fn(&S, &mut crate::Cx<S>) -> crate::El,
            _: &mut crate::Cx<S>,
            _: (f32, f32),
        ) -> crate::El {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn states<'a>(&'a mut self, _: &'a mut S) -> crate::states::States<'a> {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn key_state<'a>(&'a mut self, _: &'a mut S) -> Option<&'a mut S> {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn stage_hears(&self, _: &S) -> bool {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn driver(&self) -> &dyn crate::runtime::driver::PlaygroundDriver {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn driver_mut(&mut self) -> &mut dyn crate::runtime::driver::PlaygroundDriver {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn apply(&mut self, _: f64, _: &mut S) -> bool {
            match self.never {}
        }

        #[inline(always)]
        #[doc(hidden)] pub fn typing(&self, _: &S) -> bool {
            match self.never {}
        }
    }

    #[doc(hidden)] pub enum Moved {}
    #[doc(hidden)] pub enum Nav {}
    #[doc(hidden)] pub enum Region {}

    #[doc(hidden)] pub type Attach<S> = fn(
        &mut crate::Runtime<S>,
        Option<Playground<S>>,
        &crate::AppSpec<S>,
        Option<Option<String>>,
        Option<String>,
        bool,
    ) -> Result<(), String>;

    #[inline(always)]
    #[doc(hidden)] pub fn call<X: 'static>(
        view: fn(&X, &mut crate::Cx<X>) -> crate::El,
        state: &X,
        cx: &mut crate::Cx<X>,
    ) -> crate::El {
        view(state, cx)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_stage(_key: &str) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn window_size_for_stage<S: 'static>(
        _: &crate::Runtime<S>,
        _: (f32, f32),
    ) -> Option<(f32, f32)> {
        None
    }

    #[inline(always)]
    #[doc(hidden)] pub fn stage_element(_: &[crate::ElementInfo], _: &str) -> Option<usize> {
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn arg(argv: &[String], i: &mut usize) -> Option<String> {
        let name = argv.get(*i + 1).filter(|v| !v.starts_with("--")).cloned();
        if name.is_some() {
            *i += 1;
        }
        name
    }
}

#[allow(dead_code)]
#[doc(hidden)] pub mod inspect_socket {
    #[doc(hidden)] pub const TOOLING_DISABLED_ERROR: &str =
        "--inspect-socket requires a debug build with the default rune/json feature or the rune/tooling feature (run with --features rune/tooling)";
    #[doc(hidden)] pub const UNSUPPORTED_PLATFORM_ERROR: &str =
        "--inspect-socket is only supported on Unix (domain socket) and Windows (local named pipe)";

    #[doc(hidden)] pub mod recording {
        use std::path::Path;

        fn has_url_scheme_prefix(raw: &str) -> bool {
            let Some((scheme, _)) = raw.split_once(':') else {
                return false;
            };
            let bytes = scheme.as_bytes();
            bytes.len() >= 2
                && bytes[0].is_ascii_alphabetic()
                && bytes[1..]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        }

        #[doc(hidden)] pub fn ffmpeg_local_output_arg(path: &Path) -> String {
            let raw = path.display().to_string();
            #[cfg(windows)]
            if let Some(rest) = raw.strip_prefix(r"\\?\")
                && rest.len() >= 3
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && &rest.as_bytes()[1..3] == br":\"
            {
                return rest.to_owned();
            }
            if path.is_relative() && !raw.starts_with("./") && !raw.starts_with(".\\") {
                let first = raw.split(['/', '\\']).next().unwrap_or("");
                let needs_prefix = raw.starts_with('-')
                    || has_url_scheme_prefix(&raw)
                    || (!cfg!(windows) && first.contains(':'));
                if needs_prefix {
                    return ["./", raw.as_str()].concat();
                }
            }
            raw
        }
    }
}
