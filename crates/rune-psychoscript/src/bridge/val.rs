//! Copyable, lifetime-free JS values ([`Val`]) and heap slot tags ([`SlotKind`]) scoped to a
//! [`super::HostCtx`] call frame.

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
/// Primitives and 48-bit opaque host [`Val::Token`] values carry their payload inline with zero
/// JS heap allocation and zero `ValBuf` slot. Heap-backed values carry `(frame_gen, slot_index,
/// SlotKind)` so stale values can never alias another call frame's slots.
#[derive(Clone, Copy, Debug)]
pub enum Val {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    /// An opaque 48-bit host token (`<= Val::MAX_TOKEN`), packed inline into a NaN-boxed VM slot.
    Token(u64),
    Slot(u32, u32, SlotKind),
}

impl Val {
    pub const UNDEFINED: Val = Val::Undefined;
    pub const NULL: Val = Val::Null;
    /// Maximum 48-bit payload storable in [`Val::Token`] (`(1 << 48) - 1`).
    pub const MAX_TOKEN: u64 = psychoscript::TOKEN_MASK;

    #[inline]
    pub const fn bool(b: bool) -> Self {
        Val::Bool(b)
    }

    #[inline]
    pub const fn num(n: f64) -> Self {
        Val::Num(n)
    }

    /// Constructs an opaque 48-bit host token, masking `payload` to its low 48 bits.
    #[inline]
    pub const fn token(payload: u64) -> Self {
        Val::Token(payload & Self::MAX_TOKEN)
    }

    /// Checked version of [`Val::token`]: returns `None` if `payload > Val::MAX_TOKEN`.
    #[inline]
    pub const fn try_token(payload: u64) -> Option<Self> {
        if payload <= Self::MAX_TOKEN {
            Some(Val::Token(payload))
        } else {
            None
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

    #[inline]
    pub const fn is_token(self) -> bool {
        matches!(self, Val::Token(_))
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

    #[inline]
    pub const fn as_token(self) -> Option<u64> {
        match self {
            Val::Token(payload) => Some(payload),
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
