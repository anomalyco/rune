//! Shared declarative setter macros for `rune-kit-core` overlay and control builders.

/// Generates repetitive builder setters forwarding to fields on `self` (such as `self.core.*`,
/// `self.handlers.*`, `self.headless`, or direct fields), preserving doc comments and signatures.
macro_rules! builder_setters {
    (@one $(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p; self }
    };
    (@one $(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p); self }
    };
    (@one $(#[$m:meta])* [into] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p.into(); self }
    };
    (@one $(#[$m:meta])* [some_into] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p.into()); self }
    };
    (@one $(#[$m:meta])* [rc] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some(::std::rc::Rc::new($p)); self }
    };
    (@one $(#[$m:meta])* [push] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+.push($p); self }
    };
    (@one $(#[$m:meta])* [flag] $f:ident() => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self) -> Self { self.$($path).+ = true; self }
    };
    (@one $(#[$m:meta])* [opt_owned] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p.map(str::to_owned); self }
    };
    (@one $(#[$m:meta])* [max0] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p.max(0.0); self }
    };
    (@one $(#[$m:meta])* [some_max0] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p.max(0.0)); self }
    };
    (@one $(#[$m:meta])* [non_empty] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self {
            let v: String = $p.into();
            self.$($path).+ = (!v.is_empty()).then_some(v);
            self
        }
    };
    (@one $(#[$m:meta])* [call] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = self.$($path).+.$f($p); self }
    };
    (@one $(#[$m:meta])* [call_s($S:ident)] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f<$S: 'static>(mut self, $p: $T) -> Self { self.$($path).+ = self.$($path).+.$f($p); self }
    };
    ($($(#[$meta:meta])* [$($kind:tt)+] $name:ident ($($args:tt)*) => $($path:ident).+;)*) => {
        $(crate::overlays::combobox::builder_setters!(@one $(#[$meta])* [$($kind)+] $name ($($args)*) => $($path).+);)*
    };
}
pub(crate) use builder_setters;

/// Generates `backdrop_blur` and `surface_fill` setters forwarding to a [`crate::overlays::popover::PopupSurface`] field.
macro_rules! popup_surface_setters {
    ($($path:ident).+) => {
        /// Blurs what the window draws behind the popup surface ([`rune::El::backdrop_blur`]),
        /// overriding [`crate::Kit::metrics`]'s `popup_backdrop`. `0.0` turns blur off; negative or
        /// non-finite values clamp to `0.0`.
        pub fn backdrop_blur(mut self, sigma: f32) -> Self { self.$($path).+ = self.$($path).+.backdrop_blur(sigma); self }
        /// Replaces the popup's surface fill colour (for example a translucent tint over
        /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop`.
        pub fn surface_fill(mut self, fill: rune::Color) -> Self { self.$($path).+ = self.$($path).+.surface_fill(fill); self }
    };
}
pub(crate) use popup_surface_setters;

/// Generates `menu_width`, `match_trigger_width`, and `menu_min_width` setters forwarding to a
/// [`crate::overlays::popover::MenuWidth`] field.
macro_rules! menu_width_setters {
    ($($path:ident).+) => {
        /// Explicit width in points for the open popup (clamped to `>= 0.0`; non-finite values
        /// clear it), overriding [`Self::match_trigger_width`] and [`Self::menu_min_width`]
        /// regardless of call order while leaving the trigger's own width unchanged.
        pub fn menu_width(mut self, width: f32) -> Self { self.$($path).+ = self.$($path).+.fixed(width); self }
        /// Matches the open popup's width to the trigger's laid-out width (floored at
        /// [`Self::menu_min_width`] when set and clamped to the viewport bounds), updating when the
        /// trigger resizes. Works with both [`Self::build`] and split [`Self::build_trigger`] /
        /// [`Self::build_overlay`]; overridden by explicit [`Self::menu_width`] regardless of order.
        pub fn match_trigger_width(mut self) -> Self { self.$($path).+ = self.$($path).+.match_trigger(); self }
        /// Minimum width floor in points for the open popup (clamped to `>= 0.0`; non-finite values
        /// clear it). Floors [`Self::match_trigger_width`] (`trigger_w.max(min_w)`); overridden by
        /// explicit [`Self::menu_width`].
        pub fn menu_min_width(mut self, width: f32) -> Self { self.$($path).+ = self.$($path).+.min(width); self }
    };
}
pub(crate) use menu_width_setters;