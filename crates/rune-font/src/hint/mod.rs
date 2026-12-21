//! TrueType v40 (ClearType / subpixel) bytecode hinting interpreter.
//!
//! Pure Rust, zero-external-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`.
//! Executes `fpgm`, `prep`, `cvt `, and per-glyph `glyf` bytecode with FreeType/skrifa v40
//! backward-compatibility semantics (preserving horizontal widths and linear metrics in
//! [`HintMode::Vertical`] and [`HintMode::SmoothLcd`]).

#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod autohint;
#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod blues;
#[cfg(feature = "tt-hinting")]
mod composite;
#[cfg(feature = "tt-hinting")]
mod delta;
#[cfg(feature = "tt-hinting")]
mod exec;
mod gasp;
#[cfg(feature = "tt-hinting")]
mod glyph;
mod math;
#[cfg(feature = "tt-hinting")]
mod misc;
#[cfg(feature = "tt-hinting")]
mod ops_math;
#[cfg(feature = "tt-hinting")]
mod ops_point;
#[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod record;
#[cfg(feature = "tt-hinting")]
mod state;
#[cfg(feature = "tt-hinting")]
mod zone;

#[cfg(not(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown")))))]
#[path = "autohint_stub.rs"]
mod autohint;

#[cfg(feature = "tt-hinting")]
use alloc::vec::Vec;
use core::fmt;

use rune_alloc::SmallVec;

#[cfg(feature = "tt-hinting")]
use crate::be::{i16_at, try_reserve, try_resize_fill, vec_bytes};
use crate::be::{tags, u16_at, u32_at};
use crate::error::FontError;
#[cfg(feature = "tt-hinting")]
use crate::gvar::PHANTOM_POINTS;
use crate::sfnt::FontRef;

pub use autohint::{AutoHintMetrics, BlueZone, MAX_BLUE_ZONES, autohint_points};
pub use gasp::{Gasp, GaspRange, gasp_behavior, gasp_flags};
#[cfg(feature = "tt-hinting")]
pub use glyph::outline_glyph_hinted;
pub use math::{
    F2Dot14, F26Dot6, ONE_14, Point26, PointI32, RoundMode, RoundState, ceil_26, compute_hinted_scale,
    compute_rounded_ppem, div_16dot16, div_26dot6, dot14, floor_26, mul_16dot16, mul_26dot6,
    mul_div, mul_div_no_round, mul14, normalize14, round_26, scale_funit,
};
#[cfg(feature = "tt-hinting")]
pub use misc::getinfo_bits;
#[cfg(feature = "tt-hinting")]
pub use state::{GraphicsState, MAX_CALL_DEPTH, MAX_INSTRUCTIONS, RetainedState, Vm};
#[cfg(feature = "tt-hinting")]
pub use zone::{CoordAxis, DefTable, FuncDef, ON_CURVE, ProgramKind, TOUCH_BOTH, TOUCH_X, TOUCH_Y, Zone, ZoneId};

/// Emits a scaled glyph outline when `tt-hinting` is disabled, delegating to light autohinting if
/// active on `instance` and otherwise emitting unhinted scaled outlines.
#[cfg(not(feature = "tt-hinting"))]
pub fn outline_glyph_hinted(
    font: &FontRef<'_>,
    instance: &HintInstance,
    gid: crate::be::GlyphId,
    scratch: &mut crate::glyf::GlyphScratch,
    sink: &mut dyn crate::outline::OutlineSink,
) -> Result<crate::outline::GlyphMetrics, HintError> {
    #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    if let Some(metrics) = instance.autohint_metrics() {
        return autohint::outline_glyph_autohinted(
            font, instance.ppem(), instance.units_per_em(), instance.coords(), metrics, gid,
            scratch, sink,
        );
    }
    let scale = instance.ppem() / instance.units_per_em().max(1) as f32;
    crate::outline::outline_glyph_scaled_dyn(font, gid, instance.coords(), scale, scratch, sink)
        .map_err(HintError::Font)
}

/// Extra stack slots reserved above `maxp.maxStackElements` (FreeType heuristic).
#[cfg(feature = "tt-hinting")]
const STACK_SLACK: usize = 32;
/// Largest `ppem` accepted so `ppem * 64.0` fits cleanly inside `i32`.
const MAX_PPEM: f32 = 16_777_216.0;

/// TrueType hinting target mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HintMode {
    /// Disable TrueType hinting and emit scaled design outlines.
    None,
    /// TrueType v40 ClearType grayscale / vertical-only hinting (backward-compatibility enabled,
    /// linear horizontal metrics preserved; matches DirectWrite natural mode).
    #[default]
    Vertical,
    /// Full monochrome (bi-level) hinting along both X and Y axes without v40 backward
    /// compatibility.
    Mono,
    /// TrueType v40 horizontal LCD smooth hinting with symmetrical rendering and linear horizontal
    /// metrics preserved.
    SmoothLcd,
    /// Light vertical-only blue-zone and stem autohinting (matching FreeType/skrifa
    /// `Target::Smooth { mode: Light }`), leaving horizontal coordinates and advances untouched.
    AutoLight,
    /// Runs TrueType v40 hinting when the face carries `glyf` outlines with hinting tables,
    /// otherwise falls back to [`Self::AutoLight`].
    AutoFallback,
    /// Runs TrueType v40 horizontal LCD hinting ([`Self::SmoothLcd`]) when the face carries `glyf`
    /// outlines with hinting tables, otherwise falls back to [`Self::AutoLight`] (including on
    /// `CFF`/`CFF2` faces, as `rune-font` does not implement a native PostScript hinter).
    AutoFallbackLcd,
}

impl HintMode {
    /// Returns `true` for smooth / ClearType hinting modes and light autohinting.
    #[inline]
    pub const fn is_smooth(self) -> bool {
        matches!(
            self,
            Self::Vertical
                | Self::SmoothLcd
                | Self::AutoLight
                | Self::AutoFallback
                | Self::AutoFallbackLcd
        )
    }

    /// Returns `true` when horizontal linear metrics are preserved (locking v40 backward
    /// compatibility on).
    #[inline]
    pub const fn preserves_linear_metrics(self) -> bool {
        matches!(
            self,
            Self::Vertical
                | Self::SmoothLcd
                | Self::AutoLight
                | Self::AutoFallback
                | Self::AutoFallbackLcd
        )
    }

    /// Resolves whether v40 backward-compatibility mode is active for a given `instruct_control`
    /// bitmask.
    #[inline]
    pub const fn backward_compatibility(self, instruct_control: u8) -> bool {
        self.preserves_linear_metrics() || (self.is_smooth() && (instruct_control & 0x04) == 0)
    }
}

/// Error returned while initializing or executing the TrueType hinting interpreter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintError {
    Font(FontError),
    UnexpectedEof,
    StackOverflow,
    StackUnderflow,
    CallStackOverflow,
    CallStackUnderflow,
    InstructionBudgetExceeded,
    DivideByZero,
    InvalidJump,
    InvalidZone(i32),
    InvalidCvtIndex(usize),
    InvalidStorageIndex(usize),
    InvalidPointIndex(usize),
    InvalidContourIndex(usize),
    InvalidDefinition(i32),
    TooManyDefinitions,
    DefinitionInGlyphProgram,
    NestedDefinition,
    UnhandledOpcode(u8),
    InvalidStackValue(i32),
    NegativeLoopCounter,
    InvalidPpem,
}

impl From<FontError> for HintError {
    #[inline]
    fn from(err: FontError) -> Self {
        Self::Font(err)
    }
}

impl fmt::Display for HintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Font(e) => fmt::Display::fmt(e, f),
            Self::UnexpectedEof => f.write_str("unexpected end of TrueType bytecode"),
            Self::StackOverflow => f.write_str("TrueType value stack overflow"),
            Self::StackUnderflow => f.write_str("TrueType value stack underflow"),
            Self::CallStackOverflow => f.write_str("TrueType call stack overflow"),
            Self::CallStackUnderflow => f.write_str("TrueType call stack underflow"),
            Self::InstructionBudgetExceeded => {
                f.write_str("TrueType bytecode exceeded instruction or loop budget")
            }
            Self::DivideByZero => f.write_str("TrueType division by zero"),
            Self::InvalidJump => f.write_str("TrueType relative jump out of bounds"),
            Self::InvalidZone(z) => write!(f, "invalid TrueType zone index {z}"),
            Self::InvalidCvtIndex(i) => write!(f, "TrueType CVT index {i} out of bounds"),
            Self::InvalidStorageIndex(i) => write!(f, "TrueType storage index {i} out of bounds"),
            Self::InvalidPointIndex(i) => write!(f, "TrueType point index {i} out of bounds"),
            Self::InvalidContourIndex(i) => write!(f, "TrueType contour index {i} out of bounds"),
            Self::InvalidDefinition(k) => write!(f, "undefined TrueType function or instruction {k}"),
            Self::TooManyDefinitions => f.write_str("too many TrueType function definitions"),
            Self::DefinitionInGlyphProgram => {
                f.write_str("FDEF/IDEF is not permitted inside a glyph program")
            }
            Self::NestedDefinition => f.write_str("nested FDEF/IDEF definition"),
            Self::UnhandledOpcode(op) => write!(f, "unhandled TrueType opcode 0x{op:02X}"),
            Self::InvalidStackValue(v) => write!(f, "invalid TrueType stack argument {v}"),
            Self::NegativeLoopCounter => f.write_str("negative TrueType SLOOP count"),
            Self::InvalidPpem => f.write_str("invalid non-positive or non-finite hinting ppem"),
        }
    }
}

impl core::error::Error for HintError {}

/// Hinting resource limits parsed from `maxp` version 1.0 (zeroed for version 0.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HintLimits {
    pub max_zones: u16,
    pub max_twilight_points: u16,
    pub max_storage: u16,
    pub max_function_defs: u16,
    pub max_instruction_defs: u16,
    pub max_stack_elements: u16,
    pub max_size_of_instructions: u16,
}

impl HintLimits {
    /// Parses `maxp` v1.0 hinting limits from raw `maxp` table bytes.
    pub fn parse_maxp(data: &[u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::MAXP);
        if data.len() < 6 {
            return Err(err);
        }
        let version = u32_at(data, 0).ok_or(err)?;
        if version == 0x0001_0000 && data.len() >= 28 {
            Ok(Self {
                max_zones: u16_at(data, 14).ok_or(err)?,
                max_twilight_points: u16_at(data, 16).ok_or(err)?,
                max_storage: u16_at(data, 18).ok_or(err)?,
                max_function_defs: u16_at(data, 20).ok_or(err)?,
                max_instruction_defs: u16_at(data, 22).ok_or(err)?,
                max_stack_elements: u16_at(data, 24).ok_or(err)?,
                max_size_of_instructions: u16_at(data, 26).ok_or(err)?,
            })
        } else {
            Ok(Self::default())
        }
    }
}

/// Zero-copy view of a font's TrueType hinting tables (`fpgm`, `prep`, `cvt `, `cvar`, and `maxp`
/// limits).
#[derive(Clone, Copy, Debug)]
pub struct HintProgram<'a> {
    pub fpgm: &'a [u8],
    pub prep: &'a [u8],
    pub cvt: &'a [u8],
    pub cvar: &'a [u8],
    pub limits: HintLimits,
    pub units_per_em: u16,
    pub head_flags: u16,
    pub axis_count: u16,
    pub has_glyf: bool,
}

impl<'a> HintProgram<'a> {
    /// Parses TrueType hinting tables and limits from `font`.
    pub fn parse(font: &FontRef<'a>) -> Result<Self, FontError> {
        let head = font.head()?;
        let limits = HintLimits::parse_maxp(font.expect_table(tags::MAXP)?)?;
        let fpgm = font.table_data(tags::FPGM).unwrap_or(&[]);
        let prep = font.table_data(tags::PREP).unwrap_or(&[]);
        let cvt = font.table_data(tags::CVT).unwrap_or(&[]);
        let cvar = font.table_data(tags::CVAR).unwrap_or(&[]);
        let axis_count = match font.gvar()? {
            Some(g) => g.axis_count(),
            None => font.fvar()?.map_or(0, |f| f.axis_count()),
        };
        let has_glyf = font.table_record(tags::GLYF).is_some()
            && font.table_record(tags::LOCA).is_some();
        Ok(Self {
            fpgm,
            prep,
            cvt,
            cvar,
            limits,
            units_per_em: head.units_per_em,
            head_flags: head.flags,
            axis_count,
            has_glyf,
        })
    }

    /// Returns the number of 16-bit Control Value Table entries.
    #[inline]
    pub const fn cvt_len(&self) -> usize {
        self.cvt.len() / 2
    }

    /// Returns `true` when this face contains `glyf` outlines and any TrueType bytecode.
    #[inline]
    pub const fn has_hinting(&self) -> bool {
        self.has_glyf
            && !(self.limits.max_size_of_instructions == 0
                && self.fpgm.is_empty()
                && self.prep.is_empty())
    }
}

/// Returns `true` when `font` contains TrueType `glyf` outlines and embedded bytecode (`fpgm`,
/// `prep`, or glyph instructions), matching FreeType/skrifa's `prefer_interpreter`.
pub fn has_hinting(font: &FontRef<'_>) -> bool {
    if font.table_record(tags::GLYF).is_none() || font.table_record(tags::LOCA).is_none() {
        return false;
    }
    let fpgm_len = font.table_record(tags::FPGM).map_or(0, |r| r.length);
    let prep_len = font.table_record(tags::PREP).map_or(0, |r| r.length);
    let max_ins = font
        .table_data(tags::MAXP)
        .and_then(|d| HintLimits::parse_maxp(d).ok())
        .map_or(0, |l| l.max_size_of_instructions);
    !(max_ins == 0 && fpgm_len == 0 && prep_len == 0)
}

/// Cached per-size TrueType hinting state produced by executing `fpgm` and `prep`.
///
/// Reused immutably across all glyphs of the same face, `ppem`, variation location, and
/// [`HintMode`].
#[derive(Clone, Debug)]
pub struct HintInstance {
    #[cfg(feature = "tt-hinting")]
    pub(crate) fdefs: Vec<FuncDef>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) idefs: Vec<FuncDef>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) cvt: Vec<i32>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) storage: Vec<i32>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) twilight_orig: Vec<Point26>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) twilight_cur: Vec<Point26>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) twilight_tags: Vec<u8>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) retained: RetainedState,
    #[cfg(feature = "tt-hinting")]
    pub(crate) max_stack: usize,
    #[cfg(feature = "tt-hinting")]
    pub(crate) axis_count: u16,
    pub(crate) units_per_em: u16,
    pub(crate) ppem: f32,
    pub(crate) coords: SmallVec<F2Dot14, 8>,
    #[cfg(feature = "tt-hinting")]
    pub(crate) has_glyf: bool,
    #[cfg(feature = "tt-hinting")]
    tables: Option<glyph::HintTables>,
    pub(crate) requested_mode: HintMode,
    #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(crate) autohint: Option<AutoHintMetrics>,
}

impl HintInstance {
    /// Creates a new hinting instance for `font` at `ppem`, normalized `coords`, and `mode`.
    pub fn new(
        font: &FontRef<'_>,
        ppem: f32,
        coords: &[F2Dot14],
        mode: HintMode,
    ) -> Result<Self, HintError> {
        let program = HintProgram::parse(font)?;
        #[cfg(any(feature = "tt-hinting", all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        let mut inst = Self::from_program(&program, ppem, coords, mode)?;
        #[cfg(not(any(feature = "tt-hinting", all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))))]
        let inst = Self::from_program(&program, ppem, coords, mode)?;
        #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        if inst.autohint.is_some() {
            inst.autohint = Some(AutoHintMetrics::from_font(font, ppem, coords));
        }
        #[cfg(feature = "tt-hinting")]
        if inst.has_glyf && !matches!(inst.retained.mode, HintMode::None) && !inst.uses_autohint() {
            inst.tables = glyph::HintTables::from_font(font, coords);
        }
        Ok(inst)
    }

    /// Creates a new hinting instance from a parsed [`HintProgram`].
    pub fn from_program(
        program: &HintProgram<'_>,
        ppem: f32,
        coords: &[F2Dot14],
        mode: HintMode,
    ) -> Result<Self, HintError> {
        if !ppem.is_finite() || ppem <= 0.0 || ppem >= MAX_PPEM {
            return Err(HintError::InvalidPpem);
        }
        let mut owned_coords: SmallVec<F2Dot14, 8> = SmallVec::new();
        owned_coords
            .try_reserve(coords.len())
            .map_err(|_| FontError::OutOfMemory)?;
        owned_coords.extend_from_slice(coords);
        let fallback_auto = cfg!(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))));
        let resolved_mode = match mode {
            HintMode::AutoFallback if cfg!(feature = "tt-hinting") && program.has_hinting() => HintMode::Vertical,
            HintMode::AutoFallbackLcd if cfg!(feature = "tt-hinting") && program.has_hinting() => HintMode::SmoothLcd,
            HintMode::AutoFallback | HintMode::AutoFallbackLcd if fallback_auto => HintMode::AutoLight,
            HintMode::AutoFallback | HintMode::AutoFallbackLcd => HintMode::None,
            other => other,
        };
        #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        if resolved_mode == HintMode::AutoLight {
            return Ok(Self::empty(
                program, ppem, owned_coords, mode, resolved_mode,
                Some(AutoHintMetrics::from_units_per_em(program.units_per_em, ppem)),
            ));
        }
        #[cfg(not(feature = "tt-hinting"))]
        {
            let _ = resolved_mode;
            Ok(Self::empty(program, ppem, owned_coords, mode, HintMode::None, None))
        }
        #[cfg(feature = "tt-hinting")]
        Self::from_program_tt(program, ppem, coords, owned_coords, mode, resolved_mode)
    }

    fn empty(
        program: &HintProgram<'_>,
        ppem: f32,
        coords: SmallVec<F2Dot14, 8>,
        requested_mode: HintMode,
        effective_mode: HintMode,
        autohint: Option<AutoHintMetrics>,
    ) -> Self {
        #[cfg(not(feature = "tt-hinting"))]
        let _ = effective_mode;
        #[cfg(not(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        let _ = autohint;
        Self {
            #[cfg(feature = "tt-hinting")]
            fdefs: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            idefs: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            cvt: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            storage: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            twilight_orig: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            twilight_cur: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            twilight_tags: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            retained: RetainedState::new(effective_mode, 0, 0),
            #[cfg(feature = "tt-hinting")]
            max_stack: 0,
            #[cfg(feature = "tt-hinting")]
            axis_count: program.axis_count,
            units_per_em: program.units_per_em,
            ppem,
            coords,
            #[cfg(feature = "tt-hinting")]
            has_glyf: program.has_glyf,
            #[cfg(feature = "tt-hinting")]
            tables: None,
            requested_mode,
            #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
            autohint,
        }
    }

    #[cfg(feature = "tt-hinting")]
    fn from_program_tt(
        program: &HintProgram<'_>,
        ppem: f32,
        coords: &[F2Dot14],
        owned_coords: SmallVec<F2Dot14, 8>,
        mode: HintMode,
        resolved_mode: HintMode,
    ) -> Result<Self, HintError> {
        if matches!(resolved_mode, HintMode::None | HintMode::AutoLight) || !program.has_glyf {
            let effective = if resolved_mode == HintMode::AutoLight { HintMode::None } else { resolved_mode };
            return Ok(Self::empty(program, ppem, owned_coords, mode, effective, None));
        }

        let scale = compute_hinted_scale(ppem, program.units_per_em, program.head_flags)
            .ok_or(HintError::InvalidPpem)?;
        let r_ppem = compute_rounded_ppem(scale, program.units_per_em);
        let cvt_len = program.cvt_len();
        let mut cvt = Vec::new();
        try_reserve(&mut cvt, cvt_len)?;
        for i in 0..cvt_len {
            let raw = i16_at(program.cvt, i * 2).unwrap_or(0) as i32;
            cvt.push(raw * 64);
        }
        if !program.cvar.is_empty() {
            misc::apply_cvar_deltas(program.cvar, program.axis_count, coords, &mut cvt)?;
        }
        let cvt_scale = scale >> 6;
        for value in &mut cvt {
            *value = mul_16dot16(*value, cvt_scale);
        }

        let mut storage = Vec::new();
        try_resize_fill(&mut storage, program.limits.max_storage as usize, 0)?;
        let mut fdefs = Vec::new();
        try_resize_fill(
            &mut fdefs,
            program.limits.max_function_defs as usize,
            FuncDef::default(),
        )?;
        let mut idefs = Vec::new();
        try_resize_fill(
            &mut idefs,
            program.limits.max_instruction_defs as usize,
            FuncDef::default(),
        )?;
        let tw_len = program
            .limits
            .max_twilight_points
            .saturating_add(PHANTOM_POINTS as u16) as usize;
        let mut twilight = Zone::new();
        twilight.resize_zero(tw_len)?;
        twilight.unscaled.clear();
        copy_into(&mut twilight.contours, &[tw_len.min(u16::MAX as usize) as u16])?;
        let mut glyph = Zone::new();
        let max_stack = (program.limits.max_stack_elements as usize).saturating_add(STACK_SLACK);
        let mut stack = Vec::new();
        try_resize_fill(&mut stack, max_stack, 0)?;

        let retained = {
            let mut vm = Vm::new(
                RetainedState::new(resolved_mode, scale, r_ppem),
                &mut stack,
                &mut cvt,
                &mut storage,
                &mut twilight,
                &mut glyph,
                DefTable::Mut(&mut fdefs),
                DefTable::Mut(&mut idefs),
                &owned_coords,
                program.axis_count,
            );
            vm.graphics.pedantic = false;
            vm.run(ProgramKind::Font, program.fpgm, program.prep, &[], false)?;
            vm.run(ProgramKind::Prep, program.fpgm, program.prep, &[], false)?;
            vm.graphics.retained
        };

        Ok(Self {
            fdefs,
            idefs,
            cvt,
            storage,
            twilight_orig: twilight.orig,
            twilight_cur: twilight.cur,
            twilight_tags: twilight.tags,
            retained,
            max_stack,
            axis_count: program.axis_count,
            units_per_em: program.units_per_em,
            ppem,
            coords: owned_coords,
            has_glyf: true,
            tables: None,
            requested_mode: mode,
            #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
            autohint: None,
        })
    }

    /// Returns the requested [`HintMode`] passed when constructing this instance.
    #[inline]
    pub const fn mode(&self) -> HintMode { self.requested_mode }

    /// Returns the resolved [`HintMode`] after evaluating [`HintMode::AutoFallback`] or
    /// [`HintMode::AutoFallbackLcd`].
    #[inline]
    pub const fn effective_mode(&self) -> HintMode {
        #[cfg(feature = "tt-hinting")]
        { self.retained.mode }
        #[cfg(not(feature = "tt-hinting"))]
        if self.uses_autohint() { HintMode::AutoLight } else { HintMode::None }
    }

    /// Returns `true` when this instance uses light vertical autohinting rather than TrueType
    /// bytecode.
    #[inline]
    pub const fn uses_autohint(&self) -> bool {
        #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        { self.autohint.is_some() }
        #[cfg(not(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        { false }
    }

    /// Returns the cached [`AutoHintMetrics`] when light autohinting is active.
    #[inline]
    pub const fn autohint_metrics(&self) -> Option<&AutoHintMetrics> {
        #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        { self.autohint.as_ref() }
        #[cfg(not(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        { None }
    }

    #[inline]
    pub const fn ppem(&self) -> f32 { self.ppem }

    #[inline]
    pub const fn rounded_ppem(&self) -> i32 {
        #[cfg(feature = "tt-hinting")]
        { self.retained.ppem }
        #[cfg(not(feature = "tt-hinting"))]
        { 0 }
    }

    #[inline]
    pub const fn scale(&self) -> i32 {
        #[cfg(feature = "tt-hinting")]
        { self.retained.scale }
        #[cfg(not(feature = "tt-hinting"))]
        { 0 }
    }

    #[inline]
    pub const fn units_per_em(&self) -> u16 { self.units_per_em }

    #[inline]
    pub fn coords(&self) -> &[F2Dot14] { &self.coords }

    /// Returns `true` when glyph-level bytecode execution is enabled (neither [`HintMode::None`]
    /// nor disabled by `prep` via `INSTCTRL`).
    #[inline]
    pub const fn is_enabled(&self) -> bool {
        #[cfg(feature = "tt-hinting")]
        {
            self.uses_autohint()
                || (self.has_glyf
                    && !matches!(self.retained.mode, HintMode::None)
                    && (self.retained.instruct_control & 1) == 0)
        }
        #[cfg(not(feature = "tt-hinting"))]
        { self.uses_autohint() }
    }

    /// Returns `true` when TrueType v40 backward-compatibility mode is active.
    #[inline]
    pub const fn backward_compatibility(&self) -> bool {
        #[cfg(feature = "tt-hinting")]
        { self.retained.mode.backward_compatibility(self.retained.instruct_control) }
        #[cfg(not(feature = "tt-hinting"))]
        { self.effective_mode().backward_compatibility(0) }
    }

    #[inline]
    pub fn cvt(&self) -> &[i32] {
        #[cfg(feature = "tt-hinting")]
        { &self.cvt }
        #[cfg(not(feature = "tt-hinting"))]
        { &[] }
    }

    #[inline]
    pub fn storage(&self) -> &[i32] {
        #[cfg(feature = "tt-hinting")]
        { &self.storage }
        #[cfg(not(feature = "tt-hinting"))]
        { &[] }
    }

    /// Returns the number of active `FDEF` entries populated by `fpgm`/`prep`.
    #[inline]
    pub fn function_count(&self) -> usize {
        #[cfg(feature = "tt-hinting")]
        { self.fdefs.iter().filter(|d| d.active).count() }
        #[cfg(not(feature = "tt-hinting"))]
        { 0 }
    }
}

/// Reusable scratch storage embedded inside [`crate::glyf::GlyphScratch`] for hinted decoding.
#[derive(Clone, Debug, Default)]
pub(crate) struct HintScratch {
    #[cfg(feature = "tt-hinting")]
    pub out_scaled: Vec<Point26>,
    #[cfg(feature = "tt-hinting")]
    pub out_tags: Vec<u8>,
    #[cfg(feature = "tt-hinting")]
    pub out_contours: Vec<u16>,
    #[cfg(feature = "tt-hinting")]
    pub stack: Vec<i32>,
    #[cfg(feature = "tt-hinting")]
    pub cvt: Vec<i32>,
    #[cfg(feature = "tt-hinting")]
    pub storage: Vec<i32>,
    #[cfg(feature = "tt-hinting")]
    pub twilight: Zone,
    #[cfg(feature = "tt-hinting")]
    pub glyph: Zone,
    #[cfg(feature = "tt-hinting")]
    pub components: Vec<composite::HintComponent>,
    #[cfg(feature = "tt-hinting")]
    pub comp_deltas: Vec<(i32, i32)>,
    #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub auto: autohint::AutoHintScratch,
}

impl HintScratch {
    #[inline]
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "tt-hinting")]
            out_scaled: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            out_tags: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            out_contours: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            stack: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            cvt: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            storage: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            twilight: Zone::new(),
            #[cfg(feature = "tt-hinting")]
            glyph: Zone::new(),
            #[cfg(feature = "tt-hinting")]
            components: Vec::new(),
            #[cfg(feature = "tt-hinting")]
            comp_deltas: Vec::new(),
            #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
            auto: autohint::AutoHintScratch::new(),
        }
    }

    #[cfg(feature = "tt-hinting")]
    pub fn reset(&mut self) {
        self.out_scaled.clear();
        self.out_tags.clear();
        self.out_contours.clear();
        self.components.clear();
        self.comp_deltas.clear();
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        #[cfg(feature = "tt-hinting")]
        let tt = vec_bytes(&self.out_scaled)
            .saturating_add(vec_bytes(&self.out_tags))
            .saturating_add(vec_bytes(&self.out_contours))
            .saturating_add(vec_bytes(&self.stack))
            .saturating_add(vec_bytes(&self.cvt))
            .saturating_add(vec_bytes(&self.storage))
            .saturating_add(self.twilight.allocated_bytes())
            .saturating_add(self.glyph.allocated_bytes())
            .saturating_add(vec_bytes(&self.components))
            .saturating_add(vec_bytes(&self.comp_deltas));
        #[cfg(not(feature = "tt-hinting"))]
        let tt = 0usize;
        #[cfg(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        let auto = self.auto.allocated_bytes();
        #[cfg(not(all(feature = "autohint", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        let auto = 0;
        tt.saturating_add(auto)
    }
}

#[cfg(feature = "tt-hinting")]
#[inline]
pub(crate) fn copy_into<T: Copy>(dst: &mut Vec<T>, src: &[T]) -> Result<(), FontError> {
    dst.clear();
    try_reserve(dst, src.len())?;
    dst.extend_from_slice(src);
    Ok(())
}
