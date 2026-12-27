//! Lightweight accessibility audit rule identifiers and source locations shared across
//! `rune-core`, `rune-runtime`, `rune-cli`, and external static source checkers.

#![forbid(unsafe_code)]

use core::fmt;

/// Accessibility audit rule checked by `Runtime::a11y_audit`, `Runtime::a11y_audit_with`, and
/// `rune check --a11y`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum A11yAuditRule {
    /// Interactive control role with no computed accessible name (WCAG 4.1.2).
    UnnamedControl,
    /// Focusable node with a non-interactive role, or interactive control role that cannot take focus.
    FocusRoleMismatch,
    /// Enabled visible focusable or pressable hit box smaller than the minimum target size (WCAG 2.5.8).
    SmallTarget,
    /// Visible `Image` node in the accessibility tree with no computed accessible name (WCAG 1.1.1).
    UnnamedImage,
    /// Control whose explicit `.label()` does not contain its visible label words (WCAG 2.5.3).
    LabelInNameMismatch,
    /// Duplicate computed accessible names among focusable siblings in a list or toolbar.
    DuplicateSiblingName,
    /// Text contrast below threshold against the composited solid fill behind it (WCAG 1.4.3, opt-in).
    LowTextContrast,
    /// Control or disclosure whose `El::controls` (`aria-controls`) key does not resolve to a mounted node (opt-in).
    DanglingControls,
}

impl A11yAuditRule {
    /// Every defined [`A11yAuditRule`] in stable bit order.
    pub const ALL: [Self; 8] = [
        Self::UnnamedControl,
        Self::FocusRoleMismatch,
        Self::SmallTarget,
        Self::UnnamedImage,
        Self::LabelInNameMismatch,
        Self::DuplicateSiblingName,
        Self::LowTextContrast,
        Self::DanglingControls,
    ];

    /// Internal bitmask bit used by `A11yAuditOptions`.
    #[doc(hidden)]
    #[inline]
    pub const fn bit(self) -> u8 {
        match self {
            Self::UnnamedControl => 1 << 0,
            Self::FocusRoleMismatch => 1 << 1,
            Self::SmallTarget => 1 << 2,
            Self::UnnamedImage => 1 << 3,
            Self::LabelInNameMismatch => 1 << 4,
            Self::DuplicateSiblingName => 1 << 5,
            Self::LowTextContrast => 1 << 6,
            Self::DanglingControls => 1 << 7,
        }
    }

    /// Stable kebab-case rule slug used in JSON-RPC responses, `rune inspect a11y-audit`, and
    /// `rune check --a11y`.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnnamedControl => "unnamed-control",
            Self::FocusRoleMismatch => "focus-role-mismatch",
            Self::SmallTarget => "small-target",
            Self::UnnamedImage => "unnamed-image",
            Self::LabelInNameMismatch => "label-in-name-mismatch",
            Self::DuplicateSiblingName => "duplicate-sibling-name",
            Self::LowTextContrast => "low-text-contrast",
            Self::DanglingControls => "dangling-controls",
        }
    }

    /// Parses a kebab-case rule slug returned by [`Self::as_str`].
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "unnamed-control" => Some(Self::UnnamedControl),
            "focus-role-mismatch" => Some(Self::FocusRoleMismatch),
            "small-target" => Some(Self::SmallTarget),
            "unnamed-image" => Some(Self::UnnamedImage),
            "label-in-name-mismatch" => Some(Self::LabelInNameMismatch),
            "duplicate-sibling-name" => Some(Self::DuplicateSiblingName),
            "low-text-contrast" => Some(Self::LowTextContrast),
            "dangling-controls" => Some(Self::DanglingControls),
            _ => None,
        }
    }
}

impl fmt::Display for A11yAuditRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Source call site of a keyed element reported by an accessibility audit (1-based line and
/// column, populated in debug-assertion builds from `El::key` / `El::set_key`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct A11ySourceLocation {
    /// Source file path as recorded by [`core::panic::Location::file`].
    pub file: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
}

impl A11ySourceLocation {
    /// Creates a source location from a `file`, 1-based `line`, and 1-based `column`.
    #[inline]
    pub fn new(file: impl Into<String>, line: u32, column: u32) -> Self {
        Self {
            file: file.into(),
            line,
            column,
        }
    }

    /// Copies a [`core::panic::Location`] captured via `#[track_caller]`.
    #[inline]
    pub fn from_panic_location(loc: &core::panic::Location<'_>) -> Self {
        Self {
            file: loc.file().to_owned(),
            line: loc.line(),
            column: loc.column(),
        }
    }
}

impl fmt::Display for A11ySourceLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}
