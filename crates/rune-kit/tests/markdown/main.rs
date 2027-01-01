// `Runtime<String>` view function pointers require `fn(&String, &mut Cx<String>) -> El`.
#[allow(clippy::ptr_arg)]
mod markdown;
mod markdown_autolink_code;
#[allow(clippy::ptr_arg)]
mod markdown_blocks_and_highlights;
mod markdown_copy_source;
mod markdown_diff_frame;
mod markdown_find;
mod markdown_hard_breaks;
mod markdown_inline_code_pad;
mod markdown_link_hover;
mod markdown_link_menu;
mod markdown_link_rect;
mod markdown_list_copy;
mod markdown_math_suffix;
mod markdown_missing_image;
mod markdown_quote_frame;
mod markdown_select;
#[allow(clippy::ptr_arg)]
mod markdown_stream_tail;
mod markdown_strong_heading_color;
mod markdown_style_options;
#[allow(clippy::ptr_arg)]
mod markdown_table_card;
mod markdown_table_optimal_outline;
mod markdown_text_links;
mod sibling_roots;
// The integration tests' helpers; this binary uses only some of them.
#[allow(dead_code)]
#[path = "../integration/support.rs"]
mod support;
