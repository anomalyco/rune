//! Copyable, lifetime-free JS values ([`Val`]) and heap slot tags ([`SlotKind`]) scoped to a
//! [`super::HostCtx`] call frame.

/// Normalized 48-bit inline token payload with a private inner field so unmasked payloads or
/// reserved internal namespace bits cannot be forged outside [`Val`]'s constructors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TokenBits(u64);

impl TokenBits {
    #[inline]
    pub(crate) const fn raw(self) -> u64 {
        self.0
    }
}

/// Classification of a heap-backed [`Val::Slot`] captured at intern time (O(1) tag check).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Str,
    Object,
    Array,
    Function,
    Bytes,
    Other,
}

/// A live JS value valid within the active [`super::HostCtx`] call frame.
///
/// Primitives and opaque [`Val::Token`] values carry their payload inline with zero JS heap
/// allocation and zero `ValBuf` slot. Heap-backed values carry `(frame_gen, slot_index, SlotKind)`
/// so stale values can never alias another call frame's slots.
#[derive(Clone, Copy, Debug)]
pub enum Val {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    /// An opaque inline token packed into a NaN-boxed 48-bit VM slot.
    ///
    /// Bit 47 is reserved for internal `@rune/ui` handles; public host tokens use the low 47 bits
    /// (`0..=Val::MAX_TOKEN`) via [`Val::token`] and [`Val::try_token`].
    Token(TokenBits),
    Slot(u32, u32, SlotKind),
}

const FULL_TOKEN_MASK: u64 = Val::UI_TOKEN_BIT | Val::MAX_TOKEN;
const TOKEN_OVERLAP: u64 = Val::UI_TOKEN_BIT & Val::MAX_TOKEN;
const _: () = assert!(FULL_TOKEN_MASK == psychoscript::TOKEN_MASK);
const _: () = assert!(TOKEN_OVERLAP == 0);

impl Val {
    pub const UNDEFINED: Val = Val::Undefined;
    pub const NULL: Val = Val::Null;
    /// Bit 47 of the VM's 48-bit token payload, reserved strictly for internal `@rune/ui` handles.
    pub(crate) const UI_TOKEN_BIT: u64 = 1 << 47;
    /// Maximum 47-bit payload storable in a public host token (`(1 << 47) - 1`).
    pub const MAX_TOKEN: u64 = Self::UI_TOKEN_BIT - 1;
    /// Maximum 47-bit payload storable in an internal `@rune/ui` handle (`(1 << 47) - 1`).
    pub(crate) const MAX_UI_HANDLE: u64 = Self::UI_TOKEN_BIT - 1;

    #[inline]
    pub const fn bool(b: bool) -> Self {
        Val::Bool(b)
    }

    #[inline]
    pub const fn num(n: f64) -> Self {
        Val::Num(n)
    }

    /// Constructs an opaque 47-bit host token, masking `payload` to [`Val::MAX_TOKEN`].
    ///
    /// Bit 47 is always cleared so public host tokens can never collide with internal `@rune/ui`
    /// element handles.
    #[inline]
    pub const fn token(payload: u64) -> Self {
        Val::Token(TokenBits(payload & Self::MAX_TOKEN))
    }

    /// Checked version of [`Val::token`]: returns `None` if `payload > Val::MAX_TOKEN`.
    #[inline]
    pub const fn try_token(payload: u64) -> Option<Self> {
        if payload <= Self::MAX_TOKEN {
            Some(Val::Token(TokenBits(payload)))
        } else {
            None
        }
    }

    /// Restores a normalized 48-bit VM token (either a host token or an internal UI handle).
    #[inline]
    pub(crate) const fn from_raw_token(bits: u64) -> Self {
        Val::Token(TokenBits(bits & psychoscript::TOKEN_MASK))
    }

    /// Constructs an internal `@rune/ui` element handle token with bit 47 set.
    #[inline]
    pub(crate) const fn ui_handle(raw_47: u64) -> Self {
        debug_assert!(raw_47 <= Self::MAX_UI_HANDLE);
        Val::Token(TokenBits(
            Self::UI_TOKEN_BIT | (raw_47 & Self::MAX_UI_HANDLE),
        ))
    }

    /// Extracts the 47-bit payload of an internal `@rune/ui` element handle, or `None` for
    /// non-tokens and public host tokens.
    #[inline]
    pub(crate) const fn as_ui_handle(self) -> Option<u64> {
        match self {
            Val::Token(bits) if (bits.0 & Self::UI_TOKEN_BIT) != 0 => {
                Some(bits.0 & Self::MAX_UI_HANDLE)
            }
            _ => None,
        }
    }

    #[inline]
    pub const fn is_undefined(self) -> bool {
        matches!(self, Val::Undefined)
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        matches!(self, Val::Null)
    }

    #[inline]
    pub const fn is_nullish(self) -> bool {
        matches!(self, Val::Undefined | Val::Null)
    }

    /// Whether this value is a public host token (returns `false` for internal UI handles).
    #[inline]
    pub const fn is_token(self) -> bool {
        matches!(self, Val::Token(bits) if (bits.0 & Self::UI_TOKEN_BIT) == 0)
    }

    #[inline]
    pub const fn is_str(self) -> bool {
        matches!(self, Val::Slot(_, _, SlotKind::Str))
    }

    #[inline]
    pub const fn is_obj_ref(self) -> bool {
        matches!(
            self,
            Val::Slot(
                _,
                _,
                SlotKind::Object | SlotKind::Array | SlotKind::Function | SlotKind::Bytes
            )
        )
    }

    #[inline]
    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Val::Bool(b) => Some(b),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_f64(self) -> Option<f64> {
        match self {
            Val::Num(n) => Some(n),
            _ => None,
        }
    }

    /// Returns the 47-bit payload if this value is a public host token, or `None` for non-tokens
    /// and internal UI handles.
    #[inline]
    pub const fn as_token(self) -> Option<u64> {
        match self {
            Val::Token(bits) if (bits.0 & Self::UI_TOKEN_BIT) == 0 => Some(bits.0),
            _ => None,
        }
    }

    #[inline]
    pub fn as_i64(self) -> Option<i64> {
        let n = self.as_f64()?;
        if n.is_finite()
            && n.fract() == 0.0
            && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&n)
        {
            Some(n as i64)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_u32(self) -> Option<u32> {
        let n = self.as_f64()?;
        if n.is_finite() && n.fract() == 0.0 && n >= 0.0 && n <= u32::MAX as f64 {
            Some(n as u32)
        } else {
            None
        }
    }

    #[inline]
    pub fn as_i32(self) -> Option<i32> {
        let n = self.as_f64()?;
        if n.is_finite() && n.fract() == 0.0 && n >= i32::MIN as f64 && n <= i32::MAX as f64 {
            Some(n as i32)
        } else {
            None
        }
    }
}

impl From<bool> for Val {
    #[inline]
    fn from(b: bool) -> Self {
        Val::Bool(b)
    }
}

impl From<f64> for Val {
    #[inline]
    fn from(n: f64) -> Self {
        Val::Num(n)
    }
}

impl From<i32> for Val {
    #[inline]
    fn from(n: i32) -> Self {
        Val::Num(n as f64)
    }
}

impl From<u32> for Val {
    #[inline]
    fn from(n: u32) -> Self {
        Val::Num(n as f64)
    }
}

impl From<i64> for Val {
    #[inline]
    fn from(n: i64) -> Self {
        Val::Num(n as f64)
    }
}

impl From<u64> for Val {
    #[inline]
    fn from(n: u64) -> Self {
        Val::Num(n as f64)
    }
}

impl From<usize> for Val {
    #[inline]
    fn from(n: usize) -> Self {
        Val::Num(n as f64)
    }
}
