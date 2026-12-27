use std::cell::RefCell;
use std::rc::Rc;

use super::{EmbedObservability, FrameSummary};
use crate::frame::stage::{FrameStage, StageBoundary, StageGuard};
use crate::runtime::Runtime;
use crate::{App, AppSpec, Env, FrameGate, FrameObservation, el};

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Stage(FrameStage, StageBoundary, Option<u64>),
    Encoded(u64),
}

#[test]
fn embed_observability_emits_redraw_end_before_encoded_with_matching_seq() {
    let seen: Rc<RefCell<Vec<Seen>>> = Rc::new(RefCell::new(Vec::new()));
    let cb = Rc::clone(&seen);
    let gate = FrameGate::new(true);
    let mut app = App::new(AppSpec::new("embed-obs", (100.0, 60.0), || (), |_, _| el()))
        .on_frame_observation_when(gate.clone(), move |ev| match ev {
            FrameObservation::Stage(s)
                if matches!(s.stage(), FrameStage::Redraw | FrameStage::Runtime) =>
            {
                cb.borrow_mut().push(Seen::Stage(s.stage(), s.boundary(), s.seq()));
            }
            FrameObservation::Encoded(f) => {
                cb.borrow_mut().push(Seen::Encoded(f.seq()));
            }
            _ => {}
        });

    let mut obs = EmbedObservability::default();
    obs.set(app.observability.take(), Some("ios-main"));
    let rt = Runtime::new((), |_, _| el(), (100.0, 60.0), Env::default());

    // Drawn frame 0: Redraw::Begin -> Runtime -> Redraw::End -> Encoded(0).
    let scope = obs.begin(false);
    {
        let _runtime = StageGuard::enter(FrameStage::Runtime);
    }
    let drawn = FrameSummary { drew: true, cpu_us: 250, ..Default::default() };
    obs.finish(scope, &drawn, None, rt.core());

    // Suspended frame emits nothing and does not advance seq.
    let suspended = obs.begin(true);
    obs.finish(suspended, &FrameSummary::default(), None, rt.core());

    // Drawn frame 1 while gate is disabled emits nothing, then frame 2 resumes.
    gate.set_enabled(false);
    let gated = obs.begin(false);
    obs.finish(gated, &drawn, None, rt.core());

    gate.set_enabled(true);
    let scope2 = obs.begin(false);
    obs.finish(scope2, &drawn, None, rt.core());

    assert_eq!(
        *seen.borrow(),
        vec![
            Seen::Stage(FrameStage::Redraw, StageBoundary::Begin, Some(0)),
            Seen::Stage(FrameStage::Runtime, StageBoundary::Begin, Some(0)),
            Seen::Stage(FrameStage::Runtime, StageBoundary::End, Some(0)),
            Seen::Stage(FrameStage::Redraw, StageBoundary::End, Some(0)),
            Seen::Encoded(0),
            Seen::Stage(FrameStage::Redraw, StageBoundary::Begin, Some(2)),
            Seen::Stage(FrameStage::Redraw, StageBoundary::End, Some(2)),
            Seen::Encoded(2),
        ]
    );
}
