use rune_el::el::text_spec::style_ref::*;
use crate::{Family, OpticalSize, TextStyle};
use std::rc::Rc;
    use super::*;

    #[test]
    fn four_way_probe_keeps_colliding_regular_and_semibold_shared() {
        let reg = TextStyle::new(14.0, 400.0);
        let semi = TextStyle::new(14.0, 600.0);
        let r1 = StyleRef::from_style(reg);
        let s1 = StyleRef::from_style(semi);
        let r2 = StyleRef::from_style(reg);
        let s2 = StyleRef::from_style(semi);
        assert!(StyleRef::ptr_eq(&r1, &r2), "14pt regular reused despite hash collision with 14pt semibold");
        assert!(StyleRef::ptr_eq(&s1, &s2), "14pt semibold reused despite hash collision with 14pt regular");
        assert!(StyleRef::from_style(crate::tok::type_::BODY).0.is_none(), "BODY stays unallocated None");
        let unique = TextStyle::new(37.25, 456.0);
        let u = StyleRef::from_style(unique);
        let weak = Rc::downgrade(u.0.as_ref().unwrap());
        drop(u);
        assert!(weak.upgrade().is_none(), "transient style drops when last StyleRef drops");
    }

    #[test]
    fn two_slot_mru_is_bit_exact_and_never_retains_stale_styles() {
        let title = TextStyle::new(15.0, 600.0).lh(20.0);
        let detail = TextStyle::new(12.0, 400.0).lh(16.0);
        let mono = TextStyle::new(12.0, 400.0).lh(16.0).mono();
        let named = TextStyle::new(13.0, 500.0).family(Family::Named("Inter Display"));
        let neg_zero = TextStyle { tracking: -0.0, ..detail };
        let italic = TextStyle { italic: true, ..detail };
        let opt_fixed = TextStyle { optical_size: OpticalSize::Fixed(12.0), ..detail };
        let with_var = TextStyle { variations: "wght=550,opsz=14", ..detail };
        let with_feat = TextStyle { features: "tnum=1,ss01=1", ..detail };

        let t1 = StyleRef::from_style(title);
        let d1 = StyleRef::from_style(detail);
        // Alternating between two styles hits the 2-slot MRU with zero allocation.
        let before = crate::tooling::test_alloc::allocs();
        for _ in 0..32 {
            let t = StyleRef::from_style(title);
            let d = StyleRef::from_style(detail);
            assert!(StyleRef::ptr_eq(&t, &t1));
            assert!(StyleRef::ptr_eq(&d, &d1));
        }
        assert_eq!(crate::tooling::test_alloc::allocs() - before, 0);

        // Distinct bit-level styles never alias an MRU entry.
        let distinct = [
            StyleRef::from_style(mono),
            StyleRef::from_style(named),
            StyleRef::from_style(neg_zero),
            StyleRef::from_style(italic),
            StyleRef::from_style(opt_fixed),
            StyleRef::from_style(with_var),
            StyleRef::from_style(with_feat),
        ];
        for s in &distinct {
            assert!(!StyleRef::ptr_eq(s, &d1));
            assert!(!StyleRef::ptr_eq(s, &t1));
        }
        assert!(StyleRef::ptr_eq(&StyleRef::from_style(with_var), &distinct[5]));
        assert!(StyleRef::ptr_eq(&StyleRef::from_style(with_feat), &distinct[6]));

        // Dropping the last strong owner immediately invalidates the MRU weak ref.
        let transient = TextStyle::new(41.5, 475.0);
        let tr = StyleRef::from_style(transient);
        let weak = Rc::downgrade(tr.0.as_ref().unwrap());
        drop(tr);
        assert!(weak.upgrade().is_none(), "MRU must hold Weak so transient style drops immediately");
        let tr2 = StyleRef::from_style(transient);
        assert!(tr2.matches(transient));
    }
