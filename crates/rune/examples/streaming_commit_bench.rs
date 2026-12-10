//! Headless streaming commit benchmark: 3,000 rows, 25 mounted, cached sidebar and rows.
//! cargo run --profile perf -p rune --example streaming_commit_bench --features frame-profile
//! Commit includes view and layout; GPU upload/presentation are excluded.
use rune::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, col, el, memo, region_with, row, text};

#[global_allocator]
static ALLOC: procwatch::alloc::Counting = procwatch::alloc::Counting::system();

const ROWS: usize = 3_000;
const FRAMES: usize = 480;

struct State {
    keys: Vec<String>,
    revision: u64,
    versioned: bool,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let sidebar = region_with("sidebar", (), || {
        col().key("sidebar").w(220.0).h_full().children((0..40).map(|i| {
            row().h(20.0).child(text(format!("Conversation {i}")).font(TextStyle::new(12.0, 400.0)))
                .child(el().size(8.0, 8.0).fill(Color::WHITE))
        }))
    });
    let mut rows = col().key("rows").w_full().growth(GrowthSpec::default())
        .virtual_rows(ROWS, 72.0,
            |s: &State, i| s.keys[i].as_str().into(),
            |s: &State, i| {
                let revision = if i == ROWS - 1 { s.revision } else { 0 };
                memo(&s.keys[i], revision, || {
                    col().w_full().h(72.0).padding(6.0).gap(3.0)
                        .child(row().gap(6.0)
                            .child(el().size(14.0, 14.0).fill(Color::WHITE))
                            .child(text(format!("Message {i}")).font(TextStyle::new(12.0, 600.0))))
                        .child(text(format!("Streaming response revision {revision}: deterministic text payload"))
                            .font(TextStyle::new(13.0, 400.0)))
                        .child(el().h(2.0).w(200.0 + (revision % 50) as f32).fill(Color::WHITE))
                })
            }).virtual_overscan(1.0, 0.5);
    if s.versioned { rows = rows.virtual_rows_version(0); }
    row().w_full().h_full().child(sidebar)
        .child(col().key("scroll").grow(1.0).h_full()
            .scroll(ScrollSpec { stick_bottom: true }).child(rows))
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn main() {
    assert!(!cfg!(debug_assertions), "use --profile perf");
    let check = std::env::args().any(|arg| arg == "--check");
    for versioned in [false, true] {
        for hz in [60, 120] {
            let mut rt = Runtime::new(State {
                keys: (0..ROWS).map(|i| format!("message-{i:04}")).collect(),
                revision: 0, versioned,
            }, view, (1440.0, 900.0), Env::new(true, 2.0));
            let mut times = Vec::with_capacity(FRAMES);
            let mut phases = [0.0; 12];
            let mut alloc_phases = [(0, 0); 6];
            let (mut count, mut size) = (0, 0);
            for f in 0..FRAMES + 60 {
                rt.state.revision += 1;
                // Force the same rebuild caused by a streaming state change, while keeping
                // the commit measurement separate from motion ticking and paint building.
                rt.invalidate();
                rune::take_frame_phases();
                rune::take_frame_allocations();
                let commits = rt.stats.commits;
                rt.frame(1.0 / hz as f64);
                let row = rune::take_frame_phases();
                let allocations = rune::take_frame_allocations();
                let used = (allocations[1].0, allocations[1].1);
                if f >= 60 {
                    assert_eq!(rt.stats.commits - commits, 1, "one streaming commit per frame");
                    times.push(row[1] * 1000.0);
                    for (sum, value) in phases.iter_mut().zip(row) { *sum += value * 1000.0; }
                    for (sum, value) in alloc_phases.iter_mut().zip(allocations) { sum.0 += value.0; sum.1 += value.1; }
                    count += used.0;
                    size += used.1;
                }
            }
            let mounted = rt.elements().iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("message-"))).count();
            assert!((20..=30).contains(&mounted), "mounted {mounted}");
            if check {
                assert!(count <= FRAMES as u64 * 120, "streaming allocation budget: {count} in {FRAMES} commits");
                assert_eq!(alloc_phases[5], (0, 0), "steady apply must allocate nothing");
            }
            let p50 = percentile(&mut times, 0.5);
            let p95 = percentile(&mut times, 0.95);
            println!("ALLOC_PHASES {:?}", alloc_phases.map(|(a,b)| (a / FRAMES as u64, b / FRAMES as u64)));
            let means = phases.map(|v| v / FRAMES as f64);
            println!("METRIC versioned={versioned} hz={hz} mounted={} commit_us_p50={p50:.3} commit_us_p95={p95:.3} allocs={:.1} bytes={:.1} view_us={:.3} layout_us={:.3} apply_us={:.3} commit_cpu_us={:.3}",
                mounted, count as f64 / FRAMES as f64, size as f64 / FRAMES as f64,
                means[0], means[2], means[5], means[7]);
        }
    }
}
