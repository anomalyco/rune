//! Active OS keyboard input source and IME conversion mode reported on [`Cx::input_source`] and
//! `Runtime::input_source`, and driven on transitions to `App::on_input_source_change`.

use super::*;
use crate::InputSource;

impl CxCore {
    /// Current host [`InputSource`], recording a lazy read for the view and any enclosing
    /// `memo` / `region` scope.
    #[inline]
    #[doc(hidden)] pub fn input_source(&self) -> InputSource {
        self.input_source_read.set(true);
        crate::memo::read_input_source(&self.input_source_gen, self.input_source_gen.get());
        (*self.input_source).clone()
    }
}

impl<S> Cx<S> {
    /// Current active keyboard input source and IME conversion mode reported by the host OS
    /// ([`InputSource::UNKNOWN`] before the platform monitor reports, on platforms without a
    /// probe, or in headless runs until overridden via `Runtime::set_input_source`).
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read this rebuild automatically
    /// when the active input source or IME conversion mode changes, while unrelated memos and
    /// views that never call this stay cached and do not start an OS watcher.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, InputConversionMode, InputSource, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let src = cx.input_source();
    ///     let key = match src.conversion_mode {
    ///         InputConversionMode::Native => "native",
    ///         InputConversionMode::Alphanumeric => "ascii",
    ///         _ => "unknown",
    ///     };
    ///     el().key(key).size(10.0, 10.0)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.find("unknown").is_some());
    /// rt.set_input_source(
    ///     InputSource::new()
    ///         .with_uses_ime(true)
    ///         .with_conversion_mode(InputConversionMode::Native),
    /// );
    /// rt.frame(1.0 / 60.0);
    /// assert!(rt.find("native").is_some());
    /// ```
    #[inline(always)]
    pub fn input_source(&self) -> InputSource {
        self.core.input_source()
    }
}
