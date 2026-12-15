//! Text selection, links, text marks, field click/caret handling and select-all.
use super::*;

pub(super) mod additive;
pub(super) mod blink;
pub(super) mod caret;
pub(super) mod click;
pub(super) mod drag;
pub(crate) mod field_lines;
pub(crate) mod highlight_reads;
pub(super) mod highlights;
pub(crate) mod host;
pub(crate) mod image_menu;
mod link_decos;
pub(crate) mod link_menu;
pub(super) mod links;
pub(crate) mod lookup;
pub(crate) mod menu;
pub(crate) mod positioned;
pub(super) mod select_all;
pub(crate) mod selectable;
pub(super) mod text_marks;
pub(crate) mod touch_ui;
pub(super) mod visibility;

#[cfg(test)]
mod caret_style_tests;
#[cfg(test)]
mod conceal_tests;
#[cfg(test)]
mod hover_offset_tests;
#[cfg(test)]
mod overlap_tests;
#[cfg(test)]
mod replace_tests;
#[cfg(test)]
mod selection_extend_tests;
