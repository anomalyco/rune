#ifndef RUNE_IOS_VIEW_H
#define RUNE_IOS_VIEW_H

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

// App-defined constructor exported by libios_hello.a.
// Returns a +1 retained RuneView* (UIView*). Must be called on the main thread.
void *ios_hello_create_view(void);

// Built-in Rune iOS lifecycle helpers exported by crate `rune`.
void rune_ios_view_wake(void *view);
void rune_ios_view_pause(void *view);
void rune_ios_view_resume(void *view);
void rune_ios_view_set_keyboard_inset(void *view, float points);
void rune_ios_view_memory_warning(void *view);
void rune_ios_view_scroll_to_top(void *view);
void rune_ios_view_destroy(void *view);
bool rune_ios_open_url(const char *url_utf8);

#ifdef __cplusplus
}
#endif

#endif
