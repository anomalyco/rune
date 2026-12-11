use super::*;

#[test]
fn wrap_rows_registers_rest_hook_without_touching_wrap_widths() {
    struct App {
        show: bool,
        slot: Rc<RefCell<Option<Rc<RefCell<GutterCaches>>>>>,
    }
    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let out = if s.show {
            LineNumberGutter::new("alpha beta gamma delta epsilon zeta eta theta")
                .wrap_width(Some(40.0))
                .build(&Kit::neutral(true))
        } else {
            el()
        };
        *s.slot.borrow_mut() = Some(gutter_caches_slot());
        out
    }
    std::thread::spawn(|| {
        let cap = Rc::new(RefCell::new(None));
        let mut rt = rune::Runtime::new(
            App { show: true, slot: Rc::clone(&cap) },
            view,
            (200.0, 120.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let slot = cap.borrow().clone().unwrap();
        assert!(slot.borrow().wrap_rows_bytes() > 0, "expected wrap measurement to populate wrap_rows");
        // Advance one commit without the gutter so wrap_rows entries are stale, then rest.
        rt.update(|s, _| s.show = false);
        rt.frame(0.0);
        rt.rest();
        #[cfg(not(target_arch = "wasm32"))]
        assert!(
            slot.borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET / 4,
            "native visible rest keeps recent wrap_rows bounded by the 25% warm floor",
        );
        #[cfg(target_arch = "wasm32")]
        assert_eq!(slot.borrow().wrap_rows_bytes(), 0, "wrap_rows must rest without touching wrap_widths");
        // Updating wrap_widths afterward rests both caches on the runtime's slot.
        assert!(slot.borrow_mut().update_wrap_width(1, 120.0));
        rt.update(|s, _| s.show = true);
        rt.frame(0.0);
        assert!(slot.borrow().wrap_rows_bytes() > 0);
        rt.update(|s, _| s.show = false);
        rt.frame(0.0);
        rt.rest();
        #[cfg(not(target_arch = "wasm32"))]
        assert!(slot.borrow().wrap_rows_bytes() <= WRAP_ROWS_BUDGET / 4);
        #[cfg(target_arch = "wasm32")]
        assert_eq!(slot.borrow().wrap_rows_bytes(), 0);
        assert_eq!(slot.borrow().wrap_width(1), None);
    })
    .join()
    .unwrap();
}
