//! The harness the runtime's exhaustive walks share: every sequence of an alphabet up to a depth,
//! from each of a walk's seeds, dealt out as jobs of two-letter prefixes (alphabet² per seed) to
//! workers that draw on one budget for the whole test process, so walks that run at once share
//! the machine's cores instead of each starting its own threads.
//!
//! A walker starts every sequence from its seed (`Walker::start`) and compares after every
//! letter (`Walker::step`). Visiting a prefix on its own is a start and the prefix's steps, each
//! compared, which is exactly how every longer sequence that begins with it starts. So when a
//! walker's start checks nothing about what the last sequence left, `Prefixes::Covered` plays
//! only the full-length sequences, and every shorter one is checked as the opening of the first
//! of them that continues it with the alphabet's first letter. A walker whose start does check
//! what the last sequence left (an assertion in its reset, a comparison right after it) takes
//! `Prefixes::Visited`: every prefix is played as its own sequence, so that check runs after each.

use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

/// Letters each job fixes: `alphabet.len()^SHARD` jobs per seed.
const SHARD: usize = 2;

/// One walk's runtime and reference, started over for every sequence.
pub(super) trait Walker {
    /// What a sequence starts from (a seeded selection, a titlebar with or without caption
    /// buttons); `()` when every sequence starts the same.
    type Seed: Copy + Debug + Sync;
    type Letter: Copy + Debug + Sync;
    /// Back to the seed's state, running any check the walker makes there.
    fn start(&mut self, seed: Self::Seed) -> Result<(), String>;
    /// Plays one letter on both sides and compares what each left.
    fn step(&mut self, letter: Self::Letter) -> Result<(), String>;
}

/// Whether a walk plays each prefix as its own sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Prefixes {
    /// Only full-length sequences play; each checks its prefixes on the way.
    Covered,
    /// Every sequence from one letter to the full length plays from its own start.
    Visited,
}

/// What a walk checked.
#[derive(Debug, Default)]
pub(super) struct Outcome {
    /// Distinct sequences, of every length from one letter up, checked after each of their steps.
    pub(super) sequences: usize,
    /// Full-length sequences played.
    pub(super) leaves: usize,
    /// The first sequence that differed, per worker that found one.
    pub(super) failures: Vec<String>,
}

/// Plays every sequence of `alphabet` up to `depth` letters from each seed, and asserts that none
/// differed and that every one was checked. Returns how many were.
pub(super) fn walk_all<W: Walker>(
    new: impl Fn() -> W + Sync,
    seeds: &[W::Seed],
    alphabet: &[W::Letter],
    depth: usize,
    prefixes: Prefixes,
) -> usize {
    let outcome = run(new, seeds, alphabet, depth, prefixes);
    println!("{} sequences up to length {depth}", outcome.sequences);
    assert!(outcome.failures.is_empty(), "sequences differ from the reference: {:#?}", outcome.failures);
    let expected: usize = seeds.len() * (1..=depth as u32).map(|n| alphabet.len().pow(n)).sum::<usize>();
    assert_eq!(outcome.sequences, expected, "every sequence ran");
    assert_eq!(outcome.leaves, seeds.len() * alphabet.len().pow(depth as u32), "every full-length sequence ran");
    outcome.sequences
}

/// `walk_all` without the assertions.
pub(super) fn run<W: Walker>(
    new: impl Fn() -> W + Sync,
    seeds: &[W::Seed],
    alphabet: &[W::Letter],
    depth: usize,
    prefixes: Prefixes,
) -> Outcome {
    assert!(depth > 0 && !alphabet.is_empty() && !seeds.is_empty(), "a walk has letters to play");
    let plan = Plan { seeds, alphabet, depth, shard: SHARD.min(depth), prefixes };
    let jobs = Jobs { next: AtomicUsize::new(0), count: seeds.len() * plan.per_seed(), stop: AtomicBool::new(false) };
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(jobs.count);
    let tallies: Vec<Outcome> = std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..workers).map(|_| scope.spawn(|| work(&new, &plan, &jobs))).collect();
        // The test's own thread works too, under the same budget.
        let mut tallies = vec![work(&new, &plan, &jobs)];
        for helper in helpers {
            tallies.push(helper.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        }
        tallies
    });
    let mut outcome = Outcome::default();
    for tally in tallies {
        outcome.sequences += tally.sequences;
        outcome.leaves += tally.leaves;
        outcome.failures.extend(tally.failures);
    }
    outcome
}

/// The walker threads running in this process, across every walk: no more at once than the
/// machine has cores.
struct Budget {
    free: Mutex<usize>,
    changed: Condvar,
}

fn budget() -> &'static Budget {
    static BUDGET: OnceLock<Budget> = OnceLock::new();
    BUDGET.get_or_init(|| Budget {
        free: Mutex::new(std::thread::available_parallelism().map_or(4, |n| n.get())),
        changed: Condvar::new(),
    })
}

/// Wakes every worker waiting on the budget to look again: a permit came back, or a walk ran
/// out of jobs and its waiting workers can leave. The lock is taken and dropped first, so a
/// waiter between its check and its wait still hears it.
fn wake_waiters() {
    let budget = budget();
    drop(budget.free.lock().unwrap_or_else(PoisonError::into_inner));
    budget.changed.notify_all();
}

/// One walk's jobs, dealt out in order.
struct Jobs {
    next: AtomicUsize,
    count: usize,
    /// A worker found a difference or panicked: the others stop at their next sequence.
    stop: AtomicBool,
}

impl Jobs {
    fn stopped(&self) -> bool { self.stop.load(Ordering::Relaxed) }

    fn done(&self) -> bool { self.stopped() || self.next.load(Ordering::Relaxed) >= self.count }

    fn take(&self) -> Option<usize> {
        if self.stopped() {
            return None;
        }
        let job = self.next.fetch_add(1, Ordering::Relaxed);
        if job < self.count {
            return Some(job);
        }
        wake_waiters();
        None
    }

    fn halt(&self) {
        self.stop.store(true, Ordering::Relaxed);
        wake_waiters();
    }
}

/// A worker's share of the budget, given back when it finishes or panics.
struct Permit<'a> {
    jobs: &'a Jobs,
}

impl<'a> Permit<'a> {
    /// Waits for a share of the budget, or for the walk to have nothing left for this worker.
    fn acquire(jobs: &'a Jobs) -> Option<Self> {
        let budget = budget();
        let free = budget.free.lock().unwrap_or_else(PoisonError::into_inner);
        let mut free = budget.changed.wait_while(free, |free| *free == 0 && !jobs.done()).unwrap_or_else(PoisonError::into_inner);
        if jobs.done() {
            return None;
        }
        *free -= 1;
        Some(Self { jobs })
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.jobs.stop.store(true, Ordering::Relaxed);
        }
        *budget().free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        budget().changed.notify_all();
    }
}

/// Takes jobs until the walk runs out, building its walker on its first job.
fn work<W: Walker>(new: &(impl Fn() -> W + Sync), plan: &Plan<'_, W>, jobs: &Jobs) -> Outcome {
    let mut tally = Outcome::default();
    let Some(_permit) = Permit::acquire(jobs) else { return tally };
    let mut walker = None;
    while let Some(job) = jobs.take() {
        let walker = walker.get_or_insert_with(new);
        if let Err(why) = plan.job(walker, job, jobs, &mut tally) {
            tally.failures.push(why);
            jobs.halt();
            break;
        }
    }
    tally
}

struct Plan<'a, W: Walker> {
    seeds: &'a [W::Seed],
    alphabet: &'a [W::Letter],
    depth: usize,
    /// Letters a job fixes.
    shard: usize,
    prefixes: Prefixes,
}

impl<W: Walker> Plan<'_, W> {
    fn per_seed(&self) -> usize { self.alphabet.len().pow(self.shard as u32) }

    /// Plays every sequence job `job` owns: those that begin with its seed and prefix.
    fn job(&self, walker: &mut W, job: usize, jobs: &Jobs, tally: &mut Outcome) -> Result<(), String> {
        let seed = self.seeds[job / self.per_seed()];
        let mut digits = vec![0; self.shard];
        let mut rest = job % self.per_seed();
        for digit in digits.iter_mut().rev() {
            *digit = rest % self.alphabet.len();
            rest /= self.alphabet.len();
        }
        match self.prefixes {
            Prefixes::Visited => {
                // A prefix shorter than a job belongs to the job that continues it with the
                // alphabet's first letters.
                for k in 1..self.shard {
                    if digits[k..].iter().all(|&d| d == 0) {
                        self.visit_one(walker, seed, &digits[..k], tally)?;
                    }
                }
                self.visit(walker, seed, &mut digits, jobs, tally)
            }
            Prefixes::Covered => {
                let shard = self.shard;
                digits.resize(self.depth, 0);
                loop {
                    if jobs.stopped() {
                        return Ok(());
                    }
                    self.play(walker, seed, &digits)?;
                    tally.leaves += 1;
                    // Each prefix counts once: on the sequence that continues it with first letters.
                    tally.sequences += (1..=self.depth).filter(|&k| digits[k..].iter().all(|&d| d == 0)).count();
                    if !advance(&mut digits[shard..], self.alphabet.len()) {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Plays `sequence` and every longer one that begins with it.
    fn visit(&self, walker: &mut W, seed: W::Seed, sequence: &mut Vec<usize>, jobs: &Jobs, tally: &mut Outcome) -> Result<(), String> {
        if jobs.stopped() {
            return Ok(());
        }
        self.visit_one(walker, seed, sequence, tally)?;
        if sequence.len() == self.depth {
            return Ok(());
        }
        for letter in 0..self.alphabet.len() {
            sequence.push(letter);
            self.visit(walker, seed, sequence, jobs, tally)?;
            sequence.pop();
        }
        Ok(())
    }

    fn visit_one(&self, walker: &mut W, seed: W::Seed, sequence: &[usize], tally: &mut Outcome) -> Result<(), String> {
        self.play(walker, seed, sequence)?;
        tally.sequences += 1;
        if sequence.len() == self.depth {
            tally.leaves += 1;
        }
        Ok(())
    }

    /// Starts from `seed` and plays `sequence`, naming the shortest opening of it that differed.
    fn play(&self, walker: &mut W, seed: W::Seed, sequence: &[usize]) -> Result<(), String> {
        let label = if self.seeds.len() > 1 { format!("{seed:?} ") } else { String::new() };
        walker.start(seed).map_err(|why| format!("{label}seeded: {why}"))?;
        for (i, &letter) in sequence.iter().enumerate() {
            if let Err(why) = walker.step(self.alphabet[letter]) {
                let letters: Vec<W::Letter> = sequence[..=i].iter().map(|&l| self.alphabet[l]).collect();
                return Err(format!("{label}{letters:?}: {why}"));
            }
        }
        Ok(())
    }
}

/// The next sequence in order, as an odometer over `base` letters; false after the last.
fn advance(digits: &mut [usize], base: usize) -> bool {
    for digit in digits.iter_mut().rev() {
        *digit += 1;
        if *digit < base {
            return true;
        }
        *digit = 0;
    }
    false
}

// The harness's own walks, over a recorder that keeps every sequence it was compared after.

use std::collections::HashMap;

/// Records every sequence it compared after, and how often each was the whole of a played
/// sequence; differs on `fail`.
struct Recorder<'a> {
    seen: &'a Mutex<HashMap<(u8, Vec<u8>), usize>>,
    whole: &'a Mutex<HashMap<(u8, Vec<u8>), usize>>,
    seed: u8,
    sequence: Vec<u8>,
    fail: Option<&'a [u8]>,
}

impl Recorder<'_> {
    fn flush(&mut self) {
        if !self.sequence.is_empty() {
            *self.whole.lock().unwrap().entry((self.seed, self.sequence.clone())).or_default() += 1;
        }
    }
}

impl Walker for Recorder<'_> {
    type Seed = u8;
    type Letter = u8;

    fn start(&mut self, seed: u8) -> Result<(), String> {
        self.flush();
        self.seed = seed;
        self.sequence.clear();
        Ok(())
    }

    fn step(&mut self, letter: u8) -> Result<(), String> {
        self.sequence.push(letter);
        *self.seen.lock().unwrap().entry((self.seed, self.sequence.clone())).or_default() += 1;
        if self.fail == Some(self.sequence.as_slice()) { return Err("differs".to_owned()) }
        Ok(())
    }
}

impl Drop for Recorder<'_> {
    fn drop(&mut self) { self.flush(); }
}

fn all(seeds: u8, letters: u8, depth: usize) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    for seed in 0..seeds {
        let mut level: Vec<Vec<u8>> = vec![Vec::new()];
        for _ in 0..depth {
            level = level.iter().flat_map(|s| (0..letters).map(move |l| [s.as_slice(), &[l]].concat())).collect();
            out.extend(level.iter().map(|s| (seed, s.clone())));
        }
    }
    out
}

#[allow(clippy::type_complexity)]
fn record(seeds: &[u8], alphabet: &[u8], depth: usize, prefixes: Prefixes, fail: Option<&[u8]>)
    -> (Outcome, HashMap<(u8, Vec<u8>), usize>, HashMap<(u8, Vec<u8>), usize>) {
    let (seen, whole) = (Mutex::new(HashMap::new()), Mutex::new(HashMap::new()));
    let outcome = run(|| Recorder { seen: &seen, whole: &whole, seed: 0, sequence: Vec::new(), fail }, seeds, alphabet, depth, prefixes);
    (outcome, seen.into_inner().unwrap(), whole.into_inner().unwrap())
}

#[test]
fn a_covered_walk_compares_after_every_step_of_every_sequence() {
    for depth in 1..=4 {
        let (outcome, seen, whole) = record(&[0, 1], &[0, 1, 2], depth, Prefixes::Covered, None);
        let expected = all(2, 3, depth);
        assert!(outcome.failures.is_empty());
        assert_eq!(outcome.sequences, expected.len(), "depth {depth}");
        assert_eq!(outcome.leaves, 2 * 3usize.pow(depth as u32));
        for s in &expected {
            assert!(seen.contains_key(s), "{s:?} compared at depth {depth}");
        }
        assert_eq!(seen.len(), expected.len());
        assert!(whole.keys().all(|(_, s)| s.len() == depth), "only full-length sequences play");
        assert!(whole.values().all(|&n| n == 1), "each plays once");
    }
}

#[test]
fn a_visited_walk_plays_every_prefix_as_its_own_sequence() {
    for depth in 1..=4 {
        let (outcome, seen, whole) = record(&[0, 1], &[0, 1, 2], depth, Prefixes::Visited, None);
        let expected = all(2, 3, depth);
        assert!(outcome.failures.is_empty());
        assert_eq!(outcome.sequences, expected.len(), "depth {depth}");
        assert_eq!(outcome.leaves, 2 * 3usize.pow(depth as u32));
        assert_eq!(seen.len(), expected.len());
        assert_eq!(whole.len(), expected.len(), "every sequence plays from its own start");
        assert!(expected.iter().all(|s| whole.get(s) == Some(&1)), "each once");
    }
}

#[test]
fn a_difference_names_the_shortest_sequence_and_stops_the_walk() {
    for prefixes in [Prefixes::Covered, Prefixes::Visited] {
        let (outcome, _, _) = record(&[0], &[0, 1, 2], 4, prefixes, Some(&[2, 0, 1][..]));
        assert_eq!(outcome.failures, vec!["[2, 0, 1]: differs".to_owned()], "{prefixes:?}");
    }
}
