//! Deferred inspection of the presented frame's elements from a handler or `poll`.

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{ElementsReadFn, FrameDamageReadFn, PickRead};
use crate::states::StateAccess;
use crate::{ElementInfo, FrameDamage, Tx};

impl Tx {
    /// Read every element of the last presented frame, as
    /// [`Runtime::elements`](crate::Runtime::elements) lists them. Runs `f` after this handler,
    /// before its view commit, like [`Tx::element_at`]. Nothing is built or copied when unused,
    /// and multiple calls in the same dispatch share one built list. Queries made by `f` itself
    /// wait until the next frame.
    ///
    /// ```
    /// use rune::{Color, Cx, El, Env, Runtime, Tx, el};
    ///
    /// #[derive(Default)]
    /// struct State { bordered: usize }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     el().key("card").size(80.0, 40.0).border(1.0, Color::WHITE).on_press(|_: &mut State, tx: &mut Tx| {
    ///         tx.read_elements(|s: &mut State, elements, _| {
    ///             s.bordered = elements.iter().filter(|e| e.border_color.is_some()).count();
    ///         });
    ///     })
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// let (x, y) = rt.find("card").unwrap();
    /// rt.pointer_down(x, y);
    /// rt.pointer_up(x, y);
    /// rt.frame(0.0);
    /// assert_eq!(rt.state.bordered, 1);
    /// ```
    pub fn read_elements<S: 'static>(&mut self, f: impl FnOnce(&mut S, &[ElementInfo], &mut Tx) + 'static) {
        let f: ElementsReadFn = Box::new(move |s, elements, tx| {
            if let Some(s) = s.cast::<S>() { f(s, elements, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::Elements { f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::read_elements`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect presented elements without naming `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped.
    pub fn read_elements_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, &[ElementInfo], &mut Tx) + 'static,
    ) {
        let f: ElementsReadFn = Box::new(move |s, elements, tx| f(StateAccess::new(s), elements, tx));
        self.cold_mut().pick_reads.push(PickRead::Elements { f: Rc::new(Cell::new(Some(f))) });
    }

    /// Read the last commit's rebuilt/repainted element paths and the last presented frame's
    /// damage rectangles, as [`Runtime::frame_damage`](crate::Runtime::frame_damage) returns them.
    /// Runs `f` after this handler, before its view commit, like [`Self::read_elements`]. Nothing
    /// is allocated per frame when unused, and multiple calls in the same dispatch share one
    /// snapshot. Queries made by `f` itself wait until the next frame.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, Tx, el};
    ///
    /// #[derive(Default)]
    /// struct State { last_commit: u64, rebuilt: usize }
    ///
    /// fn view(_: &State, _: &mut Cx<State>) -> El {
    ///     el().key("card").size(80.0, 40.0).on_press(|_: &mut State, tx: &mut Tx| {
    ///         tx.read_frame_damage(|s: &mut State, dmg, _| {
    ///             s.last_commit = dmg.commit;
    ///             s.rebuilt = dmg.rebuilt.len();
    ///         });
    ///     })
    /// }
    ///
    /// let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// rt.click("card");
    /// assert!(rt.state.last_commit >= 1);
    /// assert!(rt.state.rebuilt >= 1);
    /// ```
    pub fn read_frame_damage<S: 'static>(&mut self, f: impl FnOnce(&mut S, &FrameDamage, &mut Tx) + 'static) {
        let f: FrameDamageReadFn = Box::new(move |s, damage, tx| {
            if let Some(s) = s.cast::<S>() { f(s, damage, tx); }
        });
        self.cold_mut().pick_reads.push(PickRead::FrameDamage { f: Rc::new(Cell::new(Some(f))) });
    }

    /// [`Self::read_frame_damage`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can inspect rebuild markers and presented damage without naming `S`.
    pub fn read_frame_damage_erased(
        &mut self,
        f: impl FnOnce(StateAccess<'_>, &FrameDamage, &mut Tx) + 'static,
    ) {
        let f: FrameDamageReadFn = Box::new(move |s, damage, tx| f(StateAccess::new(s), damage, tx));
        self.cold_mut().pick_reads.push(PickRead::FrameDamage { f: Rc::new(Cell::new(Some(f))) });
    }
}
