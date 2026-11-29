mod markdown;
mod markdown_blocks_and_highlights;
mod markdown_copy_source;
mod markdown_diff_frame;
mod markdown_find;
mod markdown_hard_breaks;
mod markdown_link_hover;
mod markdown_link_menu;
mod markdown_link_rect;
mod markdown_list_copy;
mod markdown_quote_frame;
mod markdown_select;
mod markdown_stream_tail;
mod markdown_strong_heading_color;
mod markdown_table_card;
mod sibling_roots;
// The integration tests' helpers; this binary uses only some of them.
#[allow(dead_code)]
#[path = "../integration/support.rs"]
mod support;
