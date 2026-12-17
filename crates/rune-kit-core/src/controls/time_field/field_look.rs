//! Shared `FieldLook` builder setters for segmented fields.
//!
//! [`TimeField`](crate::TimeField) and [`DateTimeField`](crate::DateTimeField) store the same
//! nine presentation fields, so their setters are generated here to keep signatures, clamping,
//! and docs identical.

macro_rules! field_look_setters {
    ($($kind:ident),* $(,)?) => {
        $( field_look_setters!(@$kind); )*
    };
    (@label) => { field_look_setters!(@set
        /// Accessible name for the control (not drawn; wrap in [`crate::Field`] for a visible
        /// label).
        label(label: impl Into<String>) label = Some(label.into())); };
    (@description) => { field_look_setters!(@set
        /// Accessible description for the control (not drawn).
        description(description: impl Into<String>) description = Some(description.into())); };
    (@large) => { field_look_setters!(@set
        /// Uses the large field height (`FieldMetrics::large_height`, 32 pt by default).
        large() large = true); };
    (@text_style) => { field_look_setters!(@set
        /// Overrides the control's text style (defaults to `k.ty.ui_compact`).
        text_style(style: TextStyle) style = Some(style)); };
    (@height) => { field_look_setters!(@set
        /// Overrides the box height in points (clamped to at least one point).
        height(points: f32) height = crate::controls::finite_pos(points)); };
    (@width) => { field_look_setters!(@set
        /// Width in points; pass `None` to fill the parent (such as a [`crate::Field`]).
        width(width: Option<f32>) width = width); };
    (@plain) => { field_look_setters!(@set
        /// Borderless appearance with no fill, shadow, hover tint, or focus outline.
        plain() plain = true); };
    (@invalid) => { field_look_setters!(@set
        /// Marks the field invalid in addition to internal validation.
        invalid(invalid: bool) invalid = invalid); };
    (@read_only) => { field_look_setters!(@set
        /// Keeps focus, caret, and navigation while refusing edits, stepping, and clearing.
        read_only(read_only: bool) read_only = read_only); };
    (@set $(#[$doc:meta])* $name:ident($($arg:ident: $ty:ty)?) $field:ident = $value:expr) => {
        $(#[$doc])*
        pub fn $name(mut self, $($arg: $ty)?) -> Self {
            self.$field = $value;
            self
        }
    };
}

pub(crate) use field_look_setters;
