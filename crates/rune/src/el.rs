pub use rune_el::el::*;

#[cfg(test)]
mod chain_tests;
#[cfg(test)]
mod focus_tests;
#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod noop_cold_tests;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
#[path = "el"]
mod t_el_effect {
    #[allow(unused_imports)] use rune_el::el::effect::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "effect_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[path = "el"]
mod t_el_element_info {
    #[allow(unused_imports)] use rune_el::el::element_info::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "element_info_tests.rs"]
    mod element_info_inline;
}
#[cfg(test)]
#[path = "el/handlers"]
mod t_el_handlers {
    #[allow(unused_imports)] use rune_el::el::handlers::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod erased_extra_tests;
    #[cfg(test)]
    mod erased_setters_tests;
    #[cfg(test)]
    mod erased_tests;
    #[cfg(test)]
    mod handles_tests;
}
#[cfg(test)]
#[path = "el/handlers"]
mod t_el_handlers_drag_drop {
    #[allow(unused_imports)] use rune_el::el::handlers::drag_drop::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod erased_drag_tests;
}
#[cfg(test)]
#[path = "el/handlers"]
mod t_el_handlers_observers {
    #[allow(unused_imports)] use rune_el::el::handlers::observers::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod erased_observers_tests;
}
#[cfg(test)]
#[path = "el/handlers"]
mod t_el_handlers_text {
    #[allow(unused_imports)] use rune_el::el::handlers::text::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod erased_field_tests;
}
#[cfg(test)]
#[path = "el/input"]
mod t_el_input {
    #[allow(unused_imports)] use rune_el::el::input::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod pool_tests;
    #[cfg(test)]
    mod share_tests;
}
#[cfg(test)]
#[path = "el/layout"]
mod t_el_layout {
    #[allow(unused_imports)] use rune_el::el::layout::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod reverse_tests;
}
#[cfg(test)]
#[path = "el/pills"]
mod t_el_pills {
    #[allow(unused_imports)] use rune_el::el::pills::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod chip_hit_tests;
    #[cfg(test)]
    mod inline_image_tests;
    #[cfg(test)]
    mod tests;
}
#[cfg(test)]
#[path = "el/pool"]
mod t_el_pool_recycle {
    #[allow(unused_imports)] use rune_el::el::pool::recycle::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod recycle_tests;
}
#[cfg(test)]
#[path = "el"]
mod t_el_scroll {
    #[allow(unused_imports)] use rune_el::el::scroll::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "scroll_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[path = "el"]
mod t_el_text {
    #[allow(unused_imports)] use super::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "text_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[path = "el/text"]
mod t_el_text_1 {
    #[allow(unused_imports)] use super::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod secret_tests;
}
#[cfg(test)]
#[path = "el"]
mod t_el_text_spec {
    #[allow(unused_imports)] use rune_el::el::text_spec::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "text_spec_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[path = "el/text_spec"]
mod t_el_text_spec_style_ref {
    #[allow(unused_imports)] use rune_el::el::text_spec::style_ref::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "style_ref_tests.rs"]
    mod style_ref_inline;
}
#[cfg(test)]
#[path = "el/text_spec"]
mod t_el_text_spec_text_str {
    #[allow(unused_imports)] use rune_el::el::text_spec::text_str::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "text_str_tests.rs"]
    mod text_str_inline;
}
#[cfg(test)]
#[path = "el/tx"]
mod t_el_tx {
    #[allow(unused_imports)] use rune_el::el::tx::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod cold_tests;
    #[cfg(test)]
    mod test_support_tests;
    #[cfg(test)]
    mod read_anchors_tests;
    #[cfg(test)]
    mod tests;
}
#[cfg(test)]
#[path = "el/tx"]
mod t_el_tx_hover {
    #[allow(unused_imports)] use rune_el::el::tx::hover::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "hover_tests.rs"]
    mod tests;
}
#[cfg(test)]
#[path = "el/tx"]
mod t_el_tx_pick {
    #[allow(unused_imports)] use rune_el::el::tx::pick::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "pick_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "pick_live_only_tests.rs"]
    mod live_only_tests;
}
#[cfg(test)]
#[path = "el/tx"]
mod t_el_tx_rects {
    #[allow(unused_imports)] use rune_el::el::tx::rects::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "rects_tests.rs"]
    mod rects_inline;
}
#[cfg(test)]
#[path = "el/virtual_list"]
mod t_el_virtual_list {
    #[allow(unused_imports)] use rune_el::el::virtual_list::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod anchor_tests;
    #[cfg(test)]
    mod axis_tests;
    #[cfg(test)]
    mod lazy_resize_edge_tests;
    #[cfg(test)]
    mod lazy_resize_tests;
    #[cfg(test)]
    mod packing_tests;
    #[cfg(test)]
    mod prepend_splice_tests;
    #[cfg(test)]
    mod rebase_tests;
    #[cfg(test)]
    mod rekey_tests;
    #[cfg(test)]
    mod mounted_tests;
    #[cfg(test)]
    mod sections_tests;
    #[cfg(test)]
    mod sticky_tests;
}
#[cfg(test)]
#[path = "el"]
mod t_el_virtual_rows {
    #[allow(unused_imports)] use rune_el::el::virtual_rows::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    #[path = "virtual_rows_tests.rs"]
    mod tests;
    #[cfg(test)]
    #[path = "virtual_rows_append_tests.rs"]
    mod append_tests;
    #[cfg(test)]
    #[path = "virtual_rows_heights_tests.rs"]
    mod heights_tests;
    #[cfg(test)]
    mod erased_virtual_tests;
    #[cfg(test)]
    #[path = "virtual_rows_key_with_tests.rs"]
    mod key_with_tests;
}
#[cfg(test)]
#[path = "el/virtual_rows"]
mod t_el_virtual_rows_1 {
    #[allow(unused_imports)] use rune_el::el::virtual_rows::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(test)]
    mod row_source_tests;
}
#[cfg(test)]
#[path = "el/visuals"]
mod t_el_visuals {
    #[allow(unused_imports)] use rune_el::el::visuals::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    #[allow(unused_imports)] use std::fmt;
    #[allow(unused_imports)] use rune_core::HashSet;
    #[cfg(all(test, feature = "media"))]
    mod hooks_tests;
}
