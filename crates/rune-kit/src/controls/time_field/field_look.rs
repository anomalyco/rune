//! Shared `FieldLook` builder setters for segmented fields.
//!
//! [`TimeField`](crate::TimeField) and [`DateTimeField`](crate::DateTimeField) store the same
//! nine presentation fields, so their setters are generated here to keep signatures, clamping,
//! and docs identical.

macro_rules! field_look_setters {
    ($($kind:ident),* $(,)?) => {
        $( field_look_setters!(@$kind); )*
    };
    (@label) => {
        /// Accessible name for the control (not drawn; wrap in [`crate::Field`] for a visible
        /// label).
        pub fn label(mut self, label: impl Into<String>) -> Self {
            self.label = Some(label.into());
            self
        }
    };
    (@description) => {
        /// Accessible description for the control (not drawn).
        pub fn description(mut self, description: impl Into<String>) -> Self {
            self.description = Some(description.into());
            self
        }
    };
    (@large) => {
        /// Uses the large field height (`FieldMetrics::large_height`, 32 pt by default).
        pub fn large(mut self) -> Self {
            self.large = true;
            self
        }
    };
    (@text_style) => {
        /// Overrides the control's text style (defaults to `k.ty.ui_compact`).
        pub fn text_style(mut self, style: TextStyle) -> Self {
            self.style = Some(style);
            self
        }
    };
    (@height) => {
        /// Overrides the box height in points (clamped to at least one point).
        pub fn height(mut self, points: f32) -> Self {
            self.height = Some(points.max(1.0));
            self
        }
    };
    (@width) => {
        /// Width in points; pass `None` to fill the parent (such as a [`crate::Field`]).
        pub fn width(mut self, width: Option<f32>) -> Self {
            self.width = width;
            self
        }
    };
    (@plain) => {
        /// Borderless appearance with no fill, shadow, hover tint, or focus outline.
        pub fn plain(mut self) -> Self {
            self.plain = true;
            self
        }
    };
    (@invalid) => {
        /// Marks the field invalid in addition to internal validation.
        pub fn invalid(mut self, invalid: bool) -> Self {
            self.invalid = invalid;
            self
        }
    };
    (@read_only) => {
        /// Keeps focus, caret, and navigation while refusing edits, stepping, and clearing.
        pub fn read_only(mut self, read_only: bool) -> Self {
            self.read_only = read_only;
            self
        }
    };
}

pub(crate) use field_look_setters;
