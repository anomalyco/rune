//! Compatibility shim re-exporting [`rune_devtools::playground`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::playground::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::any::Any;
#[cfg(test)]
#[allow(unused_imports)]
use std::rc::Rc;
#[cfg(test)]
#[allow(unused_imports)]
use std::time::Duration;
#[cfg(test)]
#[allow(unused_imports)]
use crate::app::tooling_hooks::ErasedPlayground;
#[cfg(test)]
#[allow(unused_imports)]
use crate::states::{States, StatesRef};
#[cfg(test)]
#[allow(unused_imports)]
use crate::tok::{self, Theme, radius, type_};
#[cfg(test)]
#[allow(unused_imports)]
use crate::{Color, Cx, El, Icon, Key, KeyEvent, OverlaySpec, ScrollSpec, Shortcut, Tx, col, el, icon, row, spacer, text, text_input};
#[cfg(test)]
#[allow(unused_imports)]
use live::{SceneOps, TypedStage};
#[cfg(test)]
#[allow(unused_imports)]
use folds::Folds;
#[cfg(test)]
#[allow(unused_imports)]
use widths::Widths;
#[cfg(test)]
#[allow(unused_imports)]
use stage::{SCROLL_MARGIN, Staged, Trigger, View, trigger, trigger_tx};
#[cfg(test)]
#[allow(unused_imports)]
use story::OwnStory;
#[cfg(test)]
#[allow(unused_imports)]
use time::StageTime;
#[cfg(test)]
#[allow(unused_imports)]
use tree::Row;
#[cfg(test)]
#[path = "playground/tests.rs"]
mod tests;
