//! A scroll bar over a vertical scroll viewport's end edge, its right or, right to left
//! ([`rune::El::dir`]), its left (or, [`ScrollBarStyle::horizontal`], along a sideways viewport's
//! bottom edge, its thumb starting at the right right to left): a thin thumb that shows how far
//! it has scrolled while its content overflows. It follows the system "Show scroll bars"
//! preference ([`rune::ScrollBars`]): always shown when overflowing under `Always` (or `Automatic`
//! with a mouse), and overlaid while scrolling then faded out at rest under `WhenScrolling` (or
//! `Automatic` with a trackpad, and always on iOS). Dragging the thumb scrolls it, and pressing
//! the track above or below pages toward the press, again and again while it's held, or jumps
//! there under the "Click in the scroll bar to" preference ([`rune::system_scroller_jumps`];
//! Shift-click on Windows and [`ScrollBarStyle::windows`], Option-click elsewhere, does the
//! other). A wheel over the bar scrolls the viewport it follows, as a
//! browser's scrollbar belongs to its scroller. When the content grows or shrinks the thumb glides
//! to its new length. All of it runs through live values, so scrolling and hovering never rebuild
//! the view (in debug builds, Rune's periodic `Tx::live_only` self-check still commits once every
//! quarter second unless `Runtime::check_live_only(false)` is set; release builds never check).
//! [`ScrollBarStyle`] sets the thumb's colour and width, at rest and under the pointer.

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::panic::Location;
use std::rc::Rc;

#[cfg(test)]
use rune::{Color, ScrollPos};
use rune::{El, col, el};

use crate::Kit;

mod bar;
mod pose_chrome;
mod press;
mod reach;
mod style;
mod visibility;

use bar::*;
pub use style::ScrollBarStyle;
use style::*;

/// Opts any scroll viewport ([`El::scroll`], [`El::scroll_x`], [`El::scroll_xy`]) into
/// `rune-kit` scroll bars in one call: `viewport.scroll_bar(&k)`, `viewport.scroll_bars_xy(&k)`
/// (or `k.scroll_bar(viewport)`).
///
/// The wrapper takes the viewport's outer sizing and placement so it drops straight into the
/// parent layout, keeps the viewport's key and existing [`El::on_scroll_offset`] handler, and
/// drives the indicator through live values with zero view commits per scroll or hover frame
/// (disable Rune's debug-only self-check with `Runtime::check_live_only(false)` in tests that
/// count commits; release builds never check). The thumb
/// widens while the pointer is over the bar, and the pointer at the right edge brings up an
/// overlay bar. A clip or fade set on what it returns (`clip_fade_linear`) reaches the viewport,
/// and the bar draws whole above it.
pub trait ScrollBar {
    #[track_caller]
    fn scroll_bar(self, k: &Kit) -> El;

    /// [`ScrollBar::scroll_bar`] with the thumb drawn in `style`.
    #[track_caller]
    fn scroll_bar_styled(self, style: ScrollBarStyle) -> El;

    /// Attaches both a vertical scroll bar (end edge) and a horizontal scroll bar (bottom edge)
    /// to an [`El::scroll_xy`] viewport using [`ScrollBarStyle::from_kit`]. Both follow
    /// [`rune::system_scroll_bars`] and leave the bottom-end corner clear when both axes overflow,
    /// with zero view commits per scroll frame. Custom implementors inherit a default fallback to
    /// [`ScrollBar::scroll_bar`].
    ///
    /// ```
    /// # use rune::col;
    /// # use rune_kit_core::{Kit, ScrollBar};
    /// # let k = Kit::neutral(true);
    /// # let wide_tall_content = col();
    /// # let _ =
    /// col().key("canvas").w_full().grow(1.0).min_h(0.0)
    ///     .scroll_xy()
    ///     .child(wide_tall_content)
    ///     .scroll_bars_xy(&k)
    /// # ;
    /// ```
    #[track_caller]
    fn scroll_bars_xy(self, k: &Kit) -> El
    where
        Self: Sized,
    {
        self.scroll_bar(k)
    }

    /// [`ScrollBar::scroll_bars_xy`] with explicit vertical and horizontal styles. `vertical` is
    /// always placed on the vertical end edge and `horizontal` along the bottom edge (calling
    /// [`ScrollBarStyle::horizontal`] on `horizontal` is optional). Custom implementors inherit a
    /// default fallback to [`ScrollBar::scroll_bar_styled`] with `vertical`.
    ///
    /// ```
    /// # use rune::col;
    /// # use rune_kit_core::{Kit, ScrollBar, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// # let wide_tall_content = col();
    /// let style = ScrollBarStyle::native(k.c.border_muted, k.c.border_strong).inside().always_visible();
    /// # let _ =
    /// col().key("canvas").w_full().grow(1.0).min_h(0.0)
    ///     .scroll_xy()
    ///     .child(wide_tall_content)
    ///     .scroll_bars_xy_styled(style, style.horizontal())
    /// # ;
    /// ```
    #[track_caller]
    fn scroll_bars_xy_styled(self, vertical: ScrollBarStyle, _horizontal: ScrollBarStyle) -> El
    where
        Self: Sized,
    {
        self.scroll_bar_styled(vertical)
    }

    /// Makes this element the hover target of the scroll bar on the viewport keyed
    /// `viewport_key`: while the pointer is anywhere over it, children included, that overlay
    /// bar shows as it does with the pointer over its own area. Pair it with
    /// [`ScrollBarStyle::hover_target`] on the bar. Any hover handler the element has keeps
    /// running.
    ///
    /// ```
    /// # use rune::{col, el};
    /// # use rune_kit_core::{Kit, ScrollBar, ScrollBarStyle};
    /// # let k = Kit::neutral(true);
    /// # let style = ScrollBarStyle::from_kit(&k);
    /// # let (viewport, jump_button) = (el(), el());
    /// # let _ =
    /// col().key("timeline").child(viewport.key("scroll").scroll_bar_styled(style.hover_target()))
    ///     .child(jump_button)
    ///     .scroll_bar_hover("scroll")
    /// # ;
    /// ```
    fn scroll_bar_hover(self, viewport_key: &str) -> El;
}

impl ScrollBar for El {
    #[track_caller]
    fn scroll_bar(self, k: &Kit) -> El {
        wrap(ScrollBarStyle::from_kit(k), self, Location::caller())
    }

    #[track_caller]
    fn scroll_bar_styled(self, style: ScrollBarStyle) -> El {
        wrap(style, self, Location::caller())
    }

    #[track_caller]
    fn scroll_bars_xy(self, k: &Kit) -> El {
        let style = ScrollBarStyle::from_kit(k);
        wrap_xy(style, style.horizontal(), self, Location::caller())
    }

    #[track_caller]
    fn scroll_bars_xy_styled(self, mut vertical: ScrollBarStyle, mut horizontal: ScrollBarStyle) -> El {
        vertical.track.x = false;
        horizontal.track.x = true;
        wrap_xy(vertical, horizontal, self, Location::caller())
    }

    fn scroll_bar_hover(self, viewport_key: &str) -> El {
        let area_seg = rune::path_segment(&[viewport_key, "-scroll-area"].concat());
        self.bind_path(move |scope, patch| {
            let bars = bar_map();
            let scope = scope.to_owned();
            let area_seg = area_seg.clone();
            patch.on_hover_change_any(move |inside, tx| {
                tx.live_only();
                let now = tx.clock();
                for bar in bars_for_hover(&bars, &scope, &area_seg).into_iter().flatten() {
                    bar.note_now(now);
                    bar.hover_target(inside);
                }
            });
        })
    }
}

/// Resolves the scroll bar (and its horizontal twin, if mounted on the same `scroll_xy` area)
/// whose wrapper ends with `area_seg` nearest `scope` in the tree: inside `scope` first, then
/// walking up ancestors innermost-first (matching `El::wheel_scrolls`), preferring mounted bars
/// (`Rc::strong_count > 1`) when more than one path is cached.
fn bars_for_hover(slot: &RefCell<BarMap>, scope: &str, area_seg: &str) -> [Option<Rc<Bar>>; 2] {
    let guard = slot.borrow();
    let bars = &guard.0;
    let mut cur = Some(scope);
    while let Some(prefix) = cur {
        let mut mounted: Option<(&str, &Rc<Bar>)> = None;
        let mut any: Option<(&str, &Rc<Bar>)> = None;
        for (path, bar) in bars.iter() {
            if path.rsplit('/').next() != Some(area_seg) {
                continue;
            }
            let in_scope = path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'));
            if !in_scope {
                continue;
            }
            let better = |best: Option<(&str, &Rc<Bar>)>| {
                best.is_none_or(|(bp, _)| (path.len(), path.as_str()) < (bp.len(), bp))
            };
            if Rc::strong_count(bar) > 1 && better(mounted) {
                mounted = Some((path.as_str(), bar));
            }
            if better(any) {
                any = Some((path.as_str(), bar));
            }
        }
        if let Some((path, bar)) = mounted.or(any) {
            let horiz = bars.get(&[path, "#x"].concat()).cloned();
            return [Some(bar.clone()), horiz];
        }
        cur = prefix.rsplit_once('/').map(|(parent, _)| parent);
    }
    [None, None]
}

impl ScrollBarStyle {
    /// Wraps a viewport whose parent determines its width and height independently of its rows.
    /// The positioned wrapper keeps the viewport's outer placement. Both the viewport and the
    /// overlay track are pinned out of flow. Use [`ScrollBar::scroll_bar_styled`] for content-sized viewports.
    #[track_caller]
    pub fn fill_viewport(self, viewport: El) -> El {
        let site = Location::caller();
        let (_, key, outer, viewport) = viewport.wrap_scroll_area((site.file(), site.line(), site.column()));
        attach(self, &key, outer, viewport.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
    }
}

pub(crate) fn wrap(style: ScrollBarStyle, viewport: El, site: &'static Location<'static>) -> El {
    let (_area, key, outer, viewport) = viewport.wrap_scroll_area((site.file(), site.line(), site.column()));
    attach(style, &key, outer, viewport)
}

fn wrap_xy(vertical: ScrollBarStyle, horizontal: ScrollBarStyle, viewport: El, site: &'static Location<'static>) -> El {
    let (_area, key, outer, viewport) = viewport.wrap_scroll_area((site.file(), site.line(), site.column()));
    attach_xy(vertical, horizontal, &key, outer, viewport)
}

/// `scroll_bar(&k, "rows-area", "scroll", viewport)`: `viewport`, a vertical scroll viewport
/// ([`El::scroll`]) with key `key`, in a column keyed `area` with a scroll bar over its right
/// edge. Size the column as the viewport would be sized, and let the viewport fill it
/// (`.grow(1.0)` or `.shrink()` with `.min_h(0.0)`), or call [`ScrollBar::scroll_bar`] /
/// [`Kit::scroll_bar`] directly on the sized viewport.
pub fn scroll_bar(k: &Kit, area: &str, key: &str, viewport: El) -> El {
    attach(ScrollBarStyle::from_kit(k), key, col().key(area), viewport.key(key))
}

fn show_overlay(mode: ShowMode) -> bool {
    match mode {
        ShowMode::Always => false,
        ShowMode::Overlay => true,
        ShowMode::System => rune::system_scroll_bars().is_overlay(rune::system_scroller_overlay()),
    }
}

fn attach_overlay_hit(
    host: El,
    bar: &Rc<Bar>,
    place: impl Fn(El) -> El,
    delay: f32,
    on_drag: Rc<dyn Fn(&mut rune::Drag, &mut rune::Tx)>,
) -> El {
    let d_main = on_drag.clone();
    let main = place(el().key("press-strip").absolute(0.0, 0.0))
        .live_opacity(bar.hit.smooth_with(rune::Anim::INSTANT).rest_with(rune::Anim::INSTANT))
        .on_drag_any(move |d, tx| d_main(d, tx));
    let host = host.child(main);
    if delay > 0.0 {
        let hover = place(el().key("press-hover").absolute(0.0, 0.0))
            .live_opacity(
                bar.hover_hit.smooth_with(rune::Anim { delay, ..rune::Anim::INSTANT }).rest_with(rune::Anim::INSTANT),
            )
            .on_drag_any(move |d, tx| on_drag(d, tx));
        host.child(hover)
    } else {
        host
    }
}

fn build_track(
    bar: &Rc<Bar>,
    style: ScrollBarStyle,
    overlay: bool,
    track_key: &'static str,
    target: String,
    jumps: bool,
) -> El {
    let (drag, follows) = (bar.clone(), target.clone());
    let on_drag: Rc<dyn Fn(&mut rune::Drag, &mut rune::Tx)> = Rc::new(move |d: &mut rune::Drag, tx: &mut rune::Tx| {
        drag.note_now(tx.clock());
        drag.drag(&target, jumps, d, tx);
    });
    let slot = el().key("thumb-slot").absolute(0.0, 0.0).live_rect(bar.slot.smooth(style.track.tint)).child(
        el().key("thumb")
            .absolute(0.0, 0.0)
            .live_rect(bar.thumb.smooth(style.track.tint))
            .radius(style.thumb_radius())
            .live_fill(bar.fill.smooth(style.track.tint)),
    );
    // A wheel over the bar is the viewport's, the track standing beside it rather than in it, on
    // either axis: a sideways wheel over a table's bar scrolls the table, and a vertical wheel
    // over it chains on up from the table to the pane that holds it.
    let mut track = el()
        .key(track_key)
        .absolute(0.0, 0.0)
        .live_rect(&bar.track)
        .live_opacity(bar.opacity.smooth_with(style.track.enter).rest_with(style.track.leave))
        .a11y_hidden()
        .wheel_scrolls(follows);
    if style.track_fill.is_some() || style.track_hover.is_some() {
        track = track.live_fill(bar.track_fill.smooth(style.track.tint));
    }
    if let Some((width, color)) = style.track_border {
        let sides = if style.track.x { [width, 0.0, 0.0, 0.0] } else { [0.0, 0.0, 0.0, width] };
        track = track.border_sides(sides, color).live_border(&bar.track_border);
    }
    if style.track.arrow > 0.0 {
        let (start_ic, end_ic) = if style.track.x { (&ARROW_LEFT, &ARROW_RIGHT) } else { (&ARROW_UP, &ARROW_DOWN) };
        let mut start = rune::icon(start_ic, style.track.arrow)
            .key("arrow-start")
            .absolute(0.0, 0.0)
            .live_rect(&bar.arrow_start)
            .live_fill(bar.arrow_start_fill.smooth(style.track.tint))
            .live_text_color(bar.arrow_start_ink.smooth(style.track.tint));
        let mut end = rune::icon(end_ic, style.track.arrow)
            .key("arrow-end")
            .absolute(0.0, 0.0)
            .live_rect(&bar.arrow_end)
            .live_fill(bar.arrow_end_fill.smooth(style.track.tint))
            .live_text_color(bar.arrow_end_ink.smooth(style.track.tint));
        if style.track.x {
            start = start.mirror_in_rtl();
            end = end.mirror_in_rtl();
        }
        track = track.child(start).child(end);
    }
    // The transparent area beyond a thumb-only thumb belongs to the viewport, and an overlay bar
    // that is faded out, fading past its hold, or still settling its edge-hover reveal passes
    // presses through to underlying controls rather than capturing drags on an invisible strip.
    let gated_overlay = overlay && !style.track.gutter;
    if style.track.thumb_only {
        let slot = if gated_overlay {
            attach_overlay_hit(
                slot,
                bar,
                |e| e.live_rect(bar.slot_hit.smooth(style.track.tint)),
                style.reveal_hit_delay(),
                on_drag,
            )
        } else {
            slot.on_drag_any(move |d, tx| on_drag(d, tx))
        };
        track.child(slot)
    } else if gated_overlay {
        attach_overlay_hit(track, bar, |e| e.live_rect(&bar.hit_rect), style.reveal_hit_delay(), on_drag).child(slot)
    } else {
        track.on_drag_any(move |d, tx| on_drag(d, tx)).child(slot)
    }
}

fn attach(style: ScrollBarStyle, key: &str, outer: El, viewport: El) -> El {
    let overlay = show_overlay(style.track.show);
    let jumps = rune::system_scroller_jumps();
    let key = key.to_owned();
    let certified_native = style.is_certified_vertical_native();
    let viewport = viewport.bind_path(move |viewport_path, patch| {
        let area_path = viewport_path.rsplit_once('/').map_or("", |(p, _)| p);
        let watch = kept(area_path);
        if certified_native {
            patch.native_scroll_chrome(pose_chrome::driver(watch, overlay));
        } else {
            patch.on_scroll_offset(move |at| watch.follow_with_corner(at, overlay, 0.0));
        }
    });
    outer
        .bind_path(move |area_path, patch| {
            let bar = kept(area_path);
            bar.restyle_with_corner(style, 0.0);
            let target = rune::child_path(area_path, &key);
            let track = build_track(&bar, style, overlay, "scroll-bar", target, jumps);
            let (moved, left) = (bar.clone(), bar);
            patch
                .on_pointer_move_any(move |p, tx| {
                    tx.live_only();
                    moved.note_now(tx.clock());
                    moved.pointer(p);
                })
                .on_hover_change_any(move |inside, tx| {
                    tx.live_only();
                    left.note_now(tx.clock());
                    left.area_hover(inside);
                })
                .child(track);
        })
        .child(viewport)
}

fn attach_xy(vertical: ScrollBarStyle, horizontal: ScrollBarStyle, key: &str, outer: El, viewport: El) -> El {
    let v_overlay = show_overlay(vertical.track.show);
    let h_overlay = show_overlay(horizontal.track.show);
    let jumps = rune::system_scroller_jumps();
    let key = key.to_owned();
    let viewport = viewport.bind_path(move |viewport_path, patch| {
        let area_path = viewport_path.rsplit_once('/').map_or("", |(p, _)| p);
        let v_watch = kept(area_path);
        let h_watch = kept(&[area_path, "#x"].concat());
        patch.on_scroll_offset(move |at| {
            let mut drawn = at;
            drawn.viewport = at.drawn;
            let (cv, ch) = resolve_corners(drawn, &v_watch.style(), &h_watch.style());
            v_watch.follow_with_corner(at, v_overlay, cv);
            h_watch.follow_with_corner(at, h_overlay, ch);
        });
    });
    outer
        .bind_path(move |area_path, patch| {
            let v_bar = kept(area_path);
            let h_bar = kept(&[area_path, "#x"].concat());
            let (cv, ch) = resolve_corners(v_bar.pos.get(), &vertical, &horizontal);
            v_bar.restyle_with_corner(vertical, cv);
            h_bar.restyle_with_corner(horizontal, ch);
            let target = rune::child_path(area_path, &key);
            let v_track = build_track(&v_bar, vertical, v_overlay, "scroll-bar", target.clone(), jumps);
            let h_track = build_track(&h_bar, horizontal, h_overlay, "scroll-bar-x", target, jumps);
            let (v_moved, h_moved) = (v_bar.clone(), h_bar.clone());
            patch
                .on_pointer_move_any(move |p, tx| {
                    tx.live_only();
                    let now = tx.clock();
                    v_moved.note_now(now);
                    h_moved.note_now(now);
                    v_moved.pointer(p);
                    h_moved.pointer(p);
                })
                .on_hover_change_any(move |inside, tx| {
                    tx.live_only();
                    let now = tx.clock();
                    v_bar.note_now(now);
                    h_bar.note_now(now);
                    v_bar.area_hover(inside);
                    h_bar.area_hover(inside);
                })
                .child(v_track)
                .child(h_track);
        })
        .child(viewport)
}

#[cfg(test)]
mod hit_tests;
#[cfg(test)]
mod motion_tests;
#[cfg(test)]
mod pitch_tests;
#[cfg(test)]
mod pose_chrome_tests;
#[cfg(test)]
mod style_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod visibility_tests;
#[cfg(test)]
mod windows_tests;
#[cfg(test)]
mod xy_tests;

#[cfg(test)]
#[test]
fn filled_timeline_remount_matches_root_solved_scroll_bar() {
    fn view(reference: &bool, cx: &mut rune::Cx<bool>) -> El {
        let _ = rune::memo::layout_with("timeline", |rect| (rect[2] / 8.0) as u32);
        if *reference {
            // A whole-rect subscription always requires the normal root solve.
            let _ = cx.layout("timeline");
        }
        let list = col().key("timeline").w_full().growth(rune::GrowthSpec::default()).virtual_rows(
            300,
            28.0,
            |_: &bool, i| format!("row-{i}").into(),
            |_: &bool, _| el().w_full().h(28.0),
        );
        let vp = col()
            .key("scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(list);
        let style = ScrollBarStyle::native(Color::BLACK, Color::WHITE).inside();
        let wrapped = if *reference { vp.scroll_bar_styled(style) } else { style.fill_viewport(vp) };
        col().size(400.0, 300.0).child(el().key("header").h(36.0)).child(wrapped)
    }

    let make = |reference| rune::Runtime::new(reference, view, (400.0, 300.0), rune::Env::new(true, 1.25));
    let geometry = |rt: &rune::Runtime<bool>| {
        rt.elements()
            .into_iter()
            .map(|e| (e.path, e.rect.map(f32::to_bits), e.target.map(f32::to_bits), e.visible.map(f32::to_bits)))
            .collect::<Vec<_>>()
    };
    let (mut candidate, mut reference) = (make(false), make(true));
    let dt = 1.0 / 120.0;
    candidate.frame(0.0);
    reference.frame(0.0);
    while candidate.frame(dt) | reference.frame(dt) {}
    assert_eq!(geometry(&candidate), geometry(&reference));
    for _ in 0..16 {
        for rt in [&mut candidate, &mut reference] {
            rt.wheel(190.0, 150.0, -110.0);
            rt.frame(dt);
        }
        assert_eq!(geometry(&candidate), geometry(&reference));
    }
    assert!(reference.stats.remounts > 0);
    assert_eq!(reference.stats.bounded_remounts, 0);
    // The baseline layout engine has no subtree solver and rejects both before inspecting reads.
    if reference.stats.remount_cross_boundary_reasons.layout_read > 0 {
        assert!(candidate.stats.bounded_remounts > 0, "{:?}", candidate.stats);
    } else {
        assert!(reference.stats.remount_blocked_sizing_or_epoch > 0);
    }
}
