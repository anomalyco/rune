//! A requested deadline no clock can reach: it never arms a wake and never panics.

use super::*;
use crate::{Cx, El, Env, Runtime};

fn view(_: &(), _: &mut Cx<()>) -> El { crate::el() }

#[test]
fn an_unreachable_deadline_never_arms_a_wake() {
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::default());
    rt.core_mut().wake_at(f64::INFINITY);
    assert_eq!(rt.wake_deadline(), None, "an infinite deadline never wakes");
    rt.core_mut().wake_at(f64::MAX);
    assert_eq!(rt.wake_deadline(), Some(31_536_000.0), "a deadline past Duration's range waits a year");
    rt.core_mut().wake_at(1.5);
    assert_eq!(rt.wake_deadline(), Some(1.5), "reachable deadlines still arm");
}
