//! Timing and stage hook stubs matching `crate::profile` when `text-full` is disabled.

pub type Token = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextStage {
    Shape,
    GlyphAtlas,
    Warm,
    SystemFallback,
}

#[doc(hidden)]
pub fn set_text_phase_hooks(_enter: fn() -> Token, _exit: fn(Token)) {}

#[doc(hidden)]
pub fn set_text_stage_hooks(_enter: fn(TextStage) -> Token, _exit: fn(TextStage, Token)) {}
